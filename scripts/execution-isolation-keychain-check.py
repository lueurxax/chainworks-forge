#!/usr/bin/env python3
"""Verify an owned signed canary inside the native source sandbox."""
import argparse
import hashlib
import importlib.util
from pathlib import Path
import re
import subprocess

TEST_NAME = "signed_bridge_loses_owned_keychain_access_inside_source_runtime"
REPO = Path(__file__).resolve().parents[1]

def verify_execution(returncode, output):
    summary = re.findall(r"^test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; \d+ filtered out;", output, re.M)
    selected = re.findall(r"^test ([A-Za-z0-9_:]+) \.\.\. ok$", output, re.M)
    if returncode != 0 or summary != [("1", "0", "0", "0")] or selected != [TEST_NAME]:
        raise RuntimeError("source_signed_probe_incomplete_or_failed")
    return {"schema_version": "source_keychain_execution_v1", "passed": 1, "test_name": TEST_NAME}

def run_source_test(test_binary, probe, service, output):
    test_binary = Path(test_binary).resolve(strict=True)
    probe = Path(probe).resolve(strict=True)
    if not test_binary.is_file() or not probe.is_file() or not service.startswith("com.chainworks.forge.owned-signing-fixture."):
        raise RuntimeError("source_signed_probe_arguments_invalid")
    output = Path(output)
    output.parent.mkdir(parents=True, exist_ok=True)
    scratch = probe.parent / "source-probe-tmp"
    scratch.mkdir(mode=0o700)
    env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": str(Path.home()), "TMPDIR": str(scratch) + "/",
           "LANG": "en_US.UTF-8", "RUST_BACKTRACE": "0",
           "CHAINWORKS_SOURCE_OWNED_KEYCHAIN_PROBE": str(probe),
           "CHAINWORKS_SOURCE_OWNED_KEYCHAIN_SERVICE": service}
    result = subprocess.run([str(test_binary), TEST_NAME, "--exact", "--ignored", "--nocapture", "--color", "never", "--test-threads=1"],
                            cwd=REPO / "control-plane/crates/acp", env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=60)
    output.write_bytes(result.stdout)
    proof = verify_execution(result.returncode, result.stdout.decode("utf-8", errors="replace"))
    proof.update(test_binary_sha256=hashlib.sha256(test_binary.read_bytes()).hexdigest(),
                 probe_binary_sha256=hashlib.sha256(probe.read_bytes()).hexdigest(),
                 raw_log_sha256=hashlib.sha256(result.stdout).hexdigest())
    return proof

def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--test-binary", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    fixture_path = Path(__file__).with_name("review-storage-signing-impersonation-test.py")
    spec = importlib.util.spec_from_file_location("owned_signing_fixture", fixture_path)
    fixture = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(fixture)
    # The existing fixture owns provisioning, controls, deletion and metadata readback.
    return fixture.main(source_probe=lambda probe, service: run_source_test(args.test_binary, probe, service, args.out), argv=[])

if __name__ == "__main__":
    raise SystemExit(main())
