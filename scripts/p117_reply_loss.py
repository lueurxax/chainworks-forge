"""Independent post-commit cut and same-attempt stale writer for the P117 native trial."""
from contextlib import ExitStack
import hashlib
import json
from pathlib import Path
import signal
import socket
import sys
import time
import uuid

from p117_evidence import PRIOR, sha256


def install_peer(lab, *, repair):
    # Install only in this trial's private root. Preserve the archived source.
    source = Path(__file__).with_name('p117_trial_peer.py')
    lab.provider.rename(lab.root / 'historical_acp.py')
    if repair:
        (lab.root / 'repair-trial').touch(exist_ok=False)
    lab.provider.write_bytes(('#!' + sys.executable + '\n').encode() + source.read_bytes())
    lab.provider.chmod(0o700)


def require(ok, message):
    if not ok:
        raise ValueError(message)


OUTPUTS = {'proposal_current', 'proposal_feedback_coverage', 'proposal_revision_summary'}
INPUTS = {'proposal_current', 'idea_brief', 'proposal_fact_digest', 'proposal_review_summary',
          'score_lift_backlog', 'review_corpus_bundle_v2'}


def digest_ok(value):
    return isinstance(value, str) and len(value) == 64 and all(c in '0123456789abcdef' for c in value)


def verify_competitor(api):
    event = api['stale_competitor']
    accepted = api['new_public']
    draft = api['drafts_after_retry'][-1]
    first, = api['drafts_before_retry']
    failure, = api['validation_failures']
    diagnostic = event['diagnostic']
    problem, = diagnostic['failures']
    output = 'proposal_feedback_coverage'
    fields = problem['missing_fields']
    require(first['attempt_number'] == failure['attempt_number'] == 1
            and diagnostic['source_agent_execution_id'] == failure['agent_execution_id'] == first['agent_execution_id']
            and diagnostic['source_stage_execution_id'] == failure['stage_execution_id']
            and failure['agent_execution_id'] != event['agent_execution_id']
            and failure['stage_execution_id'] != event['stage_execution_id']
            and failure['failure_class'] == 'output_contract_mismatch'
            and problem['output_name'] == output and problem['contract_id'] == 'proposal_feedback_coverage_v1'
            and fields and len(fields) == len(set(fields))
            and failure['failure_summary'] == output + ': Missing required fields: ' + ', '.join(fields)
            and problem['sha256'] == first['hashes'][output] != draft['hashes'][output]
            and event['retained'] == first['hashes'] and first['expected_generation'] == event['base']
            and all(first['hashes'][n] == draft['hashes'][n] for n in OUTPUTS - {output}),
            'delivered diagnostic is not the original coverage failure or other draft bytes changed')
    require(draft['attempt_number'] == 2 and event['run_id'] == api['run_id']
            and event['agent_execution_id'] == draft['agent_execution_id']
            and event['base'] == draft['expected_generation'] == event['stale_base'] + 1
            and event['stale_base'] >= 0 and bool(event['stage_execution_id']),
            'stale competitor is not bound to the repair attempt')
    require(event['before']['conflict'] == 'WORKFLOW_OUTPUT_GENERATION_CONFLICT'
            and event['parallel']['conflict'] in ('WORKFLOW_OUTPUT_GENERATION_CONFLICT',
                                                   'WORKFLOW_OUTPUT_IDEMPOTENCY_CONFLICT'),
            'stale competitor not rejected')
    winner = event['winner']
    rejected = {event[k]['key'] for k in ('before','parallel')}
    require(len(rejected) == 2 and all(rejected)
            and not rejected.intersection(r['idempotency_key'] for r in
                                          api['drafts_after_retry'] + api['generations_after_retry'])
            and winner['status'] == 'staged' and winner['idempotency_key'] == draft['idempotency_key']
            and winner['expected_generation'] == event['base']
            and all(winner[k] == event[k] for k in ('run_id','agent_execution_id','stage_execution_id')),
            'competing request was retained or substituted')
    committed = [r for r in api['generations_after_retry'] if r['stage_id'] == 'author']
    require(len(committed) == 3 and {r['name']:r['sha256'] for r in committed} == draft['hashes']
            and all(r['attempt_number'] == 2 and r['idempotency_key'] == draft['idempotency_key']
                    and r['agent_execution_id'] == draft['agent_execution_id']
                    and r['generation'] == event['base'] + 1 for r in committed),
            'winner must be the sole author generation on the corrected attempt')
    require(set(accepted) == set(draft['hashes']) == OUTPUTS and digest_ok(event['changed_sha256'])
            and event['changed_sha256'] != accepted['proposal_current']['sha256']
            and {v['generation'] for v in accepted.values()} == {event['base'] + 1}
            and all(v['exact_bytes'] and v['sha256'] == draft['hashes'][k]
                    and v['agent_execution_id'] == event['agent_execution_id']
                    and v['stage_execution_id'] == event['stage_execution_id'] for k,v in accepted.items()),
            'competing bytes replaced the repaired version')


