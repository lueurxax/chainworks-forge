"""A fresh native daemon, local workspaces and its public MCP client."""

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
import sqlite3
import subprocess
import sys
import tempfile
import time
import uuid


HERE = Path(__file__).resolve().parent
DEFAULT_BINARY = Path("/Applications/Chainworks Forge.app/Contents/MacOS/chainworks-forge-daemon")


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

    def rpc(self, method, params):
        # One loopback connection per call in every arm, including the timed boundary.
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=10)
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

    def call(self, name, args):
        if name not in self.known:
            name = name.replace(".", "_")
        if name not in self.known:
            raise ValueError(f"tool {name} absent")
        packet = self.rpc("tools/call", {"name": name, "arguments": args})
        if packet.get("isError"):
            raise RuntimeError(str(packet["content"])[:1400])
        return json.loads(packet["content"][0]["text"])


class Fixture:
    def __init__(self, binary=DEFAULT_BINARY):
        # macOS constrains the length of the daemon's private UNIX socket path.
        self.root = Path(tempfile.mkdtemp(prefix="p117-db-", dir="/private/tmp")).resolve()
        self.binary = Path(binary).resolve()
        self.database = self.root / "control-plane.db"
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
        steward_source = HERE.parents[3] / "examples/steward/steward_config.yaml"
        (self.root / "examples/steward/steward_config.yaml").write_text(
            steward_source.read_text().replace("enabled: true", "enabled: false"))
        self.agent = self.root / "fake-auggie-acp"
        self.agent.write_text("#!" + sys.executable + "\n" +
                              (HERE / "fixture_agent.py").read_text().split("\n", 1)[1])
        self.agent.chmod(0o700)
        self.process = None
        self.port = None
        self.workspaces = []

    def start(self):
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            self.port = reservation.getsockname()[1]
        # A clean child-process environment: no operator credentials, no real provider on PATH.
        env = {"PATH": "/usr/bin:/bin", "HOME": str(self.root / "test-process-home"),
               "TMPDIR": str(self.root / "tmp"), "LANG": "en_US.UTF-8", "MODE": "test",
               "DATABASE_URL": f"sqlite://{self.database}?mode=rwc", "GRAPHQL_ADDR": f"127.0.0.1:{self.port}",
               "CHAINWORKS_AUTH_PRINCIPALS_PATH": str(self.auth), "CHAINWORKS_META_ROOT": str(self.root/"meta"),
               "CHAINWORKS_AUGGIE_ACP_BINARY": str(self.agent), "CHAINWORKS_XCODE_BROKER_DISABLED": "1",
               "CHAINWORKS_INVOKE_AGENT_GLOBAL_CAP": "20", "CHAINWORKS_INVOKE_AGENT_PER_RUN_CAP": "2",
               "CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_AUGGIE": "20", "RUST_LOG": "info,db::writer=debug,db::pool=debug"}
        with (self.root / "daemon.log").open("ab") as log:
            self.process = subprocess.Popen([self.binary], cwd=self.root, env=env, stdout=log,
                                            stderr=subprocess.STDOUT, start_new_session=True)
        def connect():
            if self.process.poll() is not None:
                raise RuntimeError(f"isolated daemon exited {self.process.returncode}")
            try:
                self.client = Client(self.port, self.token)
                return True
            except (OSError, RuntimeError, http.client.HTTPException):
                return False
        wait_for(connect, timeout=20, description="MCP readiness")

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

    def read(self, sql, args=()):
        db = sqlite3.connect(f"{self.database.as_uri()}?mode=ro", uri=True)
        try:
            db.row_factory = sqlite3.Row
            return [dict(row) for row in db.execute(sql, args)]
        finally:
            db.close()

    def launch(self, name, kind):
        workspace = self.root / "workspaces" / name
        workspace.mkdir()
        self.workspaces.append(workspace)
        catalog = {"schema_version": 1, "backend_profiles": {"fixture": {"provider": "auggie", "mcp": []}},
                   "agents": [{"id": role, "backend_profile": "fixture",
                               "prompt": "Run the local P117 deterministic test."} for role in ("alpha", "beta")],
                   "artifacts": {"required_witness": "${CHAINWORKS_META_ROOT:-.chainworks}/required-witness.json"}}
        matrix = self.binary.parents[1] / "Resources/codex-model-variant-matrix.v1.json"
        if not matrix.is_file():
            matrix = HERE.parents[3] / "examples/agents/codex-model-variant-matrix.v1.json"
        policy = json.loads(matrix.read_text())
        catalog["permission_profiles"] = {"LOCAL": {"filesystem": {"read": [], "write": []}}}
        catalog["contracts"] = {"LeadResolutionContract": {"format": "json"}}
        catalog["agents"][0].update(system_role="lead", permission_profile="LOCAL",
                                    lead_resolution_contract="LeadResolutionContract")
        for profile in policy["production_profiles"]:
            catalog["backend_profiles"][profile["backend_profile_id"]] = {
                "provider": policy["provider"], "model": profile["model_id"], "effort": profile["effort"]}
        state = {"label": kind, "owner": "alpha"}
        if kind == "approve":
            state.update(type="manual_gate", approval="required",
                         transitions=[{"to": "done", "when": "approval.granted == true"}])
        else:
            tasks = [{"agent": "alpha", "task": "fixture_task",
                      "inputs": [], "outputs": ["required_witness"] if kind == "retry" else []}]
            if kind == "load":
                (workspace / "load.enabled").touch()
                tasks.append({"agent": "beta", "task": "fixture_task_two", "inputs": [], "outputs": []})
            state.update(run={"parallel" if kind == "load" else "sequence": tasks},
                         transitions=[{"to": "done", "when": "always"}])
        workflow = {"schema_version": 1, "workflow": {"id": kind, "name": kind}, "initial_state": kind,
                    "states": {kind: state, "done": {"type": "end", "label": "done", "owner": "alpha"}}}
        (workspace / "catalog.yaml").write_text(json.dumps(catalog))
        (workspace / "workflow.yaml").write_text(json.dumps(workflow))
        shutil.copyfile(matrix, workspace / matrix.name)
        idea = self.client.call("ideas.create", {"title": name, "body": "Isolated P117 fixture",
                                "workspace_root_path": str(workspace), "idempotency_key": new_key()})
        idea_id = idea.get("id") or idea["idea"]["id"]
        args = {"idea_id": idea_id, "workflow_id": kind, "workflow_title": kind,
                "workspace_root": str(workspace), "artifact_root": str(workspace / "artifacts"),
                "workflow_yaml_path": str(workspace / "workflow.yaml"),
                "agent_catalog_yaml_path": str(workspace / "catalog.yaml"), "idempotency_key": new_key()}
        result = self.client.call("runs.start", args)
        run_id = result.get("id") or result.get("run", {}).get("id")
        if not run_id:
            raise RuntimeError(f"run preflight: {str(result)[:880]}")
        return run_id, workspace

    def command_targets(self, count, label):
        """P061 setup only: the native daemon subsequently owns every transition."""
        now = datetime.datetime.now(datetime.timezone.utc).isoformat()
        db = sqlite3.connect(self.database, timeout=10)
        pairs = []
        try:
            for index in range(count):
                pair = {}
                for command in ("approve", "retry"):
                    idea_id, run_id, stage, approval = [str(uuid.uuid4()) for _ in range(4)]
                    name = f"{label}-{command}-{index}"
                    workspace = self.root / "workspaces" / name
                    workspace.mkdir()
                    db.execute("INSERT INTO ideas(id,title,body,workspace_root_path,status,created_at) VALUES(?,?,?,?,?,?)",
                               (idea_id,name,"P061 operator fixture",str(workspace),"active",now))
                    db.execute("""INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,
                               workspace_root,artifact_root,started_at,current_state)
                               VALUES(?,?,?,?,?,?,?,?,?)""",
                               (run_id,idea_id,"waiting_approval" if command=="approve" else "blocked",
                                "operator-fixture",name,str(workspace),str(workspace/"artifacts"),now,command))
                    db.execute("""INSERT INTO stage_executions(id,run_id,stage_id,label,status,
                               started_at,completed_at) VALUES(?,?,?,?,?,?,?)""",
                               (stage,run_id,command,name,"waiting_approval" if command=="approve" else "failed",
                                now,None if command=="approve" else now))
                    if command == "approve":
                        db.execute("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES(?,?,?,?,?)",
                                   (approval,run_id,command,"requested",now))
                    args = {"caller_request_id": str(uuid.uuid4())}
                    args.update({"approval_id":approval,"resolution":"approve"} if command=="approve"
                                else {"stage_execution_id":stage})
                    pair[command] = {"run":run_id, "stage":stage, "args":args,
                                     "tool":"approvals.resolve" if command=="approve" else "stages.retry"}
                pairs.append(pair)
            db.commit()
        finally:
            db.close()
        return pairs
