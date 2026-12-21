#!/usr/bin/env python3
"""A caller's running signed binary must retain its exact attested bytes."""
import importlib.util
from pathlib import Path
from types import SimpleNamespace
import json
import os
import re
import subprocess
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("storage_gate", Path(__file__).with_name("review-storage-gate.py"))
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class BehaviorCounts(unittest.TestCase):
    def test_partial_coverage_and_real_failures_block_qualification(self):
        with tempfile.TemporaryDirectory() as work:
            failures = []
            path = Path(work) / "stage.log"
            def check():
                return gate.behavior_count([], path, 2, {}, Path(work), failures, "postgresql")
            with patch.object(gate, "run", return_value="test result: ok. 2 passed; 0 failed;"):
                self.assertEqual(check(), 2)
            with patch.object(gate, "run", return_value="test result: ok. 1 passed; 0 failed;"):
                self.assertIsNone(check())
            with patch.object(gate, "run", side_effect=RuntimeError("stage.log failed with exit 101")):
                path.write_text("test result: FAILED. 1 passed; 1 failed;")
                self.assertIsNone(check())
                path.write_text("could not compile")
                with self.assertRaises(RuntimeError):
                    check()
            self.assertEqual(len(failures), 2)
            self.assertEqual(failures[0]["label"], "stage")


class PostgreSQLOnly(unittest.TestCase):
    def test_import_never_loads_an_embedded_engine(self):
        import subprocess
        import sys
        for name in ("gate", "pg-outage", "v6", "load", "installation", "operator-check"):
            with self.subTest(script=name):
                subprocess.run([sys.executable, "-B", "-c",
                    "import sys,runpy; runpy.run_path(sys.argv[1]); "
                    "assert not {'sqlite3','_sqlite3'}.intersection(sys.modules)",
                    str(Path(__file__).with_name("review-storage-"+name+".py"))],check=True)

    def test_live_input_tampering_changes_the_fingerprint_without_archives(self):
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            for path in ("scripts", "control-plane"):
                (root / path).mkdir()
            for name in (
                "scripts/review_storage_pg/proof.py", "scripts/review_storage_fixture.py",
                "scripts/review-storage-installation.py", "scripts/build-forge-postgresql.sh",
                "docs/evidence/2026-12-08-p117/native-cutover/source_fixture.py",
                "control-plane/crates/db/src/session_store/reader/migration_checks.sql",
                "control-plane/crates/db/src/session_store/relational/catalog.json",
                "control-plane/crates/db/src/repos/rollout_contract_checks.rs",
                "docs/evidence/review-storage/postgres-transition/postgresql-reference-v1.json",
                "Chainworks Forge/Resources/LaunchDaemons/com.chainworks.forge.daemon.plist",
            ):
                target = root / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(b"registered")
                registered = gate.fingerprint(root)
                target.write_bytes(b"substitution")
                self.assertNotEqual(registered, gate.fingerprint(root), name)
            source = gate.fingerprint(root)
            for name in ("docs/evidence/2026-12-08-p117/db/forge_fixture.py",
                         "control-plane/crates/db/migrations/087_p083_001_artifact_lineage_report_kind.sql",
                         "control-plane/crates/db/historical-migrations/137_human_files.sql",
                         "docs/evidence/review-storage/postgres-advance/gate-76/receipt.json"):
                retired = root / name
                retired.parent.mkdir(parents=True, exist_ok=True)
                retired.write_bytes(b"historical")
                self.assertEqual(source, gate.fingerprint(root))

    def test_only_twenty_native_windows_are_registered(self):
        self.assertEqual(gate.V6["schedule"](),
            [f"{n}-{i}-P" for n in (10,1) for i in range(1,11)])
        for old in ("normalization-load","calibration","historical-control"):
            with self.assertRaises(ValueError):
                gate.V6["schedule"](old)

