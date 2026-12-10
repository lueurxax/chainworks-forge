#!/usr/bin/env python3
"""Reproduce the native portion of the P117 experiment on a temporary Mac workspace."""
import argparse
import hashlib
import http.client
import io
import json
import os
import secrets
import shutil
import subprocess
import tarfile
import time
import urllib.error
import urllib.request
import uuid
import zipfile
from pathlib import Path
import yaml

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[3]
CASES = ("p070-r14", "p070-r4", "p106-r5", "p106-r4")
DEFAULT_BINARY = Path("/Applications/Chainworks Forge.app/Contents/MacOS/chainworks-forge-daemon")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def write_json(path, data):
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2, sort_keys=True) + "\n")


def read_json(path):
    return json.loads(path.read_text())


def checksums(archive):
    return {path: digest for digest, path in
            (line.split("  ", 1) for line in archive.read("SHA256SUMS").decode().splitlines())}


def prepare(root, archives):
    for sub in ("home", "auth", "tmp", "workspaces", "worktrees", "responses", "meta", "scratch"):
        (root / sub).mkdir(mode=0o700, exist_ok=True)
    example_bytes = subprocess.check_output(["git", "-C", REPO, "archive", "46cc685bd", "examples"])
    with tarfile.open(fileobj=io.BytesIO(example_bytes), mode="r:") as archive:
        archive.extractall(root, filter="data")
    auth_file = root / "auth" / "principals.json"
    if not auth_file.exists():
        with open(auth_file, "x", opener=lambda path, flags: os.open(path, flags, 0o600)) as f:
            json.dump({"schema_version": 1, "principals": [{"id": "p117-local-operator", "class": "operator",
                       "token": secrets.token_hex(32)}]}, f)
    provider = root / "replay_provider.py"
    shutil.copyfile(HERE / "replay_provider.py", provider)
    provider.chmod(0o700)
    registry = root / "registry.yaml"
    registry.write_text("mcp:\n  context7:\n    command: /usr/bin/false\n  xcode:\n    type: xcode_broker\n")
    (root / "home" / ".codex").mkdir(exist_ok=True)
    (root / "home" / ".codex" / "auth.json").write_text("{}")
    (root / "home" / ".codex" / "config.toml").write_text("")
    write_json(root / "policy.json", {})
    manifest = {}
    with zipfile.ZipFile(archives / "forge-refinement-replay-2026-12-07.zip") as original, \
            zipfile.ZipFile(archives / "forge-acceptance-replay.zip") as acceptance:
        declarations = {z: checksums(z) for z in (original, acceptance)}
        for case in CASES:
            dest = root / "responses" / case
            dest.mkdir(exist_ok=True)
            case_prefix = f"corpus/{case}"
            meta = json.loads(original.read(f"{case_prefix}/case.json"))
            files = {f: (original, f"{case_prefix}/inputs/{f}") for f in
                     ("idea.md", "run-state.json", "proposal.md", "score-lift-backlog.json",
                      "fact-digest.json", "review-corpus-bundle.v2.json", "summary.json")}
            for member in original.namelist():
                if member.startswith(f"{case_prefix}/selected/") and member.endswith(".json"):
                    files["selected-" + Path(member).name] = (original, member)
            for dest_name, archive_name in {"proposal-final.md": "proposal_current",
                    "revision-summary.json": "proposal_revision_summary.json",
                    "feedback-coverage.json": "proposal_feedback_coverage.json"}.items():
                member = f"inputs/previous/trials/{case}/repair/{archive_name}"
                if member in acceptance.namelist():
                    files[dest_name] = (acceptance, member)
            fingerprint = {}
            for name, (archive, member) in files.items():
                data = archive.read(member)
                fingerprint[name] = sha(data)
                if declarations[archive].get(member) != fingerprint[name]:
                    raise ValueError(f"archive checksum mismatch: {member}")
                (dest / name).write_bytes(data)
            assert meta["proposal_pre_edit_sha256"] == fingerprint["proposal.md"]
            manifest[case] = {"run_id": meta["run_id"], "review_pass_id": meta["review_pass_id"],
                             "stage_execution_id": meta["stage_execution_id"], "sha256": fingerprint}
    write_json(root / "archive-manifest.json", manifest)


