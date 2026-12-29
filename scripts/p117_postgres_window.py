"""P117 DB1 matched windows. Keep the registered sampler and use P115's PostgreSQL owner."""
from collections import Counter
import concurrent.futures
from contextlib import ExitStack
import datetime
import hashlib
import json
import os
import re
from pathlib import Path
import time

from p117_load_trace import attach_trace, writer_timings, require
from review_storage_fixture import (Client, digest_file, frozen_mode, generic_catalog, read, resources,
                                    sha, version, wait_for, write, at, command_request, ms, percentile,
                                    verify, EFFECT_POLL_SECONDS)

def body(documents, run, wave, lane):
    # Both lanes intentionally share the same historical bytes in wave 1; wave 3 repeats wave 0 exactly.
    chosen_wave = 0 if wave == 3 else wave
    chosen_lane = 0 if wave == 1 else lane
    source = documents[(run + chosen_wave + chosen_lane) % len(documents)]
    size = 32768 if (run + chosen_wave + chosen_lane) % 4 == 0 else 4096
    start = (run * 97 + chosen_wave * 389 + chosen_lane * 41) % (len(source) - size - 40)
    while True:
        candidate = source[start:start + size]
        try:
            candidate.decode('utf-8')
            return candidate
        except UnicodeDecodeError:
            start += 1


def setup(lab, mode, run, docs, waves, *, paused=False):
    names = ('history_alpha', 'history_beta')
    catalog = generic_catalog({n: '.md' for n in names}, matrix_path=lab.matrix,
                              profiles={'alpha':'codex_writer_high', 'beta':'fixture_claude' if run < 8 else 'fixture_antigravity'})
    stages = {}
    spec = {}
    for i in range(waves + 1):
        sid = f'wave_{i}' if i < waves else 'tail'
        tasks = []
        conf = {}
        for lane, role in enumerate(('alpha', 'beta')):
            task = sid + '_' + role
            tasks.append({'agent': role, 'task': task, 'inputs': [], 'outputs': [names[lane]] if i < waves else []})
            if i < waves:
                conf[task] = {'outputs': {names[lane]: lab.put(body(docs, run, i, lane))},
                              'release_offset': 1 + 2 * i + .75 * run, 'submit': True, 'repeat': i == 1}
            else:
                conf[task] = {'hold': True}
        nex = f'wave_{i+1}' if i + 1 < waves else ('tail' if i < waves else 'done')
        stages[sid] = {'label': sid, 'owner': 'alpha', 'run': {'parallel': tasks}, 'transitions': [{'to': nex, 'when': 'true'}]}
        spec[sid] = {'tasks': conf}
    stages['done'] = {'type': 'end', 'label': 'done', 'owner': 'alpha'}
    # These states are reachable only for the P061 command-target fixtures.
    for sid in ('approve','retry'):
        stages[sid]={'type':'manual_gate','label':sid,'owner':'alpha','approval':'required',
                     'transitions':[{'to':'operator_done','when':'approval.granted == true'}]}
    stages['operator_done']={'type':'end','label':'Operator command applied','owner':'alpha'}
    if paused:
        stages['ready'] = {'type':'manual_gate','label':'Ready for fixture setup','owner':'alpha',
                           'approval':'required','transitions':[{'to':'wave_0','when':'approval.granted == true'}]}
    wf = frozen_mode({'schema_version': 1, 'workflow': {'id': 'native_load', 'name': 'Native load'},
                      'initial_state': 'ready' if paused else 'wave_0', 'states': stages}, mode)
    result, ws = lab.spawn(f'load-{run}', wf, catalog, {'mode': mode, 'stages': spec}, 'Native load')
    if not result.get('id'):
        raise RuntimeError(f'preflight: {str(result)[:800]}')
    return result['id'], ws


