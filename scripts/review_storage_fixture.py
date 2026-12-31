"""PostgreSQL-only workload. The P117 API, publication and timing contracts stay fixed."""
import hashlib
import datetime
import http.client
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import uuid

import re, math
REPO = Path(__file__).resolve().parents[1]
HERE = REPO / 'scripts/review_storage_pg'
sys.path.insert(0,str(HERE))
from source_fixture import Relay, expected_task_providers

def new_key():
    value = int(time.time() * 1000) << 80 | secrets.randbits(80)
    value = (value & ~(15 << 76)) | (7 << 76)
    value = (value & ~(3 << 62)) | (2 << 62)
    return str(uuid.UUID(int=value))


def digest_file(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def wait_for(check, *, timeout=24, interval=.05, description="precondition"):
    deadline = time.monotonic() + timeout
    while True:
        found = check()
        if found:
            return found
        if time.monotonic() >= deadline:
            raise RuntimeError(f"timed out waiting for {description}")
        time.sleep(interval)


class Client:
    def __init__(self, port, token):
        self.port = port
        self.token = token
        self.session = None
        self.known = {}
        self.request_id = 0
        self.rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                "clientInfo": {"name": "p117-load-lab", "version": "1"}})
        tools = self.rpc("tools/list", {})["tools"]
        self.known = {entry["name"]: entry for entry in tools}

    def rpc(self, method, params, *, timeout=10):
        # One loopback connection per call in every arm, including the timed boundary.
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=timeout)
        self.request_id += 1
        headers = {"Authorization": f"Bearer {self.token}", "Content-Type": "application/json",
                   "Accept": "application/json, text/event-stream"}
        if self.session:
            headers["Mcp-Session-Id"] = self.session
        try:
            conn.request("POST", "/mcp", json.dumps({"jsonrpc": "2.0", "id": self.request_id,
                         "method": method, "params": params}), headers)
            response = conn.getresponse()
            self.session = response.getheader("Mcp-Session-Id") or self.session
            body = response.read().decode()
            if response.status != 200:
                raise RuntimeError(f"HTTP {response.status}: {body[:300]}")
            if body.startswith("event:") or body.startswith("data:"):
                body = next(line[5:].strip() for line in body.splitlines() if line.startswith("data:"))
            packet = json.loads(body)
            if packet.get("error"):
                raise RuntimeError(str(packet["error"]))
            return packet["result"]
        finally:
            conn.close()

    def call(self, name, args, *, timeout=None):
        if name not in self.known:
            name = name.replace(".", "_")
        if name not in self.known:
            raise ValueError(f"tool {name} absent")
        params = {"name": name, "arguments": args}
        packet = self.rpc("tools/call", params) if timeout is None else self.rpc("tools/call", params, timeout=timeout)
        if packet.get("isError"):
            raise RuntimeError(str(packet["content"])[:1400])
        return json.loads(packet["content"][0]["text"])


