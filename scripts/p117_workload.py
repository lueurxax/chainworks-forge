"""Current-candidate workload adapter for the original P117 native trial drivers."""
import ast
from concurrent.futures import ThreadPoolExecutor
import gzip
import hashlib
import json
from p117_postgres import isolated_postgres, lock_command_runs
import shutil
import subprocess
from pathlib import Path
import sys
import threading
import time

from p117_evidence import PEER, PRIOR, sha256, verify_candidate
from p117_load_trace import attach_trace, require, verify_trace, writer_timings
from p117_load_search import search_protocol, search_trial, verify_search

ORDERS = {1: ('FA','AF','FA'), 10: ('AF','FA','AF')}
WAVES = 4
COMMANDS = 20


def protocol():
    return {'version':'p117_load_postgresql_v7', 'build_profile':'release, as embedded by scripts/embed-control-plane-daemon.sh',
            'preparation':'both transports require completed startup read projections for all imported targets and the paused run before provider release', 'orders':ORDERS, 'waves':WAVES, 'commands_per_kind':COMMANDS,
            'db1':{'start_ms':1000, 'alternating_command_interval_ms':120, 'reader_release_ms':4000,
                   'outcome':'first committed journal and bound domain state, 25ms monotonic polling',
                   'queue':'durable advance_run scheduled_at to started_at plus DbWriter queue/lock trace',
                   'comparison':'per kind per tier each API window nearest-rank p95 and p99 <= max corresponding file percentile; p95 < 2000 ms'},
            'db2':search_protocol(),
            'db3':'wait for imported startup jobs and retry command eligibility before first send, two arms with eight publications, four committed unread and four commands interlocked by native control_runs row locks, replay all eight, race one key against changed bytes'}


def documents():
    # Four reproducible UTF-8 histories. The original sampler chooses the same
    # 4/32 KiB windows and intentional repeats for both transports.
    return [b''.join(hashlib.sha256(f'p117-load-v1/{doc}/{line}'.encode()).hexdigest().encode() + b'\n'
                     for line in range(1024)) for doc in range(4)]


def drivers():
    sys.path.insert(0,str(PRIOR))
    import common  # imports the legacy db/measure driver; restore native-cutover lookup order
    sys.path.insert(0,str(PRIOR))
    import load
    import verify_load
    import summarize
    return load, verify_load, summarize


FAILURE_READS = {
    'artifact-index.json': """SELECT a.run_id,a.stage_id,a.name,a.agent_execution_id,
        ai.artifact_id IS NOT NULL AS indexed FROM artifacts a
        LEFT JOIN artifact_index ai ON ai.run_id=a.run_id AND ai.artifact_id=a.id
        WHERE a.name IN ('history_alpha','history_beta') LIMIT 1000""",
    'unfinished-work.json': """SELECT id,kind,status,run_id,stage_id,attempt_count,started_at,last_error
        FROM work_items WHERE status<>'completed' ORDER BY created_at LIMIT 200"""}


def run_window(binary, digest, outfile, tier, arm):
    from p117_postgres_window import run_window as collect
    from p117_load_trace import storage_driver
    verify_candidate(binary, digest)
    driver = storage_driver()
    evidence = outfile.with_name(outfile.stem + '-fixture')
    evidence.mkdir(mode=0o700)
    with isolated_postgres(evidence) as (_, port):
        lab = driver.TrialLab(binary, port, archive_peer=arm == 'F')
        try:
            collect(lab, {'A': 'api', 'F': 'files'}[arm], tier, WAVES, COMMANDS, outfile,
                    documents(), driver)
        except Exception:
            # The cause can be minutes older than the failure. Keep the whole log.
            log = lab.root / 'daemon.log'
            if log.is_file():
                with log.open('rb') as stream, gzip.open(evidence / 'daemon.log.gz', 'wb') as kept:
                    shutil.copyfileobj(stream, kept)
            replies = lab.root / 'completed-operator-window.json'
            if replies.is_file():
                shutil.copyfile(replies, evidence / replies.name)
            if lab.observer is not None:
                try:
                    for name, sql in FAILURE_READS.items():
                        (evidence / name).write_text(json.dumps(lab.read(sql), default=str))
                    errors = [e for e in lab.log_events() if e['type'] in ('submit_error', 'fixture_error')]
                    (evidence / 'agent-errors.json').write_text(json.dumps(errors))
                except Exception as diagnostic:
                    (evidence / 'readback-error.txt').write_text(type(diagnostic).__name__)
            raise
        finally:
            # The relay reads live scopes until lab.close() joins its thread.
            try:
                lab.close()
            finally:
                if lab.observer is not None:
                    lab.observer.close()
    verify_candidate(binary, digest)