def listen(stack, path):
    endpoint = stack.enter_context(socket.socket(socket.AF_UNIX))
    endpoint.bind(str(path))
    endpoint.listen(1)
    endpoint.settimeout(90)
    return endpoint


def accepted(lab, rid):
    return lab.read("""
        SELECT g.run_id,g.generation,g.base_generation,g.agent_execution_id,g.stage_execution_id,
               g.idempotency_key,g.request_hash,v.name,v.sha256
        FROM workflow_output_generations g JOIN workflow_output_versions v USING(run_id,generation)
        JOIN stage_executions s ON s.id=g.stage_execution_id AND s.run_id=g.run_id
        WHERE g.run_id=? AND s.stage_id='author' ORDER BY g.generation,v.name""", (rid,))


def verify_cut(row, source, control):
    """Compare against an uninterrupted run, independent of the kill controller."""
    match = row['request']
    rid = row['id']
    expected = source['outputs']
    require(row['old_pid'] > 0 and row['new_pid'] > 0 and row['old_pid'] != row['new_pid']
            and row['exit'] == -signal.SIGKILL and row['writer_before_return'] == 'pending'
            and row['buffer_at_cut'] == row['discarded_buffer_sha256']
            and row['discarded_buffer_sha256'] == hashlib.sha256(json.dumps(row['held_reply'],sort_keys=True).encode()).hexdigest()
            and len(row['events_ns']) == 5 and row['events_ns'][0] > 0
            and all(a < b for a,b in zip(row['events_ns'],row['events_ns'][1:])),
            'post-commit acknowledgement barrier missing')
    require(set(expected) == OUTPUTS and set(source['inputs']) == INPUTS
            and all(digest_ok(v) for v in [*expected.values(), *source['inputs'].values()])
            and match['expected_generation'] == 1 and match['agent_execution_id']
            and match['idempotency_key'] == 'fixture-' + match['agent_execution_id']
            and match['run_id'] == rid and bool(rid) and rid != control['id']
            and row['inputs'] == source['inputs'] and match['output_sha256'] == expected
            and row['author_invocations'] == 1, 'archive author or input mismatch')
    keys = ('run_id','agent_execution_id','stage_execution_id','idempotency_key','expected_generation')
    receipt = dict(schema_version=1, status='staged', **{k:match[k] for k in keys})
    require(match.get('include_accepted_generation') is True
            and row['held_reply'] == dict(receipt, accepted_generation=None)
            and row['redelivery'] == row['repeated'] == dict(receipt, accepted_generation=match['expected_generation'] + 1)
            and row['before_release'] == [], 'reply does not identify the original publication at replay')
    published = row['at_cut']
    require(published == row['after_restart'] == row['after_replay'] == row['after_completion']
            and len(published) == len(expected) == 3
            and {r['name']:r['sha256'] for r in published} == expected
            and {r['generation'] for r in published} == {match['expected_generation'] + 1}
            and len({r['request_hash'] for r in published}) == 1 and digest_ok(published[0]['request_hash'])
            and all(r['base_generation'] == match['expected_generation']
                    and all(r[k] == match[k] for k in keys[:-1]) for r in published),
            'author bundle was missing, replaced or duplicated')
    final = row['final']
    frozen = final['frozen_transport']
    require(frozen['run_id'] == rid and frozen['effective'] == frozen['stored_value'] == 'versioned_api'
            and frozen['workflow_snapshot_hash'] == final['workflow_snapshot_hash']
            and final['stages'][1]['id'] == match['stage_execution_id']
            and final['workflow_snapshot_hash'] == control['final']['workflow_snapshot_hash']
            and final['effects_count'] == 0 and row['approval_rows'] == 1
            and row['decision_count'] == 1 and row['approval_request_id']
            and row['approval_reply'] == row['approval_request_id'],
            'replay changed the route or decision')
    observations = [e['versioned_inputs'] for e in final['peer']
                    if e['type'] == 'begin' and e['stage'] == 'observe']
    require(len(observations) == 1 and len(observations[0]) == len(expected)
            and {v['name']:v['received_content_sha256'] for v in observations[0]} == expected
            and all(v['generation'] == published[0]['generation'] and v['sha256'] == expected[v['name']]
                    for v in observations[0]), 'observer did not consume the exact approved generation')
    require(set(row['exact_replay']) == OUTPUTS
            and all(row['exact_replay'][name] == final['records'][name] for name in expected)
            and final['records']['accepted_archive_receipt']['sha256'] == control['expected_witness_sha256'],
            'public read immediately after replay or observer witness differs')
    for name in (*expected, 'accepted_archive_receipt'):
        live = final['records'][name]
        clean = control['final']['records'][name]
        require(live['exact_bytes'] and clean['exact_bytes'] and live['sha256'] == clean['sha256']
                and live['generation'] == clean['generation'] and
                (name not in expected or (live['sha256'] == expected[name]
                    and live['generation'] == published[0]['generation']
                    and live['agent_execution_id'] == match['agent_execution_id']
                    and live['stage_execution_id'] == match['stage_execution_id'])),
                'public replay does not equal uninterrupted publication')


