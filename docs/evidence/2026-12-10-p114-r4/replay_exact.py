"""Reconcile actual persisted native provider responses on archived send-fence clones."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess

TEST = "p114_replay_exact_recorded_provider_outcome"


def sha(data):
    return hashlib.sha256(data).hexdigest()


def read(path):
    return json.loads(path.read_bytes())


def original_outcome(source_db, grant_id):
    with sqlite3.connect(source_db.as_uri() + "?mode=ro", uri=True) as db:
        return db.execute("""
            SELECT d.result_json,d.reconciliation_outcome,r.output_hashes_json
            FROM workflow_proposal_draft_dispatches d
            JOIN workflow_proposal_draft_grants g ON g.grant_id=d.grant_id
            JOIN workflow_proposal_draft_revisions r
              ON r.draft_revision_id=COALESCE(g.used_by_revision_id,g.parent_revision_id)
            WHERE d.grant_id=?
        """,(grant_id,)).fetchone()


def replay(work,binary):
    reports, expected = [], 0
    binary_sha256 = sha(binary.read_bytes())
    for wire in sorted(work.glob("trials/*/substantive_targeted/native")):
        source_db = next(wire.glob("native-*/control-plane.db"))
        sends = sorted(wire.glob("send-*.json"))
        expected += len(sends)
        for send in sends:
            number = send.stem.split("-")[-1]
            fence = wire / f"send-fence-{number}"
            pin = read(fence / "snapshot.json")
            if sha(send.read_bytes()) != pin["unchanged_send_sha256"]:
                raise RuntimeError("native provider request changed since send reservation")
            original_fence_db = fence / "control-plane.db"
            if sha(original_fence_db.read_bytes()) != pin["snapshot_database_sha256"]:
                raise RuntimeError("snapshot database changed")
            provider_result,outcome,hashes = original_outcome(source_db,pin["grant_id"])
            clone = wire / f"exact-replay-{number}-{binary_sha256[:12]}"
            shutil.copytree(fence,clone)
            request, receipt = clone / "replay-request.json", clone / "replay-response.json"
            request.write_text(json.dumps({
                "database":str(clone / "control-plane.db"),
                "database_sha256":pin["snapshot_database_sha256"],
                "grant_id":pin["grant_id"],
                "provider_result":provider_result,
                "provider_result_sha256":sha(provider_result.encode()) if provider_result is not None else None,
                "reconciliation_outcome":outcome,"expected_output_hashes":json.loads(hashes),
            },ensure_ascii=False)+"\n")
            env = dict(os.environ, RUST_MIN_STACK="8388608", CHAINWORKS_P114_EXACT_REPLAY_REQUEST=str(request),
                       CHAINWORKS_P114_EXACT_REPLAY_RESPONSE=str(receipt))
            with (clone / "replay.log").open("xb") as log:
                subprocess.run([str(binary),"--ignored","--exact",TEST,"--nocapture"],check=True,
                               stdout=log,stderr=subprocess.STDOUT,env=env,timeout=240)
            result = read(receipt)
            reports.append({"case":wire.parts[-3],"send":int(number),
                            "provider_request_sha256":pin["unchanged_send_sha256"],
                            "replay_receipt_sha256":sha(receipt.read_bytes()),**result})
            print("REPLAY",wire.parts[-3],number,outcome,flush=True)
    if not expected or len(reports) != expected:
        raise RuntimeError("no complete archived exact-response replay set")
    summary = {"schema_version":1,"test":TEST,"current_binary_sha256":binary_sha256,
               "replayed_native_sends":len(reports),"inference_calls":0,"receipts":reports}
    (work / f"exact-replay-summary-{binary_sha256[:12]}.json").write_text(json.dumps(summary,indent=2)+"\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",required=True,type=Path)
    parser.add_argument("--work",required=True,type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    replay(args.work.resolve(),args.binary.resolve())


if __name__ == "__main__":
    main()