def verify_windows(binary_hash, directory, tier, candidate=None):
    _, verifier, summary = drivers()
    if not __debug__:
        raise ValueError('native workload oracles require Python assertions enabled')
    search_path = directory/'marked-search.json'
    if candidate is not None:
        search_trial(candidate,binary_hash,tier,search_path)
    search = verify_search(search_path,binary_hash,tier)
    if candidate is not None:
        (directory/'marked-search-verification.json').write_text(json.dumps(search,indent=2)+'\n')
    expected, workload = verifier.expected_workload(documents(),tier)
    observations = {}
    for repetition, order in enumerate(ORDERS[tier],1):
        for arm in order:
            path = directory / f'load-{repetition}-{arm}.json'
            raw = json.loads(path.read_text())
            if (raw.get('storage') != 'postgresql' or raw.get('wal_basis') != 'current_insert_lsn_minus_redo_lsn'
                    or raw['binary_sha256'] != binary_hash or raw['mode'] != {'A':'api','F':'files'}[arm]
                    or raw['tier'] != tier or raw['waves'] != WAVES):
                raise ValueError(f'window identity mismatch: {path.name}')
            recovery = raw['fixture_recovery']
            prepared = {raw['workload_frozen_transports'][0]['run_id'],
                        *(row['run_id'] for row in raw['operator_frozen_transports'])}
            if (len(prepared) != 2 * COMMANDS + 1 or recovery['completed'] != sorted(prepared)
                    or not 0 <= recovery['after_ready_ms'] <= 120000):
                raise ValueError(f'operator recovery missing: {path.name}')
            check = verifier.inspect(raw,expected,workload)
            if (check['agent_concurrency_at_barrier'] != 2*tier
                    or sum(group['live'] for group in check['provider_mix']) != 2*tier):
                raise ValueError(f'unverified provider concurrency in {path.name}')
            observations[path.name] = {'sha256':sha256(path),'queue_waits':verify_trace(raw), **check}
    measured = summary.summarize(directory,tier,ORDERS[tier])
    return {'verification':observations,'comparison':measured,
            'db1_response_thresholds': (measured['all_api_inside_file_ceiling'] and measured['all_below_2s']
                and measured['errors_or_unverified']==0 and measured['matched_publications']
                and all(not w['errors'] for w in measured['windows'])
                and all(c['writer_traced']==COMMANDS and not (c['timeouts'] or c['busy'])
                        and 'followthrough_from_send_ms' in c for w in measured['windows'] for c in w['commands'].values())),
            'db2_wal_threshold':measured['all_below_warning'], 'db2_marked_search':search,
            'db2_thresholds':measured['all_below_warning'] and search['passed']}


def compete(original, changed, args, expected):
    """Deliver identical and changed bytes concurrently to the same committed key."""
    barrier = threading.Barrier(2,timeout=10)
    def call(client,request):
        barrier.wait()
        return client.call('workflow_outputs.submit',request)
    with ThreadPoolExecutor(max_workers=2) as pool:
        replay = pool.submit(call,original,args)
        other = {name:value+'\nchanged' for name,value in args['outputs'].items()}
        conflict = pool.submit(call,changed,{**args,'outputs':other})
        require(replay.result()==expected,'concurrent identical delivery changed its receipt')
        try:
            conflict.result()
        except RuntimeError as err:
            # The historical MCP fixture raises the repr of a JSON-RPC error.
            response = ast.literal_eval(str(err))
            require(response['code']==-32009 and response['message']=='WORKFLOW_OUTPUT_IDEMPOTENCY_CONFLICT',
                    'changed concurrent delivery lacked its typed conflict')
            return {'idempotency_key':args['idempotency_key'],'error':response['message'],'duplicate_equal':True}
        raise ValueError('conflicting concurrent submission was accepted')


