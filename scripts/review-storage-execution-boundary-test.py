"""Offline tests for the operator evidence that can block PostgreSQL admission."""
import hashlib
import json
from pathlib import Path
import runpy
import struct
import subprocess
import sys
import tempfile
import unittest


assess = runpy.run_path(str(Path(__file__).with_name("review-storage-execution-boundary.py")))["assess"]
DEPENDENCY = "sqlite_execution_dependency"
MISSING = "native_behavioral_proof_missing"
RUN = "7e9c25da-e338-4431-92e3-942bd5c095ce"
BACKUP = "7d0bc39e-d976-464d-bbea-0a73f45b7171"
LOCK = ('2026-12-14T01:10:38.081433Z \x1b[34mDEBUG\x1b[0m db::pool: sqlite physical write lock '
        'db_operation="execution.acknowledge_intents" physical_wait_ms=0 busy_retries=0\n')


class BoundaryTest(unittest.TestCase):
    """Reconstruct the immutable gate inputs without starting a daemon or requiring a previous gate."""

    def setUp(self):
        created = tempfile.TemporaryDirectory()
        self.addCleanup(created.cleanup)
        self.root = Path(created.name)
        self.receipt, self.operator = _gate(self.root)
        self.proof = self.root / "operator/operator-check.json"
        self.log = self.root / "operator/daemon.log"

    def test_paired_restore_proves_local_rows_and_pool_locks_but_cannot_grant_admission(self):
        observed = assess(self.root, self.receipt)
        self.assertEqual(observed["hold_reasons"], [DEPENDENCY, MISSING])
        self.assertTrue(observed["operator_verified"])
        self.assertEqual(observed["operator"]["postgres_archive_target_rows"], 18)
        self.assertEqual(observed["operator"]["run_id"], RUN)
        self.assertEqual(observed["operator"]["backup_id"], BACKUP)
        self.assertEqual(observed["sqlite_physical_locks"], {"execution.acknowledge_intents": 2})
        self.assertFalse(observed["trace_complete"])
        self.assertFalse(observed["passed"])

    def test_arbitrary_attestation_cannot_clear_a_hold(self):
        forged = dict(trace_complete=True, hold_reasons=[], passed=True, sqlite_attempts=0)
        (self.root / "execution-boundary.json").write_text(json.dumps(forged))
        self.proof.write_text(json.dumps({**self.operator, **forged}))
        observed = assess(self.root, {**self.receipt, **forged})
        self.assertEqual(observed["hold_reasons"], [DEPENDENCY, MISSING])
        self.assertFalse(observed["passed"])

    def test_log_noise_is_not_evidence_of_a_lock_or_of_sqlite_absence(self):
        self.log.write_text("test output: " + LOCK + "sqlite physical write lock\n")
        observed = assess(self.root, self.receipt)
        self.assertEqual(observed["sqlite_physical_lock_count"], 0)
        self.assertEqual(observed["hold_reasons"], [MISSING])

    def test_missing_log_preserves_positive_measurements(self):
        self.log.unlink()
        observed = assess(self.root, self.receipt)
        self.assertEqual(observed["hold_reasons"], [MISSING])
        self.assertEqual(observed["evidence_error"], "missing_daemon_log")

    def test_only_a_self_reported_json_attestation_is_incomplete(self):
        self.proof.write_text(json.dumps(dict(passed=True, trace_complete=True)))
        observed = assess(self.root, self.receipt)
        self.assertEqual(observed["hold_reasons"], [MISSING])
        self.assertFalse(observed["operator_verified"])
        self.assertFalse(observed["passed"])

    def test_wrong_binary_cannot_be_attributed_to_current_gate(self):
        (self.root / "control-plane").write_bytes(b"other candidate")
        observed = assess(self.root, self.receipt)
        self.assertEqual(observed["evidence_error"], "gate_identity_mismatch")
        self.assertEqual(observed["hold_reasons"], [MISSING])

    def test_foreign_source_receipt_is_incomplete(self):
        observed = assess(self.root, dict(self.receipt, source_sha256="b" * 64))
        self.assertEqual(observed["evidence_error"], "gate_identity_mismatch")
        self.assertEqual(observed["hold_reasons"], [MISSING])

    def test_operator_binary_mismatch_is_rejected(self):
        self.proof.write_text(json.dumps(dict(self.operator, binary_sha256="b" * 64)))
        observed = assess(self.root, self.receipt)
        self.assertEqual(observed["evidence_error"], "operator_identity_mismatch")
        self.assertEqual(observed["hold_reasons"], [MISSING])

    def test_recovery_requires_all_public_proofs(self):
        for field in ("passed", "auto_archive_verified", "public_restore_verified", "process_restart_verified"):
            with self.subTest(unverified=field):
                self.proof.write_text(json.dumps({**self.operator, field: False}))
                observed = assess(self.root, self.receipt)
                self.assertEqual(observed["evidence_error"], "unverified_recovery")
                self.assertEqual(observed["hold_reasons"], [DEPENDENCY, MISSING])

    def test_neither_an_unverified_recovery_nor_debug_text_establishes_sqlite_access(self):
        self.proof.write_text(json.dumps(dict(self.operator, public_restore_verified=False)))
        self.log.write_text("test output: " + LOCK)
        observed = assess(self.root, self.receipt)
        self.assertEqual(observed["hold_reasons"], [MISSING])
        self.assertEqual(observed["evidence_error"], "unverified_recovery")
        self.assertFalse(observed["operator_verified"])

    def test_symlink_to_another_daemon_log_cannot_supply_physical_events(self):
        other = self.log.with_name("other.log")
        self.log.rename(other)
        self.log.symlink_to(other)
        observed = assess(self.root, self.receipt)
        self.assertEqual(observed["hold_reasons"], [MISSING])
        self.assertEqual(observed["evidence_error"], "missing_daemon_log")
        self.assertNotIn("sqlite_physical_lock_count", observed)

    def test_changed_source_across_restart_is_rejected(self):
        changed = dict(self.operator["sources_before"], observed_sha256="d" * 64)
        self.proof.write_text(json.dumps(dict(self.operator, sources_after=changed)))
        observed = assess(self.root, self.receipt)
        self.assertEqual(observed["evidence_error"], "mandatory_readback_mismatch")
        self.assertFalse(observed["operator_verified"])

    def test_archive_rows_must_cover_the_removed_candidates_within_the_backup_frontier(self):
        for rows in (0, True, 17, 29):
            with self.subTest(invalid_rows=rows):
                self.proof.write_text(json.dumps(dict(self.operator, archive_target_count=rows)))
                observed = assess(self.root, self.receipt)
                self.assertEqual(observed["evidence_error"], "invalid_archive_measurements")
                self.assertFalse(observed["operator_verified"])

    def test_missing_evidence_cannot_be_mistaken_for_a_clean_trace(self):
        self.proof.unlink()
        observed = assess(self.root, self.receipt)
        self.assertEqual(observed["evidence_error"], "missing_receipt")
        self.assertEqual(observed["hold_reasons"], [MISSING])
        self.assertFalse(observed["passed"])

    def test_postgres_archive_events_cover_each_target_and_allow_unrelated_event_gaps(self):
        events = list(range(1, 18)) + [28]
        self.proof.write_text(json.dumps(dict(self.operator, postgres_archive_event_ids=events)))
        observed = assess(self.root, self.receipt)
        self.assertTrue(observed["operator_verified"])
        self.assertEqual(observed["operator"]["postgres_archive_event_count"], 18)
        self.assertEqual(observed["hold_reasons"], [DEPENDENCY, MISSING])

    def test_archive_events_reject_incomplete_noninteger_or_unordered_target_identities(self):
        events = list(range(1, 18))
        for case, values in {
            "null": None, "empty": [], "short": events, "duplicate": events + [17],
            "unsorted": events[::-1] + [18], "text": events + ["18"], "boolean": [True] + list(range(2, 19)),
            "float": events + [18.0], "zero": [0] + events, "outside_backup": events + [29],
        }.items():
            with self.subTest(case=case):
                self.proof.write_text(json.dumps(dict(self.operator, postgres_archive_event_ids=values)))
                observed = assess(self.root, self.receipt)
                self.assertEqual(observed["evidence_error"], "invalid_postgres_archive_events")
                self.assertFalse(observed["operator_verified"])


    def test_old_receipt_and_tampered_clone_cannot_qualify(self):
        for v in range(1,5):
            verdict=assess(self.root,dict(self.receipt,schema_version=f"review_storage_gate_receipt_v{v}"))
            self.assertFalse(verdict["passed"])
            self.assertIn(MISSING,verdict["hold_reasons"])
        self.operator["setup"]["store_instance"]["database_id"]=RUN
        self.proof.write_text(json.dumps(self.operator))
        self.assertEqual(assess(self.root,self.receipt)["evidence_error"],"cold_target_reused")


