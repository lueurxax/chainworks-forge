"""Independent, untimed native checks. Never execute or modify the candidate.

A dependency in the signed binary is a lead, not a counted runtime call. A
denial helper is not the daemon. Even a complete ES file observation
cannot see SQLite in memory. Keep those claims separate in the evidence.
"""
import hashlib
import json
import mmap
import os
from pathlib import Path
import re
import runpy
import signal
import subprocess
import sys
import tempfile


HERE = Path(__file__).resolve().parent
observer = runpy.run_path(str(HERE / "review-storage-observation.py"))
REQUIREMENT = runpy.run_path(str(HERE / "review-storage-native-qualification.py"))["REQUIREMENT"]
SCHEMA = "review_storage_execution_audit_v1"
PROBE = HERE / "review-storage-execution-trace-probe.c"
CONTROL = ("started", "missing_path", "failed_connection", "failed_before_vfs", "memory_denied",
           "background_denied", "background_denied", "file_synced", "child_killed", "reopened")
EVENTS = "exec,fork,exit,lookup,open,create,write,close"
SYMBOLS = re.compile(rb"(?m)^_sqlite3_(open(?:16|_v2)?|prepare(?:_v[23])?|step|exec|vfs_register|auto_extension)$")


class InvalidAudit(ValueError):
    """Use only fixed reason codes in the report."""


def require(condition, reason):
    if not condition:
        raise InvalidAudit(reason)


def digest(path):
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def _run(args, scratch, *, stdout=subprocess.PIPE):
    return subprocess.run(args, cwd=scratch, stdin=subprocess.DEVNULL, stdout=stdout, stderr=subprocess.PIPE,
                          env={"PATH": "/usr/bin:/bin", "LC_ALL": "C", "HOME": str(scratch), "TMPDIR": str(scratch)},
                          timeout=45, check=False)


def _tools(scratch):
    developer = _run(["/usr/bin/xcode-select", "-p"], scratch)
    require(developer.returncode == 0, "developer_tools_unavailable")
    root = Path(os.fsdecode(developer.stdout.strip()))
    require(root.is_absolute(), "invalid_developer_tools")
    tools = root / "Toolchains/XcodeDefault.xctoolchain/usr/bin"
    if tools.is_dir():
        return tools, root / "Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk"
    return root / "usr/bin", root / "SDKs/MacOSX.sdk"


def _inspect_slice(candidate, arch, tools, scratch):
    imports = _run([tools / "otool", "-arch", arch, "-L", candidate], scratch)
    require(imports.returncode == 0 and imports.stdout.splitlines(), "invalid_load_commands")
    linked = any(b"sqlite" in row.lower() for row in imports.stdout.splitlines()[1:])
    # Debug symbols can be much larger than the executable's code. Keep the
    # raw names anonymous and read only the fixed SQLite API names.
    with tempfile.TemporaryFile(dir=scratch) as out:
        symbols = _run([tools / "nm", "-arch", arch, "-j", candidate], scratch, stdout=out)
        require(symbols.returncode == 0, "invalid_symbols")
        names = []
        has_symbols = os.fstat(out.fileno()).st_size > 0
        if has_symbols:
            with mmap.mmap(out.fileno(), 0, access=mmap.ACCESS_READ) as data:
                names = sorted({match[1].decode("ascii") for match in SYMBOLS.finditer(data)})
    return {"architecture": arch, "sqlite_dylib": linked, "has_symbols": has_symbols, "sqlite_api_names": names}


def inspect_binary(candidate, tools, scratch):
    listing = _run([tools / "lipo", "-archs", candidate], scratch)
    arches = listing.stdout.decode("ascii").split()
    require(listing.returncode == 0 and 1 <= len(arches) <= 64 and len(set(arches)) == len(arches)
            and all(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,31}", arch) for arch in arches),
            "invalid_architectures")
    slices = [_inspect_slice(candidate, arch, tools, scratch) for arch in arches]
    return {"slices": slices, "sqlite_linkage_found": any(
        row["sqlite_dylib"] or row["sqlite_api_names"] for row in slices)}


