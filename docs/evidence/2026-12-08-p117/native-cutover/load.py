"""DB1/DB2 with real ACP completions. No companion writer or synthetic history tables."""
import argparse
import concurrent.futures
from contextlib import closing, contextmanager
import datetime
import hashlib
import json
import math
import os
import shutil
import sqlite3
import threading
import time
import zipfile
from pathlib import Path

from common import HERE, Lab, Client, digest_file, frozen_mode, generic_catalog, read, resources, sha, version, wait_for, write
from measure import at, command_request, ms, percentile, verify, writer_timings


CASES = ('p070-r4', 'p070-r14', 'p106-r4', 'p106-r5')
ORDER = ('AF', 'FA', 'AF')


def sources(archive):
    with zipfile.ZipFile(archive) as source:
        return [source.read(f'corpus/{case}/inputs/proposal.md') for case in CASES]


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


def setup(lab, mode, run, docs, waves):
    names = ('history_alpha', 'history_beta')
    catalog = generic_catalog({n: '.md' for n in names}, matrix_path=lab.matrix,
                              profiles={'alpha':'codex_writer_high', 'beta':'fixture_claude' if run < 8 else 'fixture_gemini'})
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
    wf = frozen_mode({'schema_version': 1, 'workflow': {'id': 'native_load', 'name': 'Native load'},
                      'initial_state': 'wave_0', 'states': stages}, mode)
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


def operator_plans(lab, source_run, targets):
    """Keep the original P061 ready rows and attach a real frozen plan so follow-up execution is valid."""
    names=('workflow_id','workflow_family','workflow_snapshot_json','workflow_snapshot_hash',
           'catalog_snapshot_json','catalog_snapshot_hash','project_key','risk_class','stack')
    source=lab.read('SELECT workspace_root,'+','.join(names)+' FROM runs WHERE id=?',(source_run,))[0]
    original=Path(source['workspace_root'])/'examples'
    versioned = (json.loads(source['workflow_snapshot_json'])['workflow'].get('execution') or {}).get('artifact_transport') == 'versioned_api'
    links = []
    with closing(sqlite3.connect(lab.database,timeout=10)) as conn, conn:
        for pair in targets:
            for kind,entry in pair.items():
                rid=entry['run']
                workspace=Path(conn.execute('SELECT workspace_root FROM runs WHERE id=?',(rid,)).fetchone()[0])
                (workspace/'examples/workflows').mkdir(parents=True)
                (workspace/'examples/agents').mkdir(parents=True)
                for name in ('workflows/trial.yaml','agents/agents.yaml','agents/codex-model-variant-matrix.v1.json'):
                    shutil.copyfile(original/name,workspace/'examples'/name)
                meta=workspace/'.chainworks'/'runs'/rid
                meta.mkdir(parents=True)
                conn.execute('UPDATE runs SET '+','.join(n+'=?' for n in names)+
                    ',workflow_yaml_path=?,agent_catalog_yaml_path=?,artifact_root=?,chainworks_meta_root=? WHERE id=?',
                    [*(source[n] for n in names),str(workspace/'examples/workflows/trial.yaml'),
                     str(workspace/'examples/agents/agents.yaml'),str(workspace/'.chainworks'),str(meta),rid])
                conn.execute("UPDATE stage_executions SET stage_type='manual_gate',owner_agent='alpha',provider='codex' WHERE id=?",
                             (entry['stage'],))
                if not versioned:
                    continue
                stage = entry['stage']
                # command_targets created these rows before the frozen workflow
                # was installed. Validate their original, untouched initial state.
                initial = conn.execute("""SELECT r.status,r.current_state,r.completed_at,s.status,s.completed_at
                    FROM runs r JOIN stage_executions s ON s.run_id=r.id
                    WHERE r.id=? AND s.id=? AND s.stage_id=? AND s.stage_type='manual_gate' AND s.attempt_number=1
                    AND NOT EXISTS(SELECT 1 FROM stage_executions other WHERE other.run_id=r.id AND other.id<>s.id)""",
                    (rid,stage,kind)).fetchone()
                expected = ('waiting_approval','approve',None,'waiting_approval') if kind=='approve' else ('blocked','retry',None,'failed')
                if initial is None or initial[:4]!=expected or (initial[4] is None)!=(kind=='approve'):
                    raise ValueError('operator fixture already has terminal or mismatched domain state')
                if kind=='approve':
                    approval = entry['args']['approval_id']
                    pending = conn.execute("""SELECT a.requested_at,g.stage_execution_id FROM approvals a
                        LEFT JOIN workflow_gate_approval_attempts g ON g.approval_id=a.id
                        WHERE a.id=? AND a.run_id=? AND a.stage_id='approve' AND a.decision='requested'
                        AND a.decided_at IS NULL AND (SELECT COUNT(*) FROM approvals WHERE run_id=?)=1""",
                        (approval,rid,rid)).fetchone()
                    if pending is None or pending[1] not in (None,stage):
                        raise ValueError('original operator fixture approval or stage binding differs')
                    if pending[1] is None:
                        conn.execute("INSERT INTO workflow_gate_approval_attempts(approval_id,stage_execution_id) VALUES(?,?)",
                                     (approval,stage))
                    after = conn.execute("SELECT stage_execution_id FROM workflow_gate_approval_attempts WHERE approval_id=?",
                                         (approval,)).fetchone()
                    if after != (stage,):
                        raise ValueError('original operator fixture approval binding missing')
                    links.append({'run_id':rid,'approval_id':approval,'requested_at':pending[0],
                                  'stage_before':pending[1],'stage_after':after[0],'initial_run_completed_at':initial[2]})
    return links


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


