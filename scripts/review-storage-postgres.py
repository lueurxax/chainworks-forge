"""PostgreSQL fixtures for the native TLS and column privilege checks."""
from contextlib import contextmanager
from functools import lru_cache
import json
from pathlib import Path
import subprocess


DB = Path(__file__).resolve().parents[1] / "control-plane/crates/db/src"
TABLES = (
    "review_storage_candidates", "review_storage_outputs", "review_storage_decisions",
    "review_storage_search_segments", "review_storage_search_applied",
    "review_storage_projection_events_v1", "review_storage_projection_cursors_v1",
    "session_stores", "session_lineages_legacy", "session_lineages", "session_generations",
    "session_events", "provider_sessions", "provider_cancellation_intents",
    "run_progress", "work_item_completions",
    "execution_frontiers", "publication_drafts", "publication_guards", "publication_settlements",
    "principal_release_admissions",
    "steward_runtime_state",
    "review_storage_event_archives",
    "execution_archive_heads",
    "scheduler_reports",
    "execution_clock_baselines",
    "storage_write_pressure_snapshots",
    "execution_source_custody",
    "execution_source_epochs",
    "work_items",
    "workflow_output_objects",
    "workflow_output_generations",
    "workflow_output_versions",
    "workflow_output_absences",
    "workflow_output_submissions",
    "workflow_output_submission_origins",
    "workflow_output_recovery_sources",
    "workflow_output_input_provenance",
    "workflow_output_approval_link_intents",
    "workflow_output_proofs",
    "workflow_approval_versions",
    "workflow_diagnostics",
    "publication_candidates",
    "publication_candidate_objects",
    "publication_acceptances",
    "publication_locations",
    "publication_decisions",
    "review_storage_search_snapshots",
    "review_storage_search_continuations",
)


READ_ONLY = ("workflow_git_push_holds", "review_protected_runs", "human_pinned_proposals","p039_agent_run_owners","p039_run_resources","p039_run_resource_peers",
             "workflow_native_release_holds")


def command_views():
    # Enumerate the current native command views for role verification.
    return tuple(table["name"] for table in json.loads(
        (DB / "session_store/relational/catalog.json").read_text()))


@lru_cache(maxsize=1)
def command_schema():
    # Build once outside every load window. The binary only formats the
    # trusted catalog and never receives a connection or credentials.
    root = DB.parents[3]
    return subprocess.run(
        [str(root / "scripts/cargo-managed"), "run", "--quiet", "--offline",
         "--locked", "-p", "db", "--bin", "execution-schema"],
        cwd=root / "control-plane", check=True, text=True, stdout=subprocess.PIPE,
    ).stdout


def provision_schema():
    # Only fixture-owned, empty databases. Share the daemon's DDL and enumerate
    # the grant targets independently of any existing PostgreSQL catalog.
    tables = ", ".join(f"public.{name}" for name in TABLES)
    return f"""
BEGIN;
REVOKE CREATE ON SCHEMA public FROM PUBLIC;
GRANT USAGE, CREATE ON SCHEMA public TO review_storage_migration;
GRANT USAGE ON SCHEMA public TO review_storage_runtime, review_storage_backup;
CREATE SCHEMA forge AUTHORIZATION review_storage_migration;
REVOKE ALL ON SCHEMA forge FROM PUBLIC;
SET LOCAL ROLE review_storage_migration;
SET LOCAL search_path TO public;
{(DB / "review_storage/postgres.sql").read_text()}
{(DB / "review_storage/search/postgres.sql").read_text()}
{(DB / "session_store/postgres.sql").read_text()}
{(DB / "session_store/authority/schema.sql").read_text()}
{(DB / "session_store/authority/scheduler.sql").read_text()}
{(DB / "review_storage/recovery/archive.sql").read_text()}
{(DB / "session_store/authority/drafts.sql").read_text()}
{(DB / "session_store/authority/commit.sql").read_text()}
{(DB / "review_storage/search/snapshot_store.sql").read_text()}
{command_schema()}
REVOKE ALL ON TABLE {tables} FROM PUBLIC, review_storage_runtime, review_storage_backup;
GRANT EXECUTE ON FUNCTION public.commit_execution(TEXT,TEXT,BIGINT,TEXT,JSONB) TO review_storage_runtime;
GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE {tables} TO review_storage_runtime;
GRANT SELECT ON TABLE {tables} TO review_storage_backup;
COMMIT;
"""