def counts(lab, run_ids):
    keys = ','.join('?' for _ in run_ids)
    row = lab.read(f'''SELECT COUNT(DISTINCT r.id) AS active_runs, COUNT(a.id) AS active_agents FROM runs r
                      LEFT JOIN stage_executions s ON r.id=s.run_id AND s.status='running'
                      LEFT JOIN agent_executions a ON s.id=a.stage_execution_id AND a.status='running'
                      WHERE r.status='running' AND r.id IN ({keys})''', run_ids)[0]
    return row


def followthrough(lab, targets):
    results=[]
    for pair in targets:
        for kind,entry in pair.items():
            rid=entry['run']
            target=lab.read('SELECT status,current_state,completed_at FROM runs WHERE id=?',(rid,))[0]
            if kind=='approve':
                ok=target['current_state']=='operator_done' and target['status']=='completed'
                finished_at=target['completed_at']
            else:
                # The replacement attempt must open its own live manual gate.
                attempts=lab.read("SELECT id,status FROM stage_executions WHERE run_id=? AND stage_id='retry' AND attempt_number=2",(rid,))
                pending=lab.read("SELECT id,requested_at FROM approvals WHERE run_id=? AND stage_id='retry' AND decision='requested'",(rid,))
                ok=target['status']=='waiting_approval' and target['current_state']=='retry' and len(attempts)==1 and len(pending)==1
                finished_at=pending[0]['requested_at'] if len(pending)==1 else None
            results.append({'run_id':rid,'command':kind,**target,'verified':ok,'followthrough_utc':finished_at})
    return results



def operator_plans(driver, lab, source, targets):
    """Prepare both control transports while the owner is stopped."""
    links = driver.postgres_operator_plans(lab, source, targets)
    if links:
        expected = {(pair['approve']['args']['approval_id'], pair['approve']['stage']) for pair in targets}
        require(len(links) == len(targets) and expected == {
            (row['approval_id'], row['stage_after']) for row in links}, 'invalid gate attempt')
    else:
        bind_file_attempts(lab, targets)
    lab.start()


def require_accepted(replies):
    """A refused command never follows through, so waiting for it would only lose the reason."""
    refused = Counter(re.sub(r'[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}', '<id>', reply.get('error') or 'no reason given')
                      for reply in replies if not reply['accepted'])
    reasons = '; '.join(f'{count}x {reason}' for reason, count in sorted(refused.items()))
    require(not refused, f'{refused.total()} of {len(replies)} operator commands were not accepted: {reasons}')


def reject_fenced_owner(path, offset):
    """Stop a stalled window only on a durable owner fence in this daemon epoch."""
    with path.open('rb') as stream:
        stream.seek(offset)
        while True:
            start = stream.tell()
            line = stream.readline(256 * 1024)
            if not line.endswith(b'\n'):
                # Keep a partial event for the next poll. Cap each log record.
                if len(line) < 256 * 1024:
                    return start
                continue
            text = re.sub(rb'\x1b\[[\d;]*m', b'', line)
            if (re.search(rb'\b(?:ERROR|WARN)\b', text) and
                    re.search(rb'\b(?:db|engine)::', text) and
                    re.search(rb'\bsession_(?:commit_unknown|store)_restart_required\b', text)):
                raise RuntimeError('PostgreSQL session owner restart required during publication drain')


def startup_completions(lines):
    """Only acknowledge the two production recovery completion events."""
    for line in lines:
        text = re.sub(r'\x1b\[[\d;]*m', '', line)
        if 'engine::recovery: Failed to rebuild startup read projections' in text:
            raise RuntimeError('operator fixture startup projection failed')
        found = re.search(
            r' INFO db::repos::projections: (?:Full projection rebuild complete|'
            r'Startup projection rebuilt in PostgreSQL) run_id=([0-9a-f-]{36})(?:\s|$)', text)
        if found:
            yield found.group(1)


