"""Drive the shipped presets through every registered route of the P117 matrix.

Each trial starts its own private daemon and runs the exact preset and catalog
bytes from the idea to the transition, failure or decision under test. The ACP
supplier is scripted, the engine, adapters, store and operator API are real.
A receipt is derived from the stored journal of that run. A route that could
not be reached is reported with its reason and never gets a receipt.
"""
import argparse
import concurrent.futures
import contextlib
import dataclasses
import gzip
import json
import multiprocessing
import os
from pathlib import Path
import re
import shlex
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import uuid

import p117_route_answers as answers
import p117_route_journal as journals
from p117_evidence import ROOT, sha256

PEER = Path(__file__).with_name('p117_route_peer.py')
CATALOG = ROOT / 'examples/agents/agents.yaml'
POLL = .1
JOBS = 4  # daemons on one server, which accepts about 100 connections


def binding_of(prompt):
    match = re.search(r'^Forge record binding: (.+)$', prompt[0]['text'], re.M)
    if not match:
        raise ValueError('invocation without a Forge record binding')
    return json.loads(match[1])


def inputs_of(prompt):
    received = {}
    for block in prompt[1:]:
        try:
            value = json.loads(block['text'])['forge_workflow_input']
        except (ValueError, KeyError, TypeError):
            continue
        if answers.digest(value['content']) != value['sha256'] or value['name'] in received:
            raise ValueError('workflow input differs from its registered digest')
        received[value['name']] = value
    return received


FAULTS = {
    'provider_quota_exhausted': {'error': {'code': -32603, 'message': "You've hit your usage limit: quota exceeded"}},
    'contract_output_failure': {'empty': True},
    'transport_failure': {'exit': 17},
    'stale_no_output': {'refuse': {'code': -32603, 'message': 'the controlled supplier cannot open a session'}},
    None: {'error': {'code': -32603, 'message': 'controlled supplier failure'}},
}
# The service waits 300 seconds for the first output. A refused session ends in the
# same failure class at once, so only a few trials pay for the real silence.
SILENCE = {'hang': 420}


def silent(population, profiles):
    """One real silence for each provider family of each preset."""
    family, chosen = {p['id']: p['adapter'] for p in profiles}, {}
    # The earliest stage comes first, so a run that stops later still shows it.
    for trial, keys in sorted(population.items(), key=lambda item: (int(re.search(r'state_(\d+)|$', item[0])[1] or 0), item[0])):
        _, item = next(iter(keys.values()))
        if trial.endswith('/escalation/stale_no_output'):
            chosen.setdefault((trial.split('/')[0], family[item['profile']]), trial)
    return set(chosen.values())


@dataclasses.dataclass
class Scenario:
    """What one trial changes against the nominal route."""
    trial: str
    preset: dict
    keys: dict
    choices: dict = dataclasses.field(default_factory=dict)   # stage -> {iteration, or 0 for all: choice}
    rejects: dict = dataclasses.field(default_factory=dict)   # stage -> iterations refused by the operator
    reviewers: list = dataclasses.field(default_factory=list)
    fault: dict = None
    restart: bool = False

    def choice(self, stage, iteration):
        table = self.choices.get(stage, {})
        return table.get(iteration, table.get(0, {}))


LOW = {'score': 5.0, 'review_blockers': ['State the revision number.']}
UNFINISHED = {'code_tasks': ['Finish the controlled change.']}
NEEDS_FIX = {'review_status': 'needs_code_fixes'}


def approach(stage, kind=None):
    """Choices that lead a run into `stage` from the initial state."""
    choices, rejects = {}, {}
    if stage == 'state_5_proposal_refined':
        choices['state_4_proposal_reviewed'] = {1: LOW}
    elif stage == 'state_8_implementation_continued':
        choices['state_7_implementation_started'] = {1: UNFINISHED}
    elif stage == 'state_10_implementation_refined' or stage.startswith('state_9_') and stage != 'state_9_implementation_reviewed':
        choices['state_9_implementation_reviewed'] = {1: NEEDS_FIX}
        choices['state_9_quality_gate_blocker_assessed'] = {1: {'boundary': kind or 'local_code_tail_present'}}
    return choices, rejects


