"""Reproduce E4 on both prototype transports with an independent, non-deduplicating recipient."""

import argparse
import json
import os
from pathlib import Path
import signal
import sqlite3
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "replay"))
from archive_fixtures import load
from transport import ApiClient, FileClient, Missing, compact, sha


def invoke(role, args, data=None, expected=0):
    child = subprocess.run([sys.executable, "-B", __file__, role, *map(str, args)],
                           input=compact(data) if data is not None else None, capture_output=True, timeout=30)
    if child.returncode != expected:
        raise RuntimeError(f"{role} exit {child.returncode}: {child.stderr.decode()[-1500:]}")
    return json.loads(child.stdout) if child.stdout else None


def output(value):
    sys.stdout.buffer.write(compact(value) + b"\n")


def recipient(db_path, operation):
    request = json.load(sys.stdin)
    with sqlite3.connect(db_path) as db:
        db.execute("PRAGMA synchronous=FULL")
        db.execute("CREATE TABLE IF NOT EXISTS effects(id INTEGER PRIMARY KEY, event_key TEXT, document BLOB)")
        if operation in ("send", "send-drop-ack"):
            # Every real send has an independently observable effect, even if a key repeats.
            raw = compact(request)
            row = db.execute("INSERT INTO effects(event_key,document) VALUES(?,?)", (request["key"], raw))
            receipt = {"id": row.lastrowid, "sha256": sha(raw)}
            db.commit()
            if operation == "send":
                output(receipt)
            return
        if operation == "unavailable":
            output({"status": "unknown"})
            return
        rows = list(db.execute("SELECT id,document FROM effects WHERE event_key=? ORDER BY id", (request["key"],)))
        if operation == "audit":
            output([{"id": i, "record": json.loads(raw)} for i, raw in rows])
        elif operation == "lookup":
            output({"status": "confirmed", "receipt": {"id": rows[0][0], "sha256": sha(rows[0][1])}}
                   if len(rows) == 1 else {"status": "unknown"})


def client(arm, root):
    return FileClient(root / "files") if arm == "file" else ApiClient(root / "api.sqlite")


def worker(root, arm, scope, state):
    with client(arm, root) as store:
        decision = json.loads(store.get(scope, "approval", 1))
        pinned = store.get(scope, "proposal", decision["proposal_version"])
        presented = store.get(scope, "presentation", decision["presentation_version"])
        assert sha(pinned) == decision["proposal_sha256"] and sha(presented) == decision["presentation_sha256"]
        event = {"key": scope + "/" + decision["kind"], "proposal_sha256": sha(pinned),
                 "presentation_sha256": sha(presented), "base": decision["base"], "target": decision["target"]}
        recipient_db = root / "external.sqlite"
        try:
            done = store.get(scope, "outcome")
        except Missing:
            done = None
        if done:
            output(json.loads(done))
            return
        if "intent" in store.list_keys(scope):
            assert store.get(scope, "intent") == compact(event)
            reply = invoke("recipient", [recipient_db, "unavailable" if state == "unknown" else "lookup"], event)
            outcome = ({"status": "delivered", **reply["receipt"]} if reply["status"] == "confirmed"
                       else {"status": "held_for_reconciliation"})
        else:
            store.put(scope, "intent", 0, "intent", compact(event))
            reply = invoke("recipient", [recipient_db, "send-drop-ack" if state == "crash" else "send"], event)
            if state == "crash":
                assert reply is None
                os.kill(os.getpid(), signal.SIGKILL)
            outcome = {"status": "delivered", **reply}
        store.put(scope, "outcome", 0, "settle", compact(outcome))
        output(outcome)


def git_fixture(path):
    path.mkdir()
    def git(*args):
        return subprocess.check_output(["git", "-c", "user.name=P117", "-c", "user.email=p117@example.invalid",
                                        "-c", "commit.gpgSign=false", "-C", str(path), *args],
                                       env={**os.environ, "GIT_AUTHOR_DATE": "2026-12-08T00:00:00Z",
                                            "GIT_COMMITTER_DATE": "2026-12-08T00:00:00Z"}).decode().strip()
    git("init", "--quiet")
    git("commit", "--allow-empty", "--quiet", "-m", "E4 base")
    base = git("rev-parse", "HEAD")
    git("commit", "--allow-empty", "--quiet", "-m", "E4 target")
    return base, git("rev-parse", "HEAD")


