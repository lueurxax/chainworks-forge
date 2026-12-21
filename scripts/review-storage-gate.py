#!/usr/bin/env python3
"""Execute native storage proofs and preserve source-bound trial receipts."""
import hashlib
import contextlib
import importlib.util
import json
import math
import os
from pathlib import Path
import re
import runpy
import secrets
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
QUALIFICATION_SPEC = importlib.util.spec_from_file_location("review_storage_native_qualification", ROOT / "scripts/review-storage-native-qualification.py")
QUALIFICATION = importlib.util.module_from_spec(QUALIFICATION_SPEC)
QUALIFICATION_SPEC.loader.exec_module(QUALIFICATION)
ATTESTATION = runpy.run_path(str(ROOT / "scripts/review-storage-attestation.py"))
IMAGE = ATTESTATION["IMAGE"]
POSTGRES = runpy.run_path(str(ROOT / "scripts/review-storage-postgres.py"))
V6 = runpy.run_path(str(ROOT / "scripts/review-storage-v6.py"))


def observer():
    return runpy.run_path(str(ROOT / "scripts/review-storage-observation.py"))


def write(path, value):
    temporary = path.with_suffix(".partial")
    temporary.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")
    temporary.replace(path)


@contextlib.contextmanager
def execution_evidence(directory, lane):
    # Read the committed state only after the last timed operation. Retain the
    # workload failure if the driver also left an incomplete observation.
    completed = False
    try:
        yield
        completed = True
    finally:
        try:
            reader = runpy.run_path(str(ROOT / "scripts/review-storage-execution-readback.py"))
            report = reader["capture"](directory / lane)
            write(directory / f"{lane}-owners.json", report)
            if report["verified"] is not True:
                raise RuntimeError(f"{lane} execution ownership mismatch")
        except Exception as error:
            if completed:
                raise
            print(f"{lane} ownership readback failed after load failure: {error}", file=sys.stderr)


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(65536), b""):
            result.update(chunk)
    return result.hexdigest()


def fingerprint(root=ROOT):
    paths = []
    for folder in ("control-plane", "scripts"):
        for path in (root / folder).rglob("*"):
            if not path.is_file() or path.is_symlink() or any(
                name in path.parts for name in ("target", ".git", "__pycache__", ".chainworks")
            ):
                continue
            # Historical DDL is no longer an executable input. Keep all live
            # catalog, migration invariant and PostgreSQL schema files bound.
            if path.suffix == ".sql" and path.parent in (
                root/"control-plane/crates/db/migrations",
                root/"control-plane/crates/db/historical-migrations",
            ):
                continue
            if path.suffix in (".rs", ".c", ".h", ".sql", ".toml", ".lock") or (
                folder == "control-plane" and path.suffix in (".py", ".json", ".yaml", ".yml")
            ) or (
                folder == "scripts"
                and ("review_storage_pg" in path.parts or "review-storage" in path.name or "execution-isolation" in path.name or path.name in ("test-gate.sh", "review_storage_fixture.py", "build-forge-postgresql.sh", "embed-control-plane-daemon.sh", "cargo-managed", "cargo-cache-env.sh", "maybe-clean-build-caches.sh", "with-build-scratch"))
            ):
                paths.append(path)
    # Keep the source set identical to the native admission fingerprint. P114
    # shares this executable and binds its fixed declaration/proving inputs.
    for relative in (
        "Chainworks Forge/Resources/LaunchDaemons/com.chainworks.forge.daemon.plist",
        "docs/evidence/review-storage/postgres-transition/postgresql-reference-v1.json",
        "docs/evidence/2026-12-08-p117/native-cutover/source_fixture.py",
        "docs/evidence/2026-12-08-p117/native-cutover/peer.py",
        "docs/evidence/rollout-contract/p114-rollout-contract.json",
        "docs/evidence/rollout-contract/review-storage/rollout-contract.json",
        "docs/evidence/rollout-contract/review-storage/failure-cases.fixture.json",
        "docs/evidence/rollout-contract/review-storage/operator-readback.fixture.json",
        "docs/evidence/rollout-contract/negative/p114-unproven-recovery.json",
        "docs/evidence/rollout-contract/operator-readback/p114-full-surface.fixture.json",
        "scripts/validate-p114-fixtures.py",
        "control-plane/crates/acp/tests/fixtures/source_confinement/peer.py",
    ):
        path = root / relative
        if path.is_file():
            paths.append(path)
    result = hashlib.sha256()
    for path in sorted(set(paths), key=lambda value: value.relative_to(root).as_posix()):
        result.update(path.relative_to(root).as_posix().encode())
        result.update(b"\0")
        result.update(digest(path).encode())
        result.update(b"\n")
    return result.hexdigest()


def run(command, log, *, env=None, timeout=1800, cwd=ROOT, observe=None):
    spec = importlib.util.spec_from_file_location("review_storage_process", ROOT / "scripts/review-storage-process.py")
    process = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(process)
    if observe:
        directory, label, target, source = observe
        launch = observer()["record"](directory, label, command, target, source)
    else:
        launch = contextlib.nullcontext(command)
    with log.open("wb") as stream, launch as invocation:
        status = process.supervise(invocation, stream, cwd, env, timeout)
    if status:
        raise RuntimeError(f"{log.name} failed with exit {status}")
    return log.read_text(errors="replace")


def behavior_count(command, log, expected, env, cwd, failures, lane):
    """Report independent Rust failures together. Stop immediately on a broken harness."""
    try:
        output = run(command, log, env=env, cwd=cwd)
    except RuntimeError as error:
        # Only a completed test harness with a failing summary is safe to
        # collect. Never proceed after a compile error, timeout or lost child.
        if (str(error) != f"{log.name} failed with exit 101" or not log.is_file()
                or not re.search(r"^test result: FAILED\. \d+ passed; [1-9]\d* failed;",
                                 log.read_text(errors="replace"), re.MULTILINE)):
            raise
        reason = str(error)
    else:
        count = sum(map(int, re.findall(r"^test result: ok\. ([0-9]+) passed;", output, re.MULTILINE)))
        if count and (expected is None or count == expected):
            return count
        reason = f"expected {expected if expected is not None else 'at least one'} executed tests, got {count}"
    failures.append({"lane": lane, "label": log.stem, "reason": reason})
    print(f"Failed {lane} {log.stem} ({reason})", flush=True)
    return None


def docker(*args):
    return subprocess.check_output(["docker", *args], timeout=30, text=True).strip()


def find_developer_id_identity():
    result = subprocess.run(
        ["security", "find-identity", "-v", "-p", "codesigning"],
        capture_output=True, text=True, timeout=10, check=False,
    )
    if result.returncode != 0:
        return None
    for line in result.stdout.splitlines():
        match = re.search(r'\b([0-9A-F]{40})\s+"(Developer ID Application:[^"]*\(R859U8DTY9\))"', line)
        if match:
            return match.group(1), match.group(2)
    return None


def build_workload_peer(directory, env):
    """Retain the managed build's exact test peer before registering any arm."""
    name = "review_storage_peer"
    manifest = ROOT / "control-plane/crates/acp/Cargo.toml"
    raw = run([str(ROOT/"scripts/cargo-managed"), "build", "--locked", "--offline",
               "--manifest-path", str(manifest), "--example", name, "--message-format=json"],
              directory/"load-peer-build.log", env=env, cwd=ROOT/"control-plane")
    matches = set()
    for line in raw.splitlines():
        if line.startswith("{"):
            row = json.loads(line)
            if (row.get("reason") == "compiler-artifact" and row.get("executable")
                    and row["target"]["name"] == name and row["target"]["kind"] == ["example"]
                    and Path(row["manifest_path"]) == manifest and not row["profile"]["test"]):
                matches.add(Path(row["executable"]))
    if len(matches) != 1:
        raise RuntimeError("unverified workload peer artifact")
    original = matches.pop()
    retained = directory / "load-peer"
    shutil.copyfile(original, retained)
    retained.chmod(0o700)
    if digest(retained) != digest(original):
        raise RuntimeError("workload peer changed during retention")


def prepare_gate_artifact(copied, supplied):
    valid = subprocess.run(
        ["codesign", "--verify", "--strict", "-R=" + QUALIFICATION.REQUIREMENT, str(copied)],
        capture_output=True, timeout=15, check=False,
    )
    if valid.returncode == 0:
        # An attesting daemon must prove its exact running executable. Signing
        # again changes the receipt hash even for an already trusted program.
        return
    if supplied:
        raise RuntimeError("supplied native binary is not trusted")
    identity = find_developer_id_identity()
    if identity is None:
        raise RuntimeError("native signing identity unavailable")
    QUALIFICATION.sign_retained_binary(copied, identity[0])


