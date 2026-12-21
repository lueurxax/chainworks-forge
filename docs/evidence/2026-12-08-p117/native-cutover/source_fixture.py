"""Host-only projection of registered synthetic output fixtures into observed ACP runtimes."""
import hashlib
import json
import math
import os
from pathlib import Path
import re
import stat
import tempfile
import threading
import uuid


LIVE_SCOPES = """
SELECT s.scope_id,s.execution_facts_json,s.runtime_layout_json,s.observation_json,
       s.run_id,s.stage_execution_id,s.agent_execution_id,s.work_item_id,s.generation,r.idea_id
FROM execution_source_scopes s
JOIN execution_source_controller e ON e.epoch=s.controller_epoch AND e.singleton=1
JOIN runs r ON r.id=s.run_id AND r.cancellation_requested_at IS NULL
JOIN work_items w ON w.id=s.work_item_id AND w.run_id=s.run_id
  AND w.status='running' AND w.kind='invoke_agent'
JOIN artifact_source_generation_claims c ON c.run_id=s.run_id AND c.owner_kind='stage_execution'
  AND c.owner_id=s.stage_execution_id AND c.stage_execution_id=s.stage_execution_id
  AND c.agent_execution_id=s.agent_execution_id AND c.source_work_item_id=s.work_item_id
  AND c.claim_state='active' AND c.closed_at IS NULL AND c.superseded_at IS NULL
  AND c.superseding_work_item_id IS NULL AND c.superseded_by_agent_execution_id IS NULL
WHERE s.schema_version='execution_source_scope_v1' AND s.state='observed'
  AND json_extract(e.identity_json,'$.pid')=? AND s.controller_identity_json=e.identity_json
"""

MAX_BYTES = 64 * 1024 * 1024
TERMINAL = {"finish", "archive_boundary", "fixture_error"}


def component(name):
    if not isinstance(name, str) or not re.fullmatch(r"[a-zA-Z0-9._-]{1,160}", name) or name in (".",".."):
        raise ValueError("invalid fixture path component")
    return name


def read_regular(name, *, dir_fd=None, limit=MAX_BYTES):
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    with os.fdopen(os.open(name, flags, dir_fd=dir_fd), "rb") as stream:
        before = os.fstat(stream.fileno())
        if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or before.st_size > limit:
            raise ValueError("fixture requires a bounded unaliased regular file")
        data = stream.read(limit+1)
        if len(data) != before.st_size or os.fstat(stream.fileno()).st_ctime_ns != before.st_ctime_ns:
            raise ValueError("fixture bytes changed during read")
        return data


def write_private(fd, name, data):
    # The peer can write to state. Never follow or truncate its names. All
    # operations are relative to the verified held state directory descriptor.
    tmp = ".relay-" + uuid.uuid4().hex
    with os.fdopen(os.open(tmp, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600, dir_fd=fd), "wb") as stream:
        stream.write(data)
    os.replace(tmp, name, src_dir_fd=fd, dst_dir_fd=fd)


def expected_task_providers(workflow, catalog):
    """Derive each scheduled task's provider from the host's fixture definitions."""
    profiles = catalog["backend_profiles"]
    roles = {a["id"]:profiles[a["backend_profile"]]["provider"] for a in catalog["agents"]}
    result = {}
    def visit(stage, node):
        if isinstance(node,list):
            for child in node:
                visit(stage,child)
        elif isinstance(node,dict):
            if "task" in node:
                role = node["agent"]
                provider = roles[role]
                # The registered Codex model matrix uses its workflow alias.
                result[stage,node["task"]] = (role,"codex" if provider == "codex_acp" else provider)
            for group in ("sequence","parallel","then"):
                if group in node:
                    visit(stage,node[group])
    for stage,state in workflow["states"].items():
        visit(stage,state.get("run"))
    return result


def project(root, plan, label, scope_id, binding, provider):
    if plan["mode"] != "api":
        raise ValueError("private source fixture requires the API data plane")
    stage = plan["stages"][binding["stage_id"]]
    spec = stage["tasks"][binding["task_name"]] if "tasks" in stage else stage
    # The host plan may contain workspace setup, other roles, or retained
    # inputs. Only the current task's synthetic OUTPUT bodies and controls cross.
    selected = {k:spec[k] for k in ("release_offset","submit","repeat","changed_body","hold",
                "pause_first","crash_after_stage","wait_after_submit","declared_only") if k in spec}
    if spec.get("first_review_only"):
        marker = root / (component(label) + "-first-archived-review")
        marker.mkdir(exist_ok=True)
        first = marker / "stage"
        try:
            os.symlink(component(binding["stage_execution_id"]), first)
        except FileExistsError:
            pass
        selected["skip_archived_review"] = os.readlink(first) != binding["stage_execution_id"]
    bodies = {}
    for key in ("outputs","first_outputs"):
        if key not in spec or spec[key] is None:
            continue
        selected[key] = {}
        for name,digest in spec[key].items():
            if name not in binding["outputs"]:
                if spec.get("declared_only"):
                    continue
                raise ValueError("fixture output outside current task declaration")
            if not isinstance(digest,str) or not re.fullmatch("[a-f0-9]{64}", digest):
                raise ValueError("invalid fixture body digest")
            selected[key][name] = digest
            if digest not in bodies:
                data = read_regular(root / "payloads" / digest)
                if hashlib.sha256(data).hexdigest() != digest:
                    raise ValueError("synthetic output bytes differ")
                bodies[digest] = data.decode("utf-8")
    return {"scope_id":scope_id, "label":label, "binding":binding, "provider":provider, "spec":selected, "payloads":bodies}