def delivery_state(lab, arm, version):
    """Bind the finalizer's exact receipt inputs to the original release, effects and bare receiver."""
    rid = arm['run_id']
    names = ('delivery_receipt','connect_upload_receipt','git_push_receipt')
    finalizer, = [event for event in arm['peer'] if event['task']=='finalize_run_and_produce_receipts']
    history = lab.read("""SELECT v.generation,v.name,v.sha256,g.stage_execution_id,g.agent_execution_id,
                                 g.request_hash,g.idempotency_key
                          FROM workflow_output_versions v JOIN workflow_output_generations g USING(run_id,generation)
                          WHERE v.run_id=? ORDER BY v.generation,v.name""",(rid,))
    receipts = {}
    for name in names:
        pin = finalizer['inputs'][name]
        member, = [entry for entry in history if entry['name']==name]
        record = version(lab.client,rid,pin['generation'],name)
        digest = hashlib.sha256(record['content'].encode()).hexdigest()
        require(record['name']==name and record['generation']==member['generation']==pin['generation']
                and digest==record['sha256']==member['sha256']==pin['sha256']
                and json.loads(record['content'])==arm[name], 'loaded release receipt mismatch: '+name)
        receipts[name] = {'generation':record['generation'],'sha256':digest}
    effects = lab.read("""SELECT id,effect_kind,status,stage_execution_id,agent_execution_id,idempotency_key,
                                 target_key,request_fingerprint,external_write_attempted
                          FROM side_effects WHERE run_id=? ORDER BY effect_kind,id""",(rid,))
    by_kind = {item['effect_kind']:item for item in effects}
    require(len(effects)==4 and set(by_kind)=={'git_commit','git_push','build_archive','connect_upload'}
            and all(item['idempotency_key'] and item['status'] in ('settled','reconciled') for item in effects)
            and {item['effect_kind']:item['status'] for item in effects}==
                {item['effect_kind']:item['status'] for item in arm['effects']},
            'loaded release side-effect membership or disposition changed')
    git_id = (arm.get('git_push_reconciliation') or arm['receipt'])['effect_id']
    require(by_kind['git_push']['id']==git_id and [by_kind['connect_upload']['idempotency_key']]==arm['native_upload_keys'],
            'loaded delivery effect identity differs from original release')
    receiver = lab.root/'receiver.git'
    ref = 'refs/heads/'+arm['branch']
    updates = (receiver/'accepted-ref-updates').read_text().splitlines()
    commit = subprocess.check_output(['git','-C',str(receiver),'rev-parse','--verify',ref],text=True,timeout=10).strip()
    require(updates==arm['receiver_updates']==['0'*40+' '+commit+' '+ref]
            and commit==arm['receiver_commit']==arm['git_push_receipt']['commit_sha']
            and commit==arm['delivery_receipt']['release_result']['commit_sha'],
            'private Git receiver was updated again or no longer has the pinned ref')
    return {'run_id':rid,'receipts':receipts,'history':history,'effects':effects,'receiver_updates':updates,
            'receiver_commit':commit,'canonical_sha256':hashlib.sha256(
                json.dumps(arm['canonical_results'],sort_keys=True,separators=(',',':')).encode()).hexdigest()}