# Every poll is a fresh, read-only SQLite statement. Use one snapshot for the
# journal, original command target and exact resulting domain state. The first
# successful read gives an upper bound on commit time, never an entity timestamp.
EFFECT_POLL_SECONDS = .025
EFFECT_SCHEMA = 'sqlite_committed_command_effect_v1'
EFFECT_QUERY = """
WITH targets(kind,run_id,request_id,original_stage_execution_id,target_approval_id) AS (VALUES {values}),
bound AS (
  SELECT t.*,j.id AS journal_id,j.payload_json,r.status,r.current_state,r.completed_at,s.status AS original_status
  FROM targets t JOIN command_journal j ON j.request_id=t.request_id AND j.run_id=t.run_id
  JOIN runs r ON r.id=t.run_id
  JOIN stage_executions s ON s.id=t.original_stage_execution_id AND s.run_id=t.run_id
    AND s.stage_id=t.kind AND s.stage_type='manual_gate' AND s.attempt_number=1
  WHERE j.result_status='completed'
    AND j.command_type=CASE t.kind WHEN 'approve' THEN 'ResolveApproval' WHEN 'retry' THEN 'RetryStage' END
)
SELECT b.kind AS command,b.run_id,b.request_id,b.journal_id,b.original_stage_execution_id,
       b.status,b.current_state,b.completed_at,e.id AS effect_stage_execution_id,a.id AS approval_id,
       b.completed_at AS followthrough_utc
FROM bound b JOIN approvals a ON a.id=b.target_approval_id AND a.run_id=b.run_id AND a.stage_id='approve'
  AND a.decision IN ('approved','granted')
JOIN workflow_gate_approval_attempts g ON g.approval_id=a.id AND g.stage_execution_id=b.original_stage_execution_id
JOIN stage_executions e ON e.run_id=b.run_id AND e.stage_id='operator_done' AND e.stage_type='end' AND e.status='completed'
WHERE b.kind='approve' AND b.original_status='completed' AND b.status='completed'
  AND b.current_state='operator_done' AND julianday(b.completed_at)>=julianday(a.decided_at)
  AND json_extract(b.payload_json,'$.ResolveApproval.approval_id')=a.id
  AND json_extract(b.payload_json,'$.ResolveApproval.decision')='approved'
  AND json_extract(b.payload_json,'$.ResolveApproval.request_id')=b.request_id
  AND json_extract(b.payload_json,'$.ResolveApproval.run_id')=b.run_id
  AND json_extract(b.payload_json,'$.ResolveApproval.stage_id')='approve'
UNION ALL
SELECT b.kind,b.run_id,b.request_id,b.journal_id,b.original_stage_execution_id,b.status,b.current_state,
       b.completed_at,e.id,a.id,a.requested_at
FROM bound b JOIN stage_executions e ON e.run_id=b.run_id AND e.stage_id='retry' AND e.attempt_number=2
  AND e.stage_type='manual_gate' AND e.status='waiting_approval'
JOIN workflow_gate_approval_attempts g ON g.stage_execution_id=e.id
JOIN approvals a ON a.id=g.approval_id AND a.run_id=b.run_id AND a.stage_id=e.stage_id AND a.decision='requested'
WHERE b.kind='retry' AND b.original_status='skipped' AND b.status='waiting_approval'
  AND b.current_state='retry' AND b.completed_at IS NULL AND b.target_approval_id IS NULL
  AND json_extract(b.payload_json,'$.RetryStage.request_id')=b.request_id
  AND json_extract(b.payload_json,'$.RetryStage.run_id')=b.run_id
  AND json_extract(b.payload_json,'$.RetryStage.stage_id')='retry'
  AND json_extract(b.payload_json,'$.RetryStage.agent_execution_id') IS NULL
"""