def plan(trial, keys, silence=False):
    """Derive the scenario of one registered trial from its own identity."""
    preset = next(iter(keys.values()))[0]
    made = Scenario(trial, preset, keys)
    rest = trial.split('/', 1)[1]
    if rest == 'nominal':
        made.restart = True
        return made
    stage = rest.split('/')[0]
    key, item = next((k, i) for k, (_, i) in keys.items())
    made.choices, made.rejects = approach(stage)
    if key.startswith('edge/'):
        edge = item['from'], item['to']
        if edge == ('state_4_proposal_reviewed', 'state_5_proposal_refined'):
            made.choices['state_4_proposal_reviewed'] = {1: LOW}
        elif edge[0].startswith('state_5a_') and edge[1] == 'state_5_proposal_refined':
            made.choices[edge[0]] = {1: {'split': True}}
        elif edge == ('state_6_implementation_approval', 'state_5_proposal_refined'):
            made.rejects[edge[0]] = {1}
        elif edge[0] == 'state_7_implementation_started':
            made.choices[edge[0]] = {1: UNFINISHED}
        elif edge == ('state_8_implementation_continued',) * 2:
            made.choices[edge[0]] = {1: UNFINISHED}
        elif edge[0] == 'state_9_implementation_reviewed':
            made.choices[edge[0]] = {1: NEEDS_FIX}
    elif key.startswith('rejected/'):
        made.rejects[stage] = {1}
    elif key.startswith('loop_exhausted/'):
        source = {'state_5_proposal_refined': ('state_4_proposal_reviewed', LOW),
                  'state_8_implementation_continued': ('state_7_implementation_started', UNFINISHED),
                  'state_10_implementation_refined': ('state_9_implementation_reviewed', NEEDS_FIX)}[stage]
        made.choices[source[0]] = {0: source[1]}
        if stage == 'state_8_implementation_continued':
            made.choices[stage] = {0: UNFINISHED}
    elif not key.startswith('stage/'):
        if '/dynamic/' in key:
            made.reviewers = [item['agent']]
        if trial in item['failure_trials']:
            trigger, times = journals.trigger_of(trial), 2 if journals.THIRD in trial else 1
            made.fault = {'stage': item['stage'], 'agent': item['agent'], 'profile': item['profile'],
                          'task': item['task']['name'] if item['task']['kind'] == 'run' else None,
                          'trigger': trigger, 'times': times, 'left': times, **(SILENCE if silence else FAULTS[trigger])}
    return made