def verify_build_identity(copied, source_sha, binary_sha, scratch, *, label="identity-initial"):
    # Old signed daemons can ignore an unknown option. Even their startup
    # fallback receives only private paths and an unusable auth configuration.
    with tempfile.TemporaryDirectory(prefix="build-identity-", dir=scratch) as home:
        private = Path(home)
        env = {
            "PATH": "/usr/bin:/bin", "HOME": home, "TMPDIR": home, "MODE": "test",
            "GRAPHQL_ADDR": "127.0.0.1:0", "CHAINWORKS_AUTH_PRINCIPALS_PATH": "invalid-relative-path",
        }
        output = run([str(copied), "--review-storage-build-identity"], private / "identity.log",
                     env=env, cwd=private, timeout=30, observe=(copied.parent, label, copied, source_sha))
        try:
            proof = json.loads(output)
        except ValueError as exc:
            raise RuntimeError("supplied artifact has no P115 build identity") from exc
    if proof != {"schema_version": "review_storage_build_identity_v1",
                 "source_sha256": source_sha, "binary_sha256": binary_sha} or digest(copied) != binary_sha:
        raise RuntimeError("P115 compiled source or retained binary identity mismatch")
    return proof


def retain_candidate(binary, copied, supplied, source_sha, scratch):
    with binary.open("rb") as source, copied.open("xb") as target:
        shutil.copyfileobj(source, target)
    copied.chmod(0o700)
    prepare_gate_artifact(copied, supplied=supplied)
    binary_sha = digest(copied)
    if supplied and digest(binary) != binary_sha:
        raise RuntimeError("supplied artifact changed during selection")
    return verify_build_identity(copied, source_sha, binary_sha, scratch)


def provisioned_boundary(copied, log_dir, env, label="packaged-initial"):
    if (env.get("MODE") not in ("packaged-app", "packaged-helper")
            or not env.get("CHAINWORKS_REVIEW_STORAGE_CONFIG")
            or any(key in env for key in ("CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG",
                                           "CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN"))
            or any(key.upper().startswith("PG") for key in env)):
        raise RuntimeError("invalid provisioned qualification configuration")
    output = run([str(copied), "--review-storage-provisioned-boundary"],
                 log_dir / "provisioned-boundary.log", env=env, timeout=60,
                 observe=(log_dir, label, copied, fingerprint()))
    proof = json.loads(output)
    denial_states = proof.get("provider_auth_denial_sqlstates")
    if (not isinstance(denial_states, dict)
            or set(denial_states) != {"review_storage_runtime", "review_storage_backup"}
            or any(state not in ("28P01", "28000") for state in denial_states.values())):
        raise RuntimeError("expected PostgreSQL authentication denial for both provisioned roles")
    if (proof.get("contract_version") != "review_storage_provisioned_boundary_v1"
            or not re.fullmatch(r"[a-f0-9]{64}", str(proof.get("server_binding_sha256")))
            or any(proof.get(key) is not True for key in (
                "normal_keychain", "authenticated_runtime_and_backup",
                "provider_keychain_denied", "provider_connection_denied"))):
        raise RuntimeError("provisioned credential boundary verification failed")
    return proof


@contextlib.contextmanager
def measurement_cluster(directory, *, output):
    """Start exactly one fresh server per window. All host waits consume the gate budget."""
    owner = os.environ.get("P115_WINDOW_OWNER")
    pipeline = runpy.run_path(str(ROOT / "scripts/review-storage-window.py"))
    ticket = output.with_suffix(".server.json")
    if ticket.exists() or ticket.is_symlink() or output.exists():
        raise ValueError("repeated server admission")
    cpus = os.cpu_count()
    record = dict(window=output.name, lane=output.parent.name, cpus=cpus, backend="postgresql_v1",
                  trial_sha256=digest(directory/"trial.json"), samples=pipeline["host_slot"](cpus))
    pipeline["verify_slot"](record["samples"], cpus)
    with contextlib.ExitStack() as stack:
        record["launch_ns"] = time.monotonic_ns()
        try:
            server = stack.enter_context(POSTGRES["temporary_cluster"](directory, owner))
        except Exception as error:
            record.update(failure=type(error).__name__, failed_ns=time.monotonic_ns(),
                          load_at_failure=os.getloadavg(), free_bytes=shutil.disk_usage(directory).free)
            write(ticket, record)
            raise
        record.update(ready_ns=time.monotonic_ns(), load_at_ready=os.getloadavg(),
                      container_sha256=hashlib.sha256(server[0].encode()).hexdigest())
        write(ticket, record)
        yield server


def run_tls_psql(container, role, password, arguments, sql=""):
    """Synthetic provisioning secrets travel only through stdin/private files."""
    script = r'''
set -eu
umask 077
work=$(mktemp -d /tmp/chainworks-tls-psql.XXXXXXXX)
cleanup() {
    if [ -f "$work/pgpass" ]; then
        size=$(wc -c < "$work/pgpass")
        dd if=/dev/zero of="$work/pgpass" bs=1 count="$size" conv=notrunc 2>/dev/null || true
    fi
    rm -rf "$work"
}
trap cleanup EXIT
trap 'exit 143' TERM
trap 'exit 130' INT
IFS= read -r password
role=$1
shift
printf '127.0.0.1:5432:review_storage:%s:%s\n' "$role" "$password" > "$work/pgpass"
unset password
chmod 600 "$work/pgpass"
env -i PATH="$PATH" PGSSLMODE=verify-full PGSSLROOTCERT=/tmp/ca.crt PGPASSFILE="$work/pgpass" \
    timeout 12 psql --no-password -h 127.0.0.1 -U "$role" -d review_storage "$@"
'''
    return subprocess.run(
        ["docker", "exec", "-i", "-u", "postgres", container, "sh", "-c", script, "psql", role, *arguments],
        input=password + "\n" + sql, text=True, capture_output=True, timeout=15, check=False,
    )


KEYCHAIN_PROVISION_C = QUALIFICATION.KEYCHAIN_REQUIREMENT_C + r"""
#include <CoreFoundation/CoreFoundation.h>
#include <Security/Security.h>
#include <stdio.h>
#include <string.h>

int main(int argc, char **argv) {
    if (argc != 4) {
        fprintf(stderr, "usage: %s <keychain_path> <daemon_path> <account>\n", argv[0]);
        return 2;
    }
    const char *kc_path = argv[1];
    const char *daemon_path = argv[2];
    const char *account = argv[3];
    char kc_pw[256];
    if (!fgets(kc_pw, sizeof(kc_pw), stdin) || !strchr(kc_pw, '\n')) {
        fprintf(stderr, "invalid keychain password input\n");
        return 3;
    }
    kc_pw[strcspn(kc_pw, "\n")] = 0;
    char secret_buf[65536];
    size_t secret_len = fread(secret_buf, 1, sizeof(secret_buf), stdin);
    if (secret_len == 0) {
        fprintf(stderr, "empty secret input\n");
        return 3;
    }

    SecKeychainSetUserInteractionAllowed(false);
    SecKeychainRef kc = NULL;
    OSStatus st = SecKeychainOpen(kc_path, &kc);
    UInt32 kc_status = 0;
    if (st != errSecSuccess || SecKeychainGetStatus(kc, &kc_status) != errSecSuccess) {
        if (kc) CFRelease(kc);
        st = SecKeychainCreate(kc_path, (UInt32)strlen(kc_pw), kc_pw, false, NULL, &kc);
        if (st != errSecSuccess) {
            fprintf(stderr, "SecKeychainCreate failed: %d\n", (int)st);
            return 4;
        }
    }

    SecTrustedApplicationRef app = NULL;
    st = exact_daemon_application(daemon_path, &app);
    if (st != errSecSuccess || !app) {
        fprintf(stderr, "exact daemon requirement failed: %d\n", (int)st);
        return 5;
    }
    CFArrayRef apps = CFArrayCreate(NULL, (const void **)&app, 1, &kCFTypeArrayCallBacks);
    CFStringRef desc = strncmp(account, "review_storage_backup", strlen("review_storage_backup")) == 0
        ? CFSTR("Chainworks Forge review-storage backup")
        : CFSTR("Chainworks Forge review-storage runtime");
    SecAccessRef access = NULL;
    st = SecAccessCreate(desc, apps, &access);
    if (st != errSecSuccess || !access) {
        fprintf(stderr, "SecAccessCreate failed: %d\n", (int)st);
        return 6;
    }
    CFArrayRef acls = NULL;
    if (SecAccessCopyACLList(access, &acls) == errSecSuccess && acls) {
        CFIndex count = CFArrayGetCount(acls);
        for (CFIndex i = 0; i < count; i++) {
            SecACLRef acl = (SecACLRef)CFArrayGetValueAtIndex(acls, i);
            CFArrayRef auths = SecACLCopyAuthorizations(acl);
            if (auths) {
                for (CFIndex j = 0; j < CFArrayGetCount(auths); j++) {
                    if (CFEqual(CFArrayGetValueAtIndex(auths, j), kSecACLAuthorizationChangeACL)) {
                        SecACLSetContents(acl, apps, desc, 0);
                    }
                }
                CFRelease(auths);
            }
        }
        CFRelease(acls);
    }

    CFStringRef svc = CFSTR("com.chainworks.forge.review-storage");
    CFStringRef acct = CFStringCreateWithCString(NULL, account, kCFStringEncodingUTF8);
    CFDataRef val = CFDataCreate(NULL, (const UInt8 *)secret_buf, (CFIndex)secret_len);

    const void *keys[] = { kSecClass, kSecAttrService, kSecAttrAccount, kSecValueData, kSecAttrAccess, kSecUseKeychain, kSecUseAuthenticationUI };
    const void *vals[] = { kSecClassGenericPassword, svc, acct, val, access, kc, kSecUseAuthenticationUIFail };
    CFDictionaryRef attrs = CFDictionaryCreate(NULL, keys, vals, 7, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    st = SecItemAdd(attrs, NULL);
    if (st != errSecSuccess) {
        fprintf(stderr, "SecItemAdd failed: %d\n", (int)st);
        return 7;
    }
    return 0;
}
"""