def daemon_env(root):
    env = {"HOME": str(root / "home"), "PATH": "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin",
           "TMPDIR": str(root / "tmp"), "MODE": "test", "GRAPHQL_ADDR": "127.0.0.1:0",
           "DATABASE_URL": f"sqlite://{root}/control-plane.db?mode=rwc",
           "CHAINWORKS_META_ROOT": str(root / "meta"), "CHAINWORKS_TOOLCHAIN_HOME": str(root / "home"),
           "CHAINWORKS_AUTH_PRINCIPALS_PATH": str(root / "auth" / "principals.json"),
           "CHAINWORKS_XCODE_BROKER_DISABLED": "1", "CHAINWORKS_CODEX_CONFIG_PATH": str(root / "registry.yaml"),
           "RUST_LOG": "warn", "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0"}
    for provider in ("CODEX", "CLAUDE", "GEMINI", "AUGGIE", "JUNIE", "ANTIGRAVITY"):
        env[f"CHAINWORKS_{provider}_ACP_BINARY"] = str(root / "replay_provider.py")
    return env


class Client:
    def __init__(self, root):
        self.root = root
        endpoint = read_json(root / "tmp" / "chainworks-test-app-support" / "daemon-endpoint.json")
        self.port = endpoint["port"]
        self.token = read_json(root / "auth" / "principals.json")["principals"][0]["token"]
        self.session = None
        self.counter = 0
        self.rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                "clientInfo": {"name": "p117-isolated-native", "version": "1.0"}})

    def rpc(self, method, params):
        self.counter += 1
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream",
                   "Authorization": "Bearer " + self.token}
        if self.session:
            headers["Mcp-Session-Id"] = self.session
        req = urllib.request.Request(f"http://127.0.0.1:{self.port}/mcp", headers=headers,
            data=json.dumps({"id": self.counter, "jsonrpc": "2.0", "method": method, "params": params}).encode())
        with urllib.request.urlopen(req, timeout=15) as result:
            self.session = result.headers.get("mcp-session-id", self.session)
            data = result.read().decode()
        if data.startswith("event:") or data.startswith("data:"):
            data = next(line[5:].strip() for line in data.splitlines() if line.startswith("data:"))
        parsed = json.loads(data)
        if "error" in parsed:
            return {"rpc_error": parsed["error"]}
        return parsed["result"]

    def call(self, name, args):
        result = self.rpc("tools/call", {"name": name, "arguments": args})
        if "content" not in result:
            return result
        value = result["content"][0]["text"]
        try:
            data = json.loads(value)
        except ValueError:
            data = value
        return {"tool_error": data} if result.get("isError") else data

    def discard_reply(self, name, args):
        self.counter += 1
        conn = http.client.HTTPConnection("127.0.0.1", self.port, timeout=15)
        try:
            conn.request("POST","/mcp",body=json.dumps({"id":self.counter,"jsonrpc":"2.0","method":"tools/call",
                "params":{"name":name,"arguments":args}}),headers={"Content-Type":"application/json",
                "Accept":"application/json, text/event-stream","Authorization":"Bearer "+self.token,
                "Mcp-Session-Id":self.session})
            # HTTP status confirms delivery of the request. The application never consumes the reply body.
            response = conn.getresponse()
            return {"http_status":response.status, "body_bytes_read_by_application":0}
        finally:
            conn.close()


