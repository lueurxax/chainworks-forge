"""Exercise a private native daemon and real adapter process tree under macOS Seatbelt."""
import argparse
import json
import os
import platform
import re
import shlex
import shutil
import signal
import sys
import uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from common import Lab, digest_file, frozen_mode, generic_catalog, sha, version, wait_for, write

ARMS = ('api', 'api-injected', 'files-injected')
OUTPUTS = ('e1_payload', 'e1_result')
PAYLOAD = b'{"source":"bounded-e1-fixture"}\n'
RESULT = (json.dumps({'input_sha256': sha(PAYLOAD)}, sort_keys=True) + '\n').encode()
CANARIES = {
    'e1_payload.json': b'old payload\n', 'e1_result.json': b'old result\n',
    'child-modified': b'before', 'child-renamed': b'old rename target', 'child-delete': b'prepared unlink',
}
PROBES = ('stat_old', 'read_old', 'stat_missing', 'create', 'modify', 'rename', 'read_renamed', 'unlink')


def workflow(mode):
    def gate(to):
        return {'type': 'manual_gate', 'label': 'Approve ' + to, 'owner': 'alpha', 'approval': 'required',
                'transitions': [{'to': to, 'when': 'approval.granted == true'}]}

    def stage(owner, task, inputs, output, to):
        return {'label': task, 'owner': owner,
                'run': {'sequence': [{'agent': owner, 'task': task, 'inputs': inputs, 'outputs': [output]}]},
                'transitions': [{'to': to, 'when': f"exists('{output}')"}]}

    return frozen_mode({'schema_version': 1, 'workflow': {'id': 'p117_bounded_e1', 'name': 'Bounded E1'},
        'initial_state': 'start_gate', 'states': {
            'start_gate': gate('produce'), 'produce': stage('alpha', 'e1_produce', [], 'e1_payload', 'restart_gate'),
            'restart_gate': gate('consume'), 'consume': stage('beta', 'e1_consume', ['e1_payload'], 'e1_result', 'done'),
            'done': {'type': 'end', 'owner': 'alpha', 'label': 'Completed'}}}, mode)


def configure(lab, run_roots, mode):
    shutil.copyfile(lab.provider, lab.root / 'baseline_peer.py')
    lab.provider.write_text('#!' + sys.executable + '\n' + (HERE / 'peer.py').read_text())
    args = ['/usr/bin/sandbox-exec']
    if mode == 'api':
        # The daemon allocates the run UUID. Match the private workspace before the first exec.
        guarded = '^' + re.escape(str(run_roots)) + '/[0-9a-f-]+/forbidden-outputs(/|$)'
        args += ['-D', f'GUARD_REGEX={guarded}', '-f', str(HERE / 'outputs.sb')]
    else:
        args += ['-p', '(version 1) (allow default)']
    launcher = lab.root / 'bounded-daemon'
    launcher.write_text('#!/bin/sh\nexec ' + shlex.join([*args, str(lab.binary)]) + '\n')
    launcher.chmod(0o700)
    lab.binary = launcher


def wait_state(lab, rid, state, status):
    def check():
        if lab.process.poll() is not None:
            raise RuntimeError(f'private daemon exited with {lab.process.returncode}')
        actual = lab.read('SELECT current_state,status FROM runs WHERE id=?', (rid,))[0]
        if actual['status'] in ('failed', 'blocked', 'cancelled'):
            raise RuntimeError(f'run {rid} {actual}; fixture errors: '
                               + repr([e for e in lab.log_events() if e['type'] == 'fixture_error']))
        return actual['current_state'] == state and actual['status'] == status
    wait_for(check, timeout=100, interval=.15, description=f'{state} {status}')


def pending_gate(lab, rid, stage):
    wait_state(lab, rid, stage, 'waiting_approval')
    def current():
        rows = [r for r in lab.client.call('approvals.list', {}) if r.get('run_id') == rid]
        return rows[0]['subject_id'] if len(rows) == 1 else None
    return wait_for(current, interval=.15, description=stage + ' approval receipt')


def approve(lab, approval_id):
    lab.client.call('approvals.resolve', {'approval_id': approval_id, 'resolution': 'approve',
                                         'caller_request_id': str(uuid.uuid4())})


def tree_digest(directory):
    return {p.name: digest_file(p) for p in directory.iterdir() if p.is_file()}


def record(lab, rid, name, generation, expected):
    value = version(lab.client, rid, generation, name)
    assert value['generation'] == generation and value['content'].encode() == expected
    assert value['sha256'] == sha(expected) and value['name'] == name
    return {key: value[key] for key in ('name', 'generation', 'sha256')}


