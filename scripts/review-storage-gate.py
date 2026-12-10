#!/usr/bin/env python3
"""Execute native storage proofs and preserve source-bound trial receipts."""
import hashlib
import json
import math
import os
from pathlib import Path
import re
import secrets
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
IMAGE = "postgres@sha256:742f40ea20b9ff2ff31db5458d127452988a2164df9e17441e191f3b72252193"


def write(path, value):
    temporary = path.with_suffix(".partial")
    temporary.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n")
    temporary.replace(path)


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(65536), b""):
            result.update(chunk)
    return result.hexdigest()


def fingerprint():
    paths = []
    for folder in ("control-plane", "scripts", "docs/evidence/2026-12-08-p117/native-cutover",
                   "docs/evidence/2026-12-08-p117/db", "docs/evidence/2026-12-08-p117/native",
                   "docs/evidence/2026-12-08-p117/replay"):
        for path in (ROOT / folder).rglob("*"):
            if not path.is_file() or path.is_symlink() or any(
                name in path.parts for name in ("target", ".git", "__pycache__")
            ):
                continue
            if path.suffix in (".rs", ".sql", ".toml", ".lock") or (
                folder == "scripts"
                and ("review-storage" in path.name or path.name in ("test-gate.sh", "cargo-managed", "cargo-cache-env.sh", "with-build-scratch"))
            ) or (folder.startswith("docs/") and path.suffix == ".py"):
                paths.append(path)
    result = hashlib.sha256()
    for path in sorted(paths, key=lambda value: value.relative_to(ROOT).as_posix()):
        result.update(path.relative_to(ROOT).as_posix().encode())
        result.update(b"\0")
        result.update(digest(path).encode())
        result.update(b"\n")
    return result.hexdigest()


def run(command, log, *, env=None, timeout=1800):
    with log.open("wb") as stream:
        result = subprocess.run(
            command, cwd=ROOT, env=env, stdout=stream, stderr=subprocess.STDOUT,
            timeout=timeout, check=False,
        )
    if result.returncode:
        raise RuntimeError(f"{log.name} failed with exit {result.returncode}")
    return log.read_text(errors="replace")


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


def create_pg_dump_wrapper(temp_dir, container, log_dir=None):
    # This proxy is only for legacy fixture dumps. Query the pinned executable
    # once at setup; a metadata probe must not pay Docker exec startup each time.
    version = docker("exec", "-u", "postgres", container, "pg_dump", "--version")
    if not re.match(r"^pg_dump \(PostgreSQL\) 17\.", version):
        raise RuntimeError("unexpected isolated pg_dump version")
    wrapper = temp_dir / "pg_dump"
    docker_binary = shutil.which("docker")
    if docker_binary is None:
        raise RuntimeError("isolated pg_dump proxy requires Docker")
    wrapper.write_text(
        f"""#!/bin/bash
set -e
if [[ "$#" -eq 1 && "$1" == "--version" ]]; then
    printf '%s\\n' {shlex.quote(version)}
    exit 0
fi
filtered=()
skip_next=0
for argument in "$@"; do
    if [[ "$skip_next" -eq 1 ]]; then
        skip_next=0
        continue
    fi
    case "$argument" in
        --host|--port) skip_next=1 ;;
        --host=*|--port=*) ;;
        *) filtered+=("$argument") ;;
    esac
done
exec {shlex.quote(docker_binary)} exec -u postgres {shlex.quote(container)} env -u PGSSLMODE -u PGPASSWORD -u PGHOST -u PGPORT pg_dump "${{filtered[@]}}"
"""
    )
    wrapper.chmod(0o700)
    local_version = subprocess.check_output(
        [str(wrapper), "--version"], text=True, timeout=30,
    ).strip()
    if local_version != version:
        raise RuntimeError("isolated pg_dump proxy version differs")
    if log_dir is not None:
        write(log_dir / "pg-dump-proxy-version.json", {
            "purpose": "legacy_fixture_proxy_only", "container": container,
            "postgres_image": IMAGE, "observed_version": version,
            "local_proxy_preflight_verified": True,
        })
    return wrapper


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


