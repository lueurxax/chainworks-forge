#!/usr/bin/env python3
"""Source attestation must bind native inputs, excluding generated runtime data."""
import hashlib
from pathlib import Path
import runpy
import tempfile
import unittest

subject = runpy.run_path(str(Path(__file__).with_name("review-storage-gate.py")))


class SourceBinding(unittest.TestCase):
    def test_native_inputs_and_generated_runtime_exclusion(self):
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            required = {
                "control-plane/source.rs":"native",
                "control-plane/helper.c":"C boundary",
                "control-plane/helper.h":"native declaration",
                "control-plane/crates/auth/src/boundary/embedded_fixture.json":"compiled tool policy",
                "control-plane/crates/workflow/tests/fixtures/catalog.yaml":"compiled workflow fixture",
                "control-plane/crates/acp/tests/fixtures/source_confinement/peer.py":"executed native source peer",
                "scripts/maybe-clean-build-caches.sh":"managed Cargo entrypoint",
                "scripts/review-storage-proof.py":"proving input",
                "scripts/execution-isolation-gate.py":"source proving input",
                "scripts/execution-isolation-keychain-check.py":"signed source proving input",
                "Chainworks Forge/Resources/LaunchDaemons/com.chainworks.forge.daemon.plist":"packaged launch",
                "control-plane/crates/engine/src/review_storage_activation/postgresql-reference-v1.json":"native corpus manifest",
                "scripts/build-forge-postgresql.sh":"immutable native corpus",
                "scripts/validate-p114-fixtures.py":"shared admission input",
                "control-plane/contracts/rollout/p114-rollout-contract.json":"shared declaration",
                "control-plane/contracts/rollout/review-storage/rollout-contract.json":"native declaration",
                "control-plane/contracts/rollout/review-storage/failure-cases.fixture.json":"native hold fixtures",
                "control-plane/contracts/rollout/review-storage/operator-readback.fixture.json":"native operator readback",
                "control-plane/contracts/rollout/negative/p114-unproven-recovery.json":"negative",
                "control-plane/contracts/rollout/operator-readback/p114-full-surface.fixture.json":"readback",
                "scripts/review_storage_pg/source_fixture.py":"imported harness",
            }
            for name, value in required.items():
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(value)
            expected = hashlib.sha256()
            for name, value in sorted(required.items()):
                expected.update(name.encode() + b"\0" + hashlib.sha256(value.encode()).hexdigest().encode() + b"\n")
            before = subject["fingerprint"](root)
            self.assertEqual(before, expected.hexdigest())
            for name in ("control-plane/.chainworks/run/src.rs", "control-plane/target/cache.rs"):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text("generated")
            self.assertEqual(subject["fingerprint"](root), before)
            (root / "control-plane/helper.c").write_text("changed native boundary")
            self.assertNotEqual(subject["fingerprint"](root), before)


if __name__ == "__main__":
    unittest.main()
