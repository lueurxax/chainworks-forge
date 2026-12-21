"""Independent libpq observations for the disposable P115 load harness."""
import ctypes as c
from functools import lru_cache
import os
from pathlib import Path
import re
import shutil
import threading
import uuid


@lru_cache(maxsize=1)
def _client():
    # Use the client library shipped with the installed PostgreSQL tools.
    prefix = Path(shutil.which("psql") or "/usr/bin/psql").resolve().parents[1]
    library = next((p for folder in (prefix / "lib", prefix / "lib/postgresql", Path("/usr/lib"))
                    for name in ("libpq.5.dylib", "libpq.dylib", "libpq.so.5")
                    if (p := folder / name).is_file()), None)
    if library is None:
        raise RuntimeError("libpq from a local PostgreSQL installation is required")
    lib = c.CDLL(str(library))
    ptr, text, num = c.c_void_p, c.c_char_p, c.c_int
    def declare(name, result, *args):
        method = getattr(lib, "PQ" + name)
        method.restype = result
        method.argtypes = args
    declare("connectdbParams", ptr, c.POINTER(text), c.POINTER(text), num)
    declare("status", num, ptr)
    declare("finish", None, ptr)
    declare("execParams", ptr, ptr, text, num, ptr, c.POINTER(text), ptr, ptr, num)
    declare("resultStatus", num, ptr)
    declare("resultErrorField", text, ptr, num)
    declare("nfields", num, ptr)
    declare("ntuples", num, ptr)
    declare("fname", text, ptr, num)
    declare("ftype", c.c_uint, ptr, num)
    declare("getvalue", text, ptr, num, num)
    declare("getisnull", num, ptr, num, num)
    declare("clear", None, ptr)
    return lib


def _bytes(value):
    if value is None:
        return None
    if isinstance(value, bytes):
        return ("\\x" + value.hex()).encode()
    data = str(value).encode("utf-8")
    if b"\x00" in data:
        raise ValueError("invalid fixture parameter")
    return data


def _array(values):
    return (c.c_char_p * (len(values) + 1))(*map(_bytes, values), None)


class Records(list):
    def fetchone(self):
        return self[0] if self else None

    def fetchall(self):
        return self

    def dictionaries(self):
        if len(set(self.names)) != len(self.names):
            raise RuntimeError("duplicate observation column")
        return [dict(zip(self.names, row, strict=True)) for row in self]


class Observer:
    """One physical session, one owner. Materialize results before releasing the lock."""
    def __init__(self, port, owner, *, read_only=True):
        self.lock = threading.RLock()
        self.owner = str(uuid.UUID(str(owner)))
        url = f"postgres://postgres@127.0.0.1:{int(port)}/review_storage"
        instance = str(uuid.UUID(os.environ["REVIEW_STORAGE_TEST_INSTANCE"]))
        if (os.environ["REVIEW_STORAGE_TEST_DATABASE_URL"] != url or int(port) == 5432
                or not 1024 < int(port) < 65536 or any(k.upper().startswith("PG") for k in os.environ)):
            raise ValueError("unexpected PostgreSQL observer endpoint")
        options = dict(hostaddr="127.0.0.1", host="127.0.0.1", port=port, dbname="review_storage",
                       connect_timeout=3, user="postgres", sslmode="disable", passfile=os.devnull,
                       application_name="p115-disposable-observer", client_encoding="UTF8",
                       options="-c search_path=pg_catalog,forge,public -c statement_timeout=10000 "
                               "-c synchronous_commit=on -c lock_timeout=3000 -c timezone=UTC "
                               f"-c chainworks.store_id={self.owner}"
                               + (" -c default_transaction_read_only=on" if read_only else ""))
        self.lib = lib = _client()
        self.conn = lib.PQconnectdbParams(_array(options.keys()), _array(options.values()), 0)
        try:
            if not self.conn or lib.PQstatus(self.conn) != 0:
                raise RuntimeError("isolated PostgreSQL observer unavailable")
            if self.execute("""SELECT current_setting('chainworks.test_instance'),
                    current_setting('chainworks.store_id'), current_setting('transaction_read_only'),
                    current_database(), current_user, pg_is_in_recovery()""") != [
                    (instance, self.owner, "on" if read_only else "off", "review_storage", "postgres", False)]:
                raise RuntimeError("PostgreSQL observer is not bound to this isolated invocation")
        except BaseException:
            self.close()
            raise

    def close(self):
        with self.lock:
            if self.conn:
                self.lib.PQfinish(self.conn)
                self.conn = None

    def __enter__(self):
        self.execute("BEGIN")
        return self

    def __exit__(self, kind, value, trace):
        if kind is not None:
            self.rollback()
        else:
            self.commit()

    def commit(self):
        self.execute("COMMIT")

    def rollback(self):
        self.execute("ROLLBACK")

    def execute(self, query, args=()):
        args = tuple(args)
        parts = query.split("?")
        if len(parts) != len(args)+1 or "\x00" in query:
            raise ValueError("observation parameter count mismatch")
        native = parts[0] + "".join("$" + str(i) + part for i,part in enumerate(parts[1:], 1))
        with self.lock:
            if not self.conn:
                raise RuntimeError("observer closed")
            lib = self.lib
            result = lib.PQexecParams(self.conn, native.encode(), len(args), None, _array(args), None, None, 0)
            if not result:
                raise RuntimeError("no response from PostgreSQL observer")
            try:
                if lib.PQresultStatus(result) not in (1, 2):
                    state = lib.PQresultErrorField(result, ord("C"))
                    reason = lib.PQresultErrorField(result, ord("M")) or b"statement failed"
                    raise RuntimeError(f"observer {state!r}: {reason.decode(errors='replace')[:180]}")
                columns = range(lib.PQnfields(result))
                kinds = [lib.PQftype(result, col) for col in columns]
                def value(row, col):
                    if lib.PQgetisnull(result,row,col):
                        return None
                    raw = lib.PQgetvalue(result,row,col)
                    if kinds[col] in (20, 21, 23, 26):
                        return int(raw)
                    if kinds[col] in (700, 701, 1700):
                        return float(raw)
                    if kinds[col] == 16:
                        return raw == b"t"
                    if kinds[col] == 17:
                        return bytes.fromhex(raw[2:].decode())
                    return raw.decode("utf-8")
                records = Records(tuple(value(row,col) for col in columns) for row in range(lib.PQntuples(result)))
                records.names = [lib.PQfname(result, col).decode() for col in columns]
                return records
            finally:
                lib.PQclear(result)