class PostgresSchema(unittest.TestCase):
    def test_native_fixtures_use_the_daemon_ddl_and_the_exact_role_allowlist(self):
        helper = gate.POSTGRES
        tables = helper["TABLES"]
        self.assertEqual(len(tables), 49)
        self.assertIn("execution_archive_heads", tables)
        self.assertIn("execution_clock_baselines", tables)
        self.assertIn("storage_write_pressure_snapshots", tables)
        self.assertIn("execution_source_epochs", tables)
        self.assertIn("execution_source_custody", tables)
        self.assertIn("scheduler_reports", tables)
        self.assertIn("review_storage_event_archives", tables)
        source = (helper["DB"] / "review_storage/backend.rs").read_text()
        names = source.split("pub const REVIEW_STORAGE_TABLES:", 1)[1].split("];", 1)[0]
        self.assertCountEqual(tables, re.findall(r'"([a-z0-9_]+)"', names))
        schema = helper["provision_schema"]()
        self.assertCountEqual(tables, re.findall(
            r"CREATE TABLE IF NOT EXISTS (?:public\.)?([a-z0-9_]+)", schema))
        self.assertNotIn("capture_publication_change", schema)
        self.assertNotIn("publication_changes", schema)
        commands = helper["command_views"]()
        views = helper["READ_ONLY"] + commands
        self.assertCountEqual(views, re.findall(
            r"CREATE OR REPLACE VIEW forge\.([a-z0-9_]+) WITH \(security_invoker=true\)", schema))
        self.assertCountEqual(commands, re.findall(
            r"ON forge\.([a-z0-9_]+) FOR EACH ROW EXECUTE FUNCTION forge\.save_",schema))
        for view in views:
            self.assertIn(f"REVOKE ALL ON TABLE forge.{view} FROM PUBLIC,review_storage_backup,review_storage_runtime;", schema)
            actions = "SELECT" if view in helper["READ_ONLY"] else "SELECT,INSERT,UPDATE,DELETE"
            self.assertIn(f"GRANT {actions} ON TABLE forge.{view} TO review_storage_runtime;",schema)
        self.assertRegex(schema, r"coupled_generation\s+BIGINT DEFAULT NULL")
        self.assertIn("candidate_id,coupled_generation FROM public.publication_drafts LIMIT 0", source)
        self.assertIn("attname='coupled_generation'", source)
        self.assertNotIn("GRANT ALL", schema)
        function = "public.commit_execution(TEXT,TEXT,BIGINT,TEXT,JSONB)"
        self.assertIn(f"REVOKE ALL ON FUNCTION {function} FROM PUBLIC;", schema)
        functions = re.findall(r"CREATE OR REPLACE FUNCTION forge\.([a-z0-9_]+)\(",schema)
        assigned = re.findall(r"GRANT EXECUTE ON FUNCTION ([^\n]+) TO (.+);",schema)
        self.assertEqual([x for x in assigned if not x[0].startswith("forge.")],
                         [(function, "review_storage_runtime")])
        self.assertCountEqual([name.split("(")[0] for name, _ in assigned if name.startswith("forge.")],
                              ["forge." + name for name in functions])
        for name, assigned_role in assigned:
            self.assertEqual(assigned_role, "review_storage_runtime")
            if name.startswith("forge."):
                self.assertIn(f"REVOKE ALL ON FUNCTION {name} FROM PUBLIC,review_storage_backup;", schema)
        self.assertIn("SECURITY INVOKER SET search_path = pg_catalog", schema)
        self.assertNotIn("ALL TABLES IN SCHEMA", schema)
        for role, privileges in (("review_storage_runtime", "SELECT, INSERT, UPDATE, DELETE"),
                                 ("review_storage_backup", "SELECT")):
            grants = re.findall(rf"GRANT {privileges} ON TABLE (public\..+) TO {role};", schema)
            self.assertEqual(len(grants), 1)
            self.assertCountEqual(grants[0].split(", "), ["public." + name for name in tables])
            check = helper["role_check_sql"](role)
            self.assertIn("attname='coupled_generation'", check)
            self.assertIn(f"(SELECT COUNT(*) FROM allowed) = {len(tables)}", check)
            for name in tables:
                self.assertIn(f"'{name}'", check)
        with self.assertRaises(ValueError):
            helper["role_check_sql"]("other_role")


class RetainedArtifact(unittest.TestCase):
    def test_existing_trusted_artifact_is_never_resigned(self):
        for supplied in (True, False):
            with self.subTest(supplied=supplied), patch.object(gate.subprocess,"run",return_value=SimpleNamespace(returncode=0)), patch.object(gate,"find_developer_id_identity") as identity, patch.object(gate.QUALIFICATION,"sign_retained_binary") as sign:
                gate.prepare_gate_artifact(Path("/unused/signed"),supplied)
                identity.assert_not_called()
                sign.assert_not_called()

    def test_untrusted_supplied_binary_cannot_be_substituted_by_a_signed_copy(self):
        with patch.object(gate.subprocess,"run",return_value=SimpleNamespace(returncode=1)), patch.object(gate,"find_developer_id_identity") as identity, patch.object(gate.QUALIFICATION,"sign_retained_binary") as sign:
            with self.assertRaisesRegex(RuntimeError,"supplied native binary is not trusted"):
                gate.prepare_gate_artifact(Path("/unused/caller"),True)
            identity.assert_not_called()
            sign.assert_not_called()

    def test_new_unsigned_local_candidate_is_signed_before_attestation(self):
        with patch.object(gate.subprocess,"run",return_value=SimpleNamespace(returncode=1)), patch.object(gate,"find_developer_id_identity",return_value=("identity","label")), patch.object(gate.QUALIFICATION,"sign_retained_binary") as sign:
            artifact = Path("/unused/new-candidate")
            gate.prepare_gate_artifact(artifact,False)
            sign.assert_called_once_with(artifact,"identity")