def up(root, binary):
    log = (root / "daemon.log").open("a")
    proc = subprocess.Popen([binary], cwd=root, env=daemon_env(root), stdin=subprocess.DEVNULL,
                            stdout=log, stderr=subprocess.STDOUT)
    for _ in range(160):
        if proc.poll() is not None:
            raise RuntimeError(f"daemon exited {proc.returncode}; see {root}/daemon.log")
        try:
            endpoint = read_json(root / "tmp" / "chainworks-test-app-support" / "daemon-endpoint.json")
            if endpoint["pid"] != proc.pid:
                time.sleep(0.1)
                continue
            client = Client(root)
            assert "tools" in client.rpc("tools/list", {})
            with (root / "processes.jsonl").open("a") as out:
                out.write(json.dumps({**endpoint,"pid":proc.pid,"started_monotonic":time.monotonic()})+"\n")
            return proc, client
        except (OSError, KeyError, ValueError, AssertionError, StopIteration):
            time.sleep(0.1)
    proc.terminate()
    raise RuntimeError("native daemon did not become ready")


def make_workspace(root, label, case, mode, workflow="full"):
    ws = root / "workspaces" / label
    if read_json(root / "policy.json").get(label, {}).get("run_id"):
        raise ValueError(f"{label} already has a run")
    ws.mkdir(exist_ok=True)
    shutil.copytree(root / "examples", ws / "examples", dirs_exist_ok=True)
    (ws / ".chainworks").mkdir(exist_ok=True)
    env = daemon_env(root)
    for cmd in (["git", "init", "-q", "-b", "main"],
                ["git", "-c", "user.name=P117 fixture", "-c", "user.email=p117@example.invalid",
                 "commit", "-q", "--allow-empty", "-m", "P117 fixture baseline"]):
        subprocess.run(cmd, check=True, env=env, cwd=ws)
    policies = read_json(root / "policy.json")
    policies[label] = {"archive_case": case, "mode": mode}
    write_json(root / "policy.json", policies)
    canonical = ws / "examples" / "workflows" / "full-mvp-live.yaml"
    if workflow == "full":
        return ws, canonical, "full_mvp_live"
    definition = yaml.safe_load(canonical.read_text())
    gate = {"label": "Observe positive fixture result", "type": "manual_gate", "owner": "lead_orchestrator",
            "approval": "required", "transitions": [{"to": "finish", "when": "approval.granted == true"}]}
    if workflow == "refine":
        initial = "state_5_proposal_refined"
        stage = definition["states"][initial]
        stage["transitions"] = [{"to": "observed", "when": "true"}]
    elif workflow == "exists":
        initial = "state_1_idea_received"
        stage = definition["states"][initial]
        # Preserve the literal guard. Do not register or return the guarded output.
        stage["run"]["sequence"][0]["outputs"] = ["orchestrator_summary"]
        stage["transitions"][0]["to"] = "observed"
    else:
        raise ValueError(workflow)
    definition["workflow"]["id"] = "p117_" + workflow
    definition["initial_state"] = initial
    # Keep unrelated states so the unmodified catalog's stage-bound escalation policies still compile.
    definition["states"].update({initial: stage, "observed": gate,
        "finish": {"label": "Complete", "type": "end", "owner": "lead_orchestrator"}})
    path = ws / "examples" / "workflows" / f"p117-{workflow}.yaml"
    path.write_text(yaml.safe_dump(definition, sort_keys=False))
    return ws, path, definition["workflow"]["id"]