def provision_disposable(container_id, port, *, restart_owner=None):
    """Prepare a fresh, isolated cluster owned by this invocation of the gate."""
    import re
    import uuid
    if not re.fullmatch(r"[a-f0-9]{64}", container_id) or not 1024 < int(port) < 65536 or int(port)==5432:
        raise ValueError("isolated PostgreSQL fixture required")
    inspect = json.loads(subprocess.check_output(
        ["docker", "inspect", "--type", "container", container_id], text=True))
    owner, = inspect
    published = owner["NetworkSettings"]["Ports"]["5432/tcp"]
    if restart_owner is not None:
        import runpy
        contract = runpy.run_path(str(Path(__file__).with_name("review-storage-attestation.py")))
        if (not re.fullmatch(r"[a-f0-9]{32}",restart_owner)
                or owner["Config"]["Labels"].get(contract["LABEL"]) != restart_owner
                or owner["Config"]["Image"] != contract["IMAGE"]
                or not owner["Mounts"] or any(m["Type"]!="volume" or not re.fullmatch(
                    r"[a-f0-9]{64}", m["Name"]) for m in owner["Mounts"])):
            raise RuntimeError("unverified restart fixture")

    if (owner["Id"] != container_id or owner["Config"]["User"] != "postgres"
            or owner["HostConfig"]["AutoRemove"] is not (restart_owner is None) or owner["HostConfig"].get("Binds")
            or any(m.get("Type") == "bind" for m in owner.get("Mounts", []))
            or published != [{"HostIp":"127.0.0.1", "HostPort":str(port)}]
            or "POSTGRES_DB=review_storage" not in owner["Config"]["Env"]
            or "POSTGRES_HOST_AUTH_METHOD=trust" not in owner["Config"]["Env"]):
        raise RuntimeError("unexpected disposable PostgreSQL identity")
    peer = ["docker", "exec", "-i", container_id, "psql", "-XqAtw", "-v",
            "ON_ERROR_STOP=1", "-U", "postgres", "-d", "review_storage"]
    def sql(body):
        return subprocess.run(peer, text=True, input=body, check=True,
                              stdout=subprocess.PIPE,timeout=60).stdout.strip()
    if sql("""SELECT count(*) FROM pg_catalog.pg_class WHERE relnamespace IN
        (SELECT oid FROM pg_catalog.pg_namespace WHERE nspname IN ('public','forge'));""") != "0":
        raise RuntimeError("disposable PostgreSQL must be empty")
    instance = str(uuid.uuid4())
    # No login is created in the loopback trust lab. Authenticated TLS probes
    # use a separate server, roles and provisioned credentials.
    sql("""CREATE ROLE review_storage_migration NOLOGIN NOINHERIT;
            CREATE ROLE review_storage_runtime NOLOGIN NOINHERIT;
            CREATE ROLE review_storage_backup NOLOGIN NOINHERIT;
            REVOKE CREATE ON DATABASE review_storage FROM PUBLIC;
        """ + provision_schema() +
        f"ALTER DATABASE review_storage SET chainworks.test_instance = '{instance}';")
    if sql("SELECT current_setting('chainworks.test_instance') || '/' || forge.revision();") != instance + "/150":
        raise RuntimeError("failed to bind disposable PostgreSQL instance")
    return instance


def host_port_answers(port, timeout=2):
    """Complete the first PostgreSQL exchange from the host, on a new socket each time."""
    import socket
    import struct
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=timeout) as peer:
            peer.settimeout(timeout)
            peer.sendall(struct.pack("!II", 8, 80877103))  # SSLRequest
            return peer.recv(1) in (b"N", b"S")
    except OSError:
        return False


