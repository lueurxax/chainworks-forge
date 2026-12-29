"""The stored journal of one route trial and the receipts it proves.

`capture` copies the rows of one run from the private store. `receipts` is the
only place that turns a journal into route receipts, and it reads nothing but
that journal and the registered matrix. The readiness check calls it again on
the published journals, so a receipt can never say more than its journal.
"""
import hashlib
import json

TERMINAL = {'completed', 'failed', 'cancelled'}
HANDOFF, THIRD = '/escalation/', '/third_provider/'  # one failure, or two in a row


class Unproved(ValueError):
    """The journal does not prove this branch."""


def need(condition, reason):
    if not condition:
        raise Unproved(reason)


def canonical(journal):
    return json.dumps(journal, separators=(',', ':'), sort_keys=True, ensure_ascii=False)


def sha(text):
    return hashlib.sha256(text.encode()).hexdigest()


def capture(read, run_id, trial, supplier):
    """Copy the durable facts of one run. Bodies stay out, their digests stay in."""
    one, = read("""SELECT id,status,current_state,workflow_id,workflow_snapshot_hash,catalog_snapshot_hash,
        workflow_snapshot_json,catalog_snapshot_json,review_routing_json,started_at FROM runs WHERE id=?""", (run_id,))
    workflow = json.loads(one.pop('workflow_snapshot_json'))
    raw = read('SELECT workflow_snapshot_json w,catalog_snapshot_json c FROM runs WHERE id=?', (run_id,))[0]
    if sha(raw['w']) != one['workflow_snapshot_hash'] or sha(raw['c']) != one['catalog_snapshot_hash']:
        raise ValueError('stored snapshot differs from its digest')
    one.pop('catalog_snapshot_json')
    one['transport'] = (workflow['workflow'].get('execution') or {}).get('artifact_transport')
    invokes = []
    for item in read("SELECT id,status,payload_json,last_error,created_at FROM work_items WHERE run_id=? AND kind='invoke_agent' ORDER BY created_at,id", (run_id,)):
        payload = json.loads(item.pop('payload_json'))
        retry = payload.get('targeted_retry') or {}
        invokes.append({**item, 'execution': (payload.get('p058_claimed') or {}).get('agent_execution_id'),
                        'stage_execution_id': payload.get('stage_execution_id'), 'agent': payload.get('agent_id'),
                        'task': payload.get('task_name'), 'index': payload.get('task_index'),
                        'profile': payload.get('backend_profile_id'), 'granted_generation': payload.get('workflow_output_generation'),
                        'inputs': payload.get('task_inputs'), 'outputs': payload.get('task_outputs'),
                        'data_plane': payload.get('workflow_data_plane'), 'retry_reason': retry.get('reason')})
    return {
        'schema_version': 'p117_route_journal_v1', 'trial': trial, 'run': one,
        'stages': read("""SELECT id,stage_id,status,iteration,attempt_number,settlement_kind,retry_reason,started_at,completed_at
            FROM stage_executions WHERE run_id=? ORDER BY started_at,id""", (run_id,)),
        'executions': read("""SELECT a.id,a.stage_execution_id,a.agent_id,a.backend_profile_id,a.provider,a.model,a.status,
            a.started_at,a.completed_at,a.escalation_tier_id,a.escalation_ledger_id,f.failure_kind,f.output_settlement
            FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id
            LEFT JOIN agent_execution_runtime_facts f ON f.agent_execution_id=a.id
            WHERE s.run_id=? ORDER BY a.started_at,a.id""", (run_id,)),
        'invokes': invokes,
        'generations': read("""SELECT generation,stage_execution_id,agent_execution_id,base_generation,created_at
            FROM workflow_output_generations WHERE run_id=? ORDER BY generation""", (run_id,)),
        'versions': read('SELECT generation,name,sha256 FROM workflow_output_versions WHERE run_id=? ORDER BY generation,name', (run_id,)),
        'artifacts': read("""SELECT id,name,file_path,checksum_sha256,agent_execution_id FROM artifacts
            WHERE run_id=? AND file_path LIKE '%/workflow-outputs/%' ORDER BY file_path,id""", (run_id,)),
        'approvals': read('SELECT id,stage_id,decision,requested_at,decided_at FROM approvals WHERE run_id=? ORDER BY requested_at,id', (run_id,)),
        'escalations': read("""SELECT id,stage_id,agent_id,policy_id,status_raw,current_tier_id,chain_attempt_index,trigger_raw,
            pause_reason_raw,stage_execution_id FROM escalation_ledger WHERE run_id=? ORDER BY created_at,id""", (run_id,)),
        'conflicts': read('SELECT * FROM workflow_conflicts WHERE run_id=?', (run_id,)),
        'commands': read("""SELECT id,command_type,result_status,caller_tool,created_at FROM command_journal
            WHERE run_id=? ORDER BY created_at,id""", (run_id,)),
        'cursors': supplier.cursors, 'calls': supplier.calls, 'restarts': supplier.restarts,
    }


