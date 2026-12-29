"""Reconstruct P117 command outcomes and advance_run waits from the isolated native store."""
from bisect import bisect_left
from datetime import datetime
import hashlib
import importlib.util
import json
import math
import re
import uuid
from pathlib import Path
from functools import lru_cache


@lru_cache(maxsize=1)
def storage_driver():
    path = Path(__file__).with_name('review-storage-load.py')
    spec = importlib.util.spec_from_file_location('p117_native_review_storage', path)
    driver = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(driver)
    from p117_postgres import NewStore

    class TrialLab(NewStore, driver.PostgresLab):
        def __init__(self, binary, port, *, archive_peer=False):
            super().__init__(binary, port)
            if archive_peer:
                try:
                    install_archive_peer(self)
                except BaseException:
                    self.close()
                    raise

    driver.TrialLab = TrialLab
    return driver


def install_archive_peer(lab):
    """Select the original synthetic ACP responder before daemon startup.

    Historical controls exchange their scripted responses with the private
    test operator. The P115 broker peer is API-only and cannot serve a file
    plan. Never reconfigure an admitted scope or fall back on a broker error.
    """
    import shutil
    import sys
    from p117_evidence import PEER, PRIOR

    if lab.process is not None or lab.relay.thread is not None:
        raise RuntimeError("archive responder must be selected before startup")
    lab.relay = None
    with lab.provider.open("w") as peer:
        peer.write("#!" + sys.executable + "\n")
        peer.write("import os\nif 'CHAINWORKS_SOURCE_CONFIG' in os.environ: raise RuntimeError('unexpected source scope')\n")
        peer.write(PEER.read_text())
    shutil.copyfile(PRIOR.parent / "db/forge_fixture.py", lab.root / "forge_fixture.py")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def epoch_ms(stamp):
    value = datetime.fromisoformat(stamp.replace('Z', '+00:00'))
    require(value.utcoffset() is not None, 'queue timestamp lacks UTC offset')
    return value.timestamp() * 1000


# Preserve the independent parser for archived SQLite event streams.
_COMMAND = r'command\.(?:ResolveApproval|RetryStage)'
_WRITER = re.compile(r'DbWriter: (executing write|committed).*?operation_name="(' + _COMMAND
                     + r')".*?write_id_hash=([0-9a-f]{16})\b.*?queue_wait_ms=(\d+)')
_LOCK = re.compile(r'sqlite write lock acquired.*?db_operation="(' + _COMMAND
                   + r')".*?write_lock_wait_ms=(\d+) busy_retries=(\d+)')
_COLOR = re.compile(r'\x1b\[[\d;]*m')


# PostgreSQL commands overlap. Each lock event is inside the span of its own write.
_PG_LOCK = re.compile(r'\bdb_write\{write_id_hash=([0-9a-f]{16})\}.*?PostgreSQL write lock acquired.*?db_operation="('
                      + _COMMAND + r')".*?write_lock_wait_ms=(\d+) busy_retries=(\d+)\b')


def command_timings(lines, epoch_zero, *, postgres=False):
    lock_at = {}
    pending, timings = {}, {}  # pending: write -> operation
    for raw in lines:
        if b'command.ResolveApproval' not in raw and b'command.RetryStage' not in raw:
            continue
        line = _COLOR.sub('',raw.decode(errors='replace'))
        match = _WRITER.search(line)
        if match:
            event, op, key, wait = match.groups()
            at = round(epoch_ms(line.split(' ',1)[0]) - epoch_zero*1000, 3)
            if event == 'executing write':
                require(key not in timings and (postgres or op not in pending.values()),
                        'ambiguous operator writer start')
                pending[key] = op
                timings[key] = dict(queue_wait_ms=int(wait),writer_execution_start_ms=at)
            else:
                require(pending.pop(key,None)==op and timings[key]['queue_wait_ms']==int(wait),
                        'unmatched command commit')
                require('lock_wait_ms' in timings[key], 'missing command lock')
                require(timings[key]['writer_execution_start_ms'] <= lock_at[key] <= at,
                        'unordered operator write')
                timings[key]['writer_commit_ms'] = at
            continue
        if postgres:
            if 'PostgreSQL write lock acquired' not in line:
                continue
            match = _PG_LOCK.search(line)
            require(match, 'command lock names no write')
            key, op, wait, retries = match.groups()
        elif match := _LOCK.search(line):
            op, wait, retries = match.groups()
            key = next((write for write, name in pending.items() if name == op), None)
        else:
            continue
        require(pending.get(key) == op and 'lock_wait_ms' not in timings[key], 'ambiguous operator lock')
        lock_at[key] = round(epoch_ms(line.split(' ', 1)[0]) - epoch_zero * 1000, 3)
        timings[key].update(lock_wait_ms=int(wait),busy_retries=int(retries))
    require(not pending, 'missing command commit')
    return timings