def _gate(root: Path) -> tuple:
    candidate = root / "control-plane"
    candidate.write_bytes(b"candidate")
    binary = hashlib.sha256(candidate.read_bytes()).hexdigest()
    identity = dict(source_sha256="a" * 64, binary_sha256=binary)
    build = dict(identity, schema_version="review_storage_build_identity_v1", binary=str(candidate))
    (root / "build-receipt.json").write_text(json.dumps(build))
    rules=runpy.run_path(str(Path(__file__).with_name("review-storage-v6.py")))
    gate = dict(identity, schema_version="review_storage_gate_receipt_v6", evidence_directory=str(root),
                revision=rules["REVISION"],declaration_sha256=rules["DECLARATION"])
    point={"owner":RUN,"seal":{"sha256":"f"*64,"length":100,"position":1},
           "current":{"execution_sha256":"a"*64}}
    sources = dict(count=15, expected_sha256="e" * 64, observed_sha256="e" * 64)
    operator = dict(
        schema_version="review_storage_operator_check_v2", binary_sha256=binary,
        store_id=RUN, cold_point=point, archive_verified_frontier=point,confirmed_frontier=point,
        cold_target_empty=True,cold_recovery_seconds=1,repair_seconds=2,
        postgres_archive_event_ids=list(range(1,19)),
        passed=True, auto_archive_verified=True, process_restart_verified=True, public_restore_verified=True,
        setup=dict(origin="completed_native_review_context_fixture_v1", run_id=RUN, accepted_item_count=12,
                   store_instance=dict(original_database_id=RUN,database_id=BACKUP,accepted_snapshot_sha256="f"*64),
                   manifest_sha256="c" * 64, accepted_identity_sha256="f" * 64),
        sources_before=sources, sources_after=sources, graphql_item_count=12,
        backup=dict(backup_id=BACKUP, frontier=28, manifest_hash="d" * 64),
        archive_target_count=18, physical_loss_candidate_count=18)
    (root / "operator").mkdir()
    (root / "operator/operator-check.json").write_text(json.dumps(operator))
    (root / "operator/daemon.log").write_text(LOCK * 2)
    return gate, operator


if __name__ == "__main__":
    unittest.main()
