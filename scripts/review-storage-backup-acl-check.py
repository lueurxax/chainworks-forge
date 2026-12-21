#!/usr/bin/env python3
"""Exercise effective backup column privileges inside the gate's owned PostgreSQL."""
import json
from pathlib import Path
import re
import runpy
import secrets
import subprocess

IMAGE = "postgres@sha256:742f40ea20b9ff2ff31db5458d127452988a2164df9e17441e191f3b72252193"
LABEL = "org.chainworks.review-storage-attestation"
TEST = "review_storage::tests::backup_role_rejects_effective_column_grants"


def owned_fixture(container_id, container_name, port, owner):
    if (not re.fullmatch(r"[0-9a-f]{64}", container_id)
            or not re.fullmatch(r"chainworks-review-storage-[0-9a-f]{12}", container_name)
            or type(port) is not int or not 1 <= port <= 65535
            or (owner is not None and not re.fullmatch(r"[0-9a-f]{32}", owner))):
        raise RuntimeError("backup_acl_fixture_identity_invalid")
    result = subprocess.run(["docker", "inspect", "--type", "container", container_id],
                            capture_output=True, text=True, timeout=15, check=False)
    try:
        records = json.loads(result.stdout)
        data, = records
        valid = (result.returncode == 0 and data["Id"] == container_id
                 and data["Name"] == "/" + container_name
                 and data["State"]["Running"] is True
                 and data["Config"]["Image"] == IMAGE
                 and (data["Config"].get("Labels") or {}).get(LABEL) == owner
                 and data["NetworkSettings"]["Ports"]["5432/tcp"]
                 == [{"HostIp": "127.0.0.1", "HostPort": str(port)}])
    except (ValueError, KeyError, TypeError):
        valid = False
    if not valid:
        raise RuntimeError("backup_acl_fixture_ownership_unconfirmed")


def check(container_id, container_name, port, directory, environment, run, owner=None):
    """Use a caller-owned fixture; the caller retains its physical teardown obligation.

    The injected run callback is the canonical gate's registered process supervisor.
    SQL and the ephemeral password never enter command arguments or retained logs.
    Existing roles are not reset, and existing databases cause a closed failure.
    """
    owned_fixture(container_id, container_name, port, owner)
    password = secrets.token_hex(24)

    def setup(database, statements):
        result = subprocess.run(
            ["docker", "exec", "-i", "-u", "postgres", container_id,
             "psql", "-Xq", "--set", "ON_ERROR_STOP=1", "-d", database],
            input=statements, capture_output=True, text=True, timeout=15, check=False)
        if result.returncode:
            # psql errors can echo the failed SQL, including the fixture password.
            raise RuntimeError("backup_acl_fixture_setup_failed")

    postgres = runpy.run_path(str(Path(__file__).with_name("review-storage-postgres.py")))
    for role in ("review_storage_migration", "review_storage_runtime", "review_storage_backup"):
        credential = f" PASSWORD '{password}'" if role == "review_storage_backup" else ""
        setup("postgres", "DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE "
              f"rolname='{role}') THEN CREATE ROLE {role} LOGIN NOINHERIT NOSUPERUSER "
              f"NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS{credential}; END IF; END $$;")
    catalogs = ("readonly", "column_insert", "column_update", "session_column_update",
                "progress_column_update", "completion_column_insert")
    for database in catalogs:
        setup("postgres", f"CREATE DATABASE {database};")
        setup(database, postgres["provision_schema"]())
    setup("column_insert", "GRANT INSERT (body) ON review_storage_outputs TO review_storage_backup;")
    setup("column_update", "GRANT UPDATE (body) ON review_storage_decisions TO PUBLIC;")
    setup("session_column_update", "GRANT UPDATE (details_json) ON session_events TO review_storage_backup;")
    setup("progress_column_update", "GRANT UPDATE (applied_revision) ON run_progress TO PUBLIC;")
    setup("completion_column_insert", "GRANT INSERT (receipt_id) ON work_item_completions TO review_storage_backup;")
    output = run(
        ["./scripts/cargo-managed", "test", "--locked", "--offline", "--manifest-path",
         "control-plane/Cargo.toml", "-p", "daemon", "--lib", TEST, "--", "--exact",
         "--ignored", "--test-threads=1"],
        Path(directory) / "backup-role-column-privileges.log",
        env={**environment, "CHAINWORKS_TEST_BACKUP_ACL_PORT": str(port),
             "CHAINWORKS_TEST_BACKUP_ACL_PASSWORD": password})
    summaries = re.findall(r"test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored;", output)
    if summaries != [("ok", "1", "0", "0")]:
        raise RuntimeError("backup_acl_native_test_did_not_execute_exactly_once")
    owned_fixture(container_id, container_name, port, owner)
    return {"schema_version": "review_storage_backup_acl_check_v1", "passed": True,
            "test": TEST, "executed": 1, "catalogs": list(catalogs),
            "container_id": container_id}