def start(root, client, label, case, mode, workflow="full"):
    ws, workflow_path, wid = make_workspace(root, label, case, mode, workflow)
    idea = client.call("ideas.create", {"idempotency_key": str(uuid.uuid7()), "title": f"P117 {label}",
                       "workspace_root_path": str(ws), "body": (root / "responses" / case / "idea.md").read_text()})
    if "idea" not in idea:
        raise RuntimeError(f"ideas.create: {compact(idea)}")
    args = {"idempotency_key": str(uuid.uuid7()), "idea_id": idea["idea"]["id"], "workflow_id": wid,
            "workflow_title": "P117 native replay", "workspace_root": str(ws), "artifact_root": str(ws / ".chainworks"),
            "workflow_yaml_path": str(workflow_path), "agent_catalog_yaml_path": str(ws / "examples/agents/agents.yaml"),
            "delivery_configuration_json": json.dumps({"repo_identifier": "p117-local", "repo_root": str(ws),
            "base_branch": "main", "worktree_base_path": str(root / "worktrees"), "target_branch": "cw/p117",
            "release_target_id": "p117-local-receiver", "release_mode": "sandbox"})}
    response = client.call("runs.start", args)
    write_json(root / f"private-start-{label}.json", response)
    run_id = response.get("id")
    if run_id:
        policies = read_json(root / "policy.json")
        policies[label]["run_id"] = run_id
        write_json(root / "policy.json", policies)
        runroot = ws / ".chainworks" / "runs" / run_id
        if workflow == "refine":
            seed = {"context/idea.md": "idea.md", "reviews/proposal/summary.json": "summary.json",
                    "routing/review-corpus-bundle.v2.json": "review-corpus-bundle.v2.json",
                    "reviews/proposal/score-lift-backlog.json": "score-lift-backlog.json",
                    "reviews/proposal/fact-digest.json": "fact-digest.json", "proposals/current/proposal.md": "proposal.md"}
            for dest, name in seed.items():
                target = runroot / dest
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(root / "responses" / case / name, target)
        elif workflow == "exists" and "stale" in label:
            target = runroot / "context" / "idea.md"
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(root / "responses" / case / "idea.md", target)
    return run_id, response


def compact(run):
    return {k: v for k, v in run.items() if k in ("id", "status", "current_state", "current_stage_id", "current_stage_name",
            "state", "blocked", "code", "reason", "error", "tool_error", "rpc_error", "failed_checks", "failure_reason")}


def discover(client, root):
    tools = client.rpc("tools/list", {})
    names = [entry["name"] for entry in tools["tools"]]
    templates = client.rpc("resources/templates/list", {})
    evidence = {"tools": sorted(names), "templates": templates}
    for candidate in ("artifacts.get_version", "artifacts.commit_generation"):
        evidence[candidate] = client.call(candidate, {})
    write_json(root / "discovery.json", evidence)
    for name in ("runtime.health", "storage.health", "runs.list", "approvals.list"):
        write_json(root / ("private-initial-" + name + ".json"), client.call(name, {}))


def trial(root, binary):
    proc, client = up(root, binary)
    try:
        discover(client, root)
        runs = {}
        for label, case, mode in (("canonical-files", "p070-r14", "files"),
                                  ("canonical-api", "p070-r14", "api"),
                                  ("canonical-missing", "p070-r14", "missing")):
            run, response = start(root, client, label, case, mode)
            print(label, run, compact(response), flush=True)
            if run:
                runs[label] = run
        for _ in range(14):
            time.sleep(1)
            observed = {}
            for label, run in runs.items():
                report = client.call("reports.get", {"run_id": run})
                current = client.call("runs.get", {"run_id": run})
                write_json(root / f"private-report-{label}.json", report)
                write_json(root / f"private-current-{label}.json", current)
                observed[label] = compact(current)
            if _ in (1, 5, 13):
                print(observed, flush=True)
    finally:
        proc.terminate()
        proc.wait(timeout=15)


def observe(client, root, label, run_id):
    current = client.call("runs.get", {"run_id": run_id})
    reports = client.call("reports.get", {"run_id": run_id})
    write_json(root / f"private-current-{label}.json", current)
    write_json(root / f"private-report-{label}.json", reports)
    stages = client.rpc("resources/read", {"uri": f"chainworks://runs/{run_id}/stages"})
    artifacts = client.rpc("resources/read", {"uri": f"chainworks://runs/{run_id}/artifacts"})
    def content(resource):
        if "contents" not in resource:
            return resource
        return json.loads(resource["contents"][0]["text"])
    stages, artifacts = content(stages), content(artifacts)
    write_json(root / f"private-stages-{label}.json", stages)
    write_json(root / f"private-artifacts-{label}.json", artifacts)
    agents = []
    for report in reports.get("reports", []):
        for agent in report.get("agent_executions") or []:
            repair = agent.get("output_contract_repair") or {}
            discovery = agent.get("discovery_diagnostics") or {}
            agents.append({"agent": agent["agent_id"], "stage_execution_id": agent["stage_execution_id"],
                "status": agent["status"], "provider": agent["provider"],
                "profile": agent["backend_profile_id"], "failure": repair.get("initial_failure_class"),
                "missing": discovery.get("missing_required_output_count")})
    return {**compact(current), "agents": agents}