def run(archives, dest):
    manifest, cases = load(archives, HERE.parents[1] / "2026-12-07-agent-data/measurements.json")
    rows = []
    with tempfile.TemporaryDirectory(prefix="forge-p117-receiver-") as tmp:
        root = Path(tmp)
        base, target = git_fixture(root / "fixture")
        for case, sources in cases.items():
            pinned = sources["accepted"]["proposal_current"]
            original = sources["frozen"]["proposal_current"]
            assert sha(pinned) != sha(original)
            for kind in ("publish", "upload"):
                for scenario in ("baseline", "lost_ack", "unknown"):
                    scope = "/".join([manifest["cases"][case]["run_id"], case, kind, scenario])
                    for arm in ("file", "api"):
                        store_dir = root / arm
                        store_dir.mkdir(exist_ok=True)
                        # The recipient belongs to each arm independently.
                        with client(arm, store_dir) as store:
                            store.put(scope, "proposal", 0, "base", original)
                            version = store.put(scope, "proposal", 1, "approved-proposal", pinned)
                            presentation = compact({"title": json.loads(pinned)["title"], "digest": sha(pinned)})
                            store.put(scope, "presentation", 0, "present", presentation)
                            approval = {"proposal_version": version["version"], "proposal_sha256": sha(pinned),
                                        "presentation_version": 1, "presentation_sha256": sha(presentation),
                                        "kind": kind, "base": base, "target": target}
                            store.put(scope, "approval", 0, "decision", compact(approval))
                        # A distinct current version exists when a fresh executor starts after approval.
                        with client(arm, store_dir) as store:
                            later = json.loads(pinned)
                            later["proposal_revision_id"] += "-later-fixture"
                            current = store.put(scope, "proposal", 2, "advance", compact(later))
                            assert current["sha256"] != version["sha256"]
                        if scenario != "baseline":
                            invoke("worker", [store_dir, arm, scope, "crash"], expected=-signal.SIGKILL)
                            with client(arm, store_dir) as store:
                                assert "intent" in store.list_keys(scope) and "outcome" not in store.list_keys(scope)
                        state = "unknown" if scenario == "unknown" else "normal"
                        result = invoke("worker", [store_dir, arm, scope, state])
                        assert result == invoke("worker", [store_dir, arm, scope, state])
                        effects = invoke("recipient", [store_dir / "external.sqlite", "audit"], {"key": scope + "/" + kind})
                        assert len(effects) == 1
                        actual = effects[0]["record"]
                        assert all(actual[k] == approval[k] for k in ("proposal_sha256","presentation_sha256","base","target"))
                        if scenario == "unknown":
                            assert result == {"status": "held_for_reconciliation"}
                        else:
                            assert result == {"status": "delivered", "id": effects[0]["id"], "sha256": sha(compact(actual))}
                        rows.append({"case": case, "scope": scope, "kind": kind, "scenario": scenario, "arm": arm,
                                     "approved_sha256": version["sha256"], "current_sha256": current["sha256"],
                                     "presentation_sha256": approval["presentation_sha256"], "outcome": result,
                                     "external_effects": len(effects), "worker_killed_after_effect": scenario != "baseline"})
    assert len(rows) == 48
    for a,b in zip(rows[::2], rows[1::2]):
        assert a["arm"] == "file" and b["arm"] == "api"
        assert {k:v for k,v in a.items() if k != "arm"} == {k:v for k,v in b.items() if k != "arm"}
    dest.write_text(json.dumps({"base": base, "target": target, "cases": rows,
                                "sources": manifest["archives"]}, indent=2, ensure_ascii=False) + "\n")


if __name__ == "__main__":
    role, *args = sys.argv[1:]
    if role == "recipient":
        recipient(Path(args[0]), args[1])
    elif role == "worker":
        worker(Path(args[0]), *args[1:])
    elif role == "run":
        parser = argparse.ArgumentParser(description=__doc__)
        parser.add_argument("--archives", type=Path, required=True)
        parser.add_argument("--out", type=Path, default=HERE / "results.json")
        opts = parser.parse_args(args)
        run(opts.archives, opts.out)