def await_operator_recovery(lab, first, targets, offset):
    """Startup projection jobs outlive HTTP readiness in both transports.

    Keep the artificial import of the 40 operator targets outside the load.
    Wait for every recovery job before releasing the first real provider.
    Record the preparation cost separately and reject failed or missing jobs.
    """
    expected = {first, *(entry['run'] for pair in targets for entry in pair.values())}
    require(len(expected) == 1 + 2 * len(targets), 'duplicate operator fixture')
    start = time.monotonic()
    seen = set()
    with (lab.root / 'daemon.log').open('rb') as stream:
        stream.seek(offset)
        pending = b''
        while not expected.issubset(seen):
            lines = (pending + stream.read()).split(b'\n')
            pending = lines.pop()
            seen.update(startup_completions(line.decode(errors='replace') for line in lines))
            if time.monotonic() - start > 120:
                raise RuntimeError(f'missing recovery jobs: {sorted(expected - seen)}')
            if not expected.issubset(seen):
                time.sleep(.1)
    return {'completed': sorted(expected), 'after_ready_ms': ms(start)}


def bind_file_attempts(lab, targets):
    with lab.offline() as db:
        for pair in targets:
            entry = pair['approve']
            approval, attempt = entry['args']['approval_id'], entry['stage']
            row = db.execute("""SELECT g.stage_execution_id FROM approvals a
                JOIN runs r ON r.id=a.run_id AND r.current_state=a.stage_id
                JOIN stage_executions s ON s.id=? AND s.run_id=r.id AND s.stage_id=a.stage_id
                LEFT JOIN workflow_gate_approval_attempts g ON g.approval_id=a.id
                WHERE a.id=? AND r.id=? AND a.decision='requested' AND r.status='waiting_approval'
                  AND s.stage_type='manual_gate' AND s.status='waiting_approval' AND s.completed_at IS NULL
                """, (attempt, approval, entry['run'])).fetchone()
            if row is None or row[0] not in (None, attempt):
                raise ValueError(f'operator fixture approval {approval} has an invalid stage attempt')
            if row[0] is None:
                db.execute("INSERT INTO workflow_gate_approval_attempts(approval_id,stage_execution_id) VALUES (?,?)",
                           (approval, attempt))
        # Confirm both existing and newly bound attempts before restarting.
        for pair in targets:
            a = pair['approve']
            row = db.execute("SELECT stage_execution_id FROM workflow_gate_approval_attempts WHERE approval_id=?",
                             (a['args']['approval_id'],)).fetchone()
            require(row == (a['stage'],), 'invalid gate attempt')


def wait_for_projection(lab, runs, mode, waves):
    if mode == 'files':
        ids = [rid for rid, _ in runs]
        slots = ','.join('?' for _ in ids)
        def counts():
            return lab.read(f"""SELECT a.run_id, count(*) AS accepted,
                count(ai.artifact_id) AS indexed FROM artifacts a
                LEFT JOIN artifact_index ai ON ai.run_id=a.run_id AND ai.artifact_id=a.id
                WHERE a.run_id IN ({slots}) AND a.name IN ('history_alpha','history_beta')
                GROUP BY a.run_id""", ids)
        deadline = time.monotonic() + 15
        while True:
            rows = counts()
            if len(rows) == len(ids) and all(r['indexed'] == r['accepted'] and r['accepted'] >= 2*waves for r in rows):
                break
            if time.monotonic() >= deadline:
                raise RuntimeError(f'file artifact projection unavailable after 15s: {rows}')
            time.sleep(.1)