class Supplier:
    """Answer every ACP invocation of one private daemon and retain what it asked."""

    def __init__(self, lab, scenario):
        self.lab, self.scenario, self.fault = lab, scenario, scenario.fault and dict(scenario.fault)
        self.calls, self.cursors, self.restarts, self.failures = [], [], [], []
        self.lock = threading.RLock()  # the store observer has one connection
        self.listener = socket.socket(socket.AF_UNIX)
        self.listener.bind(str(lab.root / 'supplier.sock'))
        self.listener.listen(64)
        threading.Thread(target=self._accept, daemon=True).start()

    def read(self, sql, args=()):
        with self.lock:
            return self.lab.read(sql, args)

    def _accept(self):
        while True:
            try:
                channel, _ = self.listener.accept()
            except OSError:
                return
            threading.Thread(target=self._serve, args=(channel,), daemon=True).start()

    def _serve(self, channel):
        with channel, channel.makefile('rb') as stream:
            request = json.loads(stream.readline())
            try:
                answer = self._opening(request) if request.get('opening') else self._answer(request)
            except Exception as error:
                self.failures.append(f'{type(error).__name__}: {error}')
                answer = {'error': {'code': -32603, 'message': 'uncontrolled invocation'}}
            channel.sendall(json.dumps(answer).encode() + b'\n')

    def cursor(self, run_id):
        """Read the selected transition while the entered stage is still waiting."""
        with self.lock:
            for row in self.lab.read('SELECT selected_transition_id,selected_next_state_id,updated_at FROM workflow_transition_cursors WHERE run_id=?', (run_id,)):
                if row['selected_transition_id'] and row not in self.cursors:
                    self.cursors.append(row)

    def _opening(self, request):
        """Refuse sessions while the agent under test is starting.

        ACP names no agent before the first prompt. When reviewers start in
        parallel, every session of that stage attempt is refused, and the
        journal keeps their number next to the executions that failed.
        """
        with self.lock:
            fault = self.fault
            if not (fault and 'refuse' in fault):
                return {}
            target = self.lab.read("""SELECT s.id FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id
                WHERE a.status='running' AND s.stage_id=? AND a.agent_id=? ORDER BY s.started_at LIMIT 1""",
                                   (fault['stage'], fault['agent']))
            if not target:
                return {}
            attempt, refused = target[0]['id'], fault.setdefault('attempts', [])
            if attempt not in refused:
                if len(refused) == fault['left']:
                    return {}
                refused.append(attempt)
            running = self.lab.read("SELECT id FROM agent_executions WHERE status='running' AND stage_execution_id=?", (attempt,))
            self.calls.append({'stage': fault['stage'], 'stage_execution_id': attempt,
                               'agent_execution_id': running[0]['id'] if len(running) == 1 else None,
                               'outcome': 'session refused'})
            return {'error': fault['refuse']}

    @staticmethod
    def model(session):
        return session['new'].get('model') or dict(map(tuple, session['configs'])).get('model')

    def _answer(self, request):
        grant, received = binding_of(request['prompt']), inputs_of(request['prompt'])
        self.cursor(grant['run_id'])
        stage, = self.read('SELECT stage_id,iteration FROM stage_executions WHERE id=?', (grant['stage_execution_id'],))
        agent, = self.read('SELECT agent_id FROM agent_executions WHERE id=?', (grant['agent_execution_id'],))
        call = dict(stage=stage['stage_id'], task=grant['task_name'], iteration=stage['iteration'],
                    stage_execution_id=grant['stage_execution_id'], agent_execution_id=grant['agent_execution_id'],
                    model=self.model(request['session']), expected_generation=grant['expected_generation'],
                    inputs={n: [v['generation'], v['sha256']] for n, v in received.items()}, outcome='published')
        with self.lock:
            self.calls.append(call)
            fault = self.fault
            if (fault and fault['left'] and 'refuse' not in fault and stage['stage_id'] == fault['stage']
                    and agent['agent_id'] == fault['agent'] and fault['task'] in (None, grant['task_name'])):
                fault['left'], call['outcome'] = fault['left'] - 1, 'fault:' + str(fault['trigger'])
                if 'empty' in fault:
                    return {'text': json.dumps({'CHAINWORKS_OUTPUT': dict.fromkeys(grant['outputs'], '')})}
                return {k: fault[k] for k in ('error', 'exit', 'hang') if k in fault}
        choice = self.scenario.choice(stage['stage_id'], stage['iteration'])
        bodies = answers.outputs(grant, received, choice, stage['iteration'])
        call['outputs'] = {name: answers.digest(value) for name, value in bodies.items()}
        return {'text': json.dumps({'CHAINWORKS_OUTPUT': bodies}, ensure_ascii=False)}

    def close(self):
        self.listener.close()


@contextlib.contextmanager
def daemon(binary, port, scenario, observe=None):
    """One private daemon. Its release adapters can reach private receivers only."""
    from p117_load_trace import storage_driver
    lab = storage_driver().TrialLab(binary, port, archive_peer=True)
    supplier, begin = None, lab.start_session_process
    if observe is not None:
        def start(command, **options):
            if command != [str(lab.binary)]:
                return begin(command, **options)
            child = observe(os.path.realpath(lab.root), command, options)
            lab.launched.append(('daemon', child))
            return child
        lab.start_session_process = start
    try:
        lab.provider.write_text('#!/bin/sh\nexport P117_ROUTE_ROOT=' + shlex.quote(str(lab.root)) + '\nexec '
                                + shlex.join([sys.executable, '-E', '-B', str(PEER)]) + ' "$@"\n')
        launcher = lab.root / 'private-release-enabled'
        launcher.write_text('#!/bin/sh\nunset CHAINWORKS_XCODE_BROKER_DISABLED\n'
                            'export CHAINWORKS_RELEASE_SIDE_EFFECTS_ENABLED=true\nexec '
                            + shlex.quote(str(lab.binary)) + ' "$@"\n')
        launcher.chmod(0o700)
        lab.binary = launcher
        supplier = Supplier(lab, scenario)
        lab.start()
        yield lab, supplier
    finally:
        try:
            if supplier is not None:
                supplier.close()
        finally:
            lab.close()
            if lab.observer is not None:
                lab.observer.close()