def writer_timings(lab, offset, *, epoch_zero):
    # The PostgreSQL owner correlates each begin, lock and commit by the
    # journal hash. Parse the entire physical log to detect accidental reuse.
    direct = storage_driver()._operator_timings(lab, epoch_zero)
    # File-contract commands go through DbWriter, which runs them concurrently.
    # Accept a lock only between the begin and commit of the write it names.
    with (lab.root / 'daemon.log').open('rb') as stream:
        queued = command_timings(stream, epoch_zero, postgres=True)
    require(direct.keys().isdisjoint(queued), 'journal recorded on both operator routes')
    for row in queued.values():
        row['storage'] = 'postgresql'
    return {**direct, **queued}


def command_identity(case, kind, journal_id):
    return {'request_id':case['args']['caller_request_id'], 'run_id':case['run'], 'kind':kind,
            'journal_id':journal_id, 'original_stage_execution_id':case['stage'],
            'target_approval_id':case['args'].get('approval_id'),
            'write_id_hash':hashlib.sha256(journal_id.encode()).hexdigest()[:16]}


def queue_rows(lab, effects):
    """Use durable claim starts for waits and keep the serialized enqueue times distinct from commits."""
    started = sorted(epoch_ms(row['started_at']) for row in lab.read(
        'SELECT started_at FROM work_items WHERE started_at IS NOT NULL AND kind <> ?', ('invoke_agent',)))
    result = {}
    for effect in effects:
        query = """
            SELECT w.id, w.run_id, w.kind, w.status, w.attempt_count, w.created_at, w.scheduled_at,
                   w.started_at, w.completed_at AS projected_completion, w.payload_json,
                   receipt.completed_at, receipt.receipt_id,
                   a.id AS authority_id, a.source_command_journal_id, a.target_stage_execution_id,
                   g.decided_at AS approval_decided_at
              FROM work_items w
              LEFT JOIN public.work_item_completions receipt
                ON receipt.store_id=current_setting('chainworks.store_id')
                AND receipt.kind=w.kind AND receipt.work_item_id=w.id AND receipt.run_id=w.run_id
                AND receipt.attempt_count=w.attempt_count AND receipt.stage_id IS NOT DISTINCT FROM w.stage_id
              LEFT JOIN retry_stage_execution_authorities a
                ON a.run_id=w.run_id AND a.source_retry_work_item_id=w.id
              LEFT JOIN approvals g ON g.id=? AND g.run_id=w.run_id
             WHERE w.run_id=? AND w.kind='advance_run' ORDER BY w.rowid
        """
        rows = lab.read(query, (effect['approval_id'], effect['run_id']))
        for row in rows:
            raw = row.pop('payload_json')
            row['payload'] = json.loads(raw)
            row['payload_sha256'] = hashlib.sha256(raw.encode()).hexdigest()
            ready, claim = map(epoch_ms, (row['scheduled_at'],row['started_at']))
            row['scheduled_to_claim_ms'] = round(claim-ready,3)
            row['coordination_claims_before'] = bisect_left(started,claim)-bisect_left(started,ready)
        result[effect['request_id']] = rows
    return result


def digest_json(value):
    wire = json.dumps(value, separators=(',', ':'), sort_keys=True, ensure_ascii=False)
    return hashlib.sha256(wire.encode()).hexdigest()


