"""Denial control and final evidence binding. The production gate never runs these fixtures as evidence."""
import hashlib
import json
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch


HERE = Path(__file__).resolve().parent
boundary = runpy.run_path(str(HERE / "review-storage-execution-boundary.py"))
audit = boundary["audit"]
gate_fixture = runpy.run_path(str(HERE / "review-storage-execution-boundary-test.py"))["_gate"]


def _write(path, value):
    data = json.dumps(value).encode("ascii")
    path.write_bytes(data)
    return hashlib.sha256(data).hexdigest()


class ArtifactTest(unittest.TestCase):
    @unittest.skipUnless(sys.platform == "darwin", "host Mach-O controls require macOS")
    def test_denial_control_rejects_all_attempts_without_loading_an_engine(self):
        with tempfile.TemporaryDirectory() as home:
            scratch = Path(home).resolve()
            tools, sdk = audit["_tools"](scratch)
            evidence = audit["_probe"](tools, sdk, scratch)
        self.assertEqual(evidence["exercised"],list(audit["CONTROL"]))
        self.assertEqual(evidence["kind"],"denial_only_no_engine_v1")
        self.assertTrue(evidence["witness_gap_rejected"])
        self.assertTrue(evidence["linkage"]["sqlite_linkage_found"])
        for row in evidence["linkage"]["slices"]:
            self.assertFalse(row["sqlite_dylib"])
            self.assertIn("open_v2", row["sqlite_api_names"])
        self.assertNotIn(home, json.dumps(evidence))
        self.assertNotIn("passed", evidence)

    def test_non_native_host_returns_only_unavailable_diagnostic(self):
        with patch.object(sys, "platform", "linux"):
            result = audit["collect_audit"](".", {})
        self.assertEqual(result["error"], "native_macos_required")
        self.assertNotIn("candidate", result)

    def test_hidden_linkage_in_second_architecture_must_be_reported(self):
        arches = type("Listing", (), dict(returncode=0, stdout=b"arm64 x86_64"))()
        symbol = "_inspect_slice"
        with patch.dict(audit["inspect_binary"].__globals__, {
                "_run": lambda *args: arches,
                symbol: lambda _, arch, *rest: {"architecture": arch, "sqlite_dylib": False,
                                               "sqlite_api_names": ["open"] if arch == "x86_64" else []}}):
            result = audit["inspect_binary"](Path("daemon"), Path("tools"), Path("scratch"))
        self.assertEqual([row["architecture"] for row in result["slices"]], ["arm64", "x86_64"])
        self.assertTrue(result["sqlite_linkage_found"])


class ExternalControlTest(unittest.TestCase):
    def setUp(self):
        self.home = Path("/private/probe")

        def process(pid):
            return {"audit_token": {"pid": pid, "pidversion": 4}}

        self.events = []

        def observe(pid, kind, **data):
            self.events.append(dict(process=process(pid), global_seq_num=len(self.events), event={kind: data}))

        target = {"path": "/private/probe/payload"}
        observe(10, "exec", target=process(11))
        observe(11, "exec", target=process(12))
        for name in ("missing", "absent"):
            observe(12, "lookup", source_dir={"path": str(self.home)}, relative_target=name)
        observe(12, "open", file=target)
        observe(12, "write", target=target)
        observe(12, "exit", stat=9)
        observe(11, "open", file=target)
        observe(11, "exit", stat=0)

    def _inspect(self):
        lines = b"\n".join(json.dumps(event).encode() for event in self.events)
        return audit["_calibrate_es"](lines, (11, 12), self.home)

    def test_file_events_bind_both_processes_and_dropped_record_is_rejected(self):
        self.assertEqual(self._inspect(), {
            "file_observations": ["direct_lookup", "failed_connection_lookup", "post_crash_open",
                                  "worker_open", "worker_write"], "injected_gap_rejected": True})

    def test_missing_write_cannot_be_inferred_from_worker_exit(self):
        self.events[5]["event"] = {"close": {}}
        self.assertNotIn("worker_write", self._inspect()["file_observations"])

    def test_pid_reuse_invalidates_worker_observation(self):
        self.events[4]["process"]["audit_token"]["pidversion"] = 5
        with self.assertRaisesRegex(audit["InvalidAudit"], "^es_identity_mismatch$"):
            self._inspect()

    def test_lost_middle_record_is_rejected_before_replay(self):
        del self.events[5]
        summary = audit["_sequence_summary"](b"\n".join(json.dumps(e).encode() for e in self.events))
        self.assertEqual((summary["missing_in_range"], summary["discontinuities"]), (1, 1))
        with self.assertRaisesRegex(audit["InvalidAudit"], "^es_sequence_gap$"):
            self._inspect()

    def test_missing_terminal_event_is_incomplete_even_with_contiguous_sequence(self):
        self.events.pop()
        with self.assertRaisesRegex(audit["InvalidAudit"], "^es_lifecycle_missing$"):
            self._inspect()

    def test_normal_worker_exit_is_not_a_crash(self):
        self.events[6]["event"]["exit"]["stat"] = 0
        with self.assertRaisesRegex(audit["InvalidAudit"], "^es_exit_mismatch$"):
            self._inspect()



if __name__=="__main__":
    unittest.main()