def verify_signed_credential_boundary(copied, temp_dir, log_dir, *, normal_keychain=False, container_owner=None):
    # This branch owns synthetic fixtures only. A packaged caller's live
    # configuration must never be treated as a fallback fixture.
    with tempfile.TemporaryDirectory(prefix="negative-mode-", dir=temp_dir) as home:
        negative = run([str(copied), "--review-storage-credential-probe"],
                       log_dir / "credential-probe-test-mode.log",
                       env={"MODE": "test", "HOME": home, "TMPDIR": home, "PATH": "/usr/bin:/bin"},
                       cwd=Path(home), timeout=30, observe=(log_dir, "packaged-negative", copied, fingerprint()))
        direct_proof = json.loads(negative)
        if direct_proof.get("production_eligible") is not False:
            raise RuntimeError("fixture mode unexpectedly eligible")
    identity = find_developer_id_identity()
    if identity is None:
        raise RuntimeError("native qualification signing identity unavailable")

    identity_sha1, identity_label = identity
    bundle_dir = temp_dir / "signed-bundle"
    macos_dir = bundle_dir / "Chainworks Forge.app/Contents/MacOS"
    macos_dir.mkdir(parents=True, exist_ok=True)
    app_binary = copied.resolve() if normal_keychain else (macos_dir / "chainworks-forge-daemon").resolve()
    if not normal_keychain:
        shutil.copy2(copied, app_binary)
        app_binary.chmod(0o755)

    if not normal_keychain:
        sign = subprocess.run(
            [
                "codesign", "--force", "--sign", identity_sha1,
                "--options", "runtime", "--identifier", "chainworks-forge-daemon",
                str(app_binary),
            ],
            capture_output=True, text=True, timeout=30, check=False,
        )
        if sign.returncode != 0:
            raise RuntimeError(f"codesign failed for packaged verification: {sign.stderr.strip()}")
    verify_sig = subprocess.run(
        ["codesign", "--verify", "--strict", "--verbose=2", str(app_binary)],
        capture_output=True, text=True, timeout=15, check=False,
    )
    if verify_sig.returncode != 0:
        raise RuntimeError(f"codesign verify failed: {verify_sig.stderr.strip()}")

    ca_cert_path = bundle_dir / "ca.crt"
    ca_key_path = bundle_dir / "ca.key"
    cert_path = bundle_dir / "server.crt"
    key_path = bundle_dir / "server.key"
    csr_path = bundle_dir / "server.csr"
    ext_path = bundle_dir / "server.ext"
    ext_path.write_text(
        "basicConstraints=critical,CA:FALSE\n"
        "keyUsage=critical,digitalSignature,keyEncipherment\n"
        "extendedKeyUsage=serverAuth\n"
        "subjectAltName=IP:127.0.0.1,IP:::1\n"
    )
    subprocess.run(
        [
            "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
            "-keyout", str(ca_key_path), "-out", str(ca_cert_path), "-days", "1",
            "-subj", "/CN=Chainworks-Review-Storage-Probe-CA",
            "-addext", "basicConstraints=critical,CA:TRUE",
            "-addext", "keyUsage=critical,keyCertSign,cRLSign",
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=15,
    )
    subprocess.run(
        [
            "openssl", "req", "-newkey", "rsa:2048", "-nodes",
            "-keyout", str(key_path), "-out", str(csr_path),
            "-subj", "/CN=127.0.0.1",
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=15,
    )
    subprocess.run(
        [
            "openssl", "x509", "-req", "-in", str(csr_path),
            "-CA", str(ca_cert_path), "-CAkey", str(ca_key_path), "-CAcreateserial",
            "-out", str(cert_path), "-days", "1", "-extfile", str(ext_path),
        ],
        check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=15,
    )
    ca_key_path.chmod(0o600)
    key_path.chmod(0o600)
    ca_pem = ca_cert_path.read_text()
    cert_pem = cert_path.read_text()

    provision_src = bundle_dir / "provision.c"
    provision_bin = bundle_dir / "provision"
    provision_src.write_text(KEYCHAIN_PROVISION_C)
    subprocess.run(
        [
            "clang", "-framework", "CoreFoundation", "-framework", "Security",
            str(provision_src), "-o", str(provision_bin),
        ],
        check=True, capture_output=True, text=True, timeout=30,
    )

    tls_container = "chainworks-review-storage-tls-" + uuid.uuid4().hex[:12]
    admin_pw = secrets.token_hex(24)
    mig_pw = secrets.token_hex(24)
    rt_pw = secrets.token_hex(24)
    bk_pw = secrets.token_hex(24)
    kc_pw = secrets.token_hex(24)
    tls_started = False
    try:
        tls_container_id = ATTESTATION["start_fixture"](docker, (
            "run", "--detach", "--rm", "--pull=never", "--name", tls_container,
            "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user", "postgres",
            "-e", "POSTGRES_HOST_AUTH_METHOD=trust",
            "-e", "POSTGRES_DB=review_storage",
            "--publish", "127.0.0.1::5432", IMAGE,
        ), log_dir, container_owner)
        tls_started = True
        tls_port = int(docker("port", tls_container, "5432/tcp").rsplit(":", 1)[1])
        deadline = time.monotonic() + 30
        while True:
            ready = subprocess.run(
                ["docker", "exec", tls_container, "pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=3,
            )
            if ready.returncode == 0:
                break
            if time.monotonic() >= deadline:
                raise RuntimeError("isolated TLS PostgreSQL startup timed out")
            time.sleep(0.2)

        subprocess.run(
            ["docker", "exec", "-i", tls_container, "sh", "-c", "cat > /tmp/ca.crt && chmod 644 /tmp/ca.crt"],
            input=ca_pem, text=True, check=True, timeout=10,
        )
        subprocess.run(
            ["docker", "exec", "-i", tls_container, "sh", "-c", "cat > /tmp/server.crt && chmod 644 /tmp/server.crt"],
            input=cert_pem, text=True, check=True, timeout=10,
        )
        subprocess.run(
            ["docker", "exec", "-i", tls_container, "sh", "-c", "cat > /tmp/server.key && chmod 600 /tmp/server.key"],
            input=key_path.read_text(), text=True, check=True, timeout=10,
        )
        subprocess.run(
            [
                "docker", "exec", "-i", tls_container,
                "psql", "-h", "127.0.0.1", "-U", "postgres", "-d", "review_storage", "-v", "ON_ERROR_STOP=1",
            ],
            input=(
                "ALTER SYSTEM SET ssl = on;\n"
                "ALTER SYSTEM SET ssl_cert_file = '/tmp/server.crt';\n"
                "ALTER SYSTEM SET ssl_key_file = '/tmp/server.key';\n"
                f"ALTER ROLE postgres PASSWORD '{admin_pw}';\n"
            ),
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, timeout=15,
        )
        subprocess.run(
            [
                "docker", "exec", tls_container, "sh", "-c",
                'printf "local all all scram-sha-256\\nhostssl all all 0.0.0.0/0 scram-sha-256\\nhostssl all all ::/0 scram-sha-256\\n" > "$PGDATA/pg_hba.conf" && pg_ctl -D "$PGDATA" reload',
            ],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, timeout=15,
        )

        role_sql = f"""
SET password_encryption = 'scram-sha-256';
CREATE ROLE review_storage_migration LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS NOINHERIT PASSWORD '{mig_pw}';
CREATE ROLE review_storage_runtime LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS NOINHERIT PASSWORD '{rt_pw}';
CREATE ROLE review_storage_backup LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS NOINHERIT PASSWORD '{bk_pw}';
REVOKE CREATE ON DATABASE review_storage FROM PUBLIC;
{POSTGRES["provision_schema"]()}
INSERT INTO review_storage_candidates VALUES (
    'tls-backup-probe', 'tls-run', 'request-hash', 'manifest-hash', '{{"probe":"резервная копия"}}', 1
);
INSERT INTO review_storage_outputs VALUES (
    'tls-backup-probe', 'proposal_review_tls', 'tls-scope', 'body-hash', 6, 'application/octet-stream', decode('0001ff3b275c','hex')
);
INSERT INTO review_storage_decisions VALUES (
    'tls-backup-probe', 'fragment-1', 'proposal_review_tls', 'decision-1', 'selector', 'source-hash',
    'tls-scope', 'decision-hash', 6, 'application/octet-stream', decode('ff00013b275c','hex')
);
"""
        role_setup = run_tls_psql(tls_container, "postgres", admin_pw, ["-v", "ON_ERROR_STOP=1"], role_sql)
        if role_setup.returncode != 0:
            raise RuntimeError("isolated TLS role/schema provisioning failed")

        # Verify distinct role privileges directly against PostgreSQL over TLS.
        for username, password in (("review_storage_runtime", rt_pw), ("review_storage_backup", bk_pw)):
            check = run_tls_psql(tls_container, username, password, ["-At"], POSTGRES["role_check_sql"](username))
            if check.returncode != 0 or check.stdout.strip() != "t":
                raise RuntimeError(f"{username} privilege verification failed")

        bk_denied = run_tls_psql(
            tls_container, "review_storage_backup", bk_pw, ["-v", "ON_ERROR_STOP=1"],
            "INSERT INTO review_storage_candidates VALUES('x','x','x','x','{}',0);\n",
        )
        if bk_denied.returncode == 0:
            raise RuntimeError("review_storage_backup was unexpectedly allowed to INSERT")

        keychain_path = bundle_dir / "probe.keychain-db"
        connection_fields = {
            "contract_version": "review_storage_v1",
            "host": "127.0.0.1",
            "port": tls_port,
            "database": "review_storage",
            "username": "review_storage_runtime",
            "tls_root_certificate_pem": ca_pem,
            "execution_store_id": str(uuid.uuid4()),
        }
        connection_identity = json.dumps(connection_fields)
        backup_connection_identity = json.dumps({**connection_fields, "username": "review_storage_backup"})
        entries = {
            "review_storage_runtime":rt_pw,
            "review_storage_runtime_connection":connection_identity,
            "review_storage_backup":bk_pw,
            "review_storage_backup_connection":backup_connection_identity,
        }
        credential_scope = QUALIFICATION.normal_keychain_credentials(app_binary, entries) if normal_keychain else contextlib.nullcontext()
        with credential_scope as provisioning:
            if not normal_keychain:
                for account, payload in (
                    ("review_storage_runtime", rt_pw),
                    ("review_storage_runtime_connection", connection_identity),
                    ("review_storage_backup", bk_pw),
                    ("review_storage_backup_connection", backup_connection_identity),
                ):
                    subprocess.run(
                        [str(provision_bin), str(keychain_path), str(app_binary), account],
                        input=kc_pw + "\n" + payload, text=True, check=True, capture_output=True, timeout=15,
                    )
                keychain_path.chmod(0o600)

            config_path = bundle_dir / "review-storage.json"
            write(config_path, {
                "contract_version": "review_storage_v1",
                "fixture": False,
                "host": "127.0.0.1",
                "port": tls_port,
                "database": "review_storage",
                "username": "review_storage_runtime",
            })
            config_path.chmod(0o600)

            probe_env = os.environ.copy()
            probe_env["MODE"] = "packaged-app"
            probe_env["CHAINWORKS_REVIEW_STORAGE_CONFIG"] = str(config_path)
            probe_env.pop("CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN", None)
            if not normal_keychain:
                probe_env["CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN"] = str(keychain_path)
            if normal_keychain:
                existing_proof = provisioned_boundary(app_binary, log_dir, probe_env)
            with observer()["record"](log_dir, "packaged-credential",
                    [str(app_binary), "--review-storage-credential-probe"], app_binary, fingerprint()) as invocation:
                signed_probe = subprocess.run(invocation, env=probe_env, capture_output=True, text=True,
                                              timeout=60, check=False)
        (log_dir / "credential-probe-signed.log").write_text(
            f"exit={signed_probe.returncode}\nstdout={signed_probe.stdout}\nstderr={signed_probe.stderr}\n"
        )
        if signed_probe.returncode != 0:
            raise RuntimeError(f"signed credential probe failed with exit {signed_probe.returncode}")
        proof = json.loads(signed_probe.stdout)
        proof["direct_probe"] = direct_proof
        if normal_keychain:
            proof["provisioned_read_only"] = existing_proof
        proof["signing_identity"] = identity_label
        proof["tls_scram_roles_verified"] = True
        if normal_keychain:
            proof["normal_keychain_provisioning"] = {**provisioning, "owned_items_cleanup_verified":True}
        boundary_verified = (
            proof.get("signed_hardened_daemon_and_acl_verified") is True
            and proof.get("provider_keychain_denial_verified") is True
            and proof.get("provider_connection_denial_verified") is True
            and proof.get("backup_export_restore_verified") is True
            and proof.get("backup_export_format") == "native_logical_v1"
            and proof.get("probe_keychain_override") is (not normal_keychain)
            and proof.get("production_eligible") is normal_keychain
            and proof.get("error_code") is None
        )
        if not boundary_verified:
            raise RuntimeError(
                f"signed credential probe did not satisfy boundary proof: error={proof.get('error_code')} production_eligible={proof.get('production_eligible')}"
            )
        return proof, normal_keychain
    finally:
        if tls_started:
            subprocess.run(
                ["docker", "stop", "--time", "3", tls_container_id],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10,
            )


def check_installation(copied,directory,environment,receipt):
    installation=runpy.run_path(str(ROOT/"scripts/review-storage-installation.py"))
    installation["qualify"](copied,directory,environment,receipt,globals())


def main():
    gate_start = time.monotonic_ns()
    directory = Path(os.environ.get(
        "CHAINWORKS_REVIEW_STORAGE_REPORT_DIR",
        str(ROOT / "docs/evidence/review-storage" / time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())),
    )).resolve()
    directory.mkdir(parents=True, exist_ok=True)
    container_owner = os.environ.pop("CHAINWORKS_REVIEW_STORAGE_CONTAINER_OWNER", None)
    budget_path = Path(os.environ.get(
        "CHAINWORKS_REVIEW_STORAGE_BUDGETS",
        str(ROOT / "docs/evidence/review-storage/trial-budgets.json"),
    ))
    budgets = json.loads(budget_path.read_text())
    write(directory / "registered-budgets.json", budgets)
    receipt = {
        "schema_version": "review_storage_gate_receipt_v6",
        "revision": V6["REVISION"], "declaration_sha256": V6["DECLARATION"],
        "source_sha256": fingerprint(), "binary_sha256": "",
        "behavior": "not_run", "load": "not_run", "recovery": "not_run",
        "normalization": "not_run", "installation": "not_run",
        "production_eligible": False, "budgets": budgets,
        "evidence_directory": str(directory),
    }
    container = "chainworks-review-storage-" + uuid.uuid4().hex[:12]
    started = False
    boundary = runpy.run_path(str(ROOT / "scripts/review-storage-execution-boundary.py"))
    final_execution = None
    temp_dir = Path(tempfile.mkdtemp(prefix="review-storage-gate-")).resolve()
    try:
        original_binary = os.environ.get("CHAINWORKS_REVIEW_STORAGE_BINARY")
        copied = directory / "control-plane"
        identity = None
        credential_mode = os.environ.get("CHAINWORKS_REVIEW_STORAGE_CREDENTIAL_MODE", "isolated-fixture")
        receipt["credential_mode"] = credential_mode
        if digest(V6["CONTRACT"]) != V6["DECLARATION"]:
            raise RuntimeError("unregistered rollout declaration")
        if credential_mode not in ("provisioned-read-only", "isolated-fixture"):
            raise RuntimeError("unknown credential qualification mode")
        if credential_mode == "provisioned-read-only" and not original_binary:
            raise RuntimeError("provisioned qualification requires the running signed binary")
        if original_binary:
            original_binary = Path(original_binary).resolve(strict=True)
            identity = retain_candidate(original_binary, copied, True, receipt["source_sha256"], temp_dir)

        # Only the read-only credential subprocess receives the production
        # configuration. All matrix and recovery work uses its own fixtures.
        credential_env = os.environ.copy()
        for key in ("CHAINWORKS_REVIEW_STORAGE_CONFIG", "CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG",
                    "CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN", "MODE"):
            os.environ.pop(key, None)
        if credential_mode == "provisioned-read-only":
            initial_boundary = provisioned_boundary(copied, directory, credential_env)
            write(directory / "credential-boundary.json", initial_boundary)
        free = shutil.disk_usage(ROOT).free
        if free < budgets["minimum_free_disk_bytes"]:
            raise RuntimeError("operating_budget_exceeded: free disk")
        if any(budgets[name] <= 0 for name in ("rpo_seconds", "rto_seconds", "backup_pause_seconds")):
            raise RuntimeError("invalid operating budgets")
        if budgets["new_paid_services_allowed"]:
            raise RuntimeError("this local gate provisions only cached unpaid infrastructure")
        run(["./scripts/lint-rollout-contract",
             "docs/evidence/rollout-contract/review-storage/rollout-contract.json"],
            directory / "declaration.log")
        run([sys.executable, "scripts/review-storage-v6-test.py"],
            directory / "v6-regression.log")
        run([sys.executable, "scripts/review-storage-load-test.py"],
            directory / "load-measurement-regression.log")
        writer_trace = run([sys.executable, "scripts/review-storage-writer-trace-test.py"],
                           directory / "writer-trace-correlation.log")
        writer_counts = re.findall(r"(?m)^Ran ([0-9]+) tests? in [^\r\n]+$", writer_trace)
        writer_ok = re.findall(r"(?m)^OK$", writer_trace)
        if writer_counts != ["13"] or len(writer_ok) != 1:
            raise RuntimeError("writer trace regression requires 13 executed, unskipped OK tests")
        run([sys.executable, "scripts/review-storage-native-qualification-test.py"],
            directory / "native-provisioning-regression.log")
        run([sys.executable, "scripts/review-storage-fingerprint-test.py"],
            directory / "source-binding-regression.log")
        run([sys.executable, "scripts/review-storage-gate-test.py"],
            directory / "retained-artifact-regression.log")
        run([sys.executable, "scripts/review-storage-backup-acl-check-test.py"],
            directory / "backup-role-column-regression.log")
        run([sys.executable, "scripts/execution-isolation-gate-test.py"],
            directory / "isolation-gate-regression.log")
        run([sys.executable, "scripts/review-storage-process-test.py"],
            directory / "owned-process-regression.log")
        run([sys.executable, "scripts/review-storage-attestation-test.py"],
            directory / "attestation-ownership-regression.log")
        run([sys.executable, "scripts/execution-isolation-keychain-check-test.py"],
            directory / "isolation-selection-regression.log")
        run([sys.executable, "scripts/review-storage-execution-boundary-test.py"],
            directory / "execution-boundary-regression.log")
        run([sys.executable, "scripts/review-storage-execution-trace-audit-test.py"],
            directory / "execution-trace-audit-regression.log")
        print("Starting isolated PostgreSQL 17 for native storage proofs", flush=True)
        container_id = ATTESTATION["start_fixture"](docker, ("run", "--detach", "--rm", "--pull=never", "--name", container,
               "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user", "postgres",
               "-e", "POSTGRES_HOST_AUTH_METHOD=trust", "-e", "POSTGRES_DB=review_storage",
               "--publish", "127.0.0.1::5432", IMAGE), directory, container_owner)
        started = True
        port = int(docker("port", container, "5432/tcp").rsplit(":", 1)[1])
        deadline = time.monotonic() + 30
        while True:
            ready = subprocess.run(["docker", "exec", container, "pg_isready", "-h", "127.0.0.1", "-U", "postgres"],
                                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=3)
            if ready.returncode == 0:
                break
            if time.monotonic() >= deadline:
                raise RuntimeError("isolated PostgreSQL startup timed out")
            time.sleep(.2)
        environment = os.environ.copy()
        environment["CHAINWORKS_REVIEW_STORAGE_TEST_POSTGRES"] = f"postgres://postgres@127.0.0.1:{port}/review_storage"
        environment["REVIEW_STORAGE_TEST_DATABASE_URL"] = environment["CHAINWORKS_REVIEW_STORAGE_TEST_POSTGRES"]
        environment["REVIEW_STORAGE_TEST_INSTANCE"] = POSTGRES["provision_disposable"](container_id, port)
        environment["P115_POSTGRES_SEED"] = str(temp_dir/"accepted-seed")
        environment["MODE"] = "test"
        environment["CHAINWORKS_REVIEW_STORAGE_RUNTIME_REPORT"] = str(directory)
        environment["RUST_MIN_STACK"] = "8388608"
        environment["CHAINWORKS_AUTO_CACHE_CLEANUP"] = "0"
        environment["CARGO_BUILD_JOBS"] = "2"
        environment["CHAINWORKS_REVIEW_STORAGE_BUDGETS"] = str(budget_path.resolve())
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        dependency_log = run([str(ROOT/"scripts/cargo-managed"), "tree", "--locked", "--offline",
                "--manifest-path", str(ROOT/"control-plane/Cargo.toml"), "--workspace", "--edges",
                "normal,build,dev", "--prefix", "none"], directory/"dependency-tree.log",env=environment)
        if not dependency_log.strip() or re.search(r"(?i)\b(?:libsqlite3[-_]sys|rusqlite|sqlx-sqlite|sqlite3?)\b", dependency_log):
            raise RuntimeError("sqlite_execution_dependency")
        receipt["dependency_tree_sha256"] = digest(directory/"dependency-tree.log")
        stages = (
            ("managed-postgres", ["-p","daemon","--lib","review_storage::managed::tests::"]),
            ("process-quarantine", ["-p","daemon","--test","review_context_quarantine"]),
            ("postgres-quarantine", ["-p","mcp-server","--test","review_evidence","upgrade_quarantine::"]),
            ("postgres-idea-access", ["-p","mcp-server","--test","review_evidence","p113_idea_seed_"]),
            ("p083-invariants", ["-p","db","--test","proposal_083_migrations"]),
            ("storage", ["-p", "db", "--test", "review_storage"]),
            ("session-storage", ["-p", "db", "--test", "session_storage"]),
            ("execution-storage", ["-p", "db", "--test", "execution_storage"]),
            ("advance-dispatch", ["-p", "db", "--lib", "session_store::authority::advance::tests::"]),
            ("advance-lifecycle", ["-p", "db", "--lib", "session_store::authority::advance_lifecycle::tests::"]),
            ("advance-wakeup", ["-p", "engine", "--lib", "executor::advance_dispatch_tests::"]),
            ("postgres-queue", ["-p", "db", "--test", "postgres_queue"]),
            ("control-manifest", ["-p", "engine", "--lib", "control_plane_manifest_cannot_use_an_unmodified_provider_receipt"]),
            ("native-publication", ["-p", "db", "--lib", "repos::workflow_outputs::native::tests::"]),
            ("publication-delivery", ["-p", "db", "--lib", "session_store::authority::native::tests::"]),
            ("control-mcp-replay", ["-p", "mcp-server", "--lib", "p081_idempotency"]),
            ("control-approval", ["-p", "engine", "--test", "integration", "test_resolve_approval"]),
            ("checkpoint-order", ["-p", "engine", "--test", "integration"]),
            ("operator-audit-refusal", ["-p", "mcp-server", "--lib"]),
            ("operator-completion", ["-p", "mcp-server", "--test", "proposal_088_code_writer_completion_readback"]),
            ("stage-owner", ["-p", "db", "--lib", "repos::stages::postgres::tests::"]),
            ("transition-owner", ["-p", "db", "--lib", "session_store::authority::native::transition::tests::"]),
            ("transition-progress", ["-p", "db", "--lib", "session_store::progress::transition_tests::"]),
            ("transition-cursor", ["-p", "db", "--lib", "repos::workflow_conflicts::transition_tests::"]),
            ("search-admission", ["-p", "db", "--lib", "review_storage::search::admission::tests::"]),
            ("file-catalog", ["-p", "db", "--lib", "repos::p114_rollout::catalog::tests::"]),
            ("transition-inputs", ["-p", "db", "--lib", "session_store::transition_inputs::tests::"]),
            ("invoke-selection", ["-p", "db", "--lib", "session_store::authority::queue::tests::"]),
            ("operator-projections", ["-p", "db", "--lib", "repos::projections::operator_tests::"]),
            ("control-commit", ["-p", "db", "--lib", "session_store::authority::control::tests::"]),
            ("run-list-owner", ["-p", "db", "--lib", "repos::projections::postgres_tests::"]),
            ("checkpoint-backlog", ["-p", "db", "--lib", "repos::projection_invalidation::tests::checkpoint_"]),
            ("run-owner", ["-p", "db", "--lib", "repos::runs::postgres::tests::"]),
            ("operator-receipts", ["-p", "db", "--lib", "repos::command_journal::postgres_tests::"]),
            ("private-submission", ["-p", "db", "--lib", "repos::workflow_outputs::submissions::native_tests::"]),
            ("execution-scopes", ["-p", "db", "--lib", "repos::execution_source_scopes::tests::"]),
            ("candidate-leases", ["-p", "db", "--lib", "review_storage::candidates::postgres_tests::"]),
            ("publication-owner", ["-p", "db", "--lib", "session_store::authority::publication::tests::"]),
            ("event-archives", ["-p", "db", "--lib", "review_storage::recovery::archive_tests::"]),
            ("execution-recovery", ["-p", "db", "--lib", "session_store::authority::recovery::tests::"]),
            ("steward-owner", ["-p", "db", "--lib", "repos::steward::postgres::tests::"]),
            ("snapshot-owner", ["-p", "db", "--test", "search_snapshot_owner"]),
            ("visible-page-snapshot", ["-p", "db", "--lib"]),
            ("progress-batch", ["-p", "db", "--lib", "session_store::progress::tests::"]),
            ("session-backup", ["-p", "db", "--lib", "session_store::backup::tests::"]),
            ("process-crash", ["-p", "db", "--lib", "review_storage_process_crash_matrix"]),
            ("lifecycle", ["-p", "db", "--test", "review_storage_lifecycle"]),
            ("lifecycle-worker", ["-p", "db", "--lib", "review_storage::lifecycle::tests"]),
            ("runtime-restore", ["-p", "db", "--lib", "review_storage::lifecycle::runtime_restore_tests"]),
            ("lifecycle-completion", ["-p", "db", "--test", "review_storage_lifecycle_completion"]),
            ("deferred-repair", ["-p", "db", "--lib", "review_storage::repair::repair_tests"]),
            ("local-validation", ["-p", "db", "--lib", "repos::workflow_outputs::objects::validation_tests"]),
            ("borrowed-read-isolation", ["-p", "db", "--lib", "review_storage_borrowed_preflight_"]),
            ("validation-pin-capacity", ["-p", "db", "--lib", "review_storage_validation_pins_enforce_capacity_without_evicting_working_set"]),
            ("native-deferred-repair", ["-p", "db", "--test", "review_storage_repair"]),
            ("accepted-list", ["-p", "db", "--test", "review_context", "mandatory_list"]),
            ("normalized-list", ["-p", "db", "--test", "review_context", "normalized_list"]),
            ("source-metadata-work", ["-p", "db", "--lib", "repos::review_source_access::writer_metadata_tests::queued_writer_reduces_actual_sql_work_on_pinned_graph"]),
            ("source-metadata-guards", ["-p", "db", "--lib", "repos::review_source_access::writer_metadata_tests::guards::"]),
            ("source-input-batch-work", ["-p", "db", "--lib", "repos::review_source_access::writer_metadata_tests::queued_writer_batch_reduces_actual_sql_work_on_pinned_graph"]),
            ("source-input-batch-guards", ["-p", "db", "--lib", "repos::review_source_access::writer_metadata_tests::batch_guards::"]),
            ("assignment-references", ["-p", "engine", "--lib", "assignment_retry_tests"]),
            ("search-bounds", ["-p", "db", "--lib", "review_storage::search"]),
            ("native-backup", ["-p", "db", "--lib", "review_storage::recovery::tests::native_logical_export_restores_without_live_schema"]),
            ("cold-candidate-page", ["-p", "db", "--lib", "review_storage::recovery::tests::cold_capture_page_preserves_request_order_and_rejects_cross_candidate_bytes"]),
            ("run-list-release", ["-p", "mcp-server", "--lib", "tools::runs::tests::runs_list_"]),
            ("retry-instruction-admission", ["-p", "engine", "--lib", "executor::tests::proposal_065_"]),
            ("retry-instruction-commands", ["-p", "engine", "--test", "proposal_065_operator_retry_instruction"]),
            ("bilingual-search", ["-p", "db", "--lib", "review_storage::search::tests::bilingual_p113_postgresql_preserves_citations_and_access"]),
            ("workflow-regression", ["-p", "db", "--test", "workflow_outputs"]),
            ("source-release", ["-p", "db", "--test", "review_source_access"]),
            ("run-advancement", ["-p", "engine", "--test", "integration", "run_advancement_"]),
            ("connect-checkpoint", ["-p", "engine", "--test", "integration", "test_state_11_to_state_12_happy_path"]),
            ("manual-checkpoint", ["-p", "engine", "--test", "integration", "test_simple_manual_gate_no_regression"]),
            ("approval-replay", ["-p", "engine", "--test", "integration", "test_resolve_approval_"]),
            ("file-approval-link", ["-p", "engine", "--lib", "proposal_094_links_boundary_approval_request_to_created_approval"]),
            ("native-settlement", ["-p", "engine", "--test", "review_context", "review_storage_postgres_native_review_settlement_round_trips"]),
            ("cold-fan-in", ["-p", "engine", "--test", "review_context", "cold_fan_in::"]),
            ("accepted-list-seed", ["-p", "engine", "--test", "review_context", "review_context_api_normal_flow_round_trips_three_reviews_and_both_refine_routes"]),
            ("coordinator-claims", ["-p", "db", "--lib", "advance_claim"]),
            ("empty-noninvoke-work", ["-p", "db", "--lib", "repos::work_items::noninvoke_absence_tests::empty_noninvoke_reduces_actual_sql_work"]),
            ("noninvoke-positive-work", ["-p", "db", "--lib", "repos::work_items::noninvoke_absence_tests::combined_noninvoke_reduces_positive_sql_work"]),
            ("empty-noninvoke-guards", ["-p", "db", "--lib", "repos::work_items::noninvoke_absence_tests::empty_noninvoke_guards_"]),
            ("provider-session-writer", ["-p", "db", "--lib", "repos::provider_sessions::writer_admission_tests::"]),
            ("coordinator-progress-and-ownership", ["-p", "engine", "--lib", "native_advance_"]),
            ("queue-wakeup", ["-p", "engine", "--lib", "executor::queue_wakeup_tests::"]),
            ("local-aggregate-settlement", ["-p", "engine", "--lib", "review_storage_full_large_aggregate_settlement_has_no_filesystem_reads"]),
            ("system-approval-link", ["-p", "engine", "--lib", "orchestrator::tests::versioned_boundary_outputs::p117_boundary_approval_uses_exact_versions_without_workflow_files"]),
            ("accepted-invocation-replay", ["-p", "engine", "--lib", "review_storage_post_accept_recovery"]),
            ("native-invoke-continuation", ["-p", "engine", "--lib"]),
            ("prepared-invocation-replay", ["-p", "engine", "--lib", "review_storage_pre_accept_recovery"]),
            ("command-intent-lookup", ["-p", "db", "--test", "command_idempotency_lookup"]),
            ("admission", ["-p", "engine", "--lib", "review_storage_activation"]),
            ("rollout-preflight", ["-p", "engine", "--lib", "rollout_contract_preflight"]),
            ("normative-cases", ["-p", "engine", "--test", "review_storage_normative_cases"]),
            ("native-api", ["-p", "mcp-server", "--lib", "tools::review_storage"]),
            ("native-operator-dispatch", ["-p", "mcp-server", "--lib", "review_storage_listed_lifecycle_aliases_reach_native_handlers"]),
            ("exact-output-uri", ["-p", "mcp-server", "--test", "review_evidence", "numeric_output_uri"]),
            ("accepted-list-errors", ["-p", "mcp-server", "--test", "review_evidence", "accepted_list_errors"]),
            ("graphql-policy-race", ["-p", "graphql-server", "--lib", "policy_race_has_snapshot_expired_code"]),
            ("publication-timing", ["-p", "mcp-server", "--lib", "http::tests::review_storage_native_arrival_matches_the_registered_submit_tool"]),
            ("provider-boundary", ["-p", "acp", "--lib", "storage_credentials"]),
            ("execution-startup", ["-p", "daemon", "--test", "execution_startup"]),
            ("credential-loader", ["-p", "daemon", "--lib", "review_storage"]),
            ("storage-worker-shutdown", ["-p", "daemon", "--bin", "control-plane", "shutdown_"]),
            ("proof-recovery", ["-p", "db", "--lib", "review_storage::recovery::proof_"]),
            ("human-file-release", ["-p", "db", "--lib", "repos::human_files::release_tests::"]),
            ("proof-release", ["-p", "db", "--lib", "repos::workflow_outputs::proofs::release_tests::"]),
            ("source-history-work", ["-p", "db", "--test", "source_history_work"]),
            ("human-file-http", ["-p", "graphql-server", "--lib", "server::tests::human_files::"]),
            ("workflow-conflict-read", ["-p", "db", "--test", "proposal_017_workflow_conflict_persistence", "workflow_conflict_read_"]),
            ("frozen-plan-cache", ["-p", "workflow", "--lib", "compiler::snapshot_"]),
            ("command-plan-preparation", ["-p", "engine", "--lib", "command_handler::post_approval_preparation_tests::"]),
            ("writer-owner-trace", ["-p", "db", "--lib", "writer::owner::diagnostic_tests::"]),
            ("workflow-self-loop", ["-p", "engine", "--test", "integration", "test_self_loop_transition_creates_next_iteration_before_reentering"]),
            ("workflow-end-preservation", ["-p", "engine", "--test", "integration", "test_end_state_"]),
            ("run-retry-payload", ["-p", "domain", "--lib", "retry_authority::retry_run_compat_tests::"]),
            ("fts-release-work", ["-p", "db", "--lib", "review_storage::search::fts_release_tests::fts_release_queued_metadata_avoids_repeated_raw_sql_on_actual_search"]),
            ("fts-release-policy", ["-p", "db", "--lib", "review_storage::search::fts_release_tests::fts_release_rechecks_changed_policy_before_retaining_real_page"]),
            ("advance-prefix-ownership", ["-p", "engine", "--lib", "executor::advance_claim_prefix"]),
            ("advance-prefix-eligibility", ["-p", "db", "--lib", "repos::work_items::advance_prefix_tests::"]),
            ("invoke-scheduler-commit", ["-p", "engine", "--lib", "executor::invoke_scheduler_commit_tests::"]),
            ("startup-projection-drain", ["-p", "engine", "--lib", "recovery::startup_projection_tests::"]),
        )
        receipt["behavior"] = "fail"
        receipt["behavior_counts"] = {"postgresql": {}}
        failures = []
        lane = "postgresql"
        for label, args in sorted(stages, key=lambda row: row[0] != "accepted-list-seed"):
            print(f"Running {lane} {label}", flush=True)
            test_flags = ["--test-threads=1"]
            if label == "native-invoke-continuation":
                test_flags.extend(["--ignored", "--exact",
                                   "executor::accepted_output_replay_tests::native_publication_alone_owns_stage_followthrough",
                                   "executor::accepted_output_replay_tests::empty_task_closes_its_claim_before_terminal_sweep"])
            if label == "checkpoint-order":
                test_flags.extend(["--ignored", "--exact",
                                   "approval_waits_for_durable_progress_before_replacing_a_waiting_run",
                                   "blocked_approval_allows_an_independent_retry_to_commit",
                                   "blocked_approval_excludes_a_retry_reusing_its_request",
                                   "approval_preserves_a_checkpoint_after_its_publisher_failed",
                                   "approval_imported_manual_gate_publishes_once_and_replays_with_every_local_reader_busy",
                                   "retry_failed_manual_gate_preserves_authority_and_replays_with_every_local_reader_busy",
                                   "create_idea_and_read_shared_origins_with_every_local_reader_busy",
                                   "start_run_freezes_the_plan_and_first_advance_with_every_local_reader_busy",
                                   "compute_start_dispatches_once_with_every_local_reader_busy",
                                   "search_disable_advances_the_release_frontier_without_a_local_connection"])
            if label == "visible-page-snapshot":
                test_flags.extend(["--ignored", "--exact",
                                   "repos::review_source_access::search_postgres::page::tests::visible_union_reuses_exact_nodes_only_in_the_current_snapshot"])
            if label in ("operator-completion", "local-validation"):
                test_flags.append("--include-ignored")
            if label == "session-backup":
                test_flags.append("session_store::backup::startup::tests::")
            if label == "operator-audit-refusal":
                test_flags.extend(["--include-ignored", "--exact",
                                   "tools::runs::tests::operator_response_reads_committed_transport_without_local_readers",
                                   "server::tests::unavailable_audit_owner_rejects_approval_before_dispatch_with_storage_error",
                                   "server::tests::proposal_081_audit_budget_safe_mode_denies_state_changing_mcp_call"])
            if label in ("stage-owner", "transition-owner", "transition-progress", "transition-cursor", "transition-inputs", "file-catalog", "search-admission", "invoke-selection", "operator-projections", "event-archives", "advance-dispatch", "advance-lifecycle", "control-session-replay", "control-completion-replay", "control-commit", "run-list-owner", "run-owner", "operator-receipts", "native-publication", "native-completion-projection", "publication-delivery", "private-submission", "execution-scopes", "candidate-leases", "postgres-queue", "publication-owner", "steward-owner", "snapshot-owner", "execution-recovery", "execution-storage", "session-storage", "session-backup", "storage", "process-crash", "lifecycle", "lifecycle-worker", "runtime-restore", "borrowed-read-isolation", "validation-pin-capacity", "native-deferred-repair", "source-metadata-work", "source-metadata-guards", "source-input-batch-work", "source-input-batch-guards", "empty-noninvoke-work", "noninvoke-positive-work", "empty-noninvoke-shapes", "accepted-list-snapshots", "assignment-references", "assignment-snapshots", "search-bounds", "native-backup", "bilingual-search", "native-settlement", "cold-fan-in", "normative-cases", "proof-recovery", "source-history-work", "fts-release-work", "fts-release-policy"):
                test_flags.append("--include-ignored")
            if label in ("accepted-list-seed", "source-metadata-work", "source-input-batch-work", "empty-noninvoke-work", "noninvoke-positive-work", "empty-noninvoke-shapes", "fts-release-work", "fts-release-policy"):
                test_flags.append("--exact")
            if label == "search-bounds":
                test_flags.extend(["--skip", "fts_release_tests"])
            stage_env, stage_root, stage_logs = environment, ROOT, directory
            if label == "accepted-list-seed":
                stage_env = {**environment, "CHAINWORKS_REVIEW_STORAGE_LOAD_SEED": str(temp_dir / "accepted-seed")}
            expected = {"deferred-repair": 5, "cold-candidate-page": 1, "run-list-release": 7, "retry-instruction-admission": 2, "retry-instruction-commands": 13, "advance-dispatch": 7, "advance-lifecycle": 7, "advance-wakeup": 5, "coordinator-progress-and-ownership": 13, "control-manifest": 1, "native-publication": 2, "publication-delivery": 7, "control-mcp-replay": 3, "control-approval": 5, "checkpoint-order": 10, "operator-audit-refusal": 3, "operator-completion": 4, "native-invoke-continuation": 2, "operator-projections": 4, "stage-owner": 3, "transition-owner": 19, "file-catalog": 4, "search-admission": 3, "transition-progress": 4, "transition-cursor": 4, "transition-inputs": 6, "invoke-selection": 3, "control-commit": 29, "run-list-owner": 3, "checkpoint-backlog": 3, "run-owner": 2, "operator-receipts": 4, "private-submission": 7, "execution-scopes": 13, "candidate-leases": 4, "postgres-queue": 1, "publication-owner": 1, "steward-owner": 4, "snapshot-owner": 24, "visible-page-snapshot": 1, "event-archives": 3, "execution-startup": 5, "execution-recovery": 11, "session-storage": 12, "session-backup": 18, "execution-storage": 14, "progress-batch": 2, "local-validation": 5, "source-input-batch-work": 1, "source-input-batch-guards": 5, "queue-wakeup": 9, "empty-noninvoke-work": 1, "noninvoke-positive-work": 1, "empty-noninvoke-guards": 10, "provider-session-writer": 8, "proof-recovery": 19, "human-file-release": 7, "proof-release": 2, "source-history-work": 2, "human-file-http": 4, "workflow-conflict-read": 3, "frozen-plan-cache": 17, "command-plan-preparation": 20, "writer-owner-trace": 4, "workflow-self-loop": 1, "workflow-end-preservation": 3, "run-retry-payload": 3, "fts-release-work": 1, "fts-release-policy": 1, "advance-prefix-ownership": 8, "advance-prefix-eligibility": 9, "invoke-scheduler-commit": 3, "startup-projection-drain": 4}.get(label)
            count = behavior_count([str(ROOT / "scripts/cargo-managed"), "test", "--locked", "--offline",
                          "--manifest-path", str(stage_root / "control-plane/Cargo.toml"), *args,
                          "--", *test_flags], stage_logs / f"{label}.log", expected, stage_env, stage_root, failures, lane)
            if count is not None:
                receipt["behavior_counts"][lane][label] = count
        if failures:
            write(directory / "behavior-failures.json", failures)
            raise RuntimeError(f"{len(failures)} behavior groups failed, first failure in "
                               f"{failures[0]['lane']} {failures[0]['label']}")
        normalized = {key:receipt["behavior_counts"][lane][key] for key in
                      ("normalized-list","storage","lifecycle","assignment-references")}
        if any(n <= 0 for n in normalized.values()):
            raise RuntimeError("incomplete PostgreSQL normalization or generation checks")
        receipt["normalization_sha256"] = V6["seal"](directory/"normalization-measurements.json",
            {"backend":"postgresql_v1", "counts":normalized, "source_sha256":receipt["source_sha256"],
             "logs":{k:digest(directory/(k+".log")) for k in normalized}})
        receipt["normalization"] = "pass"
        backup_acl = runpy.run_path(str(ROOT / "scripts/review-storage-backup-acl-check.py"))
        write(directory / "backup-role-column-privileges.json",
              backup_acl["check"](container_id, container, port, directory, environment, run,
                                  container_owner))
        bilingual_path = directory / "bilingual-search.json"
        if not bilingual_path.is_file():
            raise RuntimeError("bilingual-search.json proof missing")
        bilingual_bytes = bilingual_path.read_bytes()
        bilingual = json.loads(bilingual_bytes)
        receipt["bilingual_search_sha256"] = hashlib.sha256(bilingual_bytes).hexdigest()
        pg_metrics = bilingual.get("postgresql_candidate", {})
        if (
            bilingual.get("passed") is not True
            or bilingual.get("manifest_verified") is not True
            or bilingual.get("corpus_items", 0) < 12
            or pg_metrics.get("source_auth_leaks") != 0
            or pg_metrics.get("ru", {}).get("cyrillic_losses") != 0
            or pg_metrics.get("en", {}).get("mandatory_id_losses") != 0
            or pg_metrics.get("ru", {}).get("mandatory_id_losses") != 0
        ):
            raise RuntimeError("bilingual RU/EN search quality proof failed")
        # Budget measurements alone cannot certify public cold start and outage recovery.
        receipt["recovery"] = "fail"
        recovery = json.loads((directory / "recovery-measurements.json").read_text())
        expected = {"rpo_ms":budgets["rpo_seconds"]*1000,
            "rto_ms":budgets["rto_seconds"]*1000,
            "backup_pause_ms":budgets["backup_pause_seconds"]*1000,
            "min_free_disk_bytes":budgets["minimum_free_disk_bytes"],"new_paid_services":0}
        if recovery["contract"] != "review_storage_v1" or recovery["budgets"] != expected:
            raise RuntimeError("recovery measurement budget binding differs")
        for field,limit in (("backup_pause_ms",expected["backup_pause_ms"]),
                            ("restore_with_archive_ms",expected["rto_ms"]),
                            ("restore_without_archive_ms",expected["rto_ms"]),
                            ("archive_loss_interval_ms",expected["rpo_ms"])):
            value = recovery[field]
            if not isinstance(value,(int,float)) or not math.isfinite(value) or not 0<=value<=limit:
                raise RuntimeError("operating_budget_exceeded: " + field)
        if not recovery["missing_generations_without_archive"] or not recovery["post_backup_revocation_preserved"]:
            raise RuntimeError("recovery gap or source revocation proof missing")
        print("Checking native execution isolation", flush=True)
        isolation = directory / "execution-isolation"
        run([sys.executable, "scripts/execution-isolation-gate.py", "--out", str(isolation)],
            directory / "execution-isolation.log", env=environment, timeout=3600)
        isolation_receipt = json.loads((isolation / "receipt.json").read_text())
        if isolation_receipt.get("passed") is not True or isolation_receipt.get("source_sha256") != fingerprint():
            raise RuntimeError("execution isolation proof missing or stale")
        receipt["behavior"] = "pass"
        if identity is None:
            identity = retain_candidate(isolation / "control-plane", copied, False,
                                        receipt["source_sha256"], temp_dir)
        receipt["binary_sha256"] = identity["binary_sha256"]
        write(directory / "build-receipt.json", {
            **identity,
            "binary":str(copied), "budgets":budgets, "postgres_image":IMAGE,
        })
        run([sys.executable, "scripts/review-storage-signing-impersonation-test.py"],
            directory / "signing-impersonation.log")
        write(directory / "execution-audit.json", boundary["collect_audit"](directory, receipt))
        build_workload_peer(directory, environment)
        V6["register"](directory, receipt, temp_dir/"accepted-seed")
        receipt["installation"] = "fail"
        check_installation(copied, directory, environment, receipt)
        receipt["installation"] = "pass"
        print("Checking public operator recovery and daemon restart", flush=True)
        try:
            with POSTGRES["temporary_cluster"](directory,container_owner) as (cold_id,cold_port):
                cold_env={**environment,**{key:os.environ[key] for key in
                          ("REVIEW_STORAGE_TEST_INSTANCE","REVIEW_STORAGE_TEST_DATABASE_URL","CHAINWORKS_REVIEW_STORAGE_TEST_POSTGRES")}}
                run([sys.executable, str(ROOT / "scripts/review-storage-operator-check.py"),
                     "--binary", str(copied), "--postgres-port", str(cold_port),
                     "--postgres-container", cold_id,
                     "--accepted-seed", str(temp_dir / "accepted-seed"),
                     "--out", str(directory / "operator")],
                    directory / "operator.log", env=cold_env,
                    observe=(directory, "operator", copied, receipt["source_sha256"]))
        finally:
            execution = boundary["assess"](directory, receipt)
            write(directory / "execution-boundary.json", execution)
        print("Checking unavailable PostgreSQL and pending AdvanceRun recovery", flush=True)
        seed = temp_dir / "accepted-seed"
        receipt["accepted_manifest_sha256"] = digest(seed / "manifest.json")
        run([sys.executable, str(ROOT / "scripts/review-storage-pg-outage.py"),
             "--gate", str(directory), "--accepted-seed", str(seed)],
            directory / "outage.log", env=environment, timeout=600,
            observe=(directory, "outage", copied, receipt["source_sha256"]))
        boundary["verify_outage"](directory, receipt, execution["operator"]["cold_restore"], {})
        receipt["recovery"] = "pass"
        print("Verifying native credential boundary", flush=True)
        if credential_mode == "isolated-fixture":
            proof, eligible = verify_signed_credential_boundary(copied, temp_dir, directory, normal_keychain=True, container_owner=container_owner)
            write(directory / "credential-boundary.json", proof)
        else:
            eligible = True
        # Continue collecting the unchanged diagnostic windows on hold. An
        # eligible credential alone can never qualify a hybrid execution.
        if execution["hold_reasons"]:
            print("Execution hold: " + ", ".join(execution["hold_reasons"]), flush=True)
        receipt["load"] = "fail"
        if receipt["source_sha256"] != fingerprint():
            raise RuntimeError("source changed during measurement")
        print("Measuring 20 PostgreSQL windows against the registered reference", flush=True)
        with execution_evidence(directory, "load"):
            run([sys.executable, "scripts/review-storage-load.py",
                 "--binary", str(copied), "--accepted-seed",str(temp_dir/"accepted-seed"),
                 "--out",str(directory/"load"),"--budgets",str(budget_path)],
                directory/"load.log",env={**environment,
                    "P115_WINDOW_OWNER":container_owner or ""},timeout=14400)
        measured = V6["verify_matrices"](directory,receipt)
        receipt["matrices_sha256"] = V6["seal"](directory/"matrix-replay.json",measured)
        if credential_mode == "provisioned-read-only":
            final_boundary = provisioned_boundary(copied, directory, credential_env, "packaged-final")
            write(directory / "credential-boundary-final.json", final_boundary)
            if final_boundary != initial_boundary:
                raise RuntimeError("provisioned server binding changed during qualification")
        verify_build_identity(copied, receipt["source_sha256"], receipt["binary_sha256"], temp_dir, label="identity-final")
        if original_binary and digest(original_binary) != receipt["binary_sha256"]:
            raise RuntimeError("supplied artifact changed during qualification")
        if receipt["source_sha256"] != fingerprint():
            raise RuntimeError("source changed during gate execution")
        receipt["load"] = "pass" if measured["passed"] else "fail"
        final_execution = boundary["assess_final"](directory, receipt)
        write(directory / "execution-boundary-final.json", final_execution)
        receipt["execution_sha256"] = digest(directory/"execution-boundary-final.json")
        if measured["runtime_failures"]:
            raise RuntimeError("native_behavioral_proof_missing: runtime error or timeout")
        if not measured["passed"]:
            raise RuntimeError("placement_metric_regression")
        for final, proof in ((False, execution), (True, final_execution)):
            if not boundary["verified_boundary"](proof, final=final) or not eligible:
                raise RuntimeError(", ".join(proof["hold_reasons"]) or "native_behavioral_proof_missing")
        if final_execution["diagnostics"]:
            print("Diagnostic: execution_trace_incomplete (SQLite observation only)", flush=True)
        if (bilingual_path.is_symlink() or bilingual_path.read_bytes() != bilingual_bytes):
            raise RuntimeError("bilingual search evidence changed during qualification")
        # A passing disposable rehearsal cannot enroll a production server.
        receipt["production_eligible"] = credential_mode == "provisioned-read-only"
        print("Native behavior, load and recovery stages passed", flush=True)
    except Exception as error:
        write(directory / "failure.json", {"error":str(error), "receipt":receipt})
        print(str(error), file=sys.stderr, flush=True)
        return 1
    finally:
        if final_execution is None and (directory / "build-receipt.json").is_file():
            try:
                write(directory / "execution-boundary-final.json", boundary["assess_final"](directory, receipt))
            except Exception as error:
                # A failed diagnostic must never mask the original gate
                # failure, skip fixture cleanup or promote a partial run.
                receipt["production_eligible"] = False
                print(f"Final execution observation failed: {error}", file=sys.stderr)
        shutil.rmtree(temp_dir, ignore_errors=True)
        try:
            if started:
                subprocess.run(["docker", "stop", "--time", "3", container_id],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
        finally:
            end = time.monotonic_ns()
            within = end - gate_start <= 18_000*10**9
            if not within or sys.exc_info()[0]:
                receipt["production_eligible"] = False
            write(directory / "gate-timing.json", dict(start_ns=gate_start, end_ns=end,
                duration_seconds=(end-gate_start)/1e9, limit_seconds=18000, within=within))
            write(directory / "receipt.json", receipt)
    if not within:
        print("qualification_timeout", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