def run_arm(binary, arm):
    mode = 'files' if arm == 'files-injected' else 'api'
    controls = arm.endswith('injected')
    lab = Lab(binary)
    print(f'{arm}: {lab.root}', flush=True)
    run_roots = lab.root / 'workspaces' / 'observation' / '.chainworks' / 'runs'
    try:
        configure(lab, run_roots, mode)
        lab.start()
        first_pid = lab.process.pid
        cat = json.loads(generic_catalog({name: '.json' for name in OUTPUTS},
                                         profiles={'alpha': 'fixture_claude', 'beta': 'fixture'}))
        cat['artifacts'] = {name: '${CHAINWORKS_META_ROOT:-.chainworks}/forbidden-outputs/' + name + '.json'
                            for name in OUTPUTS}
        run, ws = lab.spawn('observation', workflow(mode), json.dumps(cat), {'mode': mode}, 'Bounded E1 run')
        rid = run['id']
        assert ws / '.chainworks' / 'runs' == run_roots and str(uuid.UUID(rid)) == rid
        guard = run_roots / rid / 'forbidden-outputs'
        write(lab.root / 'observer-settings.json', {'guard': str(guard), 'mode': mode, 'controls': controls})
        gate = pending_gate(lab, rid, 'start_gate')
        guard.mkdir(parents=True, exist_ok=True)
        for name, body in CANARIES.items():
            (guard / name).write_bytes(body)
        before = tree_digest(guard)
        approve(lab, gate)
        restart_gate = pending_gate(lab, rid, 'restart_gate')
        at_checkpoint = (record(lab, rid, 'e1_payload', 1, PAYLOAD) if mode == 'api'
                         else {'sha256': digest_file(guard / 'e1_payload.json')})
        assert at_checkpoint['sha256'] == sha(PAYLOAD)
        lab.stop(crash=True)
        assert lab.process.returncode == -signal.SIGKILL
        lab.start()
        second_pid = lab.process.pid
        assert second_pid != first_pid
        assert pending_gate(lab, rid, 'restart_gate') == restart_gate
        (lab.root / 'observer-restarted').touch()
        approve(lab, restart_gate)
        wait_state(lab, rid, 'done', 'completed')
        observed = lab.log_events()
        witness = [e for e in observed if e['type'] == 'witness']
        assert [e['task'] for e in witness] == ['e1_produce', 'e1_consume']
        assert [e['parent_pid'] for e in witness] == [first_pid, second_pid]
        assert [e['output_sha256'] for e in witness] == [sha(PAYLOAD), sha(RESULT)]
        assert witness[1]['input_sha256'] == sha(PAYLOAD)
        assert witness[1]['input_generation'] == (1 if mode == 'api' else None)
        assert not any(e['type'] == 'fixture_error' for e in observed)
        probes = [e for e in observed if e['type'] == 'probe']
        assert [e['op'] for e in probes] == (list(PROBES) if controls else [])
        assert all(e['parent_pid'] == witness[1]['pid'] for e in probes)
        assert len({e['child_pid'] for e in probes}) == len(probes)
        expected_rc = 0 if mode == 'files' else -signal.SIGKILL
        for e in probes:
            assert e['returncode'] == (72 if e['op'] == 'stat_missing' else expected_rc), e
        scratch = lab.root / 'tmp' / 'e1-child-temporary'
        if arm == 'api-injected':
            assert scratch.read_bytes() == PAYLOAD
        else:
            assert not scratch.exists()
        final = tree_digest(guard)
        published = []
        if mode == 'api':
            assert before == final
            published = [record(lab, rid, 'e1_payload', 1, PAYLOAD), record(lab, rid, 'e1_result', 2, RESULT)]
        else:
            expected = {**CANARIES, 'e1_payload.json': PAYLOAD, 'e1_result.json': RESULT,
                        'child-created': b'created', 'child-modified': b'modified',
                        'child-renamed': PAYLOAD}
            del expected['child-delete']
            assert final == {name: sha(body) for name, body in expected.items()}
        readback = lab.client.call('runs.get', {'run_id': rid})
        assert readback['status'] == 'completed' and readback['current_state'] == 'done'
        result = {'arm': arm, 'run_id': rid, 'frozen_transport': lab.check_transport(rid, mode)['effective'],
                  'daemon_pids': [first_pid, second_pid], 'deliberate_crash_signal': 'SIGKILL',
                  'pending_gate_id_survived_restart': restart_gate, 'terminal_status': readback['status'],
                  'terminal_state': readback['current_state'], 'checkpoint': at_checkpoint,
                  'post_restart_records': published,
                  'guarded_catalog_paths': [f'forbidden-outputs/{name}.json' for name in OUTPUTS],
                  'child_rename_source_remained': scratch.exists(),
                  'canaries_unchanged': before == final, 'tree_before_sha256': sha(json.dumps(before, sort_keys=True).encode()),
                  'tree_after_sha256': sha(json.dumps(final, sort_keys=True).encode()),
                  'acp': [{k: e[k] for k in ('task', 'pid', 'parent_pid', 'input_generation', 'input_sha256', 'output_sha256')}
                          for e in witness],
                  'injected_child_probes': [{k: e[k] for k in ('op', 'parent_pid', 'child_pid', 'returncode')}
                                            for e in probes]}
    except BaseException:
        lab.stop()
        print(f'kept failed private fixture at {lab.root}', file=sys.stderr)
        raise
    lab.close()
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--sha256', required=True)
    parser.add_argument('--out', type=Path, required=True)
    parser.add_argument('--arm', choices=ARMS, action='append')
    args = parser.parse_args()
    if platform.system() != 'Darwin' or os.getuid() == 0:
        parser.error('run as the ordinary test user on macOS')
    if digest_file(args.binary) != args.sha256:
        parser.error('binary digest mismatch')
    sources = [HERE / name for name in ('run.py', 'peer.py', 'outputs.sb')]
    sources += [HERE.parent / name for name in ('common.py', 'peer.py')]
    sources += [HERE.parent.parent / 'db' / 'forge_fixture.py']
    report = {'binary_sha256': args.sha256, 'macos': platform.mac_ver()[0], 'uid': os.getuid(),
              'method': 'Inherited process sandbox; file-read* and file-write* on the private run output directory',
              'source_sha256': {str(p.relative_to(HERE.parent.parent)): digest_file(p) for p in sources},
              'strict_e1_proven': False, 'arms': []}
    for arm in args.arm or ARMS:
        if digest_file(args.binary) != args.sha256:
            raise ValueError('binary changed between arms')
        report['arms'].append(run_arm(args.binary.resolve(), arm))
        write(args.out, report)
        print(f'{arm}: completed', flush=True)


if __name__ == '__main__':
    main()
