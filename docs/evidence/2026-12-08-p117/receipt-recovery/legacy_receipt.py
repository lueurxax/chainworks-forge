"""Re-read the previously issued successful Git receipt with the updated native daemon."""
import argparse
import json
import shutil
import sqlite3
import sys
from pathlib import Path

PRIOR = Path(__file__).resolve().parent.parent / "native-cutover"
sys.path.insert(0, str(PRIOR))
from common import Lab, digest_file, read, resources, sha, write


def main(args):
    baseline = PRIOR / "candidate-d7752e27b912/release-suffix.json"
    previous = read(baseline)
    original = previous["arms"]["api"]
    expected = original["git_push_reconciliation"]["receipt"]
    source = Path(original["fixture_root"]).resolve() / "control-plane.db"
    assert source.is_file() and source.parent.parent == Path("/private/tmp")
    lab = Lab(args.binary.resolve())
    try:
        with sqlite3.connect(source.as_uri() + "?mode=ro", uri=True) as reader, sqlite3.connect(lab.database) as target:
            reader.backup(target)
        objects = source.with_name(source.name + ".workflow-objects")
        if objects.exists():
            shutil.copytree(objects, lab.database.with_name(lab.database.name + ".workflow-objects"))
        lab.start()
        observed = lab.client.call("effects.reconcile", {"effect_id": expected["effect_id"]})
        record = resources(lab.client, expected["resource"])
        commit = json.loads(record["content"])["commit_sha"]
        assert observed["readback_source"] == "verified_workflow_receipt"
        assert observed["report_details"]["receipt"] == expected
        assert sha(record["content"].encode()) == record["sha256"] == expected["sha256"]
        assert record["generation"] == expected["generation"] and commit == original["receiver_commit"]
        write(args.out, {"run_id": original["run_id"], "baseline_sha256": digest_file(baseline),
              "previous_binary_sha256": previous["binary_sha256"], "binary_sha256": digest_file(lab.binary),
              "probe_sha256": digest_file(Path(__file__)), "previous_receipt": expected,
              "current_receipt": observed["report_details"]["receipt"], "rehash": record["sha256"], "commit": commit})
    finally:
        lab.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    main(parser.parse_args())