def mirror_controls(root, fd, label, task, mirrored):
    for name in ("window-start", "release-tail", "correct-"+component(label),
                 "unpause-"+component(label), "return-"+component(task)):
        if name in mirrored:
            continue
        try:
            data = read_regular(root / name, limit=256)
        except FileNotFoundError:
            continue
        write_private(fd, name, data)
        mirrored.add(name)


class EventOrder:
    """Check the role's real staged/replay evidence before acknowledging completion."""
    def __init__(self, bootstrap):
        self.provider = bootstrap["provider"]
        self.spec = bootstrap["spec"]
        self.binding = bootstrap["binding"]
        self.seen = set()

    def accept(self, record):
        if record.get("provider") != self.provider:
            raise ValueError("peer event differs from observed native provider")
        kind = record["type"]
        outputs = self.spec.get("outputs", {})
        allowed = [outputs]
        if "first_outputs" in self.spec:
            allowed.append(self.spec["first_outputs"])
        if kind in self.seen:
            raise ValueError("duplicate peer event")
        if kind in ("submit_error","fixture_error"):
            self.seen.add(kind)
            return
        if kind == "archive_boundary":
            if self.seen or not self.spec.get("skip_archived_review"):
                raise ValueError("unplanned archive boundary")
        elif kind == "begin":
            if self.seen or self.spec.get("skip_archived_review"):
                raise ValueError("unexpected begin")
        elif "begin" not in self.seen:
            raise ValueError("peer begin is missing")
        elif kind == "submit":
            receipt = {"schema_version":1,"status":"staged",
                       **{k:self.binding[k] for k in ("run_id","stage_execution_id","agent_execution_id","expected_generation")},
                       "idempotency_key":"fixture-"+self.binding["agent_execution_id"]}
            if (not self.spec.get("submit") or record.get("stage_receipt") != receipt
                    or record.get("hashes") not in allowed
                    or (self.spec.get("repeat") and record.get("duplicate_equal") is not True)):
                raise ValueError("private peer staged receipt, hashes or repeat differs")
        elif kind == "altered_replay":
            if (not self.spec.get("changed_body") or "submit" not in self.seen
                    or record.get("error") != {"code":-32009,"message":"workflow_output_idempotency_conflict"}):
                raise ValueError("altered replay lacks its expected conflict")
        elif kind == "finish":
            if (record.get("hashes") not in allowed
                    or (self.spec.get("submit") and record["hashes"] and "submit" not in self.seen)
                    or (self.spec.get("changed_body") and "altered_replay" not in self.seen)
                    or self.seen & {"submit_error","fixture_error"}):
                raise ValueError("peer finish lacks required publication evidence")
        self.seen.add(kind)


def collect_event(fd, events, scope_id, pid, label, binding, sequence, validate=None):
    try:
        raw = read_regular(f"event-{sequence}.json", dir_fd=fd, limit=2*1024*1024)
    except FileNotFoundError:
        return None
    record = json.loads(raw)
    expected = {"pid":pid, "scope_id":scope_id, "sequence":sequence, "label":label,
                "mode":"api", "stage":binding["stage_id"], "task":binding["task_name"],
                **{k:binding[k] for k in ("run_id","stage_execution_id","agent_execution_id")}}
    kind = record["type"]
    if (any(type(record.get(k)) is not type(v) or record[k] != v for k,v in expected.items())
            or kind not in {"begin","submit","submit_error","altered_replay",*TERMINAL}
            or type(record.get("mono")) not in (int,float) or not math.isfinite(record["mono"])
            or record["mono"] <= 0):
        raise ValueError("peer event differs from observed identity or fixture binding")
    if validate is not None:
        validate(record)
    # Publish exact bytes atomically for concurrent log_events readers. ACK
    # commits to those bytes, including the peer-originated monotonic timestamp.
    final = events / f"{component(scope_id)}-{sequence:04d}-{kind}.json"
    with tempfile.NamedTemporaryFile(dir=events, suffix=".partial", delete=False) as f:
        f.write(raw)
    os.replace(f.name,final)
    write_private(fd, f"ack-{sequence}", hashlib.sha256(raw).hexdigest().encode())
    return kind


