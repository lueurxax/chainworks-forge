"""PostgreSQL outage verification for the isolated P115 fixture."""
from __future__ import annotations
from contextlib import contextmanager
import subprocess
import uuid
from . import ADVANCE, native, require, session

KEY_MASK = (1 << 31) - 1

DDL_TIMEOUT_SECONDS = 3

def _psql(container: str) -> list:
    return ["docker", "exec", "-i", container, "psql", "-XqAt", "-v", "ON_ERROR_STOP=1",
            "-U", "postgres", "-d", "review_storage", "-f", "-"]

def _query(container: str, sql: str) -> str:
    return subprocess.check_output(_psql(container), input=sql, text=True, timeout=native.QUERY_TIMEOUT).strip()

@contextmanager
def _paused_claim(container: str, load, store: str, run: str):
    """Install a run-specific trigger on the disposable database, never on a measured window.

    Use a two-integer advisory key, distinct from the owner's one-bigint locks.
    The holder only waits for input. Server shutdown can disconnect the
    holder before it disconnects the waiter. In that case abort the fixture
    transaction too. The trigger is removed before the restart can claim.
    """
    ident = uuid.UUID(run)
    store = str(uuid.UUID(store))
    name = "fixture_claim_" + ident.hex
    left = ident.time_low & KEY_MASK
    right = ident.node & KEY_MASK
    args = f"{left},{right}"
    held = f"""SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_locks
                WHERE locktype='advisory' AND classid={left} AND objid={right} AND objsubid=2 AND granted="""
    with subprocess.Popen(_psql(container), stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, text=True) as holder:
        try:
            holder.stdin.write(f"SELECT pg_advisory_lock({args});\n")
            holder.stdin.flush()
            load.wait_for(lambda: _query(container, held + "true);") == "t", timeout=session.ATTEMPT_SECONDS,
                          description="private claim barrier not acquired")
            _query(container, f"""
                BEGIN;
                SET LOCAL lock_timeout='{DDL_TIMEOUT_SECONDS}s';
                CREATE FUNCTION public.{name}() RETURNS trigger LANGUAGE plpgsql SET search_path=pg_catalog AS $$
                BEGIN
                    PERFORM pg_advisory_xact_lock({args});
                    RAISE EXCEPTION 'fixture shutdown interrupted pending claim'
                        USING ERRCODE = '57014';
                END; $$;
                CREATE TRIGGER {name} BEFORE UPDATE OF status ON public.work_items
                  FOR EACH ROW WHEN (OLD.store_id='{store}' AND OLD.run_id='{ident}' AND OLD.kind='{ADVANCE}'
                                     AND OLD.attempt_count=0 AND NEW.attempt_count=1
                                     AND OLD.status='pending' AND NEW.status='running')
                  EXECUTE FUNCTION public.{name}();
                COMMIT;""")
            yield lambda: holder.poll() is None and _query(container, held + "false);") == "t"
        finally:
            try:
                holder.communicate(timeout=session.GRACE_SECONDS)
            except subprocess.TimeoutExpired:
                holder.kill()
                holder.wait()
                raise

def _remove_pause(container: str, run: str) -> None:
    """Require the scoped observer and its trigger function to be gone before normal daemon startup."""
    name = "fixture_claim_" + uuid.UUID(run).hex
    removed = _query(container, f"""
        BEGIN;
        DROP TRIGGER {name} ON public.work_items;
        DROP FUNCTION public.{name}();
        COMMIT;
        SELECT to_regprocedure('public.{name}()') IS NULL AND NOT EXISTS (
            SELECT 1 FROM pg_catalog.pg_trigger WHERE tgrelid='public.work_items'::regclass AND tgname='{name}');""")
    require(removed == "t", "claim pause remains installed")