def _witness(stderr):
    lines = stderr.decode("ascii").splitlines()
    require(len(lines) == len(CONTROL), "probe_witness_incomplete")
    pids = []
    for line, kind in zip(lines, CONTROL):
        item = re.fullmatch(r"([1-9][0-9]*) " + kind, line)
        require(item, "probe_witness_mismatch")
        pids.append(int(item[1]))
    parent, worker = pids[:2]
    require(parent != worker and pids == [parent] + [worker] * 7 + [parent] * 2, "probe_child_mismatch")
    return parent, worker


def _reject_witness_gap(stderr):
    lines = stderr.splitlines(keepends=True)
    try:
        _witness(b"".join(lines[:4] + lines[5:]))
    except InvalidAudit as error:
        return str(error) == "probe_witness_incomplete"
    return False


def _identity(process):
    token = process["audit_token"]
    identity = token["pid"], token["pidversion"]
    require(all(type(value) is int and value > 0 for value in identity), "invalid_es_identity")
    return identity


def _os_events(events, identities, directory):
    """Cross-check a real estrace stream for this fixture only. Do not retain raw kernel payloads."""
    parent, worker = identities
    seen, exits, observations = {}, set(), set()
    previous = None
    for message in events:
        sequence = message["global_seq_num"]
        require(type(sequence) is int and sequence >= 0 and
                (previous is None or sequence == previous + 1), "es_sequence_gap")
        previous = sequence
        event = message["event"]
        require(len(event) == 1, "invalid_es_event")
        kind, data = next(iter(event.items()))
        identity = _identity(message["process"])
        pid = identity[0]
        if kind == "exec":
            subject = _identity(data["target"])
            require(subject[0] in identities and subject[0] not in seen
                    and (subject[0] == parent or seen.get(parent) == identity), "es_exec_mismatch")
            seen[subject[0]] = subject
            continue
        if pid not in identities:
            continue
        require(pid not in exits and seen.get(pid) == identity, "es_identity_mismatch")
        if kind == "exit":
            require(type(data["stat"]) is int and data["stat"] == (signal.SIGKILL if pid == worker else 0),
                    "es_exit_mismatch")
            exits.add(pid)
        elif kind == "open" and data["file"]["path"] == str(directory / "payload"):
            require(pid == worker or worker in exits, "es_premature_readback")
            observations.add("worker_open" if pid == worker else "post_crash_open")
        elif pid == worker and kind == "write" and data["target"]["path"] == str(directory / "payload"):
            observations.add("worker_write")
        elif pid == worker and kind == "lookup":
            name = Path(data["source_dir"]["path"]) / data["relative_target"]
            if name in (directory / "missing", directory / "absent"):
                observations.add("direct_lookup" if name.name == "missing" else "failed_connection_lookup")
    require(exits == {parent, worker}, "es_lifecycle_missing")
    return sorted(observations)


def _sequence_summary(raw):
    """Keep only integer coverage statistics, including on rejected streams."""
    numbers = [json.loads(line)["global_seq_num"] for line in raw.splitlines()]
    require(numbers and all(type(n) is int and n >= 0 for n in numbers), "invalid_es_sequence")
    distinct = len(set(numbers))
    return {
        "records": len(numbers), "distinct": distinct,
        "first": numbers[0], "last": numbers[-1],
        "missing_in_range": max(numbers) - min(numbers) + 1 - distinct,
        "discontinuities": sum(b != a + 1 for a, b in zip(numbers, numbers[1:])),
    }


def _calibrate_es(raw, identities, directory):
    events = [json.loads(line) for line in raw.splitlines()]
    detected = _os_events(events, identities, directory)
    # Discard one real kernel record to verify that partial capture is rejected.
    try:
        _os_events(events[:1] + events[2:], identities, directory)
    except InvalidAudit as error:
        require(str(error) == "es_sequence_gap", "es_gap_control_failed")
    else:
        raise InvalidAudit("es_gap_control_failed")
    return {"file_observations": detected, "injected_gap_rejected": True}