def run(binary, archives, case, out):
    """Hold the real MCP reply away from the calling peer until after process death."""
    sys.path.insert(0, str(PRIOR))
    from p117_postgres import archive_labs
    with archive_labs(out) as Lab:
        return run_archive(Lab(binary), binary, archives, case, out)


def run_archive(lab, binary, archives, case, out):
    from archive import approvals, pack, scoped, state_of, summary
    from review_storage_fixture import version, wait_for, write
    row = {'events_ns': [], 'route': []}
    report = {'binary_sha256':sha256(binary), 'case':case, 'run':row,
              'clock':'monotonic_ns',
              'events':['staged_reply_held','end_turn_released','postgresql_commit_visible','daemon_dead','response_discarded']}
    try:
        source = pack(lab, archives, PRIOR/'retained-scopes')[case]
        install_peer(lab,repair=False)
        with ExitStack() as stack:
            rpc = listen(stack,lab.root/'submit.sock')
            release = listen(stack,lab.root/'end-turn.sock')
            lab.start()
            label, response, _, _ = scoped(lab,source,case,'api','reply-loss')
            rid = row['id'] = response['id']
            caller = stack.enter_context(rpc.accept()[0])
            caller.settimeout(15)
            with caller.makefile('rb') as request:
                raw = request.read(2*1024*1024+1)
            require(len(raw)<=2*1024*1024, 'request bound exceeded')
            envelope = json.loads(raw)
            args = envelope['arguments']
            row['inputs'] = envelope['inputs']
            hashes = {k:hashlib.sha256(v.encode()).hexdigest() for k,v in args['outputs'].items()}
            require(envelope['method']=='workflow_outputs.submit' and args['run_id']==rid
                    and row['inputs']==source['inputs'] and hashes==source['outputs'],
                    'unexpected archive request')
            row['request'] = {k:v for k,v in args.items() if k != 'outputs'}
            row['request']['output_sha256'] = hashes
            barrier = stack.enter_context(release.accept()[0])
            barrier.settimeout(10)
            # Do not forward the staged RPC result. Let ACP finish on its own
            # channel, so the real executor can validate and publish the bundle.
            upstream, downstream = socket.socketpair()
            stack.enter_context(upstream)
            stack.enter_context(downstream)
            downstream.settimeout(10)
            upstream.sendall(json.dumps(lab.client.call('workflow_outputs.submit',args),sort_keys=True).encode())
            upstream.shutdown(socket.SHUT_WR)
            row['events_ns'].append(time.monotonic_ns())
            row['before_release'] = accepted(lab,rid)
            require(not row['before_release'], 'publication preceded ACP completion')
            row['events_ns'].append(time.monotonic_ns())
            barrier.sendall(b'!')
            row['writer_before_return'] = barrier.recv(7,socket.MSG_WAITALL).decode()
            require(row['writer_before_return']=='pending','peer received a premature result')
            row['at_cut'] = wait_for(lambda: accepted(lab,rid), interval=.005, timeout=60,
                                     description='author generation committed before response delivery')
            row['events_ns'].append(time.monotonic_ns())
            # Observe the still-queued reply at the transport barrier. The
            # downstream read is performed only after the actual daemon exits.
            row['buffer_at_cut'] = hashlib.sha256(downstream.recv(8192,socket.MSG_PEEK)).hexdigest()
            row['old_pid'] = lab.process.pid
            lab.stop(crash=True)
            row['exit'] = lab.process.returncode
            row['events_ns'].append(time.monotonic_ns())
            caller.close()
            with downstream.makefile('rb') as reply:
                raw_reply = reply.read(8192)
            row['discarded_buffer_sha256'] = hashlib.sha256(raw_reply).hexdigest()
            row['held_reply'] = json.loads(raw_reply)
            row['events_ns'].append(time.monotonic_ns())
        lab.start()
        row['new_pid'] = lab.process.pid
        row['after_restart'] = accepted(lab,rid)
        row['redelivery'] = lab.client.call('workflow_outputs.submit',args)
        row['after_replay'] = accepted(lab,rid)
        # Use the version in the actual replay response for each public read.
        generation = row['redelivery']['accepted_generation']
        require(type(generation) is int and generation > 0, 'missing replay generation')
        row['exact_replay'] = {}
        for record in row['after_replay']:
            name = record['name']
            item = version(lab.client, rid, generation, name)
            exact = {k:item[k] for k in ('generation','name','sha256','agent_execution_id','stage_execution_id')}
            exact['exact_bytes'] = hashlib.sha256(item['content'].encode()).hexdigest() == item['sha256']
            row['exact_replay'][name] = exact
        wait_for(lambda:state_of(lab,rid)==('waiting_approval','approve'), timeout=60,
                 description='original approval after accepted reply loss')
        row['route'].append(['approve','waiting_approval'])
        inbox = wait_for(lambda:approvals(lab,rid), timeout=12, description='one pending approval')
        require(len(inbox)==1,'approval was duplicated')
        request = row['approval_request_id'] = str(uuid.uuid4())
        answer = lab.client.call('approvals.resolve',{'approval_id':inbox[0]['subject_id'],
                                  'resolution':'approve','caller_request_id':request})
        row['approval_reply'] = answer['request_id']
        wait_for(lambda:state_of(lab,rid)==('completed','done'), timeout=80, description='terminal observer')
        row['route'].append(['done','completed'])
        row['repeated'] = lab.client.call('workflow_outputs.submit',args)
        row['after_completion'] = accepted(lab,rid)
        row['approval_rows'] = len(lab.read("""SELECT id FROM command_journal WHERE run_id=?
            AND request_id=? AND result_status='completed'""",(rid,request)))
        row['decision_count'] = len(lab.read("""SELECT id FROM approvals WHERE run_id=?
            AND stage_id='approve' AND decision IN ('approved','granted')""",(rid,)))
        row['author_invocations'] = len(lab.read("""SELECT a.id FROM agent_executions a
            JOIN stage_executions s ON s.id=a.stage_execution_id WHERE s.run_id=? AND s.stage_id='author'""",(rid,)))
        row['final'] = summary(lab,rid,label,'api')
        row['observation_deadline_reached'] = False
    finally:
        write(out, report)
    return report