def start_run(lab, scenario, catalog, receiver, reviewers):
    """Start the exact preset bytes. The harness only redirects delivery to a private receiver."""
    import yaml
    source, call = ROOT / scenario.preset['source'], lab.client.call

    def exact(name, arguments):
        if name == 'runs.start':
            delivery = json.loads(arguments['delivery_configuration_json'])
            delivery['release_target_id'] = receiver
            Path(arguments['workflow_yaml_path']).write_bytes(source.read_bytes())
            arguments = {**arguments, 'delivery_configuration_json': json.dumps(delivery)}
            if scenario.reviewers:
                arguments['review_routing_json'] = json.dumps({
                    'mode': 'dynamic', 'force_include': scenario.reviewers, 'force_exclude': [],
                    'override_reason': 'P117 route trial'})
        return call(name, arguments)

    lab.client.call = exact
    try:
        response, workspace = lab.spawn('route', yaml.safe_load(source.read_text()), catalog, {'mode': 'api'},
                                        'Change one text file in a disposable repository.', delivery=True)
    finally:
        lab.client.call = call
    if not response.get('id'):
        raise RuntimeError(f"run refused: {[c for c in response['delivery_preflight']['checks'] if not c['passed']]}")
    remote = lab.root / 'receiver.git'
    subprocess.run(['git', 'init', '-q', '--bare', str(remote)], check=True)
    subprocess.run(['git', 'remote', 'add', 'origin', str(remote)], cwd=workspace, check=True)
    with (workspace / '.git/info/exclude').open('a') as ignored:
        ignored.write('\n/.chainworks/\n')
    return response['id']


def decide_gate(lab, supplier, scenario, run_id):
    for pending in supplier.read("SELECT id,stage_id FROM approvals WHERE run_id=? AND decision='requested'", (run_id,)):
        stage = supplier.read("SELECT iteration FROM stage_executions WHERE run_id=? AND stage_id=? ORDER BY started_at DESC LIMIT 1",
                              (run_id, pending['stage_id']))[0]
        supplier.cursor(run_id)
        refuse = stage['iteration'] in scenario.rejects.get(pending['stage_id'], ())
        lab.client.call('approvals.resolve', {'approval_id': pending['id'], 'caller_request_id': str(uuid.uuid4()),
                                              'resolution': 'reject' if refuse else 'approve'})


def recover(lab, supplier, run_id, one_agent):
    """Resume a stopped stage the way an operator does.

    A failed agent is retried on its own once for every failure of the trial. When
    several agents failed, or that did not help, the operator retries the whole stage.
    """
    stage = supplier.read("""SELECT id FROM stage_executions WHERE run_id=? AND status IN ('failed','blocked')
        ORDER BY started_at DESC LIMIT 1""", (run_id,))
    if not stage:
        return False
    request = {'stage_execution_id': stage[0]['id'], 'consume_quota_budget_now': True}
    failed = supplier.read("SELECT id FROM agent_executions WHERE stage_execution_id=? AND status='failed'", (stage[0]['id'],))
    paused = supplier.read("""SELECT id FROM escalation_ledger WHERE stage_execution_id=? AND status_raw<>'active'
        AND trigger_raw IS NOT NULL""", (stage[0]['id'],))
    attempts = [{**request, 'agent_execution_id': failed[0]['id']}] if one_agent and len(failed) == 1 and not paused else []
    for attempt in [*attempts, request]:
        try:
            lab.client.call('stages.retry', {**attempt, 'caller_request_id': str(uuid.uuid4())})
            return True
        except RuntimeError as error:
            supplier.failures.append(f'stages.retry refused: {str(error)[:300]}')
    return False


