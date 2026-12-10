"""Replay the frozen ten-run P117 workload and independently check each observation."""
import argparse
import datetime
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
PRIOR = HERE.parent / "2026-12-08-p117"
DRIVERS = PRIOR / "native-cutover"
sys.path.insert(0, str(DRIVERS))
from common import REPO, digest_file, read, write
# common also loads the older DB fixture; select the paired-window verifier.
sys.path.insert(0, str(DRIVERS))
from load import sources
from register import source_manifest
from summarize import summarize
from verify_load import expected_workload, inspect


def main(args):
    baseline = read(PRIOR / "receipt-recovery/candidate-28e0660b08a6/registration.json")
    binary = args.binary.resolve()
    archives = {name: digest_file(args.archives / name) for name in baseline["archive_sha256"]}
    assert archives == baseline["archive_sha256"]
    assert digest_file(binary) == baseline["binary_sha256"]
    assert source_manifest() == baseline["control_plane_source_manifest"]
    args.out.mkdir(parents=True, exist_ok=True)
    registration = args.out / "registration.json"
    settings = {
        "archive_sha256": archives, "binary_sha256": baseline["binary_sha256"],
        "source_manifest": baseline["control_plane_source_manifest"],
        "workflow_sha256": digest_file(REPO / "examples/workflows/full-mvp-live.yaml"),
        "driver_sha256": digest_file(DRIVERS / "load.py"), "order": ["AF", "FA", "AF"],
        "runs": 10, "agents": 20, "commands_per_kind_per_window": 20, "waves": 4,
        "percentile": "nearest rank for each command in each window",
        "wal": "main SQLite WAL sampled during the window, peak and increase over first sample",
    }
    if registration.exists():
        assert read(registration)["settings"] == settings
    else:
        write(registration, {"utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
                             "settings": settings})
    archive = args.archives / "forge-refinement-replay-2026-12-07.zip"
    subprocess.run([sys.executable, "-B", DRIVERS / "load.py", "--binary", binary,
                    "--archive", archive, "--out", args.out, "--modes", "AF,FA,AF",
                    "--tier", "10", "--waves", "4", "--commands", "20", "--resume"], check=True)
    expected, workload = expected_workload(sources(archive), 10)
    checked = {}
    for repetition, order in enumerate(settings["order"], 1):
        for arm in order:
            path = args.out / f"load-{repetition}-{arm}.json"
            raw = read(path)
            assert raw["binary_sha256"] == settings["binary_sha256"]
            checked[path.name] = {"sha256": digest_file(path), **inspect(raw, expected, workload)}
    write(args.out / "verification.json", checked)
    write(args.out / "summary.json", summarize(args.out))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("binary", "archives", "out"):
        parser.add_argument("--" + name, required=True, type=Path)
    main(parser.parse_args())
