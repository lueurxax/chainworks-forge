"""Observe only the command tree started by this gate. Retain no argv, environment or path text.

The launcher keeps its Popen handles, so kill, process-group cleanup, exit status and
the driver's independent PID witnesses are unchanged. ES is a filesystem and process
source. It cannot issue a library-entry record or attest an attempted in-memory open.
"""
from collections import Counter
import contextlib
import ctypes
import functools
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time
import uuid


HERE = Path(__file__).resolve().parent
SCHEMA = "execution_stream_v6"
EVENTS = ("exec,fork,exit,lookup,open,create,write,close,access,stat,mmap,rename,unlink,"
          "truncate,clone,copyfile,link,readlink,readdir,getattrlist,exchangedata")
# File opens, access checks and process lifetimes remain observable during
# timed work. Subscribe to high-volume path traversal and individual writes
# only outside the windows. The profile belongs to the source fingerprint.
WINDOW_EVENTS = ",".join(kind for kind in EVENTS.split(",")
                         if kind not in {"lookup", "write", "readlink", "getattrlist", "readdir"})


def events_for(label):
    return WINDOW_EVENTS if re.fullmatch(r"(?:10|1)-(?:[1-9]|10)-p", label) else EVENTS


SQLITE_PATH = re.compile(r"(?:\.sqlite(?:3)?(?:$|[-.])|\.db-(?:wal|shm|journal)$|^control-plane\.db$)", re.I)
CHECK = re.compile(r"[0-9a-f]{64}")
DECLARATION = HERE.parent / "control-plane/contracts/rollout/review-storage/rollout-contract.json"


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def cdhash(path):
    result = subprocess.run(["/usr/bin/codesign", "-dv", "--verbose=4", path],
                            capture_output=True, timeout=15, check=True)
    match = re.search(rb"(?m)^CDHash=([a-f0-9]{40})$", result.stderr)
    if not match:
        raise ValueError("signed executable has no CDHash")
    return match[1].decode()


def identity(process):
    token = process["audit_token"]
    return [token["pid"], token["pidversion"]]


def paths(data):
    for value in data.values():
        if isinstance(value, dict):
            if isinstance(value.get("path"), str):
                yield value["path"]
            else:
                yield from paths(value)
    for field in ("relative_target", "filename", "target_filename"):
        if isinstance(data.get(field), str):
            yield data[field]


def normalize(event, binary, control=False):
    (kind, data), = event["event"].items()
    source = event["process"]
    row = [event["global_seq_num"], event["seq_num"], event["mach_time"], kind, *identity(source)]
    if kind in ("exec", "fork"):
        proc = data["target" if kind == "exec" else "child"]
        parent = proc["parent_audit_token"]
        path = proc["executable"]["path"]
        code = proc["cdhash"].lower()
        role = "other"
        if kind == "exec" and path == binary:
            args = data["args"][1:]
            role = "daemon"
            if args[:1] == ["execution-admin"]:
                role = args[1] if args[1:2] in (["recover"], ["receipt"]) else "unknown"
            elif args[:1] == ["--review-storage-credential-probe"]:
                role = "credential"
            elif args[:1] == ["--review-storage-provisioned-boundary"]:
                role = "provisioned"
            elif args[:1] == ["--review-storage-build-identity"]:
                role = "identity"
            elif control:
                role = "worker" if args == ["worker"] else "probe"
            elif args:
                role = "unknown"
        row.extend([*identity(proc), parent["pid"], parent["pidversion"], code, role])
    elif kind == "exit":
        row.append(data["stat"])
    else:
        labels = []
        for path in paths(data):
            name = path.rsplit("/", 1)[-1]
            tag = "file"
            if control and name in ("payload", "missing", "absent"):
                tag = name
            elif SQLITE_PATH.search(name):
                tag = "sqlite"
            elif name.lower().endswith(".db"):
                tag = "ambiguous_db"
            labels.append([hashlib.sha256(os.fsencode(path)).hexdigest(), tag])
        row.append(labels)
    return row