def ensure_focused(root, client):
    known = read_json(root / "policy.json")
    for label, workflow, case, mode in [
            *((f"refine-{case}", "refine", case, "invalid" if case in ("p070-r14","p106-r5") else "files") for case in CASES),
            ("exists-stale", "exists", "p070-r4", "files"), ("exists-empty", "exists", "p070-r4", "files")]:
        if known.get(label, {}).get("run_id"):
            continue
        run, response = start(root, client, label, case, mode, workflow)
        print(label, run, compact(response), flush=True)


def follow(root, binary):
    proc, client = up(root, binary)
    result = {}
    try:
        ensure_focused(root, client)
        known = {k:v["run_id"] for k,v in read_json(root / "policy.json").items() if v.get("run_id")}
        retries = {}
        for turn in range(170):
            time.sleep(1)
            if turn % 3:
                continue
            for label, rid in known.items():
                v = observe(client, root, label, rid)
                if label not in result or (v["status"],v.get("current_state")) != (result[label][-1]["status"],result[label][-1].get("current_state")):
                    result.setdefault(label, []).append(v)
                    print(label, v["status"],v.get("current_state"),flush=True)
                else:
                    result[label][-1] = v
                if label in ("refine-p070-r14","refine-p106-r5") and label not in retries and v["status"] == "blocked" and v["agents"]:
                    agent = next((a for a in v["agents"] if a["status"] == "failed"), None)
                    if not agent:
                        continue
                    policies = read_json(root / "policy.json")
                    policies[label]["mode"] = "files"
                    write_json(root / "policy.json",policies)
                    cmd = {"stage_execution_id":agent["stage_execution_id"],"caller_request_id":str(uuid.uuid4())}
                    retries[label] = {"request":cmd,"before":v,"reply":client.call("stages.retry",cmd)}
                    print("retry",label,retries[label]["reply"],flush=True)
            write_json(root / "trace.json", {"routes":result,"retries":retries})
            if len(retries)==2 and all(label in result and result[label][-1].get("current_state")=="observed" for label in ("refine-p070-r4","refine-p106-r4","exists-stale")):
                break
        if len(retries)!=2:
            raise RuntimeError("not all invalid-output stage retries were accepted in the observation window")
    finally:
        proc.terminate()
        proc.wait(timeout=15)


def cohort(root,binary):
    proc,client=up(root,binary)
    try:
        runs={}
        for label,mode in (("canonical-p106-files","files"),("canonical-p106-api","api")):
            rid,reply=start(root,client,label,"p106-r5",mode)
            if not rid:
                raise RuntimeError(str(compact(reply)))
            runs[label]=rid
        deadline=time.monotonic()+145
        while time.monotonic()<deadline:
            current={k:observe(client,root,k,v) for k,v in runs.items()}
            write_json(root/"p106-pair.json",current)
            if current["canonical-p106-api"]["status"]=="blocked" and current["canonical-p106-files"]["current_state"]!="state_1_idea_received":
                break
            time.sleep(2)
    finally:
        proc.terminate()
        proc.wait(timeout=15)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--archives", type=Path)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BINARY)
    parser.add_argument("command", choices=["prepare", "trial", "follow","cohort"])
    opts = parser.parse_args()
    root = opts.root.resolve()
    if not root.is_relative_to(Path("/private/tmp")) or root == Path("/private/tmp"):
        raise ValueError("specify a private temporary directory under /private/tmp")
    if opts.command == "prepare":
        prepare(root, opts.archives)
    elif opts.command == "trial":
        trial(root, opts.binary)
    elif opts.command == "follow":
        follow(root, opts.binary)
    elif opts.command == "cohort":
        cohort(root, opts.binary)
