"""Private ACP replay extensions for the P117 repair and lost-reply trials.

The parent installs this as the executable next to an unmodified copy of
the historical ACP peer. No production transport or credential is configured.
"""
import hashlib
import json
import re
import socket
import uuid
from concurrent.futures import ThreadPoolExecutor
from threading import Barrier


def race(peer, args, diagnostic, retained):
    """Attempt a stale submit before and alongside the actual correction."""
    fresh = peer.client()
    other = peer.client()
    base = args['expected_generation']
    if base < 1:
        raise ValueError('missing accepted base for stale writer')
    wrong = dict(args['outputs'])
    wrong['proposal_current'] += '\nRejected competing revision\n'
    barrier = Barrier(2, timeout=10)

    def stale(concurrent):
        request = dict(args, outputs=wrong, expected_generation=base - 1,
                       idempotency_key='older-' + str(uuid.uuid4()))
        if concurrent:
            barrier.wait()
        try:
            other.call('workflow_outputs.submit', request)
        except RuntimeError as err:
            # After the winning submission the execution is already bound to
            # one immutable request. Before it, only the base check may fire.
            for code in ('WORKFLOW_OUTPUT_GENERATION_CONFLICT', 'WORKFLOW_OUTPUT_IDEMPOTENCY_CONFLICT'):
                if code in str(err) and (concurrent or code.endswith('GENERATION_CONFLICT')):
                    return dict(conflict=code, key=request['idempotency_key'])
            raise
        raise RuntimeError('the stale writer was admitted')

    before = stale(False)
    with ThreadPoolExecutor(max_workers=1) as pool:
        competing = pool.submit(stale, True)
        barrier.wait()
        result = fresh.call('workflow_outputs.submit', args)
        parallel = competing.result(timeout=15)
    peer.event('stale_competitor', dict(run_id=args['run_id'], agent_execution_id=args['agent_execution_id'],
               stage_execution_id=args['stage_execution_id'], base=base, stale_base=base - 1,
               changed_sha256=hashlib.sha256(wrong['proposal_current'].encode()).hexdigest(),
               before=before, parallel=parallel, winner=result, diagnostic=diagnostic, retained=retained))
    return result


def repair_prompt(peer, original, req, session, cwd):
    # The file arm and initial response remain the archived control. For
    # the API correction a marker alone never selects the new answer.
    parts = req['params']['prompt']
    prompt = '\n'.join(part.get('text','') for part in parts if isinstance(part,dict))
    field = re.search(r'^Forge record binding: (.+)$', prompt, re.M)
    binding = json.loads(field[1]) if field else {}
    if binding.get('stage_id') != 'author':
        return original(req, session, cwd)
    diagnostic = binding.get('retry_diagnostic')
    label = 'p070-r4-api-reject'
    if not diagnostic:
        if (peer.ROOT / ('correct-' + label)).exists():
            raise ValueError('missing retained draft diagnostic')
        return original(req, session, cwd)
    if binding.get('task_name') != 'refine_archived_proposal':
        raise ValueError('unexpected archive task')
    spec = json.loads((peer.ROOT / 'fixture-plans' / (label + '.json')).read_bytes())['stages']['author']
    originals = {}
    received = {}
    for part in parts:
        try:
            value = json.loads(part['text'])['forge_workflow_input']
        except (ValueError, KeyError, TypeError):
            continue
        if not value['name'].startswith('retained_draft/'):
            continue
        name = value['name'].split('/', 1)[1]
        digest = hashlib.sha256(value['content'].encode()).hexdigest()
        if (name in originals or value['sha256'] != digest
                or value['generation'] != binding['expected_generation']):
            raise ValueError('inconsistent private draft')
        originals[name] = value['content']
        received[name] = digest
    if received != spec['first_outputs'] or sorted(binding['outputs']) != sorted(received):
        raise ValueError('retained set differs')
    issue, = diagnostic['failures']
    name = issue['output_name']
    if (name != 'proposal_feedback_coverage' or issue['sha256'] != received[name]
            or issue['contract_id'] != 'proposal_feedback_coverage_v1'
            or diagnostic['source_agent_execution_id'] == binding['agent_execution_id']):
        raise ValueError('diagnostic does not match the retained coverage')
    # Only the rejected body comes from the controlled provider's repair.
    # Submit the other two values exactly as the retry prompt supplied them.
    correction = (peer.ROOT / 'payloads' / spec['outputs'][name]).read_bytes()
    old = json.loads(originals[name])
    new = json.loads(correction)
    missing = issue['missing_fields']
    if (hashlib.sha256(correction).hexdigest() != spec['outputs'][name] or not missing
            or len(missing) != len(set(missing))
            or any(key in old or key not in new for key in missing)):
        raise ValueError('provider response does not correct the requested fields')
    args = {k: binding[k] for k in ('run_id','stage_execution_id','agent_execution_id','expected_generation')}
    args['idempotency_key'] = 'fixture-' + args['agent_execution_id']
    args['outputs'] = {**originals, name:correction.decode()}
    result = race(peer, args, diagnostic, received)
    if peer.client().call('workflow_outputs.submit', args) != result:
        raise ValueError('correction receipt changed')
    peer.event('finish', dict(label=label, stage='author', task=binding['task_name'], run_id=binding['run_id'],
               stage_execution_id=binding['stage_execution_id'], agent_execution_id=binding['agent_execution_id'],
               mode='api',hashes=spec['outputs'], written_files=[], written_file_readback={}))
    return {'stopReason':'end_turn','sessionId':session}