def _drain(fd, output, binary, control, result):
    tracked = set()
    with os.fdopen(fd, "rb", buffering=262144) as stream:
        try:
            with gzip.open(output, "xb", compresslevel=1) as sink:
                for raw in stream:
                    try:
                        received = time.monotonic_ns()
                        record = normalize(json.loads(raw), binary, control)
                        if record[3] == "exec" and record[-1] != "other":
                            tracked.add(tuple(record[6:8]))
                        if record[3] == "exit" and tuple(record[4:6]) in tracked:
                            result["target_exits"].append([record[4],record[2],received])
                        result["last_ticks"] = record[2]
                        result["last_received_ns"] = received
                        sink.write(json.dumps(record, separators=(",", ":")).encode() + b"\n")
                        result["records"] += 1
                    except (ValueError, KeyError, TypeError, AttributeError, IndexError):
                        result["invalid"] += 1
            result["written_ns"] = time.monotonic_ns()
        except Exception:
            result["io_error"] = True
            # A broken evidence sink cannot leave a writer wedged in the kernel.
            for _ in stream:
                pass


def timebase():
    # Endpoint Security mach_time is in ticks. Match its uptime domain to
    # Darwin's monotonic clock without using a wall-clock conversion.
    ratio = (ctypes.c_uint32 * 2)()
    if ctypes.CDLL(None).mach_timebase_info(ctypes.byref(ratio)) or not all(ratio):
        raise RuntimeError("unavailable Mach timebase")
    return list(ratio)