class Fixture:
    def __init__(self, binary):
        # macOS constrains the length of the daemon's private UNIX socket path.
        self.root = Path(tempfile.mkdtemp(prefix="p117-db-", dir="/private/tmp")).resolve()
        self.binary = Path(binary).resolve()
        self.token = secrets.token_urlsafe(32)
        self.auth = self.root / "auth" / "principals.json"
        self.auth.parent.mkdir(mode=0o700)
        entry = {"schema_version": 1, "principals": [
            {"id": "p117-isolated-operator", "class": "operator", "token": self.token}]}
        with os.fdopen(os.open(self.auth, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "w") as out:
            json.dump(entry, out)
        for directory in ("test-process-home", "tmp", "workspaces", "meta"):
            (self.root / directory).mkdir()
        for directory in ("agents", "steward"):
            (self.root / "examples" / directory).mkdir(parents=True)
        (self.root / "examples/agents/agents.yaml").write_text('{"schema_version":1,"agents":[]}')
        steward_source = REPO / "examples/steward/steward_config.yaml"
        (self.root / "examples/steward/steward_config.yaml").write_text(
            steward_source.read_text().replace("enabled: true", "enabled: false"))
        self.process = None
        self.port = None
        self.workspaces = []

    def stop(self, *, crash=False):
        if self.process is None or self.process.poll() is not None:
            return
        if not crash:
            for path in self.workspaces:
                (path / "load.enabled").unlink(missing_ok=True)
        # Only the process group created for this synthetic instance is addressed.
        os.killpg(self.process.pid, signal.SIGKILL if crash else signal.SIGTERM)
        try:
            self.process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            os.killpg(self.process.pid, signal.SIGKILL)
            self.process.wait(timeout=3)

    def close(self):
        self.stop()
        shutil.rmtree(self.root)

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


def approval_request(client, approval_id, resolution):
    """The decision an operator sends. An immutable approval names the saved material that was opened."""
    def presented():
        return next((row for row in client.call('approvals.list', {}) if row['subject_id'] == approval_id
                     and row.get('presentation_state') != 'preparing'), None)
    row = wait_for(presented, description='a presented approval')
    request = {'approval_id': approval_id, 'resolution': resolution, 'caller_request_id': str(uuid.uuid4())}
    if row['presentation_contract'] != 'legacy':
        manifest = resources(client, row['readback_ref'])['manifest_utf8']
        if hashlib.sha256(manifest.encode()).hexdigest() != row['bundle_sha256']:
            raise RuntimeError('saved manifest differs from the approval')
        request.update(request_version=row['request_version'], bundle_sha256=row['bundle_sha256'])
    return request


def version(client, rid, number, name):
    return resources(client, f'chainworks://runs/{rid}/workflow-outputs/{number}/{name}')


class Lab(Fixture):
    def __init__(self, binary, matrix=None, *, source_confined=False):
        if not source_confined:
            raise ValueError('confined provider required')
        super().__init__(binary)
        self.matrix = matrix or REPO / 'examples/agents/codex-model-variant-matrix.v1.json'
        self.provider = self.root / 'archive-acp'
        self.relay = Relay(self) if source_confined else None
        header = '#!/usr/bin/python3\nEXPECT_SOURCE_SCOPE = True\n' if source_confined else '#!' + sys.executable + '\n'
        self.provider.write_text(header + (HERE / 'peer.py').read_text())
        self.provider.chmod(0o700)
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
            {'provider':provider, 'peer_sha256':digest} for provider in ('codex','claude','antigravity')]}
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
            if not path.is_relative_to(ws.resolve()) or not relative.startswith(
                    ('control-plane/contracts/rollout/', 'docs/evidence/rollout-contract/')):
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
    backends['fixture_claude'] = {'provider': 'claude', 'mcp': []}
    backends['fixture_antigravity'] = {'provider': 'antigravity', 'mcp': []}
    profiles = profiles or {'alpha': 'codex_writer_high', 'beta': 'fixture_claude'}
    agents = [{'id': role, 'backend_profile': profile, 'prompt': 'Complete the assigned isolated archive replay.'}
              for role, profile in profiles.items()]
    agents[0].update(system_role='lead', permission_profile='LOCAL', lead_resolution_contract='LeadResolutionContract')
    definitions = {name: '${CHAINWORKS_META_ROOT:-.chainworks}/outputs/' + name + suffix for name, suffix in artifacts.items()}
    return json.dumps({'schema_version': 1, 'backend_profiles': backends, 'agents': agents,
                       'permission_profiles': {'LOCAL': {'filesystem': {'read': [], 'write': []}}},
                       'contracts': {'LeadResolutionContract': {'format': 'json'}}, 'artifacts': definitions})


OPERATIONS = {"approve": "ResolveApproval", "retry": "RetryStage"}
ANSI = re.compile(r"\x1b\[[0-9;]*m")

def at(t):
    time.sleep(max(0, t - time.monotonic()))


def ms(zero):
    return round((time.monotonic() - zero) * 1000, 3)


def percentile(series, p):
    return sorted(series)[math.ceil(len(series) * p / 100) - 1] if series else None


def command_request(client, case, zero, schedule, name, index):
    at(zero + schedule)
    row = {"command": name, "ordinal": index, "scheduled_ms": round(schedule*1000),
           "send_ms": ms(zero), "accepted": False}
    try:
        value = client.call(case["tool"], case["args"])
        row["accepted"] = (value.get("status") == "accepted" and
                           value.get("request_id") == case["args"]["caller_request_id"])
        if not row["accepted"]:
            row["error"] = str(value)[:380]
    except Exception as exc:
        row["error"] = str(exc)[:380]
        row["timeout"] = isinstance(exc, TimeoutError) or "timed out" in str(exc).lower()
        row["busy"] = any(marker in str(exc).lower() for marker in ("lock timeout", "busy exhausted"))
    row["reply_ms"] = ms(zero)
    row["latency_ms"] = round(row["reply_ms"]-row["send_ms"],3)
    return row


def verify(fixture, case, name):
    rows = fixture.read("SELECT id,command_type,result_status FROM command_journal WHERE request_id=?",
                        (case["args"]["caller_request_id"],))
    correct = len(rows) == 1 and rows[0]["command_type"] == OPERATIONS[name] and rows[0]["result_status"] == "completed"
    if name == "approve":
        decisions = fixture.read("SELECT decision FROM approvals WHERE id=?", (case["args"]["approval_id"],))
        domain_ok = len(decisions) == 1 and decisions[0]["decision"] in ("approved", "granted")
    else:
        attempts = fixture.read("SELECT status,attempt_number FROM stage_executions WHERE run_id=? ORDER BY attempt_number",
                                (case["run"],))
        domain_ok = len(attempts) == 2 and attempts[0]["status"] == "skipped" and attempts[1]["attempt_number"] == 2
    return correct, domain_ok, rows[0]["id"] if correct else None


EFFECT_POLL_SECONDS = .025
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