def submit_without_reply(peer, original, req, session, cwd):
    """The output RPC and ACP end_turn use different channels.

    Never read the RPC response. The lab releases end_turn on a separate
    clock barrier once SQLite exposes the private submission. The response
    stays at the relay until after the daemon has been killed.
    """
    parts = req['params']['prompt']
    prompt = '\n'.join(part.get('text','') for part in parts if isinstance(part,dict))
    field = re.search(r'^Forge record binding: (.+)$', prompt, re.M)
    binding = json.loads(field[1]) if field else {}
    if binding.get('stage_id') != 'author':
        return original(req, session, cwd)
    plan = json.loads(next((peer.ROOT / 'fixture-plans').glob('*.json')).read_bytes())
    expected = plan['stages']['author']['outputs']
    if sorted(binding['outputs']) != sorted(expected):
        raise ValueError('archive writer output declaration differs')
    inputs = {}
    for part in parts:
        try:
            value = json.loads(part['text'])['forge_workflow_input']
        except (ValueError, KeyError, TypeError):
            continue
        actual = hashlib.sha256(value['content'].encode()).hexdigest()
        if (actual != value['sha256'] or value['name'] in inputs
                or value['generation'] != binding['expected_generation']):
            raise ValueError('archive input digest or cardinality differs')
        inputs[value['name']] = actual
    args = {k: binding[k] for k in ('run_id','stage_execution_id','agent_execution_id','expected_generation')}
    args['outputs'] = {name: (peer.ROOT / 'payloads' / digest).read_bytes().decode() for name, digest in expected.items()}
    args['idempotency_key'] = 'fixture-' + args['agent_execution_id']
    args['include_accepted_generation'] = True
    rpc = socket.socket(socket.AF_UNIX)
    rpc.settimeout(30)
    rpc.connect(str(peer.ROOT / 'submit.sock'))
    rpc.sendall(json.dumps({'method':'workflow_outputs.submit', 'arguments':args, 'inputs':inputs}).encode())
    rpc.shutdown(socket.SHUT_WR)
    # This is a scheduling barrier only. It carries no workflow bytes,
    # publication result, command acknowledgement or recovery state.
    with socket.socket(socket.AF_UNIX) as barrier:
        barrier.settimeout(30)
        barrier.connect(str(peer.ROOT / 'end-turn.sock'))
        if barrier.recv(1) != b'!':
            raise RuntimeError('end_turn barrier interrupted')
        rpc.setblocking(False)
        try:
            rpc.recv(1, socket.MSG_PEEK)
        except BlockingIOError:
            barrier.sendall(b'pending')
        else:
            raise RuntimeError('received reply bytes or early disconnect')
    peer.pending_response = rpc
    return {'stopReason':'end_turn', 'sessionId': session}


if __name__ == '__main__':
    import historical_acp as peer
    prompt = peer.prompt_result
    handler = repair_prompt if peer.ROOT.joinpath('repair-trial').exists() else submit_without_reply
    peer.prompt_result = lambda *args: handler(peer, prompt, *args)
    peer.main()
