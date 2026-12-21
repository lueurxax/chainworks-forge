#!/usr/bin/env python3
"""Fail-closed ownership, secret handling and exact native-test selection."""
import importlib.util
import json
from pathlib import Path
from types import SimpleNamespace
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("backup_acl_check", Path(__file__).with_name("review-storage-backup-acl-check.py"))
acl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(acl)
CID = "a" * 64
NAME = "chainworks-review-storage-" + "b" * 12
OWNER = "c" * 32
PASS = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 138 filtered out;"


class BackupAcl(unittest.TestCase):
    def fixture(self):
        return {"Id": CID, "Name": "/" + NAME, "State": {"Running": True},
                "Config": {"Image": acl.IMAGE, "Labels": {acl.LABEL: OWNER}},
                "NetworkSettings": {"Ports": {"5432/tcp": [{"HostIp": "127.0.0.1", "HostPort": "55432"}]}}}

    def invoke(self, output=PASS, *, data=None, setup_status=0):
        data = self.fixture() if data is None else data
        calls, runs = [], []

        def command(argv, **kwargs):
            calls.append((argv, kwargs))
            if argv[1] == "inspect":
                return SimpleNamespace(returncode=0, stdout=json.dumps([data]))
            return SimpleNamespace(returncode=setup_status, stdout="", stderr="secret SQL must not escape")

        def run(argv, log, **kwargs):
            runs.append((argv, log, kwargs))
            return output

        with patch.object(acl.subprocess, "run", side_effect=command), patch.object(acl.secrets, "token_hex", return_value="d" * 48):
            return acl.check(CID, NAME, 55432, Path("/private/fixture"), {"SAFE": "yes"}, run, OWNER), calls, runs

    def test_selects_one_ignored_native_test_and_keeps_secret_off_argv_and_proof(self):
        proof, calls, runs = self.invoke()
        self.assertEqual(proof["executed"], 1)
        self.assertEqual(len(runs), 1)
        argv, _, kwargs = runs[0]
        self.assertIn(acl.TEST, argv)
        self.assertEqual(argv[-4:], ["--", "--exact", "--ignored", "--test-threads=1"])
        self.assertEqual(kwargs["env"]["CHAINWORKS_TEST_BACKUP_ACL_PASSWORD"], "d" * 48)
        self.assertNotIn("d" * 48, json.dumps(proof))
        self.assertNotIn("d" * 48, json.dumps([call[0] for call in calls] + [argv]))
        sql = "\n".join(call[1].get("input", "") for call in calls)
        self.assertNotIn("ALTER ROLE", sql)
        self.assertNotIn("DROP", sql)
        self.assertIn("GRANT UPDATE (body) ON review_storage_decisions TO PUBLIC", sql)
        self.assertIn("GRANT UPDATE (details_json) ON session_events TO review_storage_backup", sql)
        self.assertIn("session_column_update", proof["catalogs"])
        self.assertIn("GRANT UPDATE (applied_revision) ON run_progress TO PUBLIC", sql)
        self.assertIn("GRANT INSERT (receipt_id) ON work_item_completions TO review_storage_backup", sql)
        self.assertIn("progress_column_update", proof["catalogs"])
        self.assertIn("completion_column_insert", proof["catalogs"])

    def test_mismatched_fixture_blocks_before_any_mutation(self):
        for field in ("Id", "Name", "Image", "Owner", "Port", "Running"):
            data = self.fixture()
            if field == "Id": data["Id"] = "e" * 64
            elif field == "Name": data["Name"] = "/foreign"
            elif field == "Image": data["Config"]["Image"] = "postgres:latest"
            elif field == "Owner": data["Config"]["Labels"][acl.LABEL] = "e" * 32
            elif field == "Port": data["NetworkSettings"]["Ports"]["5432/tcp"][0]["HostIp"] = "0.0.0.0"
            else: data["State"]["Running"] = False
            with self.subTest(field=field), patch.object(acl.subprocess, "run", return_value=SimpleNamespace(returncode=0, stdout=json.dumps([data]))) as command:
                with self.assertRaisesRegex(RuntimeError, "ownership_unconfirmed"):
                    acl.check(CID, NAME, 55432, Path("/private/fixture"), {}, lambda *args, **kwargs: self.fail("unexpected test"), OWNER)
                self.assertEqual(command.call_count, 1)

    def test_setup_failure_redacts_sql_and_secret(self):
        with self.assertRaisesRegex(RuntimeError, "^backup_acl_fixture_setup_failed$"):
            self.invoke(setup_status=1)

    def test_zero_skipped_failed_or_additional_tests_cannot_pass(self):
        for output in ("", PASS.replace("1 passed", "0 passed"), PASS.replace("0 ignored", "1 ignored"),
                       PASS.replace("ok.", "FAILED."), PASS + "\n" + PASS):
            with self.subTest(output=output), self.assertRaisesRegex(RuntimeError, "exactly_once"):
                self.invoke(output)


if __name__ == "__main__":
    unittest.main()