def postgres_restart(binary, Fixture, restart):
    """Run the original eight-command protocol on one store per arm."""
    from review_storage_fixture import Client, wait_for
    execute, facts, send_unread = restart.execute, restart.facts, restart.send_unread
    control = Fixture(binary)
    crash = None
    sockets = []
    try:
        crash = Fixture(binary)
        control.start()
        ctl=[pair for values in control.command_targets(4,"control") for pair in values.items()]
        control_responses=execute(control,ctl)
        require(all(c.get('status') == 'accepted' and c['same_request_id'] for c in control_responses),
                'DB3 control response missing, rejected or not bound to original request: ' + str(control_responses)[:650])
        control_facts=facts(control,ctl)
        control.stop()
        crash.start()
        items=[pair for values in crash.command_targets(4,"restart") for pair in values.items()]
        require(len(ctl) == len(items) == 8, 'expected four approval and four retry commands per arm')
        before_clients=[Client(crash.port,crash.token) for _ in items]
        # First four commands commit. The client's application never reads their responses.
        for (_,case),client in zip(items[:4],before_clients[:4]):
            sockets.append(send_unread(client,case))
        wait_for(lambda: all(f["unique_completed"] and f["state_verified"] for f in facts(crash,items[:4])),
                 timeout=25,description="unacknowledged committed commands")
        # Hold a different write transaction while the next requests reach the real listener.
        hold = crash.connection(read_only=False)
        try:
            hold.execute("BEGIN")
            locked = lock_command_runs(hold, [case for _, case in items[4:]])
            for (_,case),client in zip(items[4:],before_clients[4:]):
                sockets.append(send_unread(client,case))
            # Confirm a real PostgreSQL waiter. Merely sending TCP bytes and
            # finding no journal yet does not prove the crash interlock.
            def blocked_sessions():
                return hold.execute('''SELECT count(*) FROM pg_locks waiter
                    WHERE NOT waiter.granted AND pg_backend_pid()=ANY(pg_blocking_pids(waiter.pid))''').fetchone()[0]
            waiters = wait_for(blocked_sessions, timeout=2, interval=.01, description='blocked command writer')
            pre=facts(crash,items)
            require(len(pre) == 8 and all(x["unique_completed"] for x in pre[:4])
                    and all(not x["journals"] for x in pre[4:]), 'DB3 interlock did not split the eight commands')
            crash.stop(crash=True)
            require(crash.process.returncode == -9, 'DB3 daemon did not exit under the interlock')
        finally:
            try:
                hold.rollback()
            finally:
                hold.close()
        for conn in sockets:
            conn.close()
        crash.start()
        post_recovery=facts(crash,items)
        replay=execute(crash,items)
        post=facts(crash,items)
        return {"storage":"postgresql","source":"installed Forge daemon /mcp","control_responses":control_responses,"control":control_facts,
                "fault":{"sent_unread":len(items),"durable_before_kill":4,"blocked_by_write_interlock":4,
                         "delivered_tcp_requests":len(sockets),"daemon_exit_code":-9,
                         "locked_targets":locked,"observed_blocked_sessions":waiters},
                "last_pre_crash":pre,"after_restart_before_replay":post_recovery,
                "redeliveries":replay,"after_replay":post,"normalized_control_matches":post==control_facts,
                "native_version_history_and_delivery_receipts":None}
    finally:
        for conn in sockets:
            conn.close()
        try:
            control.close()
        finally:
            if crash is not None:
                crash.close()


def imported_retry_receipts(lab, targets):
    """Startup owns one catch-up per imported blocked run before retry is legal.

    This barrier only precedes the initial command batch. No waiting or
    repair is interposed between the crash, restart, observation and replay.
    """
    runs = [p['retry']['run'] for p in targets]
    require(runs and len(set(runs)) == len(runs), 'invalid retry target set')
    placeholders = ','.join('?' for _ in runs)
    rows = lab.read(f"""SELECT w.run_id, w.id, w.payload_json, w.status, c.receipt_id
        FROM work_items w LEFT JOIN public.work_item_completions c
          ON c.store_id=current_setting('chainworks.store_id') AND c.kind=w.kind
          AND c.work_item_id=w.id AND c.run_id=w.run_id AND c.attempt_count=w.attempt_count
          AND c.stage_id IS NOT DISTINCT FROM w.stage_id
        WHERE w.run_id IN ({placeholders}) AND w.kind='advance_run' ORDER BY w.run_id""", runs)
    require(len({r['run_id'] for r in rows}) == len(rows) and all(
        r['run_id'] in runs and r['status'] in {'pending', 'running', 'completed'}
        and json.loads(r['payload_json']) == {'reason': 'startup_catchup', 'run_id': r['run_id']}
        for r in rows), 'unexpected advance on imported retry target')
    return rows if len(rows) == len(runs) and all(
        r['status'] == 'completed' and r['receipt_id'] for r in rows) else None