@functools.lru_cache(maxsize=1)
def es_available():
    """Probe the optional macOS recorder before launching a candidate exactly once."""
    try:
        completed = subprocess.run(["/usr/bin/estrace", "-e", "exec,exit", "-o", "-", "--", "/usr/bin/true"],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
        return completed.returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


@contextlib.contextmanager
def record(directory, label, command, target, source, *, control=False):
    """Attach before exec. A private sentinel holds the FIFO across estrace's output opens."""
    folder = directory / "observation"
    folder.mkdir(mode=0o700, exist_ok=True)
    if folder.is_symlink() or not re.fullmatch(r"[a-z0-9-]+", label):
        raise ValueError("invalid observer destination")
    target = target.resolve(strict=True)
    output = folder / (label + ".es.gz")
    meta = folder / (label + ".json")
    if meta.exists() or output.exists() or output.is_symlink():
        raise ValueError("observation scope already recorded")
    binding = {"schema": SCHEMA, "scope": label, "launch": uuid.uuid4().hex,
               "source_sha256": source, "declaration_sha256": digest(DECLARATION),
               "binary_sha256": digest(target), "cdhash": cdhash(target), "events": events_for(label),
               "timebase": timebase(), "target_exits": [], "capture": "es" if es_available() else "unavailable",
               "started_ns": time.monotonic_ns(), "records": 0, "invalid": 0}
    if binding["capture"] == "unavailable":
        try:
            yield command
        finally:
            binding["driver_exit_ns"] = time.monotonic_ns()
            binding["ended_ns"] = time.monotonic_ns()
            binding["end_binary_sha256"] = digest(target)
            binding["es_sha256"] = None
            binding["verified_ns"] = time.monotonic_ns()
            with meta.open("x") as stream:
                json.dump(binding, stream, sort_keys=True, indent=2)
                stream.write("\n")
        return
    with tempfile.TemporaryDirectory(prefix="forge-es-") as home:
        channel = Path(home).resolve() / "capture"
        os.mkfifo(channel, 0o600)
        sentinel = os.open(channel, os.O_RDWR | os.O_NONBLOCK)
        reader = threading.Thread(target=_drain, daemon=True,
                                  args=(os.open(channel, os.O_RDONLY), output, str(target), control, binding))
        reader.start()
        try:
            yield ["/usr/bin/estrace", "-e", binding["events"], "-o", str(channel), "--", *command]
        finally:
            binding["driver_exit_ns"] = time.monotonic_ns()
            os.close(sentinel)
            reader.join(30)
            binding["ended_ns"] = time.monotonic_ns()
            if reader.is_alive() or not output.is_file():
                binding["io_error"] = True
            else:
                binding["es_sha256"] = digest(output)
            binding["end_binary_sha256"] = digest(target)
            binding["verified_ns"] = time.monotonic_ns()
            with meta.open("x") as stream:
                json.dump(binding, stream, sort_keys=True, indent=2)
                stream.write("\n")


def valid_id(pair):
    return len(pair) == 2 and all(type(n) is int and n > 0 for n in pair)


def validate_calls(rows, lifetimes, binding, gaps, controls):
    """The independent API stream has one kernel lifetime fence per exec/fork and exit.

    A summary counter or a VFS callback is insufficient. Every entry across threads
    must precede return, including failures, memory, or a terminal process kill.
    Lossless streams bracket all images using the same Mach clock as the ES stream.
    """
    attempts, active, covered, evidence = Counter(), set(), set(), set()
    sequence = 0
    for row in rows:
        number, ticks, pid, version, kind, value = row
        key = (pid, version)
        if type(number) is not int or number != sequence:
            # Missing records invalidate coverage but do not erase a later
            # witnessed attempt by an identified process.
            gaps.add("api_sequence_or_identity")
        sequence = number + 1 if type(number) is int else sequence + 1
        if key not in lifetimes or type(ticks) is not int or not valid_id(key):
            gaps.add("api_sequence_or_identity")
            continue
        start, end = lifetimes[key]
        if kind == "attach":
            if key in covered or key in active or ticks > start or value != binding["launch"]:
                gaps.add("api_start")
            active.add(key)
        elif kind == "detach":
            if key not in active or end is None or ticks < end or value != binding["launch"]:
                gaps.add("api_exit")
            covered.add(key)
            active.discard(key)
        elif kind == "entry":
            if (key not in active or not (start <= ticks <= (end or 0)) or
                    value not in ("open", "memory", "before_vfs", "statement", "background_write", "other")):
                gaps.add("api_lifetime")
            if start <= ticks <= (end or ticks) and isinstance(value, str):
                attempts[value] += 1
                evidence.add((pid, value))
        else:
            gaps.add("unexpected_api_event")
    if active or not covered or covered != set(lifetimes):
        gaps.add("api_including_memory_and_pre_vfs")
    if controls:
        if not all((controls["worker"], value) in evidence
                   for value in ("open", "memory", "before_vfs", "background_write")):
            gaps.add("api_probes_not_observed")
    return attempts


def replay(rows, binding, launches, peers=(), calls=(), *, control=False, peer_cdhash=None):
    """Reconstruct process membership from raw kernel births and independent launch identities."""
    gaps, live, lifetimes, descendants = set(), {}, {}, set()
    files, attempts, roles, exits, seen = Counter(), Counter(), [], {}, set()
    count = missing = holes = 0
    target_exits = []
    previous = last_kind = first_sequence = None
    missing_types, prefix_types = Counter(), {}
    missed_while_live = 0
    local = {}
    bound_workers = {}
    peer_images = {}
    expected_peers = set(peers)
    events = events_for(binding.get("scope", ""))
    if binding.get("events", events) != events:
        raise ValueError("unexpected ES subscription")
    if events == WINDOW_EVENTS:
        gaps.add("timed_file_events_limited")
    allowed = frozenset(events.split(","))
    for row in rows:
        seq, per_type, ticks, kind, pid, generation, *body = row
        ident = (pid, generation)
        if (not valid_id(ident) or kind not in allowed or
                not all(type(n) is int and n >= 0 for n in (seq, per_type, ticks))):
            raise ValueError("invalid ES record")
        count += 1
        if previous is None:
            first_sequence = seq
        if previous is None and (seq not in (0, 1) or kind != "exec"):
            gaps.add("es_start_unverified")
        if kind not in local and per_type != 0:
            prefix_types[kind] = per_type
            gaps.add("es_type_prefix_missing")
        last_kind = kind
        if previous is not None and seq != previous + 1:
            holes += 1
            missing += max(0, seq - previous - 1)
            if live:
                missed_while_live += max(0, seq - previous - 1)
            gaps.add("es_sequence_gap")
        if kind in local and per_type != local[kind] + 1:
            missing_types[kind] += max(0, per_type - local[kind] - 1)
            gaps.add("es_type_sequence_gap")
        local[kind], previous = per_type, seq
        if kind in ("exec", "fork"):
            child, version, ppid, pv, code, role = body
            new = (child, version)
            direct = role != "other"
            inherited = ident in lifetimes or (ppid, pv) in lifetimes
            if direct:
                if kind != "exec" or code != binding["cdhash"]:
                    gaps.add("candidate_image_mismatch")
                    continue
                roles.append([role, child])
                if control:
                    bound_workers[role] = child
            if not (direct or inherited):
                continue
            if not valid_id(new) or new in lifetimes or child in live and live[child] != ident:
                gaps.add("ambiguous_birth")
            if live.get(child) == ident:
                lifetimes[ident][1] = ticks
            if kind == "exec" and child in expected_peers:
                peer_images[child] = code
            if not direct or role == "worker":
                descendants.add(child)
            live[child] = new
            lifetimes[new] = [ticks, None]
            continue
        if ident not in lifetimes:
            if pid in live:
                gaps.add("unobserved_exec")
            continue
        if live.get(pid) != ident or ticks < lifetimes[ident][0]:
            gaps.add("outside_process_lifetime")
        if kind == "exit":
            status, = body
            if type(status) is not int or status < 0:
                raise ValueError("invalid termination")
            lifetimes[ident][1] = ticks
            exits[pid] = os.waitstatus_to_exitcode(status)
            if any(wanted == pid for _, wanted in roles):
                target_exits.append([pid,ticks])
            live.pop(pid, None)
        else:
            files[kind] += 1
            labels, = body
            for hashed, tag in labels:
                if not CHECK.fullmatch(hashed):
                    raise ValueError("invalid file fingerprint")
                if tag == "sqlite":
                    attempts[kind] += 1
                elif tag == "ambiguous_db":
                    gaps.add("unclassified_database_file")
                elif tag != "file" and not control:
                    gaps.add("unknown_file_target")
                if control:
                    seen.add((pid, kind, tag))
    if (live or not lifetimes or last_kind != "exit" or count != binding["records"]
            or binding["invalid"] or binding.get("io_error")):
        gaps.add("es_missing_start_or_exit")
    # The driver independently records the required launch sequence and results.
    # A missing kernel event cannot contradict those records. A different PID,
    # image, role or status actually observed still disqualifies the evidence.
    pending = list(launches)
    for role, pid in roles:
        item = next((entry for entry in pending
                     if entry[0] == role and (entry[1] is None or entry[1] == pid)), None)
        if item is None:
            gaps.add("launch_or_exit_mismatch")
            continue
        if pending[0] != item:
            gaps.add("missing_launch_event")
        del pending[:pending.index(item) + 1]
        if pid not in exits:
            gaps.add("missing_launch_event")
        elif exits[pid] != item[2]:
            gaps.add("launch_or_exit_mismatch")
    if pending or not roles:
        gaps.add("missing_launch_event")
    if binding.get("schema") == SCHEMA:
        if ([entry[:2] for entry in binding["target_exits"]] != target_exits
                or count != binding["records"] or (count and ticks != binding["last_ticks"])):
            gaps.add("unverified_terminal_event")
    if not expected_peers.issubset(descendants):
        gaps.add("missing_acp_child")
    if peer_cdhash is not None:
        if not expected_peers or not expected_peers.issubset(peer_images):
            gaps.add("missing_peer_exec")
        if any(image != peer_cdhash for image in peer_images.values()):
            gaps.add("acp_image_mismatch")
    if not files["open"] or not files["close"]:
        gaps.add("missing_file_stream")
    probes = []
    if control:
        p = bound_workers.get("worker")
        expected = {"direct_lookup": (p, "lookup", "missing"), "failed_connection_lookup": (p, "lookup", "absent"),
                    "worker_open": (p, "open", "payload"), "worker_write": (p, "write", "payload"),
                    "post_crash_open": (bound_workers.get("probe"), "open", "payload")}
        probes = sorted(tag for tag, key in expected.items() if key in seen)
        if not p or len(probes) != len(expected):
            gaps.add("missing_file_probes")
    api = validate_calls(calls, lifetimes, binding, gaps, bound_workers if control else {})
    return {"gaps": sorted(gaps), "roles": roles, "lifetimes": len(lifetimes),
            "file_probes_detected": probes, "independent_peer_pids": len(set(peers)),
            "descendants": len(descendants), "files": dict(files), "records": count,
            "discontinuities": holes, "missing_in_range": missing,
            "first_sequence": first_sequence, "first_nonzero_by_type": prefix_types,
            "missing_while_live": missed_while_live, "missing_by_type": dict(missing_types),
            "sqlite_file_events": dict(attempts), "sqlite_api_entries": dict(api),
            "attempts": 0 if control else sum(attempts.values()) + sum(api.values())}


def _source(path, hashes, root):
    if path.is_symlink() or not path.is_file() or path.resolve() != path or path.parent.is_symlink():
        raise ValueError("unbound source")
    hashes[str(path.relative_to(root))] = value = digest(path)
    return value


def _rows(path):
    with gzip.open(path, "rb") as stream:
        for line in stream:
            yield json.loads(line)


def calls_for(path, binding, hashes, root):
    """Require a separately authenticated call source. Never convert ES filenames to API records.

    Independent trace exports use a detached signature, a header binding every byte
    of the simultaneous ES recording, and a numbered record stream. No fixture
    may supply a success bit, substitute a daemon log or sign itself as a recorder.
    """
    if not path.exists():
        return ()
    signature = path.with_suffix(".sig")
    raw_hash = _source(path, hashes, root)
    _source(signature, hashes, root)
    requirement = 'anchor apple generic and certificate leaf[subject.OU] = "R859U8DTY9" and identifier "chainworks-forge-execution-observer"'
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", "--detached", signature,
                    "-R=" + requirement, path], check=True, capture_output=True, timeout=15)
    rows = _rows(path)
    if next(rows, None) != binding or digest(path) != raw_hash:
        raise ValueError("unbound API stream")
    return rows


