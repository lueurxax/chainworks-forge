"""Reproduce the registered functional matrix with the prior immutable trial drivers."""
import argparse
import concurrent.futures
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
PRIOR = HERE.parent / "native-cutover"
sys.path.insert(0, str(PRIOR))
from common import digest_file, write


def main(args):
    dest = args.out.resolve()
    dest.mkdir(parents=True, exist_ok=True)
    binary = args.binary.resolve()
    archives = args.archives.resolve()
    registration = json.loads((dest / "registration.json").read_text())
    assert digest_file(binary) == registration["binary_sha256"]
    cases = {}
    audit = []

    def archived(name, scenario, *options):
        cases[name] = [PRIOR / "archive.py", "--archives", archives, "--scenario", scenario,
                       "--timeout", "1000", *options]
        if scenario != "clean":
            audit.append(dest / (name + ".json"))

    archived("stock-p070-r14", "full", "--cases", "p070-r14")
    archived("stock-p106-r5-workspace-at-start", "full", "--cases", "p106-r5", "--p106-workspace-at-start")
    archived("stock-p106-r5-workspace-retry", "full", "--cases", "p106-r5", "--p106-workspace-retry")
    archived("clean", "clean")
    archived("reject", "reject", "--cases", "p070-r14", "p106-r5")
    archived("p070-r4-fast", "clean", "--cases", "p070-r4", "--fast-p070-r4")
    for history in ("p070-r14", "p106-r5"):
        for mode in ("files", "api"):
            archived(f"crash-{history}-{mode}", "crash", "--cases", history, "--modes", mode)
        archived(f"lost-approval-{history}-files", "approval-crash", "--cases", history, "--modes", "files")
    for name in ("db3", "race", "stale"):
        cases[name] = [PRIOR / (name + ".py")]
    cases["release-suffix"] = [PRIOR / "release_suffix.py"]
    cases["p070-r4-repair-retry"] = [PRIOR / "p070_r4_repair_retry.py", "--archives", archives]
    cases["e1-bounded-filesystem"] = [PRIOR / "observer/run.py", "--sha256", registration["binary_sha256"]]
    cases["legacy-receiver-probe"] = [PRIOR / "release_reconciliation.py", "--crash",
                                      PRIOR / "candidate-d7752e27b912/release-crash.json"]
    cases["legacy-settled-readback"] = [HERE / "legacy_receipt.py"]

    def run(name):
        output = dest / (name + ".json")
        if output.exists():
            raise FileExistsError(output)
        cmd = [sys.executable, "-B", *cases[name], "--binary", binary, "--out", output]
        print(f"START {name}", flush=True)
        with (args.logs / (name + ".log")).open("x") as stream:
            process = subprocess.run(cmd, stdout=stream, stderr=subprocess.STDOUT)
        data = json.loads(output.read_text()) if output.exists() else {}
        failed = process.returncode or data.get("errors") or data.get("error")
        print(f"END {name}: {'FAIL' if failed else 'ok'}", flush=True)
        return {"exit": process.returncode, "errors": data.get("errors") or data.get("error"),
                "sha256": digest_file(output) if output.is_file() else None}

    args.logs.mkdir(parents=True, exist_ok=True)
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        futures = {pool.submit(run, name): name for name in cases}
        results = {futures[f]: f.result() for f in concurrent.futures.as_completed(futures)}
    write(dest / "functional-replays.json", results)
    if any(v["exit"] or v["errors"] for v in results.values()):
        raise SystemExit("inspect failed runs in functional-replays.json")

    def verify(*options):
        subprocess.run([sys.executable, "-B", *options], check=True)

    for name, output in (("clean", "archive-comparison"), ("p070-r4-fast", "p070-r4-fast-comparison")):
        verify(PRIOR / "archive_checks.py", dest / (name + ".json"), dest / (output + ".json"))
    verify(PRIOR / "archive_audit.py", "--output", dest / "archive-audit.json", *audit)
    verify(PRIOR / "verify_archives.py", dest)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("binary", "archives", "out", "logs"):
        parser.add_argument("--" + arg, required=True, type=Path)
    main(parser.parse_args())