def verify_broker_replays(receipts, conflicts):
    # The confined ACP peer receives the broker's structured JSON-RPC error.
    # Public MCP replay below independently asserts its uppercase vocabulary.
    expected = {'code': -32009, 'message': 'workflow_output_idempotency_conflict'}
    keys = ('run_id', 'stage_execution_id', 'agent_execution_id', 'scope_id')
    def owners(records):
        return {tuple(row[key] for key in keys) for row in records}
    require(len(receipts) == len(conflicts) == 2 and len(owners(receipts)) == 2
            and owners(receipts) == owners(conflicts)
            and all(e['duplicate_equal'] is True for e in receipts)
            and all(e.get('error') == expected and 'result' not in e for e in conflicts),
            'same-key duplicate/changed-body results did not match the two live submissions')


def begin_restart_capture(owner, release):
    # Both producers use fixture-events. The archived release emits a
    # finalizer report, the live provider emits timestamped per-process
    # records. Seal the verified first phase before starting the second.
    events = owner.events
    sealed = owner.root / 'release-fixture-events'
    require(events == owner.root / 'fixture-events' and not events.is_symlink()
            and not sealed.exists() and not sealed.is_symlink(), 'unexpected event directory')
    require(owner.process.poll() is not None and owner.relay is None
            and release['peer'] and owner.log_events() == release['peer'],
            'release events changed before DB3')
    events.rename(sealed)
    events.mkdir(mode=0o700)


