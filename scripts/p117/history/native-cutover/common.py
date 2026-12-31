"""Private native Forge instance, actual adapters, and a deterministic ACP peer."""
import hashlib
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
EVIDENCE = HERE.parent
REPO = EVIDENCE.parents[2]
SHARED = REPO / 'scripts/review_storage_pg'
sys.path[:0] = [str(EVIDENCE / 'db')]
sys.path.append(str(SHARED))
from forge_fixture import Client, Fixture, digest_file, new_key, wait_for
from source_fixture import Relay, expected_task_providers


def write(path, value):
    tmp = path.with_suffix('.tmp')
    tmp.write_text(json.dumps(value, ensure_ascii=False, indent=2) + '\n')
    tmp.replace(path)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    return json.loads(path.read_text())


def resources(client, uri):
    result = client.rpc('resources/read', {'uri': uri})
    return json.loads(result['contents'][0]['text'])


def version(client, rid, number, name):
    return resources(client, f'chainworks://runs/{rid}/workflow-outputs/{number}/{name}')


class Lab(Fixture):
    def __init__(self, binary, matrix=None, *, source_confined=False):
        super().__init__(binary)
        self.matrix = matrix or REPO / 'examples/agents/codex-model-variant-matrix.v1.json'
        self.provider = self.root / 'archive-acp'
        self.relay = Relay(self) if source_confined else None
        header = '#!/usr/bin/python3\nEXPECT_SOURCE_SCOPE = True\n' if source_confined else '#!' + sys.executable + '\n'
        self.provider.write_text(header + (SHARED / 'peer.py').read_text())
        self.provider.chmod(0o700)
        if not source_confined:
            shutil.copyfile(EVIDENCE / 'db' / 'forge_fixture.py', self.root / 'forge_fixture.py')
        self.plans = self.root / 'fixture-plans'
        self.plans.mkdir()
        (self.root / 'payloads').mkdir()
        (self.root / 'worktrees').mkdir()
        self.events = self.root / 'fixture-events'
        self.events.mkdir()
        home = self.root / 'test-process-home'
        (home / '.codex').mkdir()
        (home / '.codex' / 'auth.json').write_text('{}')
        (home / '.codex' / 'config.toml').write_text('')
        self.registry = self.root / 'registry.yaml'
        self.registry.write_text('mcp:\n  context7:\n    command: /usr/bin/false\n  xcode:\n    type: xcode_broker\n')

    def source_environment(self):
        if self.relay is None:
            return {}
        digest = sha(self.provider.read_bytes())
        pins = {'schema':'execution_source_provider_pins_v1', 'providers':[
            {'provider':provider, 'peer_sha256':digest} for provider in ('codex','claude','gemini')]}
        return {'CHAINWORKS_SOURCE_PROVIDER_PINS':json.dumps(pins)}

    def start_relay(self):
        if self.relay is not None:
            self.relay.start()

    def stop(self, *, crash=False):
        try:
            if self.relay is not None:
                self.relay.stop()
        finally:
            super().stop(crash=crash)

    def collect_and_close(self, output):
        """Keep the original failure while finishing every owned teardown operation."""
        primary = sys.exc_info()[1]
        failed = []
        log = self.root / 'daemon.log'
        operations = [('stop', self.stop)]
        if log.exists():
            operations.append(('daemon log',lambda: shutil.copyfile(log,output/'daemon.log')))
        if self.events.exists():
            operations.append(('peer events',lambda: shutil.copytree(self.events,output/'peer-events',dirs_exist_ok=True)))
        operations.append(('owned directory', lambda: shutil.rmtree(self.root)))
        for operation, action in operations:
            try:
                action()
            except Exception as error:
                failed.append((operation,error))
        if failed:
            detail = {name:str(error) for name,error in failed}
            try:
                write(output/'teardown-failure.json',detail)
            except Exception as capture_error:
                detail['teardown evidence'] = str(capture_error)
            if primary is not None:
                primary.add_note(f"Private fixture teardown: {detail}")
            else:
                raise failed[0][1]

    def start_session_process(self, *args, **kwargs):
        if 'CHAINWORKS_QUALIFICATION_SESSION_REGISTRIES' in os.environ:
            import runpy
            launcher = runpy.run_path(str(REPO / 'scripts/review-storage-process.py'))['SessionProcess']
            return launcher(*args, **kwargs)
        return subprocess.Popen(*args, **kwargs)

    def start(self):
        with socket.socket() as reservation:
            reservation.bind(('127.0.0.1', 0))
            self.port = reservation.getsockname()[1]
        # Every credential, provider, endpoint, path and PID below belongs to this process group.
        env = {'PATH': '/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin',
               'HOME': str(self.root / 'test-process-home'), 'TMPDIR': str(self.root / 'tmp'),
               'LANG': 'en_US.UTF-8', 'MODE': 'test', 'DATABASE_URL': f'sqlite://{self.database}?mode=rwc',
               'GRAPHQL_ADDR': f'127.0.0.1:{self.port}', 'CHAINWORKS_AUTH_PRINCIPALS_PATH': str(self.auth),
               'CHAINWORKS_META_ROOT': str(self.root / 'meta'), 'CHAINWORKS_XCODE_BROKER_DISABLED': '1',
               'CHAINWORKS_TOOLCHAIN_HOME': str(self.root / 'test-process-home'),
               'CHAINWORKS_CODEX_CONFIG_PATH': str(self.registry), 'GIT_CONFIG_NOSYSTEM': '1',
               'GIT_TERMINAL_PROMPT': '0', 'CHAINWORKS_INVOKE_AGENT_GLOBAL_CAP': '20',
               'CHAINWORKS_INVOKE_AGENT_PER_RUN_CAP': '2', 'CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_AUGGIE': '20',
               'RUST_LOG': 'info,db::writer=debug,db::pool=debug'}
        for name in ('CODEX', 'CLAUDE', 'AUGGIE', 'ANTIGRAVITY', 'GEMINI', 'JUNIE'):
            env[f'CHAINWORKS_{name}_ACP_BINARY'] = str(self.provider)
        env.update(self.source_environment())
        write(self.root / 'client-port.json', self.port)
        with (self.root / 'daemon.log').open('ab') as log:
            self.process = self.start_session_process([self.binary], cwd=self.root, env=env, stdin=subprocess.DEVNULL,
                                            stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        def ready():
            if self.process.poll() is not None:
                raise RuntimeError(f'private daemon exited {self.process.returncode} in {self.root}')
            try:
                self.client = Client(self.port, self.token)
                return True
            except (OSError, RuntimeError):
                return False
        wait_for(ready, timeout=30, description='isolated MCP startup')
        self.start_relay()

    def put(self, data):
        key = sha(data)
        path = self.root / 'payloads' / key
        if not path.exists():
            path.write_bytes(data)
        return key

    def spawn(self, label, workflow, catalog, fixture, idea_body, *, delivery=False):
        ws = self.root / 'workspaces' / label
        ws.mkdir()
        self.workspaces.append(ws)
        for relative,digest in fixture.get('workspace_evidence',{}).items():
            path=(ws/relative).resolve()
            if not path.is_relative_to(ws.resolve()) or not relative.startswith('docs/evidence/rollout-contract/'):
                raise ValueError(f'not an isolated rollout evidence path: {relative}')
            payload=(self.root/'payloads'/digest).read_bytes()
            if sha(payload)!=digest:
                raise ValueError(f'project fixture changed: {relative}')
            path.parent.mkdir(parents=True,exist_ok=True)
            path.write_bytes(payload)
        if fixture.get('old_load_control'):
            (ws/'load.enabled').touch()
        config = ws / 'examples' / 'agents'
        config.mkdir(parents=True)
        catsrc = REPO / 'examples' / 'agents'
        shutil.copyfile(self.matrix, config / 'codex-model-variant-matrix.v1.json')
        for name in ('skills', 'escalation_policy.yaml', 'proposal-po-reviewer.yaml'):
            src = catsrc / name
            if src.is_dir():
                shutil.copytree(src, config / name)
            elif src.is_file():
                shutil.copyfile(src, config / name)
        catfile = config / 'agents.yaml'
        catfile.write_text(catalog)
        control = ws / 'examples' / 'workflows'
        control.mkdir()
        workfile = control / 'trial.yaml'
        workfile.write_text(json.dumps(workflow))
        write(self.plans / f'{label}.json', fixture)
        info = self.client.call('ideas.create', {'title': label, 'workspace_root_path': str(ws),
                                'body': idea_body, 'idempotency_key': new_key()})
        if self.relay is not None:
            providers = expected_task_providers(workflow,json.loads(catalog))
            self.relay.plans[info['idea']['id']] = (label, fixture, providers)
        args = {'idea_id': info['idea']['id'], 'idempotency_key': new_key(),
                'workflow_title': 'P117 isolated replay', 'workflow_id': workflow['workflow']['id'],
                'workspace_root': str(ws), 'artifact_root': str(ws / '.chainworks'),
                'workflow_yaml_path': str(workfile), 'agent_catalog_yaml_path': str(catfile)}
        if delivery:
            subprocess.run(['git', 'init', '-q', '-b', 'main'], cwd=ws, check=True)
            subprocess.run(['git', '-c', 'user.name=Replay', '-c', 'user.email=replay@example.invalid',
                            'commit', '-q', '--allow-empty', '-m', 'Isolated baseline'], cwd=ws, check=True)
            args['delivery_configuration_json'] = json.dumps({'repo_identifier': 'p117-isolated',
                'repo_root': str(ws), 'base_branch': 'main', 'worktree_base_path': str(self.root / 'worktrees'),
                'target_branch': 'fixture/p117', 'release_target_id': 'private-receiver', 'release_mode': 'sandbox'})
        response = self.client.call('runs.start', args)
        if response.get('id'):
            self.check_transport(response['id'], fixture.get('mode', 'files'))
        return response, ws

    def check_transport(self, run_id, mode):
        stored = self.read('SELECT workflow_snapshot_json,workflow_snapshot_hash FROM runs WHERE id=?', (run_id,))
        if len(stored) != 1 or not stored[0]['workflow_snapshot_json']:
            raise AssertionError(f'no frozen workflow for {run_id}')
        raw = json.loads(stored[0]['workflow_snapshot_json'])['workflow'].get('execution') or {}
        transport = raw.get('artifact_transport')
        effective = transport or 'files'
        expected = {'api': 'versioned_api', 'files': 'files'}[mode]
        if effective != expected:
            raise AssertionError(f'{run_id} froze {effective}, expected {expected}')
        return {'run_id': run_id, 'expected': expected, 'stored_value': transport, 'effective': effective,
                'workflow_snapshot_hash': stored[0]['workflow_snapshot_hash']}

    def log_events(self):
        if self.relay is not None:
            self.relay.check()
            return sorted((read(p) for p in self.events.glob('*.json')),key=lambda e:(e['mono'],e['pid']))
        return [read(path) for path in sorted(self.events.glob('*.json'))]


def frozen_mode(workflow, mode):
    config = workflow['workflow']
    if mode == 'api' or 'artifact_transport' in (config.get('execution') or {}):
        config.setdefault('execution', {})['artifact_transport'] = {'api': 'versioned_api', 'files': 'files'}[mode]
    if mode == 'files':  # only the API can keep the material of an immutable approval
        for state in workflow['states'].values():
            state.pop('presentation_contract', None)
    return workflow


def generic_catalog(artifacts, *, profiles=None, matrix_path=None):
    matrix = read(matrix_path or REPO / 'examples/agents/codex-model-variant-matrix.v1.json')
    backends = {p['backend_profile_id']: {'provider': matrix['provider'], 'model': p['model_id'], 'effort': p['effort']}
                for p in matrix['production_profiles']}
    backends['fixture'] = {'provider': 'auggie', 'mcp': []}
    backends['fixture_claude'] = {'provider': 'claude', 'mcp': []}
    backends['fixture_gemini'] = {'provider': 'gemini', 'mcp': []}
    profiles = profiles or {'alpha': 'fixture', 'beta': 'fixture'}
    agents = [{'id': role, 'backend_profile': profile, 'prompt': 'Complete the assigned isolated archive replay.'}
              for role, profile in profiles.items()]
    agents[0].update(system_role='lead', permission_profile='LOCAL', lead_resolution_contract='LeadResolutionContract')
    definitions = {name: '${CHAINWORKS_META_ROOT:-.chainworks}/outputs/' + name + suffix for name, suffix in artifacts.items()}
    return json.dumps({'schema_version': 1, 'backend_profiles': backends, 'agents': agents,
                       'permission_profiles': {'LOCAL': {'filesystem': {'read': [], 'write': []}}},
                       'contracts': {'LeadResolutionContract': {'format': 'json'}}, 'artifacts': definitions})


def outcome(lab, rid):
    stages = resources(lab.client, f'chainworks://runs/{rid}/stages')
    current = lab.client.call('runs.get', {'run_id': rid})
    keys = ('id', 'stage_id', 'attempt_number', 'status', 'settlement_kind', 'failure_reason')
    return {'id': rid, 'state': current.get('current_state'), 'status': current.get('status'),
            'workflow_snapshot_hash': current.get('workflow_snapshot_hash'),
            'stages': [{k: s.get(k) for k in keys} for s in stages]}