# Compare process ownership and all fields used by the ACP relay independently
# of the service's own read path. Private custody material is never returned.
# Materialize both sets once per poll in the same statement snapshot. Joining
# each observed peer directly to the split claim view made PostgreSQL rescan
# closed claims for every peer until the next ANALYZE. Keep every matching
# row, including duplicate bindings, for the relay's independent checks.
LIVE = """
WITH active_claims AS MATERIALIZED (
    SELECT run_id,owner_id,agent_execution_id,source_work_item_id
    FROM forge.artifact_source_generation_claims
    WHERE owner_kind='stage_execution' AND stage_execution_id=owner_id
      AND claim_state='active' AND closed_at IS NULL AND superseded_at IS NULL
      AND superseding_work_item_id IS NULL AND superseded_by_agent_execution_id IS NULL
), observed AS MATERIALIZED (
    SELECT c.scope_id,c.execution_facts_json,c.runtime_layout_json,c.observation_json,
           b.facts->>'run_id' AS run_id,b.facts->>'stage_execution_id' AS stage_execution_id,
           b.facts->>'agent_execution_id' AS agent_execution_id,b.facts->>'work_item_id' AS work_item_id,
           b.facts->>'generation' AS generation
    FROM public.execution_source_custody c
    JOIN public.execution_source_epochs e ON e.store_id=c.store_id AND e.epoch=c.controller_epoch
      AND e.identity_json=c.controller_identity_json
    JOIN public.publication_guards h ON h.store_id=c.store_id AND h.relation='execution_source_controller'
      AND h.identity='1' AND h.facts->>'epoch'=e.epoch
    JOIN public.publication_guards b ON b.store_id=c.store_id AND b.relation='execution_source_scopes'
      AND b.identity=c.scope_id AND b.facts->>'scope_id'=c.scope_id AND b.facts->>'state'='observed'
      AND b.facts->>'controller_epoch'=c.controller_epoch AND b.facts->>'execution_facts_json'=c.execution_facts_json
    WHERE c.store_id=current_setting('chainworks.store_id') AND c.custody_key IS NULL
      AND c.prepared_at IS NOT NULL AND c.observed_at IS NOT NULL AND c.completed_at IS NULL
      AND c.observation_json IS NOT NULL AND (e.identity_json::jsonb->>'pid')::bigint=?
)
SELECT o.scope_id,o.execution_facts_json,o.runtime_layout_json,o.observation_json,
       o.run_id,o.stage_execution_id,o.agent_execution_id,o.work_item_id,o.generation::bigint AS generation,r.idea_id
FROM observed o
JOIN forge.runs r ON r.id=o.run_id AND r.cancellation_requested_at IS NULL
JOIN forge.work_items w ON w.id=o.work_item_id AND w.run_id=r.id
  AND w.status='running' AND w.kind='invoke_agent'
JOIN active_claims a ON a.run_id=r.id AND a.owner_id=o.stage_execution_id
  AND a.agent_execution_id=o.agent_execution_id AND a.source_work_item_id=w.id
"""

BINDING = """SELECT store_id,import_sha256 FROM public.session_stores
    WHERE store_id=current_setting('chainworks.store_id')"""


def effect_query(original):
    query = original.replace("json_extract(", "forge.field(")
    query = re.sub(r"julianday\(([a-z.]+_at)\)", r"(\1)::timestamptz", query)
    if "julianday(" in query or "json_extract(" in query:
        raise RuntimeError("untranslated effect observation")
    return query