def await_server(cid, port, seconds=30):
    """Wait inside one deadline. A slow Docker answer is a missed attempt, not a verdict."""
    import time

    def server_answers():
        try:
            return not subprocess.run(["docker","exec",cid,"pg_isready","-h","127.0.0.1","-U","postgres"],
                                      stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,timeout=3).returncode
        except subprocess.TimeoutExpired:
            return False

    until = time.monotonic()+seconds
    # The first check runs inside the container. The tests connect through the
    # published port, whose forwarding can lag behind the server itself.
    for ready, message in ((server_answers,"PostgreSQL startup timed out"),
                           (lambda: host_port_answers(port),"PostgreSQL host port timed out")):
        while not ready():
            if time.monotonic() >= until:
                raise RuntimeError(message)
            time.sleep(.2)


@contextmanager
def stopped_after_use(stop):
    """A failed stop is an error of its own, but never replaces the failure that ended the fixture."""
    import sys
    try:
        yield
    except BaseException:
        try:
            stop()
        except (OSError, subprocess.SubprocessError) as error:
            print(f"PostgreSQL fixture was not stopped: {error}",file=sys.stderr,flush=True)
        raise
    stop()


@contextmanager
def temporary_cluster(directory, owner):
    """The same store can be restored only on physically different targets."""
    import os
    import runpy
    import uuid
    import re
    contract = runpy.run_path(str(Path(__file__).with_name("review-storage-attestation.py")))
    def docker(*args):
        return subprocess.check_output(["docker",*args],text=True,timeout=30).strip()
    name = "chainworks-review-storage-" + uuid.uuid4().hex[:12]
    cid = contract["start_fixture"](docker, (
        "run","--detach","--rm","--pull=never","--name",name,
        "--cap-drop=ALL","--security-opt=no-new-privileges","--user","postgres",
        "-e","POSTGRES_HOST_AUTH_METHOD=trust","-e","POSTGRES_DB=review_storage",
        "--publish","127.0.0.1::5432",contract["IMAGE"]),directory,owner)
    if not re.fullmatch(r"[a-f0-9]{64}",cid):
        raise RuntimeError("unconfirmed disposable PostgreSQL id")
    prior = os.environ.copy()
    changes = {}
    with stopped_after_use(lambda: docker("stop","--time","3",cid)):
        try:
            binding = docker("port",cid,"5432/tcp")
            if not re.fullmatch(r"127\.0\.0\.1:[0-9]+", binding):
                raise RuntimeError("unexpected disposable server port")
            port = int(binding.split(":")[1])
            await_server(cid,port)
            url = f"postgres://postgres@127.0.0.1:{port}/review_storage"
            changes = {"REVIEW_STORAGE_TEST_DATABASE_URL":url,"CHAINWORKS_REVIEW_STORAGE_TEST_POSTGRES":url}
            changes["REVIEW_STORAGE_TEST_INSTANCE"]=provision_disposable(cid,port)
            os.environ.update(changes)
            yield cid,port
        finally:
            for key in changes:
                if key in prior:
                    os.environ[key] = prior[key]
                else:
                    os.environ.pop(key,None)