def state_descriptor(layout, observation, daemon_pid):
    root = Path(layout["runtime_root"])
    if (root.parent != Path("/private/tmp") or not re.fullmatch("cws-[a-f0-9]{32}",root.name)
            or layout["controller"]["pid"] != daemon_pid or observation["cwd"] != str(root/"state")
            or layout["lifetime_label"] != observation["lifetime_label"]):
        raise ValueError("private fixture runtime identity differs")
    expected = {d["path"]:(d["device"], d["inode"]) for d in layout["directories"]}
    flags = os.O_DIRECTORY | os.O_RDONLY | os.O_NOFOLLOW
    root_fd = os.open(root,flags)
    try:
        opened = os.fstat(root_fd)
        if expected[str(root)] != (opened.st_dev, opened.st_ino):
            raise ValueError("runtime directory identity differs")
        state = os.open("state", flags, dir_fd=root_fd)
        try:
            opened = os.fstat(state)
            if expected[str(root/"state")] != (opened.st_dev,opened.st_ino):
                raise ValueError("state directory identity differs")
            return state
        except BaseException:
            os.close(state)
            raise
    finally:
        os.close(root_fd)


class Relay:
    def __init__(self, lab):
        self.lab = lab
        self.plans = {}
        self.thread = None
        self.error = None

    def start(self):
        if self.thread is not None:
            raise RuntimeError("private fixture relay already started")
        self.scopes = {}
        self.done = set()
        self.error = None
        self.stop_event = threading.Event()
        self.thread = threading.Thread(target=self._run, name="private ACP fixture relay", daemon=True)
        self.thread.start()

    def check(self):
        if self.error is not None:
            raise RuntimeError(f"private ACP fixture relay failed: {self.error}") from self.error

    def stop(self):
        if self.thread is None:
            return
        self.stop_event.set()
        self.thread.join()
        self.thread = None
        self.check()

    def open(self, row):
        facts, layout, obs = (json.loads(row[key]) for key in
            ("execution_facts_json","runtime_layout_json","observation_json"))
        if (any(row[k]!=facts[k] for k in ("run_id","idea_id","stage_execution_id","agent_execution_id",
                                           "work_item_id","generation"))
                or row["scope_id"] != layout["scope_id"] or row["scope_id"] != obs["scope_id"]
                or obs["agent_execution_id"] != row["agent_execution_id"] or obs["provider"] != facts["provider"]):
            raise ValueError("observed fixture scope does not match the live task")
        label,plan,expected = self.plans[facts["idea_id"]]
        task = (facts["stage_id"],facts["task_name"])
        if expected.get(task) != (facts["agent_id"],obs["provider"]):
            raise ValueError("observed role/provider differs from the host fixture task")
        binding = {k:facts[k] for k in ("run_id","stage_id","stage_execution_id","agent_execution_id","task_name")}
        binding.update(expected_generation=facts["generation"],outputs=sorted(facts["allowed_outputs"]))
        data = project(self.lab.root,plan,label,row["scope_id"],binding,obs["provider"])
        fd = state_descriptor(layout,obs,self.lab.process.pid)
        try:
            mirrored = set()
            mirror_controls(self.lab.root,fd,label,binding["task_name"],mirrored)
            write_private(fd,"fixture-bootstrap.json",json.dumps(data,ensure_ascii=False).encode())
            return {"fd":fd,"pid":obs["identity"]["pid"],"binding":binding,
                    "label":label,"sequence":1,"mirrored":mirrored,"order":EventOrder(data)}
        except BaseException:
            os.close(fd)
            raise

    def _run(self):
        try:
            while not self.stop_event.is_set():
                live = set()
                for row in self.lab.read(LIVE_SCOPES,(self.lab.process.pid,)):
                    sid = row["scope_id"]
                    if sid in self.done:
                        continue
                    live.add(sid)
                    if sid not in self.scopes:
                        self.scopes[sid] = self.open(row)
                    scope = self.scopes[sid]
                    fd, binding = scope["fd"],scope["binding"]
                    mirror_controls(self.lab.root,fd,scope["label"],binding["task_name"],scope["mirrored"])
                    while True:
                        kind = collect_event(fd,self.lab.events,sid,scope["pid"],scope["label"],binding,scope["sequence"],scope["order"].accept)
                        if kind is None:
                            break
                        scope["sequence"] += 1
                        if kind in TERMINAL:
                            os.close(fd)
                            del self.scopes[sid]
                            self.done.add(sid)
                            break
                if self.scopes.keys() - live:
                    raise RuntimeError("observed execution closed before the terminal event was drained")
                self.stop_event.wait(.02)
        except BaseException as error:
            self.error = error
        finally:
            for scope in self.scopes.values():
                os.close(scope["fd"])
