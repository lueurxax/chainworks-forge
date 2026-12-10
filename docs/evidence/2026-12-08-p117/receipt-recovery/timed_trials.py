"""Repeat the original six load windows, the light control and their independent checks."""
import argparse
import datetime
import os
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
PRIOR = HERE.parent / "native-cutover"
sys.path.insert(0, str(PRIOR))
from common import digest_file, read, write


def main(args):
    dest = args.out.resolve()
    registered = read(dest / "recovery-registration.json")
    binary = Path(registered["binary"])
    assert digest_file(binary) == registered["binary_sha256"]
    assert read(dest / "archive-verification.json")["binary_sha256"] == registered["binary_sha256"]
    recovered = read(dest / "receiver-recovery.json")
    assert recovered["binary_sha256"] == registered["binary_sha256"] and all(recovered["checks"].values())
    assert all(v["exit"] == 0 and not v["errors"] for v in read(dest / "functional-replays.json").values())
    readiness = dest / "load-readiness.json"
    if not readiness.exists():
        active = subprocess.run(["pgrep", "-f", "-x", str(binary)], capture_output=True, text=True)
        assert active.returncode == 1 and not active.stdout.strip(), "functional daemon is still running"
        write(readiness, {"utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
              "binary_sha256": registered["binary_sha256"], "active_daemons_at_exact_binary_path": 0,
              "load_average_at_readiness": os.getloadavg(), "prerequisites": {
                  name: digest_file(dest / name) for name in
                  ("archive-verification.json", "functional-replays.json", "receiver-recovery.json")}})

    def run(script, *options):
        subprocess.run([sys.executable, "-B", PRIOR / script, *options], check=True)

    for subdir, order, tier in ((dest, "AF,FA,AF", "10"), (dest / "control-one", "FA", "1")):
        run("load.py", "--binary", binary, "--archive", args.archive, "--out", subdir,
            "--modes", order, "--tier", tier, "--waves", "4", "--commands", "20", "--resume")
        flags = ["--single-run"] if tier == "1" else []
        run("summarize.py", subdir, *flags)
    run("verify_load.py", dest, "--archive", args.archive)
    run("legacy_control.py", "--binary", binary, "--out", dest / "legacy-no-writer.json")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--archive", type=Path, required=True)
    main(parser.parse_args())