class Admission(unittest.TestCase):
    def test_existing_installation_never_uses_synthetic_provisioner(self):
        for result in (True, False):
            with self.subTest(result=result), patch.object(gate, "run", return_value=json.dumps({
                    "contract_version":"review_storage_provisioned_boundary_v1",
                    "normal_keychain":True, "authenticated_runtime_and_backup":result,
                    "server_binding_sha256":"a"*64,
                    "provider_keychain_denied":True, "provider_connection_denied":True,
                    "provider_auth_denial_sqlstates":{"review_storage_runtime":"28P01","review_storage_backup":"28P01"},
                })), patch.object(gate.QUALIFICATION, "normal_keychain_credentials") as provision:
                env = {"MODE":"packaged-app","CHAINWORKS_REVIEW_STORAGE_CONFIG":"/private/test.json"}
                if result:
                    self.assertTrue(gate.provisioned_boundary(Path("/signed"), Path("/scratch"), env)
                                    ["authenticated_runtime_and_backup"])
                else:
                    with self.assertRaises(RuntimeError):
                        gate.provisioned_boundary(Path("/signed"), Path("/scratch"), env)
                provision.assert_not_called()

    def test_both_roles_require_an_explicit_authentication_denial(self):
        env = {"MODE": "packaged-app", "CHAINWORKS_REVIEW_STORAGE_CONFIG": "/owned/test.json"}
        for runtime, backup in [("28P01", None), ("28P01", "00000"), ("28P01", "08006"),
                                (None, "28000"), ("00000", "28P01"), ("08006", "28P01")]:
            evidence = {"contract_version": "review_storage_provisioned_boundary_v1",
                        "normal_keychain": True, "authenticated_runtime_and_backup": True,
                        "server_binding_sha256": "a" * 64, "provider_keychain_denied": True,
                        "provider_connection_denied": True,
                        "provider_auth_denial_sqlstates": {"review_storage_runtime": runtime,
                                                          "review_storage_backup": backup}}
            with self.subTest(runtime=runtime, backup=backup), patch.object(
                    gate, "run", return_value=json.dumps(evidence)):
                with self.assertRaises(RuntimeError):
                    gate.provisioned_boundary(Path("/signed"), Path("/scratch"), env)

    def test_mixed_configuration_is_rejected_before_probe(self):
        for key in ("CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG", "CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN", "PGHOST"):
            env = {"MODE":"packaged-app","CHAINWORKS_REVIEW_STORAGE_CONFIG":"/private/test.json",key:"bad"}
            with self.subTest(key=key), patch.object(gate, "run") as run:
                with self.assertRaises(RuntimeError):
                    gate.provisioned_boundary(Path("/signed"), Path("/scratch"), env)
                run.assert_not_called()

    def test_hash_checks_bind_compiled_source_and_the_exact_file(self):
        with tempfile.TemporaryDirectory() as directory:
            candidate = Path(directory) / "control-plane"
            candidate.write_bytes(b"candidate")
            source = "2" * 64
            sha = gate.digest(candidate)
            for compiled, reported, expected in ((source,sha,True),("3"*64,sha,False),(source,"0"*64,False)):
                proof = {"schema_version":"review_storage_build_identity_v1",
                         "source_sha256":compiled, "binary_sha256":reported}
                with self.subTest(compiled=compiled, reported=reported), patch.object(
                    gate, "run", return_value=json.dumps(proof)):
                    if expected:
                        self.assertEqual(gate.verify_build_identity(candidate,source,sha,Path(directory)),proof)
                    else:
                        with self.assertRaises(RuntimeError):
                            gate.verify_build_identity(candidate,source,sha,Path(directory))


if __name__ == "__main__":
    unittest.main()