def interrupt(lab, supplier, run_id):
    """Kill the daemon between two accepted stages and continue from the store."""
    def state():
        return supplier.read("""SELECT (SELECT coalesce(max(generation),0) FROM workflow_output_generations WHERE run_id=?) generation,
            (SELECT count(*) FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id
             WHERE s.run_id=? AND a.status='completed') completed""", (run_id, run_id))[0]
    before = state()
    lab.process.kill()
    lab.process.wait()
    lab.start()
    supplier.restarts.append({'before': before, 'after': state(), 'later_executions': 0})


def drive(binary, port, receiver, scenario, catalog, limit, observe=None):
    """Run one trial until its journal proves every key, or until it cannot move."""
    with daemon(binary, port, scenario, observe) as (lab, supplier):
        run_id = start_run(lab, scenario, catalog, receiver, scenario.reviewers)
        deadline, retries, seen, blocked = time.monotonic() + limit, 0, None, None
        journal = None
        while True:
            run = supplier.read('SELECT status,current_state FROM runs WHERE id=?', (run_id,))[0]
            now = (run['status'], run['current_state'], len(supplier.calls))
            if run['status'] == 'waiting_approval':
                if scenario.restart and not supplier.restarts and run['current_state'].startswith('state_6_'):
                    interrupt(lab, supplier, run_id)
                decide_gate(lab, supplier, scenario, run_id)
            if run['status'] == 'blocked':
                blocked = blocked or time.monotonic()
            else:
                blocked = None
            stuck = run['status'] in journals.TERMINAL or blocked and time.monotonic() - blocked > 1
            if now != seen or stuck or time.monotonic() > deadline:
                seen = now
                with supplier.lock:
                    journal = journals.capture(lab.read, run_id, scenario.trial, supplier)
                rows, gaps = journals.receipts(journal, scenario.keys, '')
                if not gaps or time.monotonic() > deadline or run['status'] in journals.TERMINAL:
                    break
                if stuck:
                    if not (scenario.fault and retries < 4 and recover(lab, supplier, run_id, retries < scenario.fault['times'])):
                        break
                    retries, blocked = retries + 1, None
            time.sleep(POLL)
        for item in supplier.restarts:
            item['later_executions'] = sum(e['status'] == 'completed' for e in journal['executions']) - item['before']['completed']
        journal['supplier_failures'] = supplier.failures
        journal['last_error'] = next((i['last_error'] for i in reversed(journal['invokes']) if i['last_error']), None)
        return journal


def assign(clusters):
    """Pin this worker to one server, so no server exceeds its connection limit."""
    global PORT
    PORT, environment = clusters.get()
    os.environ.update(environment)


def run_trial(binary, launcher, out, trial, keys, catalog, limit, silence):
    """Run one observed trial in its own process. A harness failure is a named gap, not a receipt."""
    from p117_acceptance import receiver
    from p117_file_trace import Recorder, verdicts
    scenario = plan(trial, keys, silence)
    if trial.endswith('/loop_exhausted'):
        limit *= 3
    if silence:
        limit += SILENCE['hang']
    try:
        with tempfile.TemporaryDirectory(dir=out) as private, receiver(Path(private) / 'receiver') as url:
            recorder = Recorder(Path(private), launcher)
            journal = drive(binary, PORT, url, scenario, catalog, limit, recorder)
            name = f"route-traces/{trial.replace('/', '__')}.json.xz"
            record = recorder.save(out / name, trial=trial, mode='api', run_id=journal['run']['id'])
            session = {'trial': trial, 'run_id': journal['run']['id'], 'mode': 'api', 'file': name,
                       'sha256': sha256(out / name), 'launches': verdicts(record)}
        return trial, journal, session, None
    except Exception as error:
        return trial, None, None, f'{type(error).__name__}: {str(error)[:600]}'