def capture_digest(stream, binding, hashes, root):
    if binding["capture"] == "es":
        return _source(stream, hashes, root)
    if (binding["capture"] != "unavailable" or binding["es_sha256"] is not None
            or binding["records"] != 0 or binding["invalid"] != 0 or stream.exists() or stream.is_symlink()):
        raise ValueError("inconsistent observation source")
    return None


def timeline(binding):
    if binding.get("schema") != SCHEMA or binding["timebase"] != timebase():
        raise ValueError("unverified observer clock")
    if binding.get("records") == 0:
        start, driver, ended, verified = (binding[k] for k in ("started_ns", "driver_exit_ns", "ended_ns", "verified_ns"))
        if (binding["target_exits"] or "last_ticks" in binding or "last_received_ns" in binding
                or not 0 < start <= driver <= ended <= verified):
            raise ValueError("inconsistent empty observation")
        return dict(target_exits=[], last_event_ns=None, last_received_ns=None, driver_exit_ns=driver,
                    written_ns=binding.get("written_ns"), end_ns=ended, verified_ns=verified,
                    drain_ms=None, flush_ms=None, close_ms=None, verify_ms=(verified-ended)/1e6,
                    wall_ms=(verified-start)/1e6)
    numer, denom = binding["timebase"]
    start, last, received, written, driver, ended, verified = (
        binding["started_ns"], binding["last_ticks"]*numer//denom, binding["last_received_ns"],
        binding["written_ns"], binding["driver_exit_ns"], binding["ended_ns"], binding["verified_ns"])
    if not (0 < start <= last <= received <= written <= ended <= verified and start <= driver <= ended):
        raise ValueError("inconsistent observation intervals")
    targets = []
    for pid,ticks,arrival in binding["target_exits"]:
        when = ticks*numer//denom
        if not (start <= when <= arrival <= received):
            raise ValueError("unverified process exit clock")
        targets.append(dict(pid=pid,exit_ns=when,received_ns=arrival))
    return dict(target_exits=targets,last_event_ns=last, driver_exit_ns=driver,
                last_received_ns=received, written_ns=written, end_ns=ended, verified_ns=verified,
                drain_ms=(received-last)/1e6, flush_ms=(written-received)/1e6,
                close_ms=(ended-written)/1e6, verify_ms=(verified-ended)/1e6,
                wall_ms=(verified-start)/1e6)