def loaded_restart(binary, digest, deliveries):
    """Replay into the exact two retained PostgreSQL stores, preserving the release peers."""
    drivers()  # register the historical transport helpers without opening any historical DB
    import release_restart as restart
    import review_storage_fixture as common
    import p117_postgres_window as load
    from p117_load_trace import storage_driver
    driver = storage_driver()
    arms = {}
    labels = iter(('control', 'restart'))
    require(set(deliveries) == {'control', 'restart'}
            and len({lab.store_id for lab, _ in deliveries.values()}) == 2
            and len({lab.postgres_port for lab, _ in deliveries.values()}) == 1,
            'DB3 requires independent stores on the same isolated PostgreSQL instance')

    class HistoryLab(driver.PostgresLab):
        def __init__(self, candidate):
            label = next(labels)
            owner, release = deliveries[label]
            require(owner.process.poll() is not None and (owner.relay is None or owner.relay.thread is None)
                    and owner.root.parent == Path('/private/tmp') and owner.root.name.startswith('p117-db-')
                    and owner.support.is_dir(), 'DB3 requires a stopped private release lab')
            begin_restart_capture(owner, release)
            self.__dict__.update(vars(owner))
            self.release_label, self.release = label, release
            self.workspaces = list(owner.workspaces)
            self.binary = Path(candidate).resolve()
            self.observer = None
            self.relay = common.Relay(self)
            self.provider = self.root / 'p117-loaded-provider'
            with self.provider.open('x') as out:
                out.write('#!/usr/bin/python3\nEXPECT_SOURCE_SCOPE = True\n' + PEER.read_text())
            self.provider.chmod(0o700)

        def start(self):
            super().start()
            binding, = self.read(driver.PG['BINDING'])
            require(binding['store_id'] == self.store_id, 'release store identity changed on restart')

        def close(self):
            try:
                self.stop()
            finally:
                if self.observer is not None:
                    self.observer.close()

        def spawn(self, label, workflow, catalog, fixture, idea_body, **options):
            for spec in fixture['stages']['wave_0']['tasks'].values():
                spec.update(repeat=True, changed_body=True)
            return super().spawn(label, workflow, catalog, fixture, idea_body, **options)

        def command_targets(self, count, label):
            verify_candidate(binary,digest)
            self.label = label
            rid,_ = load.setup(self,'api',0,documents(),WAVES)
            self.rid = rid
            common.write(self.root/'window-start',time.monotonic())
            rows = common.wait_for(lambda: self.versions_if_complete(),timeout=150,description='eight accepted native versions')
            events = [event for event in self.log_events() if event.get('run_id')==rid and event.get('stage')=='wave_0']
            receipts = [e for e in events if e['type']=='submit']
            conflicts = [e for e in events if e['type']=='altered_replay']
            verify_broker_replays(receipts, conflicts)
            arms[label] = {'run_id':rid, 'before':rows, 'submission_receipts':[e['stage_receipt'] for e in receipts],
                           'changed_body_conflicts':[e['error'] for e in conflicts]}
            require(label==self.release_label,'release lab arm order changed')
            arms[label]['delivery_before'] = delivery_state(self,self.release,common.version)
            self.targets = super().command_targets(count,label)
            offset = (self.root / 'daemon.log').stat().st_size
            load.operator_plans(driver, self, rid, self.targets)
            arms[label]['startup'] = load.await_operator_recovery(self, rid, self.targets, offset)
            arms[label]['retry_ready'] = common.wait_for(
                lambda: imported_retry_receipts(self, self.targets), timeout=90,
                description='all imported retry targets settled before DB3')
            arms[label]['request_ids'] = [t['args']['caller_request_id'] for pair in self.targets for t in pair.values()]
            return self.targets

        def replay_publications(self):
            # Redeliver the complete original submissions, including their original
            # producer and base. An exact accepted read alone cannot prove this.
            events = [e for e in self.log_events() if e.get('run_id')==self.rid and e['type']=='submit']
            receipts = {e['agent_execution_id']:e['stage_receipt'] for e in events}
            require(len(events)==len(receipts)==2*WAVES,'missing producer receipts for restart')
            replayed = []
            for row in arms[self.label]['before']:
                aid = row['agent_execution_id']
                receipt = receipts[aid]
                args = {k:receipt[k] for k in ('run_id','stage_execution_id','agent_execution_id',
                                              'expected_generation','idempotency_key')}
                require(args['run_id']==self.rid and args['stage_execution_id']==row['stage_execution_id']
                        and args['idempotency_key']==row['idempotency_key'] and args['expected_generation']==row['expected_generation'],
                        'receipt does not bind to accepted producer and key')
                body = load.body(documents(),0,int(row['stage_id'].removeprefix('wave_')),
                                 ('history_alpha','history_beta').index(row['name'])).decode()
                args['outputs'] = {row['name']:body}
                if not replayed:
                    arms[self.label]['competing_redelivery'] = compete(
                        self.client,common.Client(self.port,self.token),args,receipt)
                repeated = self.client.call('workflow_outputs.submit',args)
                require(receipt==repeated,'changed submission receipt after replay')
                replayed.append(repeated)
            return replayed

        def versions_if_complete(self):
            rows = self.read("""SELECT g.generation,g.idempotency_key,g.request_hash,g.agent_execution_id,
                g.stage_execution_id,s.stage_id,v.name,v.sha256,p.expected_generation,
                p.request_hash AS submission_request_hash,p.output_hashes_json
                FROM workflow_output_generations g JOIN workflow_output_versions v
                USING(run_id,generation) JOIN stage_executions s ON s.id=g.stage_execution_id
                JOIN workflow_output_submissions p ON p.run_id=g.run_id AND p.agent_execution_id=g.agent_execution_id
                    AND p.stage_execution_id=g.stage_execution_id AND p.idempotency_key=g.idempotency_key
                WHERE g.run_id=? ORDER BY g.generation""",(self.rid,))
            if len(rows) < WAVES*2:
                return None
            verify_history(rows)
            verify_counts(self, self.rid)
            for row in rows:
                record = common.version(self.client,self.rid,row['generation'],row['name'])
                wave = int(row['stage_id'].removeprefix('wave_'))
                lane = ('history_alpha','history_beta').index(row['name'])
                expected = load.body(documents(),0,wave,lane)
                if (record['content'].encode() != expected or record['sha256'] != hashlib.sha256(expected).hexdigest()
                        or record['generation'] != row['generation'] or record['sha256'] != row['sha256']
                        or record['agent_execution_id'] != row['agent_execution_id']):
                    raise ValueError('exact accepted version diverged from registered source or producer')
            return rows

        def stop(self, *, crash=False):
            try:
                if (not crash and hasattr(self, 'targets') and self.label in arms and self.process
                        and self.process.poll() is None and sys.exc_info()[0] is None):
                    with driver.postgres_effects(self, self.targets) as job:
                        arms[self.label]['effects'] = job.result(timeout=90)
                    arms[self.label]['replayed_publications'] = self.replay_publications()
                    arms[self.label]['after'] = self.versions_if_complete()
                    arms[self.label]['delivery_after'] = delivery_state(self,self.release,common.version)
            finally:
                super().stop(crash=crash)

    verify_candidate(binary,digest)
    result = postgres_restart(binary, HistoryLab, restart)
    verify_candidate(binary,digest)
    if set(arms) != {'control','restart'}:
        raise ValueError('missing matched loaded restart arm')
    def logical(rows):
        return sorted((r['stage_id'],r['name'],r['sha256']) for r in rows)
    checks = {
        'pinned_versions_and_publication_keys_stable':all(a['before']==a.get('after') for a in arms.values()),
        'matched_control_history':logical(arms['control']['before'])==logical(arms['restart']['before']),
        'eight_replayed_commands':len(result['after_replay'])==8 and len(result['redeliveries'])==8,
        'same_journal_and_outcome_as_control':result['normalized_control_matches'],
        'restart_preserved_committed_prefix':committed_prefix(result),
        'all_submission_receipts_replayed':all(len(a['replayed_publications'])==2*WAVES for a in arms.values()),
        'concurrent_changed_body_conflicts':all(a['competing_redelivery']['duplicate_equal'] and
            a['competing_redelivery']['error']=='WORKFLOW_OUTPUT_IDEMPOTENCY_CONFLICT' for a in arms.values()),
        'all_command_effects_observed':all(len(a['effects'])==len(set(a['request_ids']))==8
            and {e['request_id'] for e in a['effects']}==set(a['request_ids']) for a in arms.values()),
        'control_verified':len(result['control_responses'])==8 and all(c['status']=='accepted' and c['same_request_id'] for c in result['control_responses']),
        'replay_verified':all(c['status']=='accepted' and c['same_request_id'] for c in result['redeliveries'])
            and all(c['unique_completed'] and c['state_verified'] for c in result['after_replay']),
    }
    checks['pinned_delivery_receipts_and_effects_stable'] = all(
        arm['delivery_before']==arm.get('delivery_after') for arm in arms.values())
    checks['matched_delivery_results'] = (
        arms['control']['delivery_before']['canonical_sha256']==arms['restart']['delivery_before']['canonical_sha256']
        and arms['control']['delivery_before']['run_id']!=arms['restart']['delivery_before']['run_id'])
    result['native_version_history_and_delivery_receipts'] = 'See arms.<arm>.delivery_before and delivery_after'
    return {'checks':checks,'arms':arms,'command_interlock':result,'binary_sha256':digest,
            'remaining':'Independent Connect receiver comparison by caller'}