def collect(lab, run_ids, mode, waves, file_reads):
    wait_for_projection(lab, run_ids, mode, waves)
    rows = []
    for rid, workspace in run_ids:
        events = [e for e in lab.log_events() if e.get('run_id') == rid and e.get('type') == 'finish' and e['stage'] != 'tail']
        if len(events) != 2 * waves:
            raise RuntimeError(f'incomplete native workload {rid}: {len(events)} / {2 * waves}')
        artifacts = resources(lab.client, f'chainworks://runs/{rid}/artifacts') if mode == 'files' else []
        for e in events:
            [(name, digest)] = e['hashes'].items()
            if mode == 'api':
                # The durable native receipt identifies the generation. Verify the bytes through public MCP.
                selector=lab.read('SELECT generation FROM workflow_output_generations WHERE run_id=? AND agent_execution_id=?',
                                  (rid,e['agent_execution_id']))
                if len(selector)!=1:
                    raise RuntimeError(f'not one native generation for {rid} {name} {e["stage"]}')
                item=version(lab.client,rid,selector[0]['generation'],name)
                content = item['content'].encode()
                if item['agent_execution_id']!=e['agent_execution_id'] or item['sha256'] != digest or sha(content) != digest:
                    raise RuntimeError('exact native bytes differ')
                generation = item['generation']
            else:
                hit = [a for a in artifacts if a.get('source_agent_execution_id') == e['agent_execution_id'] and a.get('name') == name]
                if not hit:
                    hit = [a for a in artifacts if a.get('stage_id') == e['stage'] and a.get('name') == name]
                written=e['written_file_readback'].get(name, {})
                if len(hit)!=1:
                    raise RuntimeError(f'ambiguous native file registration {rid} {e["stage"]} {name}: {len(hit)}')
                native=lab.read('SELECT agent_execution_id,file_path FROM artifacts WHERE id=? AND run_id=? AND stage_id=? AND name=?',
                                (hit[0]['id'],rid,e['stage'],name))
                receipt=lab.read("""SELECT j.value->>'accepted_bytes_sha256' AS sha FROM agent_execution_discovery_diagnostics d
                    JOIN agent_executions a ON a.id=d.agent_execution_id JOIN stage_executions s ON s.id=a.stage_execution_id
                    CROSS JOIN LATERAL jsonb_array_elements(d.discovery_diagnostics_json::jsonb->'decisions') j(value) WHERE s.run_id=? AND s.stage_id=?
                    AND d.agent_execution_id=? AND j.value->>'output_name'=? AND j.value->>'status'='accepted'""",
                    (rid,e['stage'],e['agent_execution_id'],name))
                native_digest=receipt[0]['sha'].removeprefix('sha256:') if len(receipt)==1 and receipt[0]['sha'] else None
                closed=lab.read("SELECT status FROM agent_executions WHERE id=?",(e['agent_execution_id'],))
                if (len(native)!=1 or native[0]['agent_execution_id'] not in (None,e['agent_execution_id']) or
                    Path(native[0]['file_path']) != lab.root/written.get('path','') or written.get('sha256')!=digest or
                    native_digest!=digest or closed!=[{'status':'completed'}] or hit[0].get('checksum_sha256') not in (None,digest)):
                    raise RuntimeError(f'file artifact / measured bytes mismatch {rid} {e["stage"]} {name}: {len(hit)}')
                generation = None
            rows.append({'run_id': rid, 'stage': e['stage'], 'agent_execution_id': e['agent_execution_id'],
                         'name': name, 'sha256': digest, 'generation': generation})
            if mode=='files':
                rows[-1].update(artifact_id=hit[0]['id'], native_source_execution=native[0]['agent_execution_id'],
                                observed_file=written,native_capture_sha256=native_digest,post_registration_sha256=file_reads.get(hit[0]['id']),
                                post_registration_observation_matches_source=file_reads.get(hit[0]['id'])==native_digest)
    return rows