def role_check_sql(role):
    if role not in ("review_storage_runtime", "review_storage_backup"):
        raise ValueError("unexpected storage role")
    tables = ", ".join(f"'{name}'" for name in TABLES)
    commands = command_views()
    views = ", ".join(f"'{name}'" for name in commands + READ_ONLY)
    readonly = ", ".join(f"'{name}'" for name in READ_ONLY)
    writable = "TRUE" if role == "review_storage_runtime" else "FALSE"
    return f"""
WITH allowed AS (
    SELECT c.oid, c.relowner
    FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p')
      AND c.relname::TEXT = ANY(ARRAY[{tables}])
), command_views AS (
    SELECT c.oid, c.relowner, c.reloptions, c.relname::text AS name
    FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
    WHERE n.nspname='forge' AND c.relkind='v' AND c.relname::text = ANY(ARRAY[{views}])
)
SELECT CURRENT_USER = '{role}' AND SESSION_USER = CURRENT_USER
  AND NOT (rolsuper OR rolcreaterole OR rolcreatedb OR rolreplication OR rolbypassrls)
  AND NOT EXISTS (SELECT 1 FROM pg_auth_members m WHERE m.member = r.oid)
  AND NOT HAS_DATABASE_PRIVILEGE(CURRENT_USER, CURRENT_DATABASE(), 'CREATE')
  AND NOT HAS_SCHEMA_PRIVILEGE(CURRENT_USER, 'public', 'CREATE')
  AND NOT EXISTS (SELECT 1 FROM pg_namespace n WHERE n.nspowner = r.oid)
  AND NOT EXISTS (SELECT 1 FROM pg_class c WHERE c.relowner = r.oid)
  AND HAS_FUNCTION_PRIVILEGE(CURRENT_USER, 'public.commit_execution(text,text,bigint,text,jsonb)', 'EXECUTE') = {writable}
  AND (SELECT COUNT(*) FROM allowed) = {len(TABLES)}
  AND HAS_SCHEMA_PRIVILEGE(CURRENT_USER,'forge','USAGE') = {writable}
  AND NOT HAS_SCHEMA_PRIVILEGE(CURRENT_USER,'forge','CREATE')
  AND (SELECT count(*) FROM command_views) = {len(commands)+len(READ_ONLY)}
  AND NOT EXISTS (
    SELECT 1 FROM command_views c WHERE PG_GET_USERBYID(c.relowner)<>'review_storage_migration'
      OR NOT coalesce(c.reloptions @> ARRAY['security_invoker=true'],false)
      OR HAS_TABLE_PRIVILEGE(CURRENT_USER,c.oid,'SELECT') <> {writable}
      OR HAS_TABLE_PRIVILEGE(CURRENT_USER,c.oid,'TRUNCATE,REFERENCES,TRIGGER')
      OR HAS_ANY_COLUMN_PRIVILEGE(CURRENT_USER,c.oid,'REFERENCES')
      OR (NOT {writable} AND HAS_ANY_COLUMN_PRIVILEGE(CURRENT_USER,c.oid,'SELECT'))
      OR ((NOT {writable} OR c.name=ANY(ARRAY[{readonly}]))
           AND HAS_ANY_COLUMN_PRIVILEGE(CURRENT_USER,c.oid,'UPDATE,INSERT'))
      OR EXISTS (SELECT 1 FROM unnest(ARRAY['INSERT','UPDATE','DELETE']) permitted(action)
          WHERE HAS_TABLE_PRIVILEGE(CURRENT_USER,c.oid,action) <>
             ({writable} AND c.name<>ALL(ARRAY[{readonly}])))
  )
  AND EXISTS (SELECT 1 FROM pg_attribute
              WHERE attrelid='public.publication_drafts'::REGCLASS AND attname='coupled_generation'
                AND atttypid='bigint'::REGTYPE AND NOT attnotnull AND NOT attisdropped)
  AND NOT EXISTS (
    SELECT 1 FROM allowed c WHERE
      PG_GET_USERBYID(c.relowner) <> 'review_storage_migration'
      OR NOT HAS_TABLE_PRIVILEGE(CURRENT_USER, c.oid, 'SELECT')
      OR HAS_TABLE_PRIVILEGE(CURRENT_USER, c.oid, 'INSERT') <> {writable}
      OR HAS_TABLE_PRIVILEGE(CURRENT_USER, c.oid, 'UPDATE') <> {writable}
      OR HAS_TABLE_PRIVILEGE(CURRENT_USER, c.oid, 'DELETE') <> {writable}
      OR HAS_TABLE_PRIVILEGE(CURRENT_USER, c.oid, 'TRUNCATE,REFERENCES,TRIGGER')
      OR HAS_ANY_COLUMN_PRIVILEGE(CURRENT_USER, c.oid, 'REFERENCES')
      OR (NOT {writable} AND HAS_ANY_COLUMN_PRIVILEGE(CURRENT_USER, c.oid, 'INSERT,UPDATE'))
  )
  AND NOT EXISTS (
    SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
    WHERE n.nspname NOT LIKE 'pg_%' AND n.nspname <> 'information_schema'
      AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
      AND NOT EXISTS (SELECT 1 FROM allowed a WHERE a.oid = c.oid)
      AND NOT EXISTS (SELECT 1 FROM command_views v WHERE v.oid = c.oid)
      AND (
        HAS_TABLE_PRIVILEGE(CURRENT_USER, c.oid, 'SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER')
        OR HAS_ANY_COLUMN_PRIVILEGE(CURRENT_USER, c.oid, 'SELECT,INSERT,UPDATE,REFERENCES')
      )
  )
FROM pg_roles r WHERE rolname = CURRENT_USER;
"""
