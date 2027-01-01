#!/usr/bin/env python3
"""P117 load measurement oracles. No daemon, networking, or Docker required."""
from contextlib import nullcontext
import copy
from datetime import datetime, timezone
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0,str(SCRIPTS))
import p117_workload as workload
import p117_load_search as search
import p117_load_trace as trace


def writer(request,kind,ordinal=0):
    journal = 'journal-'+request
    return {'run_id':'run-'+request,'request_id':request,'journal_id':journal,'kind':kind,'command':kind,'ordinal':ordinal,
            'write_id_hash':hashlib.sha256(journal.encode()).hexdigest()[:16],
            'accepted':True,'send_ms':3800,'reply_ms':4010,'latency_ms':210,
            'writer_execution_start_ms':4002,'writer_commit_ms':4008,
            'queue_wait_ms':110,'lock_wait_ms':0,'busy_retries':0}


def marked():
    publications = []
    for i in range(2*search.WAVES):
        digest=hashlib.sha256(str(i).encode()).hexdigest()
        publications.append({'run_id':'r','stage_id':'wave_'+str(i//2),'agent_execution_id':str(i),
                             'backend':search.POSTGRES,'event_id':10+i,'generation':i+1,
                             'name':('proposal_review_alpha','proposal_review_beta')[i%2],
                             'sha256':digest,'expected_sha256':digest,'observed_sha256':digest})
    mark = dict(publications[2])
    source = {'run_id':'r','name':mark['name'],'source_sha256':mark['sha256'],'producing_generation':mark['generation']}
    hit = {'run_id':'r','producing_generation':mark['generation'],'sources':[source]}
    commands = [writer(f'{kind}-{i}',kind,i) for i in range(2) for kind in ('approve','retry')]
    return {'runs':['r'],'saturation':{'peers':[{},{}]},'release_ms':4000,
            'waiting_at_release':sorted(row['write_id_hash'] for row in commands),'release_wall_ms':4000,
            'locked_targets': sorted('run-'+k+'-'+str(i) for k in ('approve','retry') for i in range(2)),
            'clock_drift_ms':.01,'accepted_at_release':3,'publications':publications,'marked':mark,
            'wal_samples':[[3000,4096],[4000,8192],[5000,8192]],'projection_released_ms':4050,
            'lag_read':{'start_ms':4020,'end_ms':4025,'sha256':mark['sha256']},
            'operator':commands,
            'search':[{'start_ms':4001,'end_ms':4015,'hits':[]},
                      {'start_ms':4026,'end_ms':4040,'hits':[]},
                      {'start_ms':4100,'end_ms':4150,'hits':[hit],'accepted_before':4,'accepted_count':4}]}


class SearchTests(unittest.TestCase):
    def test_exact_hash_during_lag_and_authorized_match(self):
        observed = search.verify_observations(marked(),1)
        self.assertEqual(len(observed['queued_request_ids']),4)
        self.assertEqual(observed['visible_during_publication_ms'],150)

    def test_fixture_principal_reload_waits_only_during_initialization(self):
        message = str({'code':-32000, 'message':'unauthorized',
                       'data':{'request_id':'761360cc-2375-4db4-b174-71cf45f08980'}})
        for scenario in ('pending','broken','refused'):
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as folder:
                lab = Mock(root=Path(folder),port=0,token='private-fixture')
                lab.auth = lab.root/'auth'/'principals.json'
                lab.auth.parent.mkdir()
                lab.auth.write_text(json.dumps({'schema_version':1,'principals':[
                    {'id':'p117-isolated-operator','class':'operator','token':lab.token}]}))
                client = Mock()
                client.call.return_value = {'total':0,'hits':[]}
                driver = Mock()
                driver.wait_for.side_effect = lambda ready,**_:ready() or ready() or ready()
                if scenario=='pending':
                    driver.Client.side_effect = [RuntimeError('HTTP 401: pending'),RuntimeError(message),client]
                    got = search.agent_history(driver,lab,{'run_id':'r'})
                    self.assertEqual(got['principal']['run_scope'],['r'])
                    self.assertEqual(driver.Client.call_count,3)
                    client.call.assert_called_once()
                elif scenario=='broken':
                    driver.Client.side_effect = RuntimeError('invalid fixture')
                    with self.assertRaisesRegex(RuntimeError,'invalid fixture'):
                        search.agent_history(driver,lab,{'run_id':'r'})
                    driver.Client.assert_called_once()
                else:
                    driver.Client.return_value = client
                    client.call.side_effect = RuntimeError(message)
                    with self.assertRaisesRegex(RuntimeError,'unauthorized'):
                        search.agent_history(driver,lab,{'run_id':'r'})
                    driver.Client.assert_called_once()
                    client.call.assert_called_once()

    def test_agent_history_requires_registered_scope_and_exact_source(self):
        sample = marked()
        result = {'principal':{'id':'p117-history-reader','class':'agent','run_scope':['r']},
                  'method':'review_history.search.v1',
                  'arguments':{'run_id':'r','query':'проверка','language':'ru','limit':100},
                  'hits':sample['search'][-1]['hits'], 'total':1, 'complete':True}
        self.assertTrue(search.verify_agent_history(result,sample['marked'])['passed'])
        for mutation in ('class','scope','query','extra','generation','hash','partial'):
            row = copy.deepcopy(result)
            if mutation == 'class':
                row['principal']['class'] = 'operator'
            elif mutation == 'scope':
                row['principal']['run_scope'].append('other')
            elif mutation == 'query':
                row['arguments']['run_id'] = 'other'
            elif mutation == 'extra':
                row['hits'][0]['sources'].append({'run_id':'other'})
            elif mutation == 'generation':
                row['hits'][0]['producing_generation'] += 1
            elif mutation == 'hash':
                row['hits'][0]['sources'][0]['source_sha256'] = 'wrong'
            else:
                row['complete'] = False
            with self.subTest(mutation=mutation), self.assertRaises(ValueError):
                search.verify_agent_history(row,sample['marked'])

    def test_marked_commands_reject_unrelated_run_locks(self):
        data = marked()
        data['locked_targets'][0] = 'unrelated'
        with self.assertRaisesRegex(ValueError, 'cohort differs'):
            search.marked_commands(data)

    def test_nonvacuous_writer_queue_and_all_http_replies(self):
        data = marked()
        for row in data['operator']:
            row['queue_wait_ms']=0
        with self.assertRaisesRegex(ValueError,'no proven queued writer'):
            search.verify_observations(data,1)
        data['operator'][0]['queue_wait_ms']=3
        self.assertEqual(len(search.marked_commands(data)),1)
        data['operator'][-1].update(reply_ms=34001,latency_ms=30201)
        with self.assertRaisesRegex(ValueError,'30 seconds'):
            search.verify_observations(data,1)

    def test_reader_release_must_follow_an_observed_waiting_command(self):
        for change in ({'waiting_at_release':[]}, {'waiting_at_release':['0'*16]},
                       {'release_ms':3999.5}):
            data = marked()
            data.update(change)
            with self.subTest(change=change),self.assertRaisesRegex(ValueError,'observed waiting command'):
                search.marked_commands(data)

    def queue_line(self, ms, event, key='0123456789abcdef', operation='command.RetryStage'):
        stamp = datetime.fromtimestamp(1_000_000+ms/1000,timezone.utc).isoformat(timespec='microseconds')
        return (f'{stamp} DEBUG db::pool: PostgreSQL command {event} '
                f'db_operation="{operation}" write_id_hash={key}\n').encode()

    def await_queue(self, log, moments):
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            (root/'daemon.log').write_bytes(b'before\n'+log)
            with patch.object(search.time,'sleep'):
                return search.await_waiting_commands(SimpleNamespace(root=root),len(b'before\n'),1_000_000,
                                                     iter(moments).__next__)

    def test_reader_waits_for_a_command_that_is_still_queued(self):
        waiting = self.queue_line(4050,'queued')
        # Too early, then queued for less than the proof, then released.
        self.assertEqual(self.await_queue(waiting,[3990,4100,4151]),['0123456789abcdef'])
        # A partial record or an executing command proves no waiting command.
        for log in (waiting[:-20], waiting+self.queue_line(4060,'executing'),
                    self.queue_line(4050,'queued',operation='command.CancelRun')):
            self.assertEqual(self.await_queue(log,[4200,5100,5200]),[])
        with self.assertRaisesRegex(ValueError,'twice'):
            self.await_queue(waiting*2,[4200])

    def test_search_does_not_accept_same_bytes_or_name_only(self):
        for field in ('producing_generation','source_sha256','run_id','name'):
            data = marked()
            data['search'][2]['hits'][0]['sources'][0][field]='wrong'
            with self.subTest(field=field),self.assertRaises(ValueError):
                search.verify_observations(data,1)

    def test_search_requires_another_publication_on_both_sides_of_visibility(self):
        for before,count in ((3,4),(4,search.WAVES*2)):
            data = marked()
            data['search'][2].update(accepted_before=before,accepted_count=count)
            with self.subTest(count=count),self.assertRaises(ValueError):
                search.verify_observations(data,1)

    def test_thresholds_and_missed_exact_read(self):
        for key in ('late','wal','stale','wrong_exact','already_indexed','wrong_tier','hash','writer','drift'):
            data = marked()
            if key=='late':
                data['search'][2]['end_ms']=34000.1
            if key=='wal':
                data['wal_samples'][0][1]=128*1024*1024
            if key=='stale':
                data['marked']['generation']=1
            if key=='wrong_exact':
                data['lag_read']['sha256']='x'
            if key=='already_indexed':
                data['search'][1]['hits']=data['search'][2]['hits']
            if key=='wrong_tier':
                data['runs'].append('other')
            if key=='hash':
                data['publications'][-1]['observed_sha256']='bad'
            if key=='writer':
                data['operator'][0]['write_id_hash']='bad'
            if key=='drift':
                data['clock_drift_ms']=5
            with self.subTest(key=key),self.assertRaises(ValueError):
                search.verify_observations(data,1)

    def test_unavailable_fixture_cannot_be_a_pass_or_replace_existing_measurements(self):
        with tempfile.TemporaryDirectory() as name,patch.dict(os.environ,{'CHAINWORKS_P117_DB2_DOCKER':'0'}):
            binary=Path(name)/'candidate'
            binary.write_bytes(b'candidate')
            digest=workload.sha256(binary)
            out=Path(name)/'sample.json'
            self.assertFalse(search.verify_search(out,digest,1)['passed'])
            search.search_trial(binary,digest,1,out)
            result=search.verify_search(out,digest,1)
            self.assertFalse(result['passed'])
            self.assertEqual(result['status'],'not_run')
            with self.assertRaisesRegex(ValueError,'refusing'):
                search.search_trial(binary,digest,1,out)


def command_window():
    spec = importlib.util.spec_from_file_location('p115_samples',SCRIPTS/'review-storage-load-test.py')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    base=module.complete_windows()[0]
    queue={}
    for row,effect in zip(base['commands'],base['effects']):
        kind=row['kind']
        request=row['request_id']
        schedule=1000+120*(row['ordinal']*2+(kind=='retry'))
        row.update(command=kind,reply_ms=20,scheduled_ms=schedule,queue_wait_ms=0,lock_wait_ms=0,busy_retries=0,
                   writer_execution_start_ms=12,writer_commit_ms=19,
                   write_id_hash=hashlib.sha256(row['journal_id'].encode()).hexdigest()[:16])
        effect.update(from_send_ms=10,after_reply_ms=0)
        rid=row['run_id']
        item={'kind':'advance_run','run_id':rid,'id':'work-'+rid,'payload':{'run_id':rid},'attempt_count':1,
              'status':'completed','created_at':'2026-01-01T00:00:00Z','approval_decided_at':'2026-01-01T00:00:00Z',
              'scheduled_at':'2026-01-01T00:00:00Z','started_at':'2026-01-01T00:00:02Z',
              'completed_at':'2026-01-01T00:00:03Z','scheduled_to_claim_ms':2000,'coordination_claims_before':2}
        queue[request]=[item]
        if kind=='approve':
            queue[request].append({**item,'id':'second-'+rid,'payload':{'run_id':rid,'reason':'state_transition',
                                                                       'from':'approve','to':'operator_done'}})
        else:
            item.update(authority_id='a',source_command_journal_id=row['journal_id'],
                        target_stage_execution_id=effect['effect_stage_execution_id'])
            item['payload'].update(reason='operator_full_stage_retry',source_work_item_id=item['id'],
                                   source_stage_execution_id=row['original_stage_execution_id'],
                                   target_stage_execution_id=effect['effect_stage_execution_id'],retry_authority_id='a')
        for entry in queue[request]:
            entry['receipt_id'] = trace.digest_json(['advance_run', entry['id'], 1, entry['completed_at']])[:32]
    return {'storage':'postgresql','store_id':'store','operator':base['commands'],'operator_followthrough':base['effects'],'advance_run':queue,
            'operator_frozen_transports':[{'run_id':row['run_id']} for row in base['commands']],
            'effect_clock_zero':base['effect_clock_zero'],'effect_poll_seconds':base['effect_poll_seconds']}


class AbsoluteLatencyTests(unittest.TestCase):
    WARNING = 128 * 2**20

    def window(self, tier, latency=300):
        operator = [dict(command=kind, ordinal=i, accepted=True, journal_unique=True, state_verified=True, latency_ms=latency,
                         queue_wait_ms=5, lock_wait_ms=0, send_ms=1000, reply_ms=1000 + latency)
                    for kind in ('approve', 'retry') for i in range(workload.COMMANDS)]
        runs = [f'run-{i}' for i in range(2 * workload.COMMANDS + 1)]
        raw = dict(storage='postgresql', wal_basis='current_insert_lsn_minus_redo_lsn', binary_sha256='digest', tier=tier,
                   waves=workload.WAVES, fixture_recovery=dict(completed=sorted(runs), after_ready_ms=10),
                   workload_frozen_transports=[dict(run_id=runs[0])], operator_frozen_transports=[dict(run_id=r) for r in runs[1:]],
                   publications=[{}] * (8 * tier), registered_work_bundles=8 * tier, operator=operator,
                   operator_followthrough=[dict(command=r['command'], verified=True, from_send_ms=400) for r in operator],
                   process_samples=[[0, dict(active_runs=tier, active_agents=2 * tier)]],
                   reader=dict(release_ms=900, outstanding_at_release=0, last_outstanding_reply_after_release_ms=0,
                               baseline_bytes=1, pinned_peak_bytes=2, window_peak_bytes=3, whole_workload_wal_peak_bytes=3,
                               exact_while_pinned=True, queue_depth_lower_upper_at_release=[1, 1]),
                   accepted_count_samples=[[5000, 8 * tier]], drain_accepted_count_samples=[], provider_finishes=[dict(at_ms=9000)],
                   fixture_errors=[], submissions=[], wal_samples=[[0, 3]])
        return self.timed(raw)

    def timed(self, raw):
        verifier, summary = workload.drivers()
        raw['latencies_ms'] = {kind: {f'p{p}': summary.percentile([
            r['latency_ms'] for r in raw['operator'] if r['command'] == kind and r['accepted'] and r['journal_unique'] and r['state_verified']], p)
            for p in (95, 99)} for kind in ('approve', 'retry')}
        return raw

    def verdict(self, change=lambda raw: None, tier=1, repetition=2):
        verifier, _ = workload.drivers()
        live = dict(agent_concurrency_at_barrier=2 * tier, provider_mix=[dict(live=2 * tier)])
        with tempfile.TemporaryDirectory() as name:
            for i in range(1, workload.REPETITIONS + 1):
                raw = self.window(tier)
                if i == repetition:
                    change(raw)
                    self.timed(raw)
                (Path(name) / f'load-{i}.json').write_text(json.dumps(raw))
            with (patch.object(workload, 'verify_search', return_value=dict(passed=True)),
                  patch.object(workload, 'verify_trace', return_value={}), patch.object(verifier, 'inspect', return_value=live)):
                return workload.verify_windows('digest', Path(name), tier)

    def test_every_window_and_command_is_judged_by_its_own_p95(self):
        for tier in workload.TIERS:
            result = self.verdict(tier=tier)
            self.assertTrue(result['db1_response_thresholds'] and result['db2_thresholds'])
            self.assertEqual(result['comparison']['accepted_commands'], 2 * workload.COMMANDS * workload.REPETITIONS)

        def slow(kind, count, latency):
            def change(raw):
                for row in [r for r in raw['operator'] if r['command'] == kind][:count]:
                    row.update(latency_ms=latency, reply_ms=row['send_ms'] + latency)
            return change
        for kind in ('approve', 'retry'):
            for repetition in range(1, workload.REPETITIONS + 1):
                with self.subTest(kind=kind, repetition=repetition):
                    self.assertFalse(self.verdict(slow(kind, 2, 2000), repetition=repetition)['db1_response_thresholds'])
        # The p99 is reported. One slow command of twenty moves it and not the p95.
        result = self.verdict(slow('retry', 1, 5000))
        self.assertTrue(result['db1_response_thresholds'])
        self.assertGreater(max(w['commands']['retry']['p99'] for w in result['comparison']['windows']), 2000)

    def test_one_bad_command_or_window_error_fails_db1(self):
        for name, change in (
                ('refused', lambda raw: raw['operator'][0].update(accepted=False)),
                ('second journal entry', lambda raw: raw['operator'][0].update(journal_unique=False)),
                ('unverified state', lambda raw: raw['operator'][0].update(state_verified=False)),
                ('timeout', lambda raw: raw['operator'][0].update(timeout=True)),
                ('busy', lambda raw: raw['operator'][0].update(busy=True)),
                ('untraced', lambda raw: raw['operator'][0].pop('queue_wait_ms')),
                ('no durable completion time', lambda raw: [r.pop('from_send_ms') for r in raw['operator_followthrough']]),
                ('window error', lambda raw: raw.update(fixture_errors=['peer failed']))):
            with self.subTest(name=name):
                self.assertFalse(self.verdict(change)['db1_response_thresholds'])
        for name, change in (('lost command', lambda raw: raw['operator'].pop()),
                             ('repeated command', lambda raw: raw['operator'][0].update(ordinal=1)),
                             ('unfinished effect', lambda raw: raw['operator_followthrough'][0].update(verified=False)),
                             ('lost publication', lambda raw: raw['publications'].pop())):
            with self.subTest(name=name), self.assertRaises(AssertionError):
                self.verdict(change)
        for change in (lambda raw: raw.update(binary_sha256='other'), lambda raw: raw.update(tier=10),
                       lambda raw: raw.update(waves=1), lambda raw: raw['operator_frozen_transports'].pop()):
            with self.assertRaises(ValueError):
                self.verdict(change)

    def test_each_registered_publication_is_accepted_once_with_its_own_bytes(self):
        verifier, _ = workload.drivers()
        tier = 1
        expected, registered = verifier.expected_workload(workload.documents(), tier)
        raw = self.window(tier)
        operator = raw['operator']
        for i, row in enumerate(operator):
            row.update(run_id=f'target-{i}', request_id=f'request-{i}', scheduled_ms=row['send_ms'])
        raw.update(publications=[dict(run_id='load', stage=stage, name=name, sha256=digest, generation=i + 1)
                                 for i, ((_, stage, name), digest) in enumerate(expected.items())],
                   workload_frozen_transports=[dict(run_id='load', artifact_transport='versioned_api')],
                   operator_frozen_transports=[dict(run_id=r['run_id'], artifact_transport='versioned_api') for r in operator],
                   operator_followthrough=[dict(run_id=r['run_id'], command=r['command'], verified=True) for r in operator],
                   submissions=[dict(duplicate_equal=True if i < 2 * tier else None) for i in range(len(expected))],
                   native_objects={k: registered[k] for k in ('unique_objects', 'unique_bytes')},
                   wal_samples=[[0, 3], [20, 3]], wal_drain_samples=[], initial_live_provider_processes=2,
                   initial_native_provider_mix=[], host_load_average_at_start=[1], host_load_average_after_drain=[1])
        verifier.inspect(copy.deepcopy(raw), expected, registered)
        for name, change in (
                ('changed bytes', lambda r: r['publications'][0].update(sha256='0' * 64)),
                ('accepted twice', lambda r: r['publications'].append(dict(r['publications'][0], generation=9))),
                ('not accepted', lambda r: r['publications'].pop()),
                ('skipped version', lambda r: r['publications'][-1].update(generation=9)),
                ('repeat not recognized', lambda r: r['submissions'][0].update(duplicate_equal=False)),
                ('extra submission', lambda r: r['submissions'].append({})),
                ('other transport', lambda r: r['workload_frozen_transports'][0].update(artifact_transport='other')),
                ('other target transport', lambda r: r['operator_frozen_transports'][0].update(artifact_transport='other')),
                ('repeated request', lambda r: r['operator'][0].update(request_id='request-1')),
                ('unverified command', lambda r: r['operator'][0].update(state_verified=False)),
                ('stored bytes', lambda r: r['native_objects'].update(unique_bytes=1))):
            changed = copy.deepcopy(raw)
            change(changed)
            with self.subTest(name=name), self.assertRaises(AssertionError):
                verifier.inspect(changed, expected, registered)

    def test_wal_growth_fails_db2_alone(self):
        def grow(raw):
            raw['reader'].update(window_peak_bytes=self.WARNING, whole_workload_wal_peak_bytes=self.WARNING)
            raw['wal_samples'] = [[0, self.WARNING]]
        result = self.verdict(grow)
        self.assertEqual((result['db1_response_thresholds'], result['db2_thresholds']), (True, False))


class CommandWriterTraceTests(unittest.TestCase):
    start = b'2026-01-01T00:00:00.001Z DEBUG DbWriter: executing write operation_name="command.RetryStage" write_id_hash=1234567890abcdef queue_wait_ms=1'
    lock = b'2026-01-01T00:00:00.002Z DEBUG sqlite write lock acquired db_operation="command.RetryStage" write_lock_wait_ms=2 busy_retries=0'
    end = b'2026-01-01T00:00:00.004Z DEBUG DbWriter: committed operation_name="command.RetryStage" write_id_hash=1234567890abcdef queue_wait_ms=1'

    pg_lock = lock.replace(b'sqlite', b'db_write{write_id_hash=1234567890abcdef}: db::pool: PostgreSQL')

    def test_overlapping_postgres_commands_keep_their_own_lock_and_commit(self):
        def other(line, at):
            return line.replace(b'1234567890abcdef', b'fedcba0987654321').replace(line[19:23], at)
        lines = [self.start, other(self.start, b'.002'), self.pg_lock, self.end,
                 other(self.pg_lock, b'.005').replace(b'wait_ms=2', b'wait_ms=3'), other(self.end, b'.006')]
        self.assertEqual(trace.command_timings(lines, 1767225600, postgres=True), {
            '1234567890abcdef': dict(queue_wait_ms=1, lock_wait_ms=2, busy_retries=0,
                                     writer_execution_start_ms=1, writer_commit_ms=4),
            'fedcba0987654321': dict(queue_wait_ms=1, lock_wait_ms=3, busy_retries=0,
                                     writer_execution_start_ms=2, writer_commit_ms=6)})
        # The archived SQLite writer ran one command at a time and named no write in its lock event.
        with self.assertRaisesRegex(ValueError, 'ambiguous operator writer start'):
            trace.command_timings([line.replace(b'PostgreSQL', b'sqlite') for line in lines], 1767225600)

    def test_postgres_writer_routes_are_bound_to_disjoint_journals(self):
        start, lock, end = self.start, self.pg_lock, self.end
        native = {'1234567890abcdef': {'storage': 'postgresql'}}
        driver = Mock()
        with tempfile.TemporaryDirectory() as tmp, patch.object(trace, 'storage_driver', return_value=driver):
            lab = Mock(root=Path(tmp))
            def observe(lines):
                (lab.root / 'daemon.log').write_bytes(b'\n'.join(lines))
                return trace.writer_timings(lab, 0, epoch_zero=1767225600)
            driver._operator_timings.return_value = {'abcdef0123456789': {'storage': 'postgresql'}}
            rows = observe([start, lock.replace(b'command.RetryStage', b'publish'), lock, end])
            self.assertEqual(rows['1234567890abcdef'], dict(
                storage='postgresql', queue_wait_ms=1, lock_wait_ms=2, busy_retries=0,
                writer_execution_start_ms=1, writer_commit_ms=4))
            self.assertIn('abcdef0123456789', rows)
            for lines in ([start, lock], [start, self.lock, end], [start, lock, lock, end],
                          [start, start, lock, end], [start, lock, end.replace(b'abcdef', b'fedcba')],
                          [start, lock.replace(b'.002Z', b'.005Z'), end],
                          [start, lock.replace(b'RetryStage', b'ResolveApproval'), end],
                          [start, lock.replace(b'db_write{write_id_hash=1234567890abcdef}: ', b''), end],
                          [start, lock.replace(b'abcdef', b'fedcba'), end]):
                with self.subTest(lines=lines), self.assertRaises(ValueError):
                    observe(lines)
            driver._operator_timings.return_value = native
            with self.assertRaisesRegex(ValueError, 'both'):
                observe([start, lock, end])

    def test_interleaved_projection_does_not_consume_command_events(self):
        def index(line):
            return line.replace(b'command.RetryStage',b'review_storage.search_snapshot')
        lines = [self.start,index(self.start),self.lock,index(self.lock),index(self.end),self.end]
        self.assertEqual(trace.command_timings(lines,1767225600),{
            '1234567890abcdef':dict(queue_wait_ms=1,lock_wait_ms=2,busy_retries=0,
                                    writer_execution_start_ms=1,writer_commit_ms=4)})

    def test_incomplete_or_ambiguous_operator_evidence_is_rejected(self):
        for lines in ([self.start,self.lock], [self.start,self.end], [self.start,self.start],
                      [self.start,self.lock,self.lock,self.end], [self.end],
                      [self.start,self.lock,self.end.replace(b'abcdef',b'fedcba')]):
            with self.subTest(lines=lines),self.assertRaises(ValueError):
                trace.command_timings(lines,1767225600)


class LoadLifetimeTests(unittest.TestCase):
    def test_a_refused_command_ends_the_window_with_its_reason(self):
        import p117_postgres_window as window
        ok = {'accepted': True}
        window.require_accepted([ok, ok])
        with self.assertRaisesRegex(ValueError, r'2 of 3 operator commands .*1x retry_commit_unknown; 1x timed out'):
            window.require_accepted([{'accepted': False, 'error': 'timed out during admission'}, ok,
                                     {'accepted': False, 'error': 'retry_commit_unknown'}])
        # The daemon hides the cause behind INTERNAL and a request id; its log has both.
        hidden = [{'accepted': False, 'error': f"INTERNAL request_id {n}2687fae-e14c-46e5-b0cc-2f6368c0a778"} for n in (0, 1)]
        with self.assertRaisesRegex(ValueError, r'accepted: 2x INTERNAL request_id <id>$'):
            window.require_accepted(hidden)

    def test_a_failed_window_keeps_what_explains_it(self):
        import gzip
        import p117_postgres_window
        early = b'the cause\n' + b'x' * (300 * 1024)
        with tempfile.TemporaryDirectory() as tmp:
            lab = Mock(root=Path(tmp) / 'lab')
            lab.root.mkdir()
            lab.read.side_effect = lambda sql: [{'last_error': 'why'}] if 'work_items' in sql else []
            lab.log_events.return_value = [{'type': 'begin'}, {'type': 'submit_error', 'reason': 'late ACK'}]
            (lab.root / 'daemon.log').write_bytes(early)
            driver = Mock()
            driver.TrialLab.return_value = lab
            def fail(*args):
                (lab.root / 'completed-operator-window.json').write_text('{"operator": []}')
                raise ValueError('refused')
            with (patch.object(workload, 'verify_candidate'), patch.object(workload, 'documents', return_value=[]),
                  patch.object(trace, 'storage_driver', return_value=driver),
                  patch.object(workload, 'isolated_postgres', return_value=nullcontext(('test', 123))),
                  patch.object(p117_postgres_window, 'run_window', side_effect=fail),
                  self.assertRaisesRegex(ValueError, 'refused')):
                workload.run_window('binary', 'digest', Path(tmp) / 'window.json', 1)
            kept = Path(tmp) / 'window-fixture'
            self.assertEqual((kept / 'completed-operator-window.json').read_text(), '{"operator": []}')
            self.assertEqual(gzip.decompress((kept / 'daemon.log.gz').read_bytes()), early)
            self.assertEqual(json.loads((kept / 'unfinished-work.json').read_text()), [{'last_error': 'why'}])
            self.assertEqual(json.loads((kept / 'agent-errors.json').read_text()),
                             [{'type': 'submit_error', 'reason': 'late ACK'}])

    def exercise(self, search_trial, failing):
        from contextlib import nullcontext
        import p117_postgres_window
        events = []
        lab, driver = Mock(), Mock()
        driver.TrialLab.return_value = lab
        lab.observer.close.side_effect = lambda: events.append('observer')
        def stop():
            events.append('relay')
            if failing:
                raise RuntimeError('relay failed')
        lab.close.side_effect = stop
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / 'window.json'
            if search_trial:
                with (patch.object(search, 'verify_candidate'),
                      patch.object(search, 'storage_driver', return_value=driver),
                      patch.object(search, 'private_backend', return_value=nullcontext(123)),
                      patch.object(search, 'search_protocol', return_value={'fixture_enabled': True}),
                      patch.object(search, 'collect', side_effect=lambda *args: args[-1].update(marked={})),
                      patch.object(search, 'agent_history', return_value={})):
                    search.search_trial('binary', 'digest', 1, out)
                    result = json.loads(out.read_text())
                    self.assertEqual(result['status'], 'failed' if failing else 'observed')
                    if failing:
                        self.assertIn('relay failed', result['error'])
            else:
                with (patch.object(workload, 'verify_candidate'),
                      patch.object(workload, 'documents', return_value=[]),
                      patch.object(trace, 'storage_driver', return_value=driver),
                      patch.object(workload, 'isolated_postgres', return_value=nullcontext(('test', 123))),
                      patch.object(p117_postgres_window, 'run_window'),
                      self.assertRaisesRegex(RuntimeError, 'relay failed') if failing else nullcontext()):
                    workload.run_window('binary', 'digest', out, 1)
        self.assertEqual(events, ['relay', 'observer'])

    def test_operator_and_search_join_relay_before_releasing_observer(self):
        for search_trial in (False, True):
            for failing in (False, True):
                with self.subTest(search_trial=search_trial, failing=failing):
                    self.exercise(search_trial, failing)


class QueueAndRestartTests(unittest.TestCase):
    def test_competing_delivery_needs_exact_duplicate_and_typed_conflict(self):
        args={'outputs':{'history_alpha':'original'},'idempotency_key':'same'}
        class Client:
            denial = 'WORKFLOW_OUTPUT_IDEMPOTENCY_CONFLICT'
            def call(self,tool,request):
                if request['outputs']!=args['outputs'] and self.denial:
                    raise RuntimeError(str({'code':-32009,'message':self.denial}))
                return 'receipt'
        other=Client()
        self.assertTrue(workload.compete(Client(),other,args,'receipt')['duplicate_equal'])
        for denial in (None,'different_error'):
            other.denial=denial
            with self.assertRaises(ValueError):
                workload.compete(Client(),other,args,'receipt')

    def test_response_effect_and_durable_advance_traces(self):
        workload.drivers()
        raw = command_window()
        waits = trace.verify_trace(raw)
        self.assertEqual(waits['approve']['advance_2_scheduled_to_claim_ms']['p95'],2000)
        self.assertEqual(waits['approve']['writer_execution_ms']['p95'],7)
        self.assertNotIn('advance_2_scheduled_to_claim_ms',waits['retry'])
        for key in ('wrong_delay','missing','clock','retry','transition','schedule','writer'):
            row=copy.deepcopy(raw)
            if key=='wrong_delay':
                row['advance_run']['request-retry-1'][0]['scheduled_to_claim_ms']=0
            if key=='missing':
                row['advance_run']['request-approve-0'].pop()
            if key=='clock':
                row['operator_followthrough'][0]['from_send_ms']=0
            if key=='retry':
                row['advance_run']['request-retry-2'][0]['source_command_journal_id']='another'
            if key=='transition':
                row['advance_run']['request-approve-2'][1]['payload']['to']='another'
            if key=='schedule':
                row['operator'][0]['scheduled_ms']+=1
            if key=='writer':
                row['operator'][0]['write_id_hash']='another'
            with self.subTest(key=key),self.assertRaises(ValueError):
                trace.verify_trace(row)

    def test_distinct_startup_receipt_must_precede_retry(self):
        raw = command_window()
        items = raw['advance_run']['request-retry-0']
        seed = dict(items[0], id='seed', payload={'run_id':items[0]['run_id'], 'reason':'startup_catchup'})
        seed['receipt_id'] = trace.digest_json(['advance_run', 'seed', 1, seed['completed_at']])[:32]
        items.insert(0, seed)
        with self.assertRaisesRegex(ValueError, 'startup'):
            trace.verify_trace(raw)
        items[1]['created_at']='2026-01-01T00:00:04Z'
        trace.verify_trace(raw)
        seed['receipt_id']='observed-in-another-attempt'
        with self.assertRaisesRegex(ValueError, 'completion'):
            trace.verify_trace(raw)

    def test_restart_rejects_missing_or_aliased_generation(self):
        rows=[{'generation':i+1,'agent_execution_id':i,'idempotency_key':str(i),'stage_id':'wave_'+str(i//2),
               'name':n,'sha256':str(i),'output_hashes_json':json.dumps({n:str(i)})}
              for i,n in enumerate(('history_alpha','history_beta')*4)]
        workload.verify_history(rows)
        for key in ('generation','agent_execution_id','idempotency_key','output_hashes_json'):
            changed=copy.deepcopy(rows)
            changed[0][key]=changed[1][key]
            with self.subTest(key=key),self.assertRaises(ValueError):
                workload.verify_history(changed)

    def test_only_exact_native_run_locks_count_as_an_interlock(self):
        from p117_postgres import lock_command_runs
        hold = Mock()
        cases = [{'run': str(i)} for i in range(4)]
        rows = [(c['run'],) for c in cases]
        hold.execute.return_value.fetchall.return_value = rows
        self.assertEqual(lock_command_runs(hold, cases), ['0', '1', '2', '3'])
        query, ids = hold.execute.call_args.args
        self.assertIn("relation='control_runs'", query)
        self.assertIn("current_setting('chainworks.store_id')", query)
        self.assertIn("FOR UPDATE", query)
        self.assertEqual(ids, ['0', '1', '2', '3'])
        for bad in [rows[:-1], [*rows[:-1], ('other',)]]:
            hold.execute.return_value.fetchall.return_value = bad
            with self.assertRaisesRegex(ValueError, 'interlock'):
                lock_command_runs(hold, cases)

    def test_postgres_restart_requires_a_verified_split_and_releases_the_interlock(self):
        import review_storage_fixture as fixture
        settled = [{'journals':[i], 'unique_completed':True, 'state_verified':True} for i in range(8)]
        split = settled[:4] + [{'journals':[]} for _ in range(4)]
        for blocked in (True, False):
            with self.subTest(blocked=blocked):
                control, crash, transport = Mock(), Mock(), Mock()
                for lab in (control, crash):
                    lab.command_targets.return_value = [
                        {'approve':{'run':str(2*i)}, 'retry':{'run':str(2*i+1)}} for i in range(4)]
                crash.process.returncode = -9
                hold = crash.connection.return_value
                hold.execute.return_value.fetchall.return_value = [(str(i),) for i in range(4,8)]
                hold.execute.return_value.fetchone.return_value = (1,)
                transport.execute.return_value = [{'status':'accepted','same_request_id':True}] * 8
                transport.facts.side_effect = [settled, settled[:4], split if blocked else settled, split, settled]
                factory = Mock(side_effect=[control, crash])
                with patch.object(fixture, 'Client'), patch.object(workload.time, 'sleep'):
                    if blocked:
                        report = workload.postgres_restart('fixture', factory, transport)
                        self.assertTrue(workload.committed_prefix(report))
                        self.assertEqual(report['storage'], 'postgresql')
                        crash.stop.assert_called_once_with(crash=True)
                    else:
                        with self.assertRaisesRegex(ValueError, 'interlock'):
                            workload.postgres_restart('fixture', factory, transport)
                        crash.stop.assert_not_called()
                crash.connection.assert_called_once_with(read_only=False)
                self.assertEqual(hold.execute.call_args_list[0].args, ('BEGIN',))
                self.assertIn("FOR UPDATE", hold.execute.call_args_list[1].args[0])
                self.assertEqual(hold.execute.call_args_list[1].args[1], ['4','5','6','7'])
                self.assertIn("pg_blocking_pids", hold.execute.call_args_list[2].args[0])
                hold.rollback.assert_called_once()
                hold.close.assert_called_once()
                control.close.assert_called_once()
                crash.close.assert_called_once()

    def test_restart_requires_unchanged_unread_commands(self):
        settled=[{'journals':[i],'unique_completed':True,'state_verified':True} for i in range(8)]
        pre=settled[:4]+[{'journals':[]} for _ in range(4)]
        result={'last_pre_crash':pre,'after_restart_before_replay':copy.deepcopy(pre),
                'after_replay':settled,'fault':{'daemon_exit_code':-9,'delivered_tcp_requests':8}}
        self.assertTrue(workload.committed_prefix(result))
        result['after_restart_before_replay'][0]['journals']=[]
        self.assertFalse(workload.committed_prefix(result))


if __name__=='__main__':
    unittest.main()