def run_window(lab, mode, tier, waves, command_count, out, docs, driver):
    binary = lab.binary
    with ExitStack() as stack:
        lab.start()
        first = setup(lab, mode, 0, docs, waves, paused=True)
        ready = "SELECT id FROM approvals WHERE run_id=? AND decision='requested'"
        wait_for(lambda: lab.read(ready, (first[0],)), description='operator fixture barrier')
        original, = lab.read(driver.PG['BINDING'])
        targets = lab.command_targets(command_count, f'operator-{mode}')
        offset = (lab.root / 'daemon.log').stat().st_size
        operator_plans(driver, lab, first[0], targets)
        recovery = await_operator_recovery(lab, first[0], targets, offset)
        require(lab.read(driver.PG['BINDING']) == [original], 'operator setup changed store')
        driver.release_fixture(lab, (*first, {}))
        runs = [first] + [setup(lab, mode, i, docs, waves) for i in range(1, tier)]
        run_ids = [rid for rid, _ in runs]
        effects = stack.enter_context(driver.postgres_effects(lab, targets))
        frozen_transports = [lab.check_transport(rid,mode) for rid in run_ids]
        frozen_operator_transports = [lab.check_transport(entry['run'],mode) for pair in targets for entry in pair.values()]
        clients = [Client(lab.port, lab.token) for _ in range(command_count * 2)]
        def saturated():
            live = [e for e in lab.log_events() if e['type'] == 'begin' and e['stage'] == 'wave_0']
            if len(live) < 2 * tier:
                failed = lab.read("SELECT id FROM runs WHERE status IN ('failed','cancelled','blocked') "
                                  "AND id IN (" + ','.join('?' for _ in run_ids) + ")", run_ids)
                if failed:
                    raise RuntimeError(f"first wave failed before saturation: {failed}")
            pids={e['pid'] for e in live}
            try:
                for pid in pids: os.kill(pid,0)
            except ProcessLookupError:
                return False
            return (len(pids) == 2 * tier and counts(lab, run_ids)['active_agents'] == 2 * tier)
        wait_for(saturated, timeout=160, interval=.2, description='paired live first-wave providers')
        print(mode, 'saturated', counts(lab, run_ids), flush=True)
        provider_mix=lab.read("SELECT provider,count(*) AS live FROM agent_executions WHERE status='running' GROUP BY provider")
        reader = lab.connection()
        stack.callback(reader.close)
        reader.execute('BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY')
        reader.execute('SELECT count(*) FROM command_journal').fetchone()
        zero = time.monotonic() + .3
        epoch = time.time() + zero - time.monotonic()
        (lab.root / 'window-start').write_text(str(zero))
        load_average_at_start=list(os.getloadavg())
        sampled = []
        process = []
        peak = 0
        marked = None
        exact_pinned = None
        progress = []
        sample_keys = ','.join('?' for _ in run_ids)
        if mode == 'api':
            count_sql = f"SELECT count(*) AS accepted FROM workflow_output_versions WHERE name IN ('history_alpha','history_beta') AND run_id IN ({sample_keys})"
        else:
            count_sql = f"SELECT count(*) AS accepted FROM artifacts WHERE name IN ('history_alpha','history_beta') AND run_id IN ({sample_keys})"
        file_reads={}
        def capture_accepted_files():
            if mode != 'files': return
            artifacts=lab.read(f"SELECT id,file_path FROM artifacts WHERE name IN ('history_alpha','history_beta') AND run_id IN ({sample_keys}) ORDER BY created_at,id",run_ids)
            current={row['file_path']:row['id'] for row in artifacts}
            for name,identifier in current.items():
                path=Path(name)
                if identifier not in file_reads and path.is_relative_to(lab.root) and path.is_file():
                    file_reads[identifier]=digest_file(path)
        wal_release = None
        release_ms = None
        wal_post = None
        baseline = lab.retained_wal()
        pressure = lab.client.call('storage.write_pressure', {}).get('freshness')
        with concurrent.futures.ThreadPoolExecutor(max_workers=command_count * 2) as pool:
            jobs = []
            for i, pair in enumerate(targets):
                for offset, name in enumerate(('approve', 'retry')):
                    ordinal = 2 * i + offset
                    task = pool.submit(command_request, clients[ordinal], pair[name], zero, 1 + .12 * ordinal, name, i)
                    jobs.append((name, pair[name], task))
            next_count = 0
            while True:
                now = ms(zero)
                size = lab.retained_wal()
                sampled.append([now, size])
                peak = max(peak, size)
                if now >= next_count:
                    process.append([now, counts(lab, run_ids)])
                    progress.append([ms(zero), lab.read(count_sql, run_ids)[0]['accepted']])
                    capture_accepted_files()
                    next_count += 500
                if mode == 'api' and exact_pinned is None and 3400 <= now < 3980:
                    try:
                        item = version(lab.client, run_ids[0], 'latest', 'history_alpha')
                        marked = {k: item[k] for k in ('generation', 'name', 'sha256')}
                        exact = version(lab.client, run_ids[0], marked['generation'], marked['name'])
                        exact_pinned = sha(exact['content'].encode()) == marked['sha256']
                    except (RuntimeError, KeyError):
                        pass
                if release_ms is None and now >= 4000:
                    wal_release = size
                    reader.rollback()
                    release_ms = ms(zero)
                if wal_post is None and now >= 5000:
                    wal_post = size
                if now >= 10000 and all(j.done() for _, _, j in jobs):
                    break
                time.sleep(.025)
            replies = [(name, case, j.result()) for name, case, j in jobs]
        write(lab.root/'completed-operator-window.json', {
            'start_wall_epoch':epoch,'release_ms':release_ms,'wal_at_release_bytes':wal_release,
            'wal_at_5s_bytes':wal_post,'baseline_bytes':baseline,'peak_bytes':peak,'wal_samples':sampled,
            'accepted_count_samples':progress,'process_samples':process,
            'operator':[{'run_id':case['run'],'request_id':case['args']['caller_request_id'],**r} for _,case,r in replies]})
        require_accepted([reply for _, _, reply in replies])
        # Native dispatch can continue after operator replies; retain the WAL maximum over the entire write workload too.
        drain_samples = []
        drain_progress = []
        print(mode,'operator timing complete; verifying native work and draining the queue',flush=True)
        deadline = time.monotonic() + 1800
        # A poisoned owner needs a new process. Fail this entire sample, never
        # restart it or substitute another measurement inside the same window.
        next_fence_check = time.monotonic() + 60
        log_offset = offset
        next_check = 0
        while time.monotonic() < deadline:
            now = ms(zero)
            drain_samples.append([now, lab.retained_wal()])
            if now >= next_check:
                if time.monotonic() >= next_fence_check:
                    log_offset = reject_fenced_owner(lab.root/'daemon.log', log_offset)
                    next_fence_check = time.monotonic() + 30
                blocked = lab.read(f"SELECT id,current_state FROM runs WHERE status='blocked' AND id IN ({sample_keys})", run_ids)
                if blocked:
                    raise RuntimeError(f'native workload blocked: {blocked}')
                drain_progress.append([ms(zero), lab.read(count_sql, run_ids)[0]['accepted']])
                capture_accepted_files()
                terminal = [e for e in lab.log_events() if e['type'] == 'begin' and e['stage'] == 'tail']
                if len(terminal) == 2*tier:
                    break
                next_check = now + 500
            time.sleep(.025)
        else:
            raise RuntimeError('timed out draining native publications')
        accepted = collect(lab, runs, mode, waves, file_reads)
        def all_followed():
            result=followthrough(lab,targets)
            return result if all(r['verified'] for r in result) else None
        applied=wait_for(all_followed,timeout=240,interval=.5,description='all approvals reached end and all retry attempts opened their real gate')
        objects=None
        if mode=='api':
            objects=lab.read(f"""SELECT count(*) AS unique_objects,sum(size_bytes) AS unique_bytes,
                count(*) FILTER (WHERE inline_body IS NOT NULL) AS inline_objects,count(*) FILTER (WHERE inline_body IS NULL) AS external_objects
                FROM workflow_output_objects WHERE sha256 IN (SELECT sha256 FROM workflow_output_versions
                WHERE name IN ('history_alpha','history_beta') AND run_id IN ({sample_keys}))""",run_ids)[0]
        timings = writer_timings(lab, 0, epoch_zero=epoch)
        rows = []
        for kind, case, row in replies:
            row['journal_unique'], row['state_verified'], jid = verify(lab, case, kind)
            row['run_id']=case['run']
            row['request_id']=case['args']['caller_request_id']
            effect=next(item for item in applied if item['run_id']==case['run'])
            if effect['followthrough_utc']:
                at_ms=(datetime.datetime.fromisoformat(effect['followthrough_utc']).timestamp()-epoch)*1000
                effect['from_send_ms']=round(at_ms-row['send_ms'],3)
                effect['after_reply_ms']=round(at_ms-row['reply_ms'],3)
            if jid:
                row.update(timings.get(hashlib.sha256(jid.encode()).hexdigest()[:16], {}))
            rows.append(row)
        receipts = [{k: e[k] for k in ('stage','task','run_id','agent_execution_id','expected_generation','duplicate_equal') if k in e}
                    for e in lab.log_events() if e['type'] == 'submit']
        offered = [{'at_ms': round((e['mono']-zero)*1000,3), 'stage': e['stage'], 'run_id': e['run_id'], 'hashes': e['hashes']}
                   for e in lab.log_events() if e['type'] == 'finish' and e['stage'] != 'tail']
        pending = [row for row in rows if row['send_ms'] <= release_ms <= row['reply_ms']]
        queued_bounds=[sum(r['writer_execution_start_ms']-r['queue_wait_ms']-rounding<=release_ms<=r['writer_execution_start_ms']
                           for r in rows if 'writer_execution_start_ms' in r) for rounding in (0,1)]
        window = {'mode': mode, 'tier': tier, 'waves': waves, 'binary_sha256': digest_file(binary),
                  'registered_work_bundles': 2*tier*waves, 'operator': rows, 'publications': accepted,
                  'operator_followthrough':applied,
                  'workload_frozen_transports':frozen_transports,'operator_frozen_transports':frozen_operator_transports,
                  'file_reads_by_native_artifact_id':file_reads,
                  'native_objects':objects,
                  'initial_live_provider_processes':2*tier,'initial_native_provider_mix':provider_mix,
                  'provider_finishes': offered, 'submissions': receipts, 'process_samples': process, 'accepted_count_samples': progress,
                  'wal_samples': sampled, 'wal_drain_samples': drain_samples, 'drain_accepted_count_samples': drain_progress,
                  'storage_freshness_before': pressure, 'start_wall_epoch': epoch,
                  'host_load_average_at_start':load_average_at_start,'host_load_average_after_drain':list(os.getloadavg()),
                  'reader': {'baseline_bytes': baseline, 'pinned_peak_bytes': max(x[1] for x in sampled if x[0] <= release_ms),
                             'wal_at_release_bytes': wal_release, 'release_ms': release_ms, 'wal_at_5s_bytes': wal_post,
                             'marked': marked, 'exact_while_pinned': exact_pinned, 'window_peak_bytes': peak,
                             'whole_workload_wal_peak_bytes':max(peak,max(x[1] for x in drain_samples)),
                             'queue_depth_lower_upper_at_release':queued_bounds,
                             'outstanding_at_release': len(pending), 'last_outstanding_reply_after_release_ms':
                                 max((x['reply_ms']-release_ms for x in pending), default=0)},
                  'latencies_ms': {kind: {f'p{p}': percentile([r['latency_ms'] for r in rows if r['command']==kind and r['accepted'] and r['journal_unique'] and r['state_verified']], p)
                                          for p in (95,99)} for kind in ('approve','retry')},
                  'fixture_errors': [e for e in lab.log_events() if 'error' in e['type']]}
        window.update(storage='postgresql', store_id=lab.store_id, fixture_recovery=recovery, wal_basis='current_insert_lsn_minus_redo_lsn')
        try:
            attach_trace(driver, lab, window, targets, effects.result(timeout=5))
        except Exception:
            # Keep raw observations on failure, never in the accepted window path.
            write(out.with_suffix('.incomplete.json'), window)
            raise
        write(out, window)
        print(mode, window['latencies_ms'], 'WAL peak', peak, flush=True)
        return window