def visits(journal):
    """Entered states in order. Retries of one visit share its iteration."""
    order = []
    for stage in journal['stages']:
        key = (stage['stage_id'], stage['iteration'])
        if key not in order:
            order.append(key)
    return order


def settled(journal, state, *, status='completed'):
    return [s for s in journal['stages'] if s['stage_id'] == state and s['status'] == status]


def taken(journal, preset):
    """Edges that this run followed.

    The store keeps the last selected transition, so the driver reads it while
    the next stage waits. A pair of consecutive states names its edge on its own
    only when the preset has a single edge between them.
    """
    edges, order = set(), visits(journal)
    for cursor in journal['cursors']:
        source, _, rest = cursor['selected_transition_id'].partition('__to__')
        target, _, ordinal = rest.rpartition('__')
        need(any(a == source and b == target for (a, _), (b, _) in zip(order, order[1:])),
             'cursor without the stage visits it selected')
        edges.add((source, int(ordinal), target))
    for (source, _), (target, _) in zip(order, order[1:]):
        same = [e for e in preset['routes'] if (e['from'], e['to']) == (source, target)]
        if len(same) == 1:
            edges.add((source, same[0]['ordinal'], target))
    return edges


def frontier(journal, names, ceiling):
    return max((v['generation'] for v in journal['versions'] if v['name'] in names and v['generation'] <= ceiling), default=0)


def bound_executions(journal, action):
    """Every execution of one registered action, in order."""
    states = {s['id']: s for s in journal['stages']}
    invokes = {i['execution']: i for i in journal['invokes'] if i['execution']}
    result = []
    for execution in journal['executions']:
        invoke = invokes.get(execution['id'])
        need(execution['stage_execution_id'] in states, 'execution without its stage')
        if (states[execution['stage_execution_id']]['stage_id'] != action['stage']
                or execution['agent_id'] != action['agent'] or invoke is None):
            continue
        if action['task']['kind'] == 'run' and invoke['task'] != action['task']['name']:
            continue
        need(invoke['data_plane'] == 'forge_api_v1', 'invocation outside the versioned API')
        result.append((execution, invoke))
    return result


def accepted_ids(journal, execution):
    generations = {g['generation'] for g in journal['generations'] if g['agent_execution_id'] == execution['id']}
    versions = {(v['generation'], v['name']): v['sha256'] for v in journal['versions'] if v['generation'] in generations}
    ids = []
    for artifact in journal['artifacts']:
        generation, name = artifact['file_path'].split('/workflow-outputs/')[1].split('/', 1)
        key = (int(generation), name)
        if key in versions:
            need(artifact['checksum_sha256'] == versions[key] and artifact['agent_execution_id'] == execution['id'],
                 'accepted version differs from its artifact record')
            ids.append(artifact['id'])
    need(ids and len(ids) == len(versions), 'no accepted version for this action')
    return sorted(ids)


def trigger_of(trial):
    mark = next((m for m in (HANDOFF, THIRD) if m in trial), None)
    return trial.rpartition(mark)[2] if mark else None


def ladder(preset, action):
    """The providers of the frozen policy in tier order."""
    policy, = [p for p in preset['escalation_policies'] if p['policy_id'] == action['escalation_policy']]
    return [(t['tier_id'], t['backend_profile_id']) for t in policy['tiers'] if t.get('backend_profile_id')]


def climbed(journal, preset, action, recovered, observed):
    """Two failures in a row and the recovery followed one ledger tier by tier."""
    path = [e for e, _ in bound_executions(journal, action) if e['started_at'] <= recovered['started_at']]
    tiers = ladder(preset, action)[:3]
    ledgers = {e['escalation_ledger_id'] for e in path}
    need(len(tiers) == 3 and [(e['escalation_tier_id'], e['backend_profile_id']) for e in path] == tiers
         and [e['status'] for e in path] == ['failed', 'failed', 'completed'] and len(ledgers) == 1
         and [r['current_tier_id'] for r in journal['escalations'] if r['id'] in ledgers] == [tiers[-1][0]],
         'the handoffs did not follow the tier order')
    need(all(e['id'] in observed for e in path), 'the adapter was not observed')
    return [e['backend_profile_id'] for e in path]