@contextmanager
def observing_committed_effects(database, targets):
    """Observe all requested effects concurrently with the unchanged command traffic."""
    cases = [(kind,t['run'],t['args']['caller_request_id'],t['stage'],t['args'].get('approval_id'))
             for pair in targets for kind,t in pair.items()]
    if not cases or len({c[2] for c in cases}) != len(cases):
        raise ValueError('missing or duplicate command effect target')
    sql = EFFECT_QUERY.format(values=','.join(['(?,?,?,?,?)']*len(cases)))
    args = [v for case in cases for v in case]
    stopped = threading.Event()

    def observe():
        observed = {}
        with closing(sqlite3.connect(database.as_uri()+'?mode=ro', uri=True, isolation_level=None)) as db:
            db.row_factory = sqlite3.Row
            while not stopped.is_set():
                rows = db.execute(sql,args).fetchall()
                stamp = time.monotonic_ns()
                if len({r['request_id'] for r in rows}) != len(rows):
                    raise ValueError('ambiguous committed operator effect')
                for r in rows:
                    observed.setdefault(r['request_id'], {**dict(r),'verified':True,
                        'schema_version':EFFECT_SCHEMA,'observed_monotonic_ns':stamp})
                if len(observed)==len(cases):
                    return list(observed.values())
                stopped.wait(EFFECT_POLL_SECONDS)
        raise RuntimeError('committed operator effect observation interrupted')

    with concurrent.futures.ThreadPoolExecutor(max_workers=1,thread_name_prefix='sqlite-effect') as worker:
        result = worker.submit(observe)
        try:
            yield result
        finally:
            stopped.set()


