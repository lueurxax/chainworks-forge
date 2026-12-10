"""Run independent P117 route and recovery checks on the two original histories."""
import argparse
import concurrent.futures
import re
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from stock_route import CASES, CATALOG, GATE, HERE, PRESET, PRIOR
from common import digest_file, read, write


def capture_host_observations(dest):
    observations = {}
    for case in CASES:
        run = read(dest / ("stock-" + case + ".json"))
        root = Path(run["private_root"])
        lines = (root / "daemon.log").read_text(errors="replace").splitlines()
        reasons = []
        for line in lines:
            if "Headless Xcode admission held" in line:
                plain = re.sub(r"\x1b\[[0-9;]*m", "", line)
                reason = re.search(r"\breason=(\w+)", plain)
                if reason:
                    reasons.append(reason.group(1))
        with sqlite3.connect((root / "control-plane.db").as_uri() + "?mode=ro", uri=True) as db:
            counts = dict(db.execute("SELECT status,count(*) FROM work_items WHERE run_id=? GROUP BY status",
                                     (run["run_id"],)))
            gate_id = run["approvals"][GATE]["request"]["approval_id"]
            decisions = [r[0] for r in db.execute("SELECT decision FROM approvals WHERE run_id=? AND id=?",
                                                  (run["run_id"], gate_id))]
        observations[case] = {"run_id": run["run_id"], "xcode_admission_at_startups": reasons,
                              "work_items_by_status_after_observation": counts, "initial_gate_decisions": decisions}
    write(dest / "host-admission.json", observations)


def main(args):
    dest = args.out.resolve()
    dest.mkdir(parents=True, exist_ok=True)
    if args.after_load:
        deadline = time.monotonic() + 4200
        while not args.after_load.is_file():
            if time.monotonic() >= deadline:
                raise TimeoutError("load summary did not appear")
            time.sleep(2)
        assert read(args.after_load)["accepted_commands"] == 240
    expected = read(PRIOR.parent / "receipt-recovery/candidate-28e0660b08a6/registration.json")
    assert digest_file(args.binary) == expected["binary_sha256"]
    assert {name: digest_file(args.archives / name) for name in expected["archive_sha256"]} == expected["archive_sha256"]
    cases = {"stock-" + c: [HERE / "stock_route.py", "--case", c, "--archives", args.archives] for c in CASES}
    for c in ("p070-r14", "p106-r5"):
        cases["writer-crash-" + c] = [PRIOR / "archive.py", "--scenario", "crash", "--cases", c,
            "--modes", "api", "--archives", args.archives, "--timeout", "240"]
    cases["connect"] = [HERE / "connect_probe.py"]
    cases["git-recovery"] = [PRIOR.parent / "receipt-recovery/receiver_trial.py"]
    logs = Path(tempfile.mkdtemp(prefix="p117-stock-logs-", dir="/private/tmp"))
    print("Private logs:", logs, flush=True)
    def run(name):
        output = dest / (name + ".json")
        if output.exists():
            raise FileExistsError(output)
        start = time.time()
        with (logs / (name + ".log")).open("w") as stream:
            p = subprocess.run([sys.executable, "-B", *cases[name], "--binary", args.binary, "--out", output],
                               stdout=stream, stderr=subprocess.STDOUT)
        print(name, p.returncode, flush=True)
        return {"exit": p.returncode, "duration_seconds": round(time.time() - start, 3),
                "sha256": digest_file(output) if output.is_file() else None}
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        futures = {pool.submit(run, name): name for name in cases}
        results = {futures[f]: f.result() for f in concurrent.futures.as_completed(futures)}
    write(dest / "verification.json", {"binary_sha256": expected["binary_sha256"], "archive_sha256": expected["archive_sha256"],
          "preset_sha256": digest_file(PRESET), "catalog_sha256": digest_file(CATALOG), "results": results})
    if any(v["exit"] for v in results.values()):
        raise SystemExit("inspect private logs and recorded outcomes")
    capture_host_observations(dest)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "archives", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    parser.add_argument("--after-load", type=Path)
    main(parser.parse_args())