def recovery(journal, action, trigger):
    pairs = bound_executions(journal, action)
    failed = next(((e, i) for e, i in pairs if e['status'] == 'failed'), None)
    need(failed, 'the injected failure was not recorded')
    execution, invoke = failed
    need(execution['backend_profile_id'] == action['profile'], 'the failure is not on the registered profile')
    good = [(e, i) for e, i in pairs if e['status'] == 'completed' and e['started_at'] > execution['completed_at']]
    need(good, 'no recovered execution')
    recovered, resumed = good[0]
    if trigger is not None:
        ledger = [r for r in journal['escalations'] if r['id'] == execution['escalation_ledger_id']]
        need(len(ledger) == 1 and ledger[0]['trigger_raw'] == trigger, 'the ledger did not record this trigger')
    names = set(invoke['inputs'] or []) | set(invoke['outputs'] or [])
    before = frontier(journal, names, invoke['granted_generation'])
    at_failure = frontier(journal, names, max((g['generation'] for g in journal['generations']
                                               if g['created_at'] <= execution['completed_at']), default=0))
    return {'error': '/'.join(filter(None, [execution['failure_kind'], trigger])),
            'failed_execution': execution['id'], 'recovered_execution': recovered['id'],
            'recovered_profile': recovered['backend_profile_id'], 'accepted_before': before,
            'accepted_at_failure': at_failure, 'resumed_from': frontier(journal, names, resumed['granted_generation']),
            'version_ids': accepted_ids(journal, recovered)}


def observed_executions(journal):
    """Executions whose adapter process reached the supplier.

    A refused session names no agent. It proves the failed executions of its
    stage attempt only when there is exactly one refusal for each of them.
    """
    seen = {c['agent_execution_id'] for c in journal['calls'] if c['agent_execution_id']}
    refused = [c['stage_execution_id'] for c in journal['calls'] if c['outcome'] == 'session refused']
    for attempt in set(refused):
        failed = [e['id'] for e in journal['executions'] if e['stage_execution_id'] == attempt and e['id'] not in seen]
        if len(failed) == refused.count(attempt):
            seen.update(failed)
    return seen


def receipt(journal, preset, key, item, digest):
    trial, run = journal['trial'], journal['run']
    need(run['workflow_id'] == preset['id'] and run['transport'] == 'versioned_api', 'another workflow or transport')
    observed = observed_executions(journal)
    row = {'trial': trial, 'binding': key, 'run_id': run['id'], 'workflow': run['workflow_id'],
           'snapshot': run['workflow_snapshot_hash'], 'catalog': run['catalog_snapshot_hash'],
           'journal_sha256': digest, 'transport': run['transport'],
           'invoked_profiles': sorted({e['backend_profile_id'] for e in journal['executions'] if e['id'] in observed})}
    if not key:
        need(run['status'] == 'completed', f"run stopped {run['status']} in {run['current_state']}")
        need([s for s, _ in visits(journal)] == preset['nominal_stages'], 'another path')
        need(journal['restarts'] and all(r['before'] == r['after'] and r['later_executions'] for r in journal['restarts']),
             'no verified restart')
        row.update(final_status='completed', restart_verified=True)
    elif key.startswith('edge/'):
        edge = (item['from'], item['ordinal'], item['to'])
        need(edge in taken(journal, preset), 'edge not taken')
        row['edge'] = list(edge)
    elif key.startswith('stage/'):
        done = settled(journal, item['id'])
        need(done, 'stage not completed')
        row.update(stage=item['id'], stage_execution_id=done[0]['id'])
    elif key.startswith('rejected/'):
        denied = [a for a in journal['approvals'] if a['stage_id'] == item['id'] and a['decision'] == 'rejected']
        need(denied, 'no rejected decision')
        done = settled(journal, item['id'])
        need(done, 'rejected gate not settled')
        row.update(stage=item['id'], stage_execution_id=done[0]['id'], decision='rejected', approval_id=denied[0]['id'])
    elif key.startswith('loop_exhausted/'):
        limit, rounds = item['loop']['max'], settled(journal, item['id'])
        need(len({s['iteration'] for s in rounds}) == limit, f"{len({s['iteration'] for s in rounds})} of {limit} rounds")
        need(run['status'] == 'blocked' and journal['conflicts'], 'the run did not stop on its budget')
        row.update(stage=item['id'], stage_execution_id=rounds[-1]['id'], counter=item['loop']['counter'], limit=limit, exhausted=True)
    else:
        row.update(stage=item['stage'], agent=item['agent'], profile=item['profile'])
        if trial in item['failure_trials']:
            row.update(recovery(journal, item, trigger_of(trial)))
            if THIRD in trial:
                recovered, = [e for e in journal['executions'] if e['id'] == row['recovered_execution']]
                row['handoffs'] = climbed(journal, preset, item, recovered, observed)
        else:
            good = [e for e, _ in bound_executions(journal, item)
                    if e['status'] == 'completed' and e['backend_profile_id'] == item['profile']]
            need(good, 'no completed execution of this action on its profile')
            row['version_ids'] = accepted_ids(journal, good[0])
        need(item['dispatch'] != 'adapter' or item['profile'] in row['invoked_profiles'], 'the adapter was not observed')
    return row


def receipts(journal, keys, digest):
    """Split the registered keys of one trial into proved rows and named gaps."""
    rows, gaps = [], {}
    for key, (preset, item) in keys.items():
        try:
            rows.append(receipt(journal, preset, key, item, digest))
        except Unproved as reason:
            gaps[key] = str(reason)
    return rows, gaps