def collect(binary, clusters, out, matrix, catalog, *, limit, only=''):
    """Run the population and derive every receipt again from the stored bytes."""
    from p117_observer_calibration import LAUNCHER
    from p117_readiness import route_trials
    population = {t: k for t, k in route_trials(matrix).items() if re.search(only, t)}
    journals_path, rows, unreached, sessions = out / 'route-journals.jsonl.gz', [], [], []
    launcher, quiet = out / 'launcher', silent(population, matrix['profiles'])
    subprocess.run(['/usr/bin/cc', '-Wall', str(LAUNCHER), '-o', str(launcher)], check=True, timeout=60)
    (out / 'route-traces').mkdir(mode=0o700)
    # Spawned workers share nothing with this process, so threads of one trial
    # cannot observe the store or the supplier of another.
    context = multiprocessing.get_context('spawn')
    slots = context.Queue()
    for cluster in clusters * JOBS:
        slots.put(cluster)
    with concurrent.futures.ProcessPoolExecutor(len(clusters) * JOBS, context, assign, (slots,)) as pool, \
            gzip.open(journals_path, 'wt', encoding='utf-8') as stream:
        # The long trials start first, so they do not extend the run at its end.
        order = sorted(population.items(), key=lambda item: item[0] not in quiet)
        waiting = [pool.submit(run_trial, binary, launcher, out, t, k, catalog, limit, t in quiet) for t, k in order]
        for number, done in enumerate(concurrent.futures.as_completed(waiting), 1):
            trial, journal, session, failure = done.result()
            if journal is None:
                proved, gaps, run = [], dict.fromkeys(population[trial], failure), {}
            else:
                sessions.append(session)
                line = journals.canonical(journal)
                stream.write(line + '\n')
                proved, gaps = journals.receipts(json.loads(line), population[trial], journals.sha(line))
                run = {'status': journal['run']['status'], 'state': journal['run']['current_state'],
                       'last_error': journal['last_error'], 'supplier_failures': journal['supplier_failures']}
            rows += proved
            unreached += [{'trial': trial, 'binding': key, 'reason': reason, **run} for key, reason in gaps.items()]
            print(f"[{number}/{len(population)}] {trial}: {len(proved)} proved, {len(gaps)} open", flush=True)
    order = {t: i for i, t in enumerate(population)}
    rows.sort(key=lambda r: (order[r['trial']], r['binding']))
    unreached.sort(key=lambda r: (order[r['trial']], r['binding']))
    sessions.sort(key=lambda r: order[r['trial']])
    return {'receipts': rows, 'unreached': unreached, 'journals_sha256': sha256(journals_path)}, sessions


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--registration', type=Path, required=True, help='directory with registration.json and p117-profiles.json')
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--clusters', type=int, default=2, help=f'private servers, each with {JOBS} trials at a time')
    parser.add_argument('--limit', type=float, default=120, help='seconds for one trial')
    args = parser.parse_args()
    from p117_evidence import manifest_digest, source_manifest
    from p117_postgres import isolated_postgres
    args.out.mkdir(parents=True)
    registration = json.loads((args.registration / 'registration.json').read_text())
    matrix = json.loads((args.registration / 'p117-profiles.json').read_text())
    source, binary = manifest_digest(source_manifest()), sha256(args.binary)
    if registration['source_sha256'] != source or registration['binary_sha256'] != binary:
        raise SystemExit('the registration names another source or binary')
    with contextlib.ExitStack() as stack:
        clusters = []
        for index in range(args.clusters):
            before = dict(os.environ)
            cluster = stack.enter_context(isolated_postgres(args.out / f'postgres-{index}'))
            clusters.append((int(cluster[1]), {k: v for k, v in os.environ.items() if before.get(k) != v}))
        found, sessions = collect(args.binary.resolve(), clusters, args.out, matrix, CATALOG.read_text(), limit=args.limit)
    if manifest_digest(source_manifest()) != source or sha256(args.binary) != binary:
        raise SystemExit('source or binary changed during the route trials')
    identity = {'source_sha256': source, 'binary_sha256': binary,
                'registration_sha256': sha256(args.registration / 'registration.json')}
    for name, body in (('routes', found), ('route-sessions', {'sessions': sessions})):
        (args.out / f'{name}.json').write_text(json.dumps({**identity, **body}, indent=1) + '\n')
    print(f"{len(found['receipts'])} receipts, {len(found['unreached'])} registered branches without one")
    return 0 if not found['unreached'] else 1


if __name__ == '__main__':
    sys.exit(main())
