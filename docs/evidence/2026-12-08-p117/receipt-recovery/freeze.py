"""Verify the previous registration, then freeze a new endpoint-identical comparison."""
import argparse
import os
import shutil
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
PRIOR = HERE.parent / "native-cutover"
BASELINE = PRIOR / "candidate-d7752e27b912"
sys.path.insert(0, str(PRIOR))
from common import REPO, digest_file, read, write
from register import register


def main(args):
    baseline = read(BASELINE / "registration.json")
    for line in (BASELINE / "SHA256SUMS").read_text().splitlines():
        expected, name = line.split("  ", 1)
        if digest_file(BASELINE / name) != expected:
            raise RuntimeError("baseline changed: " + name)
    if any(digest_file(args.archives / name) != value for name, value in baseline["archive_sha256"].items()):
        raise ValueError("archive inputs differ from previous study")
    frozen = Path(tempfile.mkdtemp(prefix="p117-receiver-bin-", dir="/private/tmp")) / "control-plane"
    shutil.copyfile(args.binary, frozen)
    os.chmod(frozen, 0o500)
    digest = digest_file(frozen)
    dest = HERE / ("candidate-" + digest[:12])
    dest.mkdir()
    (dest / "control-one").mkdir()
    register(frozen, args.archives, dest / "registration.json")
    registered = read(dest / "registration.json")
    scripts = {str(f.relative_to(REPO)): digest_file(f) for f in
               (HERE / "protocol.md", HERE / "archived_trials.py", HERE / "receiver_trial.py",
                HERE / "timed_trials.py", HERE / "compare.py", HERE / "legacy_receipt.py",
                Path(__file__).resolve())}
    expected_sources = dict(baseline["source_sha256"])
    # These two supplementary observations carry the exact post-registration
    # driver digests in their signed-off raw results (native-cutover/README.md).
    for driver, raw in (("release_suffix.py", "release-suffix.json"), ("release_reconciliation.py", "release-reconciliation.json")):
        expected_sources[str((PRIOR / driver).relative_to(REPO))] = read(BASELINE / raw)["scenario_sha256"]
    for key, expected in expected_sources.items():
        assert registered["source_sha256"][key] == expected, key
    for name in ("pairs", "runs_per_window", "initial_acp_pids", "bundles_per_arm", "per_command_per_window",
                 "offered_operator_interval_ms", "held_reader_s", "thresholds", "percentile", "archive_sha256"):
        assert registered[name] == baseline[name], name
    write(dest / "recovery-registration.json", {"binary": str(frozen), "binary_sha256": digest,
          "previous_binary_sha256": baseline["binary_sha256"], "previous_results_sha256sums": digest_file(BASELINE / "SHA256SUMS"),
          "previous_accepted_git_fault_sha256": digest_file(BASELINE / "release-crash.json"),
          "supplemental_inputs_sha256": scripts, "registration_sha256": digest_file(dest / "registration.json")})
    print(frozen, flush=True)
    print(dest, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--archives", required=True, type=Path)
    main(parser.parse_args())