KEYCHAIN_PROVISION_C = r"""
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
    st = SecTrustedApplicationCreateFromPath(daemon_path, &app);
    if (st != errSecSuccess || !app) {
        fprintf(stderr, "SecTrustedApplicationCreateFromPath failed: %d\n", (int)st);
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


def verify_signed_credential_boundary(copied, temp_dir, log_dir):
    direct_env = {
        key: value
        for key, value in os.environ.items()
        if key != "CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN"
    }
    direct_probe = subprocess.run(
        [str(copied), "--review-storage-credential-probe"],
        env=direct_env, capture_output=True, text=True, timeout=30, check=False,
    )
    if direct_probe.returncode != 0:
        raise RuntimeError(f"direct credential probe failed with exit {direct_probe.returncode}")
    direct_proof = json.loads(direct_probe.stdout)
    if direct_proof.get("production_eligible") is True:
        if direct_proof.get("probe_keychain_override") is not False:
            raise RuntimeError("direct credential probe reported production_eligible with probe_keychain_override")
        return direct_proof, True
    if direct_proof.get("production_eligible") is not False:
        raise RuntimeError("direct credential probe reported production_eligible != false")

    identity = find_developer_id_identity()
    if identity is None:
        direct_proof["signing_identity_present"] = False
        return direct_proof, False

    identity_sha1, identity_label = identity
    bundle_dir = temp_dir / "signed-bundle"
    macos_dir = bundle_dir / "Chainworks Forge.app/Contents/MacOS"
    macos_dir.mkdir(parents=True, exist_ok=True)
    app_binary = (macos_dir / "chainworks-forge-daemon").resolve()
    shutil.copy2(copied, app_binary)
    app_binary.chmod(0o755)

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
        docker(
            "run", "--detach", "--rm", "--pull=never", "--name", tls_container,
            "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user", "postgres",
            "-e", "POSTGRES_HOST_AUTH_METHOD=trust",
            "-e", "POSTGRES_DB=review_storage",
            "--publish", "127.0.0.1::5432", IMAGE,
        )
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
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
REVOKE CREATE ON DATABASE review_storage FROM PUBLIC;
GRANT USAGE, CREATE ON SCHEMA public TO review_storage_migration;
GRANT USAGE ON SCHEMA public TO review_storage_runtime;
GRANT USAGE ON SCHEMA public TO review_storage_backup;
CREATE TABLE review_storage_candidates (
    candidate_id TEXT PRIMARY KEY, run_id TEXT NOT NULL, request_hash TEXT NOT NULL,
    manifest_hash TEXT NOT NULL, manifest_json TEXT NOT NULL, created_at BIGINT NOT NULL
);
CREATE TABLE review_storage_outputs (
    candidate_id TEXT NOT NULL REFERENCES review_storage_candidates(candidate_id), name TEXT NOT NULL,
    access_scope_id TEXT NOT NULL, sha256 TEXT NOT NULL, size_bytes BIGINT NOT NULL,
    mime_type TEXT NOT NULL, body BYTEA NOT NULL, PRIMARY KEY(candidate_id, name)
);
CREATE TABLE review_storage_decisions (
    candidate_id TEXT NOT NULL REFERENCES review_storage_candidates(candidate_id), fragment_id TEXT NOT NULL,
    output_name TEXT NOT NULL, decision_id TEXT NOT NULL, selector TEXT NOT NULL, source_sha256 TEXT NOT NULL,
    access_scope_id TEXT NOT NULL, sha256 TEXT NOT NULL, size_bytes BIGINT NOT NULL, mime_type TEXT NOT NULL,
    body BYTEA NOT NULL, PRIMARY KEY(candidate_id, fragment_id)
);
ALTER TABLE review_storage_candidates OWNER TO review_storage_migration;
ALTER TABLE review_storage_outputs OWNER TO review_storage_migration;
ALTER TABLE review_storage_decisions OWNER TO review_storage_migration;
GRANT SELECT, INSERT, UPDATE, DELETE ON review_storage_candidates, review_storage_outputs, review_storage_decisions TO review_storage_runtime;
GRANT SELECT ON review_storage_candidates, review_storage_outputs, review_storage_decisions TO review_storage_backup;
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
        role_check_sql = """
