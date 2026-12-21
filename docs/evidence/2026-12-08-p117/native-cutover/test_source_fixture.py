"""Private fixture isolation and relay tests, independent of provider credentials."""
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import peer as fixture_peer


class ProjectionTests(unittest.TestCase):
    def setUp(self):
        self.assertIsNotNone(importlib.util.find_spec("source_fixture"), "private projection is missing")
        import source_fixture
        self.api = source_fixture
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        (self.root / "payloads").mkdir()
        self.state = self.root / "state"
        self.state.mkdir()
        self.events = self.root / "events"
        self.events.mkdir()
        self.fd = os.open(self.state, os.O_RDONLY | os.O_DIRECTORY)
        self.addCleanup(os.close, self.fd)
        self.binding = {"run_id":"run", "stage_id":"wave", "stage_execution_id":"stage",
                        "agent_execution_id":"execution", "expected_generation":2,
                        "task_name":"alpha", "outputs":["review"]}
        self.body = "точные байты\n"
        self.digest = hashlib.sha256(self.body.encode()).hexdigest()
        (self.root / "payloads" / self.digest).write_bytes(self.body.encode())
        self.plan = {"mode":"api", "stages":{"wave":{"tasks":{
            "alpha":{"submit":True, "release_offset":1.35, "outputs":{"review":self.digest}},
            "beta":{"outputs":{"foreign":"not-readable"}}}}, "other":{"secret":"unrelated"}},
            "workspace_evidence":{"protected":"never"}}
        self.wire = {"type":"finish", "scope_id":"scope", "sequence":1, "pid":os.getpid(),
            "provider":"codex","mono":123.375, "label":"case", "stage":"wave", "task":"alpha", "mode":"api",
            **{k:self.binding[k] for k in ("run_id", "stage_execution_id", "agent_execution_id")}}
        self.raw = json.dumps(self.wire, ensure_ascii=False, indent=1).encode()

    def project(self):
        return self.api.project(self.root, self.plan, "case", "scope", self.binding, "codex")

    def test_host_expected_role_uses_canonical_acp_provider(self):
        from common import generic_catalog
        catalog = json.loads(generic_catalog({"out":".json"},profiles={"alpha":"codex_writer_high","beta":"fixture_claude"}))
        workflow = {"states":{"publish":{"run":{"parallel":[{"agent":"alpha","task":"contribute"},
                                                          {"agent":"beta","task":"validate"}]}}}}
        self.assertEqual(self.api.expected_task_providers(workflow,catalog),
                         {("publish","contribute"):("alpha","codex"),("publish","validate"):("beta","claude")})

    def test_provider_matching_execution_facts_must_still_match_registered_role(self):
        relay = self.api.Relay(None)
        relay.plans["idea"] = ("case",self.plan,{("wave","alpha"):("alpha","codex")})
        keys = {"run_id":"run","idea_id":"idea","stage_execution_id":"stage","agent_execution_id":"aid",
                "work_item_id":"work","generation":0}
        facts = {**keys,"stage_id":"wave","task_name":"alpha","agent_id":"alpha","provider":"claude"}
        row = {**keys,"scope_id":"scope","runtime_layout_json":json.dumps({"scope_id":"scope"}),
               "execution_facts_json":json.dumps(facts),
               "observation_json":json.dumps({"scope_id":"scope","agent_execution_id":"aid","provider":"claude"})}
        with self.assertRaisesRegex(ValueError,"host fixture task"):
            relay.open(row)

    def test_only_selected_synthetic_bytes_and_offsets(self):
        value = self.project()
        self.assertEqual(value["payloads"], {self.digest:self.body})
        self.assertEqual(value["spec"]["release_offset"], 1.35)
        self.assertEqual(value["binding"], self.binding)
        for omit in ["not-readable", "protected", "unrelated", str(self.root)]:
            self.assertNotIn(omit, json.dumps(value))

    def test_body_alias_and_wrong_hash_are_rejected(self):
        body = self.root / "payloads" / self.digest
        body.write_text("changed")
        with self.assertRaises(ValueError):
            self.project()
        body.unlink()
        (self.root / "other").write_bytes(self.body.encode())
        body.symlink_to(self.root / "other")
        with self.assertRaises((ValueError, OSError)):
            self.project()

    def test_first_review_only_is_chosen_host_side_per_stage(self):
        self.plan["stages"]["wave"]["tasks"]["alpha"]["first_review_only"] = True
        self.assertFalse(self.project()["spec"]["skip_archived_review"])
        self.assertFalse(self.project()["spec"]["skip_archived_review"])
        self.binding["stage_execution_id"] = "newstage"
        self.assertTrue(self.project()["spec"]["skip_archived_review"])

    def test_global_zero_bytes_are_mirrored_for_current_and_future_peers(self):
        self.api.mirror_controls(self.root, self.fd, "case", "alpha", set())
        self.assertFalse((self.state/"window-start").exists())
        raw = b"123.45678901234567\n"
        (self.root/"window-start").write_bytes(raw)
        for private in [self.state, self.root/"late"]:
            private.mkdir(exist_ok=True)
            fd = os.open(private, os.O_RDONLY | os.O_DIRECTORY)
            try:
                self.api.mirror_controls(self.root, fd, "case", "alpha", set())
            finally:
                os.close(fd)
            self.assertEqual((private/"window-start").read_bytes(), raw)

    def relay(self):
        return self.api.collect_event(self.fd, self.events, "scope", os.getpid(),
                                      "case", self.binding, 1)

    def test_terminal_requires_observed_staged_receipt_and_matching_replay(self):
        self.assertTrue(hasattr(self.api,"EventOrder"),"terminal validation is missing")
        self.plan["stages"]["wave"]["tasks"]["alpha"].update(repeat=True,changed_body=True)
        validate = self.api.EventOrder(self.project()).accept
        with self.assertRaises(ValueError):
            validate(self.wire)
        validate({**self.wire, "type":"begin"})
        with self.assertRaises(ValueError):
            validate(self.wire)
        receipt = {"schema_version":1,"status":"staged","run_id":"run","stage_execution_id":"stage",
                   "agent_execution_id":"execution","expected_generation":2,"idempotency_key":"fixture-execution"}
        submit = {**self.wire,"type":"submit","duplicate_equal":True,
                  "hashes":{"review":self.digest},"stage_receipt":receipt}
        for change in [{"duplicate_equal":False},{"stage_receipt":{**receipt,"status":"accepted"}},
                       {"hashes":{"review":"wrong"}}]:
            with self.assertRaises(ValueError):
                validate({**submit, **change})
        validate(submit)
        with self.assertRaises(ValueError):
            validate(self.wire)
        with self.assertRaises(ValueError):
            validate({**self.wire, "type":"altered_replay","error":"unrelated runtime error"})
        conflict = {"code":-32009,"message":"workflow_output_idempotency_conflict"}
        for error in [str({**conflict,"code":-32603}), {**conflict,"code":-32603},
                      {**conflict,"message":"failed to serialize workflow_output_idempotency_conflict"}]:
            with self.assertRaises(ValueError):
                validate({**self.wire,"type":"altered_replay","error":error})
        validate({**self.wire, "type":"altered_replay","error":conflict})
        validate({**self.wire, "hashes":{"review":self.digest}})

    def test_private_peer_rejects_foreign_prompt_binding_before_publication(self):
        peer = self.root/"standalone"
        peer.write_text("#!/usr/bin/python3\nEXPECT_SOURCE_SCOPE = True\n" +
                        Path(fixture_peer.__file__).read_text())
        (self.state/"fixture-bootstrap.json").write_text(json.dumps(self.project()))
        parts = [{"type":"text","text":"Forge record binding: "+json.dumps({**self.binding,"run_id":"wrong"})}]
        request = {"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{"prompt":parts}}
        import time
        with subprocess.Popen(["/usr/bin/python3","-I","-S","-B",str(peer)], cwd=self.state,
                env={"CHAINWORKS_SOURCE_CONFIG":str(self.root/"control"/"broker.json")},
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
            try:
                child.stdin.write((json.dumps(request)+"\n").encode())
                child.stdin.flush()
                self.assertEqual(self.await_event(child, time.monotonic()+3), "fixture_error")
                stdout, stderr = child.communicate(timeout=3)
                self.assertNotEqual(child.returncode,0)
                self.assertIn(b"private fixture prompt binding differs",stderr)
                self.assertNotIn(b"end_turn",stdout)
            finally:
                if child.poll() is None:
                    child.kill()

    def await_event(self, child, deadline, sequence=1):
        import time
        while time.monotonic()<deadline and child.poll() is None:
            event = self.api.collect_event(self.fd,self.events,"scope",child.pid,"case",self.binding,sequence)
            if event:
                return event
            time.sleep(.005)
        self.fail("standalone peer produced no bound error event")

    def test_apple_peer_shares_original_host_window_clock_and_release_offset(self):
        import time
        boot = self.project()
        boot["spec"] = {"release_offset":.1}
        (self.state/"fixture-bootstrap.json").write_text(json.dumps(boot))
        peer = self.root/"standalone"
        peer.write_text("#!/usr/bin/python3\nEXPECT_SOURCE_SCOPE = True\n" +
                        Path(fixture_peer.__file__).read_text())
        parts = [{"type":"text","text":"Forge record binding: "+json.dumps(self.binding)}]
        request = {"jsonrpc":"2.0","id":1,"method":"session/prompt","params":{"prompt":parts}}
        launch = time.monotonic()
        with subprocess.Popen(["/usr/bin/python3","-I","-S","-B",str(peer)], cwd=self.state,
                env={"CHAINWORKS_SOURCE_CONFIG":str(self.root/"control"/"broker.json")},
                stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE) as child:
            try:
                child.stdin.write((json.dumps(request)+"\n").encode())
                child.stdin.flush()
                self.assertEqual(self.await_event(child, time.monotonic()+3), "begin")
                begin = json.loads((self.state/"event-1.json").read_bytes())["mono"]
                zero = time.monotonic()
                self.assertGreaterEqual(begin, launch)
                self.assertLessEqual(begin, zero)
                (self.state/"window-start").write_text(str(zero))
                self.assertEqual(self.await_event(child,zero+3,sequence=2),"finish")
                finish = json.loads((self.state/"event-2.json").read_bytes())["mono"]
                self.assertGreaterEqual(finish,zero+.1)
                self.assertLessEqual(finish,time.monotonic())
                stdout, stderr = child.communicate(timeout=3)
                self.assertEqual(child.returncode,0,stderr)
                self.assertIn(b"end_turn",stdout)
            finally:
                if child.poll() is None:
                    child.kill()

    def test_exact_native_bytes_are_saved_before_hash_ack(self):
        self.assertIsNone(self.relay())
        self.assertFalse((self.state/"ack-1").exists())
        (self.state/"event-1.json").write_bytes(self.raw)
        self.assertEqual(self.relay(), "finish")
        self.assertEqual(next(self.events.glob("*.json")).read_bytes(), self.raw)
        self.assertEqual((self.state/"ack-1").read_text(), hashlib.sha256(self.raw).hexdigest())

    def test_mismatched_execution_or_pid_and_event_alias_get_no_ack(self):
        event = self.state/"event-1.json"
        for change in [{"pid":os.getpid()+1}, {"agent_execution_id":"wrong"}, {"scope_id":"wrong"}]:
            event.write_text(json.dumps({**self.wire, **change}))
            with self.assertRaises(ValueError):
                self.relay()
        event.unlink()
        (self.root/"outside").write_bytes(self.raw)
        event.symlink_to(self.root/"outside")
        with self.assertRaises((OSError,ValueError)):
            self.relay()
        self.assertFalse((self.state/"ack-1").exists())
        self.assertEqual(list(self.events.iterdir()), [])


class PeerTests(unittest.TestCase):
    def test_apple_python_peer_starts_with_no_host_module_and_refuses_missing_config(self):
        with tempfile.TemporaryDirectory() as tmp:
            peer = Path(tmp)/"standalone"
            peer.write_text("#!/usr/bin/python3\nEXPECT_SOURCE_SCOPE = True\n" +
                            Path(fixture_peer.__file__).read_text())
            actual = subprocess.run(["/usr/bin/python3","-I","-S","-B",str(peer)], cwd=tmp,
                env={}, input=b"", stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            self.assertNotEqual(actual.returncode, 0)
            self.assertIn(b"missing confined broker configuration",actual.stderr)

    def test_missing_ack_fails_and_changed_ack_fails(self):
        self.assertTrue(hasattr(fixture_peer,"await_ack"),"peer acknowledgement is missing")
        with tempfile.TemporaryDirectory() as tmp:
            ack = Path(tmp)/"ack"
            for body in [None, "wrong"]:
                if body:
                    ack.write_text(body)
                with self.assertRaises(RuntimeError):
                    fixture_peer.await_ack(ack, "a"*64, timeout=.01)


if __name__ == "__main__":
    unittest.main()