def command_advances(row, items):
    """Retain startup work, proving its separate receipt before the command."""
    for item in items:
        stamp = item.get('completed_at')
        require(stamp and item['status'] == 'completed' and item['kind'] == 'advance_run'
                and item['run_id'] == row['run_id'] and item.get('projected_completion') is None
                and item['receipt_id'] == digest_json(['advance_run', item['id'], item['attempt_count'], stamp])[:32],
                'missing or incorrect native advance completion')
    startup = [item for item in items if item['payload'].get('reason') == 'startup_catchup']
    if not startup:
        return items
    require(row['kind'] == 'retry' and len(items) == 2 and startup == items[:1]
            and startup[0]['payload'] == {'reason': 'startup_catchup', 'run_id': row['run_id']}
            and startup[0]['attempt_count'] == 1
            and epoch_ms(startup[0]['scheduled_at']) <= epoch_ms(startup[0]['started_at'])
            <= epoch_ms(startup[0]['completed_at']) <= epoch_ms(items[1]['created_at']),
            'unexpected startup work in operator cohort')
    return items[1:]


def verify_successor(store, first, child):
    # Plain transitions and the sealed PostgreSQL successor carry the same
    # edge. Validate the additional parent, attempt, payload and export binding.
    edge = dict(run_id=first['run_id'], reason='state_transition', **{'from':'approve', 'to':'operator_done'})
    payload = child['payload']
    if payload == edge:
        require(not child['id'].startswith('transition-export:'), 'missing export binding')
        return
    body = dict(payload)
    seal = body.pop('seal', None)
    export = body.get('effects')
    expected = set(edge) | {'parent','parent_attempt','parent_sha256','cursor_sha256','effects'}
    if export is True:
        expected.add('export_cursor')
        cursor = body.get('export_cursor') or {}
        require(cursor.get('run_id') == first['run_id'] and cursor.get('current_state_id') == 'approve',
                'wrong export cursor')
    successor = uuid.UUID(hex=digest_json(['state_transition',store,first['id']])[:32])
    require(type(export) is bool and set(body) == expected
            and all(body.get(k) == v for k,v in edge.items())
            and body['parent'] == first['id'] and body['parent_attempt'] == first['attempt_count']
            and body['parent_sha256'] == first['payload_sha256']
            and re.fullmatch('[0-9a-f]{64}',body['cursor_sha256'])
            and child['id'] == ('transition-export:' if export else '') + str(successor)
            and seal == digest_json([store, body]), 'invalid PostgreSQL transition successor')


def verify_advances(row, effect, items, store):
    rid = row['run_id']
    kind = row['kind']
    require(len(items)==(2 if kind=='approve' else 1), 'missing or duplicated advance_run')
    for item in items:
        require(item['status']=='completed' and item['kind']=='advance_run' and item['attempt_count']==1
                and item['payload']['run_id']==item['run_id']==rid, 'wrong advance_run identity or status')
        scheduled, claimed, completed = map(epoch_ms, (item['scheduled_at'],item['started_at'],item['completed_at']))
        require(scheduled<=claimed<=completed and item['scheduled_to_claim_ms']==round(claimed-scheduled,3)
                and item['coordination_claims_before']>=0, 'incorrect advance_run wait')
    first = items[0]
    if kind=='approve':
        require(first['payload']=={'run_id':rid} and first['approval_decided_at']==first['created_at'],
                'approval advances do not match the grant and terminal transition')
        verify_successor(store, first, items[1])
    else:
        p = first['payload']
        require(p['reason']=='operator_full_stage_retry' and p['source_work_item_id']==first['id']
                and p['source_stage_execution_id']==row['original_stage_execution_id']
                and p['target_stage_execution_id']==first['target_stage_execution_id']==effect['effect_stage_execution_id']
                and p['retry_authority_id']==first['authority_id'] and first['source_command_journal_id']==row['journal_id'],
                'retry advance does not belong to this journal and gate attempt')


def verify_writer(row):
    require(row['write_id_hash']==hashlib.sha256(row['journal_id'].encode()).hexdigest()[:16],
            'writer trace belongs to another journal')
    require(all(type(row[k]) is int and row[k]>=0 for k in ('queue_wait_ms','lock_wait_ms','busy_retries')),
            'writer queue or lock observation is absent')
    require(row['send_ms']<=row['reply_ms'] and row['latency_ms']==round(row['reply_ms']-row['send_ms'],3)
            and row['writer_execution_start_ms']<=row['writer_commit_ms']
            and all(math.isfinite(row[k]) for k in ('writer_execution_start_ms','writer_commit_ms','reply_ms')),
            'invalid response or writer timestamps')