SELECT current_user = 'review_storage_runtime'
  AND NOT (rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication OR rolbypassrls)
  AND NOT EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member = r.oid)
  AND NOT has_database_privilege(current_user, current_database(), 'CREATE')
  AND NOT has_schema_privilege(current_user, 'public', 'CREATE')
  AND NOT EXISTS (SELECT 1 FROM pg_namespace n WHERE n.nspowner = r.oid)
  AND NOT EXISTS (SELECT 1 FROM pg_class c WHERE c.relowner = r.oid)
  AND NOT EXISTS (
    SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'public'
      AND c.relname IN (
        'review_storage_candidates', 'review_storage_outputs', 'review_storage_decisions',
        'review_storage_search_segments', 'review_storage_search_applied',
        'review_storage_projection_events_v1', 'review_storage_projection_cursors_v1'
      )
      AND c.relkind IN ('r', 'p')
      AND has_table_privilege(current_user, c.oid, 'TRUNCATE,TRIGGER')
  )
  AND NOT EXISTS (
    SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname NOT LIKE 'pg_%' AND n.nspname <> 'information_schema'
      AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
      AND NOT (
        n.nspname = 'public'
        AND c.relname IN (
          'review_storage_candidates', 'review_storage_outputs', 'review_storage_decisions',
          'review_storage_search_segments', 'review_storage_search_applied',
          'review_storage_projection_events_v1', 'review_storage_projection_cursors_v1'
        )
      )
      AND (
        has_table_privilege(current_user, c.oid, 'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
        OR has_any_column_privilege(current_user, c.oid, 'SELECT,INSERT,UPDATE,REFERENCES')
      )
  )
FROM pg_roles r WHERE rolname = current_user;
"""
        rt_check = run_tls_psql(tls_container, "review_storage_runtime", rt_pw, ["-At"], role_check_sql)
        if rt_check.returncode != 0 or rt_check.stdout.strip() != "t":
            raise RuntimeError("review_storage_runtime privilege verification failed")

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
        }
        connection_identity = json.dumps(connection_fields)
        backup_connection_identity = json.dumps({**connection_fields, "username": "review_storage_backup"})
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
            "enabled": True,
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
        probe_env["CHAINWORKS_REVIEW_STORAGE_PROBE_KEYCHAIN"] = str(keychain_path)
        signed_probe = subprocess.run(
            [str(app_binary), "--review-storage-credential-probe"],
            env=probe_env, capture_output=True, text=True, timeout=60, check=False,
        )
        (log_dir / "credential-probe-signed.log").write_text(
            f"exit={signed_probe.returncode}\nstdout={signed_probe.stdout}\nstderr={signed_probe.stderr}\n"
        )
        if signed_probe.returncode != 0:
            raise RuntimeError(f"signed credential probe failed with exit {signed_probe.returncode}")
        proof = json.loads(signed_probe.stdout)
        proof["direct_probe"] = direct_proof
        proof["signing_identity"] = identity_label
        proof["tls_scram_roles_verified"] = True
        boundary_verified = (
            proof.get("signed_hardened_daemon_and_acl_verified") is True
            and proof.get("provider_keychain_denial_verified") is True
            and proof.get("provider_connection_denial_verified") is True
            and proof.get("backup_export_restore_verified") is True
            and proof.get("backup_export_format") == "native_logical_v1"
            and proof.get("probe_keychain_override") is True
            and proof.get("production_eligible") is False
            and proof.get("error_code") is None
        )
        if not boundary_verified:
            raise RuntimeError(
                f"signed credential probe did not satisfy boundary proof: error={proof.get('error_code')} production_eligible={proof.get('production_eligible')}"
            )
        return proof, False
    finally:
        if tls_started:
            subprocess.run(
                ["docker", "stop", "--time", "3", tls_container],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10,
            )


def main():
    directory = Path(os.environ.get(
        "CHAINWORKS_REVIEW_STORAGE_REPORT_DIR",
        str(ROOT / "docs/evidence/review-storage" / time.strftime("%Y%m%dT%H%M%SZ", time.gmtime())),
    )).resolve()
    directory.mkdir(parents=True, exist_ok=True)
    budget_path = Path(os.environ.get(
        "CHAINWORKS_REVIEW_STORAGE_BUDGETS",
        str(ROOT / "docs/evidence/review-storage/trial-budgets.json"),
    ))
    budgets = json.loads(budget_path.read_text())
    write(directory / "registered-budgets.json", budgets)
    receipt = {
        "schema_version": "review_storage_gate_receipt_v1",
        "source_sha256": fingerprint(), "binary_sha256": "",
        "behavior": "not_run", "load": "not_run", "recovery": "not_run",
        "production_eligible": False, "budgets": budgets,
        "evidence_directory": str(directory),
    }
    container = "chainworks-review-storage-" + uuid.uuid4().hex[:12]
    started = False
    temp_dir = Path(tempfile.mkdtemp(prefix="review-storage-gate-")).resolve()
    try:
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
        print("Starting isolated PostgreSQL 17 for native storage proofs", flush=True)
        docker("run", "--detach", "--rm", "--pull=never", "--name", container,
               "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user", "postgres",
               "-e", "POSTGRES_HOST_AUTH_METHOD=trust", "-e", "POSTGRES_DB=review_storage",
               "--publish", "127.0.0.1::5432", IMAGE)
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
        pg_dump_wrapper = create_pg_dump_wrapper(temp_dir, container, directory)
        environment = os.environ.copy()
        environment["CHAINWORKS_REVIEW_STORAGE_TEST_POSTGRES"] = f"postgres://postgres@127.0.0.1:{port}/review_storage"
        environment["REVIEW_STORAGE_TEST_DATABASE_URL"] = environment["CHAINWORKS_REVIEW_STORAGE_TEST_POSTGRES"]
        environment["CHAINWORKS_REVIEW_STORAGE_RUNTIME_REPORT"] = str(directory)
        environment["CHAINWORKS_REVIEW_STORAGE_PG_DUMP"] = str(pg_dump_wrapper)
        environment["RUST_MIN_STACK"] = "8388608"
        environment["CHAINWORKS_REVIEW_STORAGE_BUDGETS"] = str(budget_path.resolve())
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        stages = (
            ("storage", ["-p", "db", "--test", "review_storage"]),
            ("process-crash", ["-p", "db", "--lib", "review_storage_process_crash_matrix"]),
            ("lifecycle", ["-p", "db", "--test", "review_storage_lifecycle"]),
            ("native-backup", ["-p", "db", "--lib", "review_storage::recovery::tests::native_logical_export_restores_without_live_schema"]),
            ("bilingual-search", ["-p", "db", "--lib", "review_storage::search::tests::bilingual_p113_postgresql_matches_or_exceeds_sqlite_control"]),
            ("workflow-regression", ["-p", "db", "--test", "workflow_outputs"]),
            ("native-settlement", ["-p", "engine", "--test", "review_context", "review_storage_postgres_native_review_settlement_round_trips"]),
            ("system-approval-link", ["-p", "engine", "--lib", "orchestrator::tests::versioned_boundary_outputs::p117_boundary_approval_uses_exact_versions_without_workflow_files"]),
            ("accepted-invocation-replay", ["-p", "engine", "--lib", "review_storage_post_accept_recovery"]),
            ("prepared-invocation-replay", ["-p", "engine", "--lib", "review_storage_pre_accept_recovery"]),
            ("admission", ["-p", "engine", "--lib", "review_storage_activation"]),
            ("rollout-preflight", ["-p", "engine", "--lib", "rollout_contract_preflight"]),
            ("normative-cases", ["-p", "engine", "--test", "review_storage_normative_cases"]),
            ("native-api", ["-p", "mcp-server", "--lib", "tools::review_storage"]),
            ("publication-timing", ["-p", "mcp-server", "--lib", "http::tests::review_storage_native_arrival_matches_the_registered_submit_tool"]),
            ("provider-boundary", ["-p", "acp", "--lib", "storage_credentials"]),
            ("credential-loader", ["-p", "daemon", "--lib", "review_storage"]),
        )
        for label, args in stages:
            print(f"Running {label}", flush=True)
            test_flags = ["--test-threads=1"]
            if label in ("storage", "process-crash", "lifecycle", "native-backup", "bilingual-search", "native-settlement", "normative-cases"):
                test_flags.append("--include-ignored")
            output = run(["./scripts/cargo-managed", "test", "--locked", "--offline",
                          "--manifest-path", "control-plane/Cargo.toml", *args,
                          "--", *test_flags], directory / f"{label}.log", env=environment)
            counts = re.findall(r"test result: ok\. ([0-9]+) passed", output)
            if not counts or sum(map(int, counts)) == 0:
                raise RuntimeError(f"no executed tests in {label}")
        bilingual_path = directory / "bilingual-search.json"
        if not bilingual_path.is_file():
            raise RuntimeError("bilingual-search.json proof missing")
        bilingual = json.loads(bilingual_path.read_text())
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
        receipt["behavior"] = "pass"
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
        receipt["recovery"] = "pass"
        original_binary = os.environ.get("CHAINWORKS_REVIEW_STORAGE_BINARY")
        if original_binary:
            binary = Path(original_binary).resolve()
        else:
            before_build = fingerprint()
            run(["./scripts/cargo-managed", "build", "--locked", "--offline",
                 "--manifest-path", "control-plane/Cargo.toml", "-p", "daemon"],
                directory / "build.log", env=environment)
            if before_build != fingerprint():
                raise RuntimeError("source changed during native build")
            cache = subprocess.check_output(["./scripts/cargo-managed", "--print-env"], cwd=ROOT, text=True)
            target = next(line.split("=", 1)[1] for line in cache.splitlines()
                          if line.startswith("CARGO_TARGET_DIR="))
            binary = Path(target) / "debug/control-plane"
        copied = directory / "control-plane"
        shutil.copy2(binary, copied)
        copied.chmod(0o700)
        receipt["binary_sha256"] = digest(copied)
        write(directory / "build-receipt.json", {
            "source_sha256":fingerprint(), "binary_sha256":receipt["binary_sha256"],
            "binary":str(copied), "budgets":budgets, "postgres_image":IMAGE,
        })
        print("Verifying native credential boundary", flush=True)
        proof, eligible = verify_signed_credential_boundary(copied, temp_dir, directory)
        write(directory / "credential-boundary.json", proof)
        receipt["production_eligible"] = eligible
        if receipt["source_sha256"] != fingerprint():
            raise RuntimeError("source changed before native load; repeat behavior on the current source")
        print("Running native paired load comparison", flush=True)
        receipt["load"] = "fail"
        run([sys.executable, str(ROOT / "scripts/review-storage-load.py"),
             "--binary", str(copied), "--postgres-port", str(port),
             "--postgres-container",container,
             "--out", str(directory / "load"), "--budgets", str(budget_path)],
            directory / "load.log", env=environment, timeout=14400)
        load = json.loads((directory / "load/comparison.json").read_text())
        if not load["passed"]:
            raise RuntimeError("placement_metric_regression")
        receipt["load"] = "pass"
        if receipt["source_sha256"] != fingerprint():
            raise RuntimeError("source changed during gate execution")
        print("Native behavior, load and recovery stages passed", flush=True)
    except Exception as error:
        write(directory / "failure.json", {"error":str(error), "receipt":receipt})
        print(str(error), file=sys.stderr, flush=True)
        return 1
    finally:
        write(directory / "receipt.json", receipt)
        shutil.rmtree(temp_dir, ignore_errors=True)
        if started:
            subprocess.run(["docker", "stop", "--time", "3", container],
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=10)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