def collect(lab, run_ids, mode, waves, file_reads):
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
                receipt=lab.read("""SELECT j.value->>'$.accepted_bytes_sha256' AS sha FROM agent_execution_discovery_diagnostics d
                    JOIN agent_executions a ON a.id=d.agent_execution_id JOIN stage_executions s ON s.id=a.stage_execution_id
                    JOIN json_each(d.discovery_diagnostics_json,'$.decisions') j WHERE s.run_id=? AND s.stage_id=?
                    AND d.agent_execution_id=? AND j.value->>'$.output_name'=? AND j.value->>'$.status'='accepted'""",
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


def run_window(binary, archive, mode, tier, waves, command_count, out, matrix=None, *, saturation_only=False):
    lab = Lab(binary, matrix)
    print(f'{mode} private root {lab.root}', flush=True)
    try:
        lab.start()
        runs = [setup(lab, mode, i, sources(archive), waves) for i in range(tier)]
        run_ids = [rid for rid, _ in runs]
        targets = lab.command_targets(command_count, f'operator-{mode}')
        operator_plans(lab,run_ids[0],targets)
        frozen_transports = [lab.check_transport(rid,mode) for rid in run_ids]
        frozen_operator_transports = [lab.check_transport(entry['run'],mode) for pair in targets for entry in pair.values()]
        clients = [Client(lab.port, lab.token) for _ in range(command_count * 2)]
        def saturated():
            live = [e for e in lab.log_events() if e['type'] == 'begin' and e['stage'] == 'wave_0']
            pids={e['pid'] for e in live}
            try:
                for pid in pids: os.kill(pid,0)
            except ProcessLookupError:
                return False
            return (len(pids) == 2 * tier and counts(lab, run_ids)['active_agents'] == 2 * tier)
        wait_for(saturated, timeout=160, interval=.2, description='paired live first-wave providers')
        print(mode, 'saturated', counts(lab, run_ids), flush=True)
        provider_mix=lab.read("SELECT provider,count(*) AS live FROM agent_executions WHERE status='running' GROUP BY provider")
        if saturation_only:
            print(provider_mix,flush=True)
            return
        trace_offset = (lab.root / 'daemon.log').stat().st_size
        reader = sqlite3.connect(f'{lab.database.as_uri()}?mode=ro', uri=True)
        reader.execute('BEGIN')
        reader.execute('SELECT count(*) FROM command_journal').fetchone()
        wal_path = Path(str(lab.database) + '-wal')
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
        baseline = wal_path.stat().st_size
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
                size = wal_path.stat().st_size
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
        reader.close()
        write(lab.root/'completed-operator-window.json', {
            'start_wall_epoch':epoch,'release_ms':release_ms,'wal_at_release_bytes':wal_release,
            'wal_at_5s_bytes':wal_post,'baseline_bytes':baseline,'peak_bytes':peak,'wal_samples':sampled,
            'accepted_count_samples':progress,'process_samples':process,
            'operator':[{'run_id':case['run'],'request_id':case['args']['caller_request_id'],**r} for _,case,r in replies]})
        # Native dispatch can continue after operator replies; retain the WAL maximum over the entire write workload too.
        drain_samples = []
        drain_progress = []
        print(mode,'operator timing complete; verifying native work and draining the queue',flush=True)
        deadline = time.monotonic() + 1800
        next_check = 0
        while time.monotonic() < deadline:
            now = ms(zero)
            drain_samples.append([now, wal_path.stat().st_size])
            if now >= next_check:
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
                sum(inline_body IS NOT NULL) AS inline_objects,sum(inline_body IS NULL) AS external_objects
                FROM workflow_output_objects WHERE sha256 IN (SELECT sha256 FROM workflow_output_versions
                WHERE name IN ('history_alpha','history_beta') AND run_id IN ({sample_keys}))""",run_ids)[0]
        timings = writer_timings(lab, trace_offset, epoch_zero=epoch)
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
        if out:
            write(out, window)
        print(mode, window['latencies_ms'], 'WAL peak', peak, flush=True)
        return window
    except (Exception, KeyboardInterrupt) as exc:
        if out:
            data={'mode':mode,'tier':tier,'binary_sha256':digest_file(binary),'error':str(exc) or type(exc).__name__,
                  'fixture_events':[e for e in lab.log_events() if e['type'] in ('submit_error','fixture_error')],
                  'private_root':str(lab.root)}
            if 'sampled' in locals(): data['wal_samples']=sampled
            intermediate=lab.root/'completed-operator-window.json'
            if intermediate.exists(): data['completed_operator_window']=read(intermediate)
            if 'drain_progress' in locals(): data['drain_accepted_count_samples']=drain_progress
            if 'drain_samples' in locals(): data['wal_drain_samples']=drain_samples
            if 'replies' in locals():
                data['operator']=[]
                for kind,case,obs in replies:
                    obs['journal_unique'],obs['state_verified'],_=verify(lab,case,kind)
                    data['operator'].append(obs)
            write(out.with_name(out.stem+'-error.json'),data)
        raise
    finally:
        lab.stop()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', required=True, type=Path)
    parser.add_argument('--archive', required=True, type=Path)
    parser.add_argument('--out', required=True, type=Path)
    parser.add_argument('--modes', default='AF,FA,AF')
    parser.add_argument('--tier', type=int, default=10)
    parser.add_argument('--waves', type=int, default=4)
    parser.add_argument('--commands', type=int, default=20)
    parser.add_argument('--matrix', type=Path, help='Catalog matrix for a historical compatibility pilot')
    parser.add_argument('--saturation-only', action='store_true', help='Check provider limits and then stop before the timed window')
    parser.add_argument('--resume', action='store_true', help='Continue after already verified windows of the identical candidate')
    parser.add_argument('--next-window-only', action='store_true', help='Stop after completing exactly one new window and its WAL drain')
    args = parser.parse_args()
    for i, pair in enumerate(args.modes.split(','),1):
        for arm in pair:
            dest = args.out / f'load-{i}-{arm}.json'
            if dest.exists():
                saved=read(dest)
                if (args.resume and saved.get('binary_sha256')==digest_file(args.binary) and saved.get('tier')==args.tier and
                    saved.get('waves')==args.waves and saved.get('mode')=={'A':'api','F':'files'}[arm] and
                    len(saved.get('operator', []))==2*args.commands and len(saved.get('publications',[]))==2*args.tier*args.waves and
                    all(item['verified'] for item in saved['operator_followthrough']) and len(saved['operator_followthrough'])==2*args.commands):
                    continue
                raise SystemExit(f'result exists: {dest}')
            run_window(args.binary.resolve(), args.archive, {'A':'api','F':'files'}[arm], args.tier, args.waves, args.commands, dest, args.matrix, saturation_only=args.saturation_only)
            if args.next_window_only:
                raise SystemExit(0)
