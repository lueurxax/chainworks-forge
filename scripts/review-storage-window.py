"""Keep measured workloads serial while bounded, supervised ES writers finish."""
from contextlib import contextmanager
import hashlib
import math
import os
import re
from pathlib import Path
import runpy
import subprocess
import sys
import time

# Includes the current workload. Only compression and trace delivery for
# already reaped deployments can outlive their workload.
CAPACITY = 2


def host_slot(cpus):
    """Wait only before creating the next isolated server, never inside a workload."""
    samples = []
    while True:
        load = os.getloadavg()[0]
        if not math.isfinite(load) or load < 0 or not cpus:
            raise ValueError("invalid host load")
        samples.append(dict(observed_ns=time.monotonic_ns(), load_1m=load))
        if load < cpus:
            return samples
        time.sleep(5)


def verify_slot(samples, cpus):
    if not samples or not cpus:
        raise ValueError("missing server admission")
    previous = 0
    for i, row in enumerate(samples):
        load = row["load_1m"]
        if (not math.isfinite(load) or load < 0 or (load < cpus) != (i == len(samples)-1)
                or not previous < row["observed_ns"]):
            raise ValueError("changed server admission")
        previous = row["observed_ns"]


def runtime_events(path):
    """Retain line numbers, including background failures with successful RPCs."""
    if path.is_symlink() or not path.is_file():
        raise ValueError("missing daemon evidence")
    raw = path.read_bytes()
    signals, blocking, rollups = [], [], []
    for line, text in enumerate(raw.splitlines(), 1):
        if not any(key in text for key in (b"SIGTERM received", b"ERROR", b"timed out",
                                            b"rollup failed", b"deadline expired")):
            continue
        text = re.sub(rb"\x1b\[[\d;]*m", b"", text)
        if b" INFO control_plane: SIGTERM received" in text:
            signals.append(line)
        if b"storage write-pressure rollup failed" in text:
            rollups.append(line)
        if b"timed out" in text or b"deadline expired" in text:
            blocking.append(line)
        elif b" ERROR " in text:
            blocking.append(line)
    if len(signals) != 3:
        raise ValueError("missing or ambiguous daemon stop")
    return dict(daemon_sha256=hashlib.sha256(raw).hexdigest(), stops=signals,
                blocking=blocking, rollup_warnings=rollups)


def finish(home, trial, binary, rules):
    marker = home / "workload-done.json"
    pending = home / ".workload-done"
    rules["seal"](pending, dict(trial=trial["trial"], name=home.name,
                              binary_sha256=rules["digest"](binary),
                              window_sha256=rules["digest"](home / "window.json"),
                              end_ns=time.monotonic_ns()))
    os.link(pending, marker)
    pending.unlink()


def verify_marker(home, stamp, rules):
    marker = home / "workload-done.json"
    proof = rules["read"](marker)
    if (proof != {key: stamp[key] for key in ("trial", "name", "binary_sha256", "window_sha256", "end_ns")}
            or rules["digest"](marker) != stamp["workload_sha256"]):
        raise ValueError(f"{home.name}: changed workload marker")


@contextmanager
def drains():
    """Each child owns its own synchronous process supervisor and signal handlers.

    Keep the inherited session and every ancestor registry. On cancellation,
    let each supervisor finish draining its own verified tree.
    """
    pending = []

    def reap(wait=False):
        for name, child in list(pending):
            status = child.wait() if wait else child.poll()
            if status is not None:
                pending.remove((name, child))
                if status:
                    raise RuntimeError(f"{name}: observer supervisor failed ({status})")
                if wait:
                    break

    def record(command, log, *, observe):
        root, tag, binary, source = observe
        marker = log.with_suffix("") / "workload-done.json"
        if marker.exists() or marker.is_symlink():
            raise ValueError("reused measurement")
        reap()
        while len(pending) >= CAPACITY:
            reap(wait=True)
        with log.with_suffix(".supervisor.log").open("xb") as stream:
            start = time.monotonic_ns()
            child = subprocess.Popen([sys.executable, __file__, root, tag, binary, source,
                                      log, *command], stdout=stream, stderr=subprocess.STDOUT)
        pending.append((tag, child))
        while not marker.is_file():
            reap()
            if child.returncode is not None and not marker.is_file():
                raise RuntimeError(f"{tag}: missing workload marker")
            time.sleep(.05)
        return start

    try:
        yield record
        while pending:
            reap(wait=True)
    finally:
        for _, proc in pending:
            if proc.poll() is None:
                proc.terminate()
        for _, proc in pending:
            proc.wait()


if __name__ == "__main__":
    root, tag, binary, source, log, *command = sys.argv[1:]
    gate = runpy.run_path(str(Path(__file__).with_name("review-storage-gate.py")))
    gate["run"](command, Path(log), timeout=3600, observe=(Path(root),tag,Path(binary),source))