def _probe(tools, sdk, scratch, *, root=None, source=None):
    binary = scratch / "negative-control"
    build = _run([tools / "clang", "-isysroot", sdk, "-std=c17", "-Wall", "-Wextra", "-Werror",
                  PROBE, "-o", binary], scratch)
    require(build.returncode == 0, "probe_build_failed")
    linkage = inspect_binary(binary, tools, scratch)
    require(all(not row["sqlite_dylib"] and set(row["sqlite_api_names"]) == {"open_v2","open","exec"}
                for row in linkage["slices"]), "denied_entry_control_missed")
    result = {"source_sha256": digest(PROBE), "binary_sha256": digest(binary), "linkage": linkage,
              "kind":"denial_only_no_engine_v1"}
    observed = scratch / "observed"
    observed.mkdir(mode=0o700)
    try:
        capture = _run(["/usr/bin/estrace", "-e", EVENTS, "-o", "-", binary], observed)
        require(capture.returncode == 0, "es_client_unavailable")
        identities = _witness(capture.stderr)
        result["external_sequence"] = _sequence_summary(capture.stdout)
        result["external_observer"] = _calibrate_es(capture.stdout, identities, observed)
        witness = capture
    except InvalidAudit as error:
        result["external_error"] = str(error)
    except (OSError, subprocess.SubprocessError, KeyError, ValueError, TypeError, AttributeError):
        result["external_error"] = "es_capture_unavailable_or_invalid"
    if "external_error" in result:
        # Distinguish an unavailable observer from an unexercised control.
        direct = scratch / "direct"
        direct.mkdir(mode=0o700)
        witness = _run([binary], direct)
        require(witness.returncode == 0 and not witness.stdout, "probe_execution_failed")
        _witness(witness.stderr)
    result["exercised"] = list(CONTROL)
    result["witness_gap_rejected"] = _reject_witness_gap(witness.stderr)
    if root is not None:
        # Replay the very same observer and exit accounting used on the product.
        sandbox = scratch / "replay"
        sandbox.mkdir(mode=0o700)
        with observer["record"](root, "denial-control", [binary], binary, source, control=True) as command:
            replay = _run(command, sandbox)
        require(replay.returncode == 0 and not replay.stdout, "control_capture_failed")
        result["pids"] = list(_witness(replay.stderr))
        result["cdhash"] = observer["cdhash"](binary)
    return result


def collect_audit(directory, receipt):
    """An isolated control must never count as a production SQLite event."""
    source = receipt.get("source_sha256")
    binary = receipt.get("binary_sha256")
    result = dict(schema_version=SCHEMA, source_sha256=source, binary_sha256=binary)
    if sys.platform != "darwin":
        return dict(result, error="native_macos_required")
    try:
        candidate = Path(directory).resolve() / "control-plane"
        require(candidate.is_file() and not candidate.is_symlink() and digest(candidate) == binary,
                "candidate_digest_mismatch")
        with tempfile.TemporaryDirectory(prefix="execution-audit-") as home:
            scratch = Path(home).resolve()
            signed = _run(["/usr/bin/codesign", "--verify", "--strict", "--all-architectures",
                           "-R=" + REQUIREMENT, candidate], scratch)
            result["product_signature"] = signed.returncode == 0
            tools, sdk = _tools(scratch)
            result["candidate"] = inspect_binary(candidate, tools, scratch)
            result["negative_control"] = _probe(tools, sdk, scratch, root=Path(directory), source=source)
        require(not candidate.is_symlink() and digest(candidate) == binary, "candidate_digest_mismatch")
    except InvalidAudit as error:
        result["error"] = str(error)
    except (OSError, subprocess.SubprocessError, ValueError):
        result["error"] = "native_audit_unavailable"
    return result