def inspect(root, receipt, label, hashes, *, control=None):
    target = root / "control-plane"
    folder = root / "observation"
    stream = folder / (label + ".es.gz")
    meta = folder / (label + ".json")
    _source(meta, hashes, root)
    binding = json.loads(meta.read_bytes())
    binary = control["binary_sha256"] if control else receipt["binary_sha256"]
    if (binding["schema"] != SCHEMA or binding["scope"] != label or binding["events"] != events_for(label)
            or binding["source_sha256"] != receipt["source_sha256"]
            or binding["declaration_sha256"] != digest(DECLARATION) or not uuid.UUID(binding["launch"]).int
            or binding["binary_sha256"] != binary or binding["end_binary_sha256"] != binary
            or not 0 < binding["started_ns"] < binding["ended_ns"]
            or binding["cdhash"] != (control["cdhash"] if control else cdhash(target))):
        raise ValueError("unbound observation")
    launches, peers = [], []
    peer_witness = peer_cdhash = None
    gaps = set()
    if capture_digest(stream, binding, hashes, root) != binding["es_sha256"]:
        gaps.add("es_digest_mismatch")
    if control:
        parent, worker = control["pids"]
        launches = [["probe", parent, 0], ["worker", worker, -9]]
    elif label=="installation":
        proof=root/"installation.json"
        if _source(proof,hashes,root)!=receipt["installation_sha256"]:
            gaps.add("installation_evidence_changed")
        launches=json.loads(proof.read_bytes())["launches"]
    elif label.startswith(("packaged-", "identity-")):
        role = "credential" if label in ("packaged-credential", "packaged-negative") else "provisioned"
        if label.startswith("identity-"):
            role = "identity"
        launches = [[role, None, 0]]
    else:
        if label == "operator":
            proof, codes = root / "operator/operator-check.json", [-9, 0]
        elif label == "outage":
            proof, codes = root / "outage/recovery.json", [-9, 1, 1, 1, -9, 0]
        else:
            proof, codes = root / "load" / label.upper() / "window.json", [0, 0, 0]
        try:
            _source(proof, hashes, root)
            evidence = json.loads(proof.read_bytes())
            launches = evidence["launches"]
            expected = [["recover", 0], *[["daemon", status] for status in codes]]
            if label in ("operator", "outage"):
                expected.append(["receipt", 0])
            else:
                peers = [p["pid"] for p in evidence["native_saturation"]["peers"]]
                if _source(root/"load-peer", hashes, root) != evidence["peer_sha256"]:
                    gaps.add("acp_image_mismatch")
                peer_cdhash = cdhash(root/"load-peer")
                if len(set(peers)) != 2 * int(label.split("-")[0]):
                    gaps.add("unbound_acp_peer")
            if ([(r, s) for r, _, s in launches] != list(map(tuple, expected))
                    or not all(type(p) is int and p > 0 for _, p, _ in launches)):
                gaps.add("unexpected_launch_schedule")
            if label == "outage" and ([launches[i][1] for i in (1, 5, 6)] != [
                    evidence["offline"]["original_pid"], evidence["offline"]["restarted_pid"],
                    evidence["pending"]["restarted_pid"]]
                    or evidence["offline"]["restarted_pid"] != evidence["pending"]["original_pid"]):
                gaps.add("outage_pid_mismatch")
            # The live saturation snapshot checks only the first wave. Reconcile
            # every peer saved by the separate source-custody relay as well.
            if label != "operator":
                relay = proof.parent / "peer-events"
                starts = {}
                witness = hashlib.sha256()
                for event in sorted(relay.glob("*-begin.json")):
                    if event.is_symlink() or relay.is_symlink():
                        raise ValueError("unbound peer")
                    raw = event.read_bytes()
                    witness.update(hashlib.sha256(raw).digest())
                    begin = json.loads(raw)
                    key = begin["agent_execution_id"]
                    if begin["type"] != "begin" or key in starts:
                        gaps.add("duplicate_peer")
                    starts[key] = begin["pid"]
                peer_witness = witness.hexdigest()
                if label != "outage" and not {x["agent_execution_id"] for x in evidence["accepted"]} <= starts.keys():
                    gaps.add("unwitnessed_peer")
                if not starts:
                    gaps.add("missing_peer_witnesses")
                peers.extend(starts.values())
        except (OSError, KeyError, TypeError, ValueError, IndexError):
            gaps.add("launch_witness_missing")
            launches = []
    try:
        calls = calls_for(folder / (label + ".calls.gz"), binding, hashes, root)
    except (OSError, KeyError, TypeError, ValueError, subprocess.SubprocessError):
        gaps.add("unverified_api_source")
        calls = ()
    if binding["capture"] == "unavailable":
        gaps.add("es_unavailable")
    rows = _rows(stream) if binding["capture"] == "es" else ()
    result = replay(rows, binding, launches, peers, calls,
                    control=bool(control), peer_cdhash=peer_cdhash)
    if peer_cdhash is not None:
        result["peer_cdhash"] = peer_cdhash
    if peer_witness is not None:
        result["peer_begin_records_sha256"] = peer_witness
    result["gaps"] = sorted(gaps.union(result["gaps"]))
    result["timing"] = timeline(binding)
    result["launch"] = binding["launch"]
    return result