def verify_trace(window):
    # Reuse the owner oracle to reject stale approval IDs, unbound retries, duplicate
    # effects, missing samples, and any duration derived from an entity timestamp.
    driver = storage_driver()
    require(window.get('storage') == 'postgresql', 'missing PostgreSQL owner')
    columns = {'backend':driver.PG_BACKEND, 'effect_clock_zero':window['effect_clock_zero'], 'effect_poll_seconds':window['effect_poll_seconds'],
               'commands':window['operator'], 'effects':window['operator_followthrough']}
    driver.committed_command_samples(columns)
    effects = {e['request_id']:e for e in columns['effects']}
    queue = window['advance_run']
    require(set(effects)==set(queue), 'advance_run request cohort differs')
    ids = [i['id'] for items in queue.values() for i in items]
    require(len(ids) == len(set(ids)), 'duplicate advance_run work identity')
    queue = {c['request_id']:command_advances(c,queue[c['request_id']]) for c in columns['commands']}
    require(sum(map(len,queue.values())) == 60, 'incomplete command advances')
    require({c['run_id'] for c in columns['commands']}=={r['run_id'] for r in window['operator_frozen_transports']}
            and len(window['operator_frozen_transports'])==40, 'missing frozen command transport')
    by_kind = {}
    for row in columns['commands']:
        verify_writer(row)
        request = row['request_id']
        effect = effects[request]
        require(row['command']==row['kind'] and row['scheduled_ms']==1000+120*(row['ordinal']*2+(row['kind']=='retry')),
                'command kind or registered schedule differs')
        verify_advances(row,effect,queue[request],window['store_id'])
        observed = (effect['observed_monotonic_ns']/1e9-window['effect_clock_zero'])*1000
        for key,start in (('from_send_ms','send_ms'),('after_reply_ms','reply_ms')):
            require(effect[key]==round(observed-row[start],3), 'effect was not timed at committed observation')
        group = by_kind.setdefault(row['kind'], {'writer_queue_ms':[], 'write_lock_ms':[],
            'send_to_writer_start_ms':[], 'writer_execution_ms':[], 'writer_commit_to_reply_ms':[]})
        group['writer_queue_ms'].append(row['queue_wait_ms'])
        group['write_lock_ms'].append(row['lock_wait_ms'])
        # Wall-clock joins are diagnostic only. Queue is inside the first
        # interval and lock acquisition inside the second. Neither is additive.
        group['send_to_writer_start_ms'].append(round(row['writer_execution_start_ms']-row['send_ms'],3))
        group['writer_execution_ms'].append(round(row['writer_commit_ms']-row['writer_execution_start_ms'],3))
        group['writer_commit_to_reply_ms'].append(round(row['reply_ms']-row['writer_commit_ms'],3))
        for index, item in enumerate(queue[request],1):
            group.setdefault(f'advance_{index}_scheduled_to_claim_ms',[]).append(item['scheduled_to_claim_ms'])
    return {kind:{name:{f'p{p}':driver.percentile(values,p) for p in (50,95,99)}
                  for name,values in groups.items()} for kind,groups in by_kind.items()}


def attach_trace(load, lab, window, targets, effects):
    zero = float((lab.root/'window-start').read_text())
    window.update(effect_clock_zero=zero, effect_poll_seconds=load.EFFECT_POLL_SECONDS,
                  effect_endpoint='first read-only PostgreSQL snapshot with committed journal and bound terminal run or retry approval',
                  advance_run=queue_rows(lab,effects), operator_followthrough=effects)
    timings = writer_timings(lab,0,epoch_zero=window['start_wall_epoch'])
    by_id = {e['request_id']:e for e in effects}
    for row in window['operator']:
        case = targets[row['ordinal']][row['command']]
        ok, state, jid = load.verify(lab,case,row['command'])
        require(ok and state and jid, 'command has no unique verified native journal')
        identity = command_identity(case,row['command'],jid)
        require(all(row[k]==identity[k] for k in ('run_id','request_id')), 'request identity changed')
        row.update(identity)
        trace = timings.get(row['write_id_hash'])
        require(trace and all(row.get(k)==v for k,v in trace.items()), 'writer trace is missing or belongs to another command')
        effect = by_id[row['request_id']]
        observed = (effect['observed_monotonic_ns']/1e9-zero)*1000
        effect.update(from_send_ms=round(observed-row['send_ms'],3),after_reply_ms=round(observed-row['reply_ms'],3))
    verify_trace(window)