def verify_counts(lab, rid):
    # The PostgreSQL observer binds one positional argument per marker.
    counts, = lab.read("""SELECT
        (SELECT count(*) FROM workflow_output_submissions WHERE run_id=?) AS staged,
        (SELECT count(*) FROM workflow_output_generations WHERE run_id=?) AS generations,
        (SELECT count(*) FROM workflow_output_versions WHERE run_id=?) AS versions""", (rid,) * 3)
    require(counts == dict(staged=2*WAVES, generations=2*WAVES, versions=2*WAVES),
            'unexpected unbound submission, generation or version')


def verify_history(rows):
    expected = {(f'wave_{i}',name) for i in range(WAVES) for name in ('history_alpha','history_beta')}
    require([r['generation'] for r in rows]==list(range(1,2*WAVES+1))
            and {(r['stage_id'],r['name']) for r in rows}==expected
            and len({r['idempotency_key'] for r in rows})==len({r['agent_execution_id'] for r in rows})==2*WAVES
            and all(json.loads(r['output_hashes_json'])=={r['name']:r['sha256']} for r in rows),
            'publication count, producer, key or staged output hash mismatch')


def committed_prefix(result):
    pre,post = result['last_pre_crash'],result['after_restart_before_replay']
    return (len(pre)==len(post)==8 and pre[:4]==post[:4]==result['after_replay'][:4]
            and all(r['unique_completed'] and r['state_verified'] for r in pre[:4])
            and all(not r['journals'] for r in pre[4:]+post[4:])
            and result['fault']['daemon_exit_code']==-9 and result['fault']['delivered_tcp_requests']==8)
