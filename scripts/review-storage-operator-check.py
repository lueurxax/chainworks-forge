#!/usr/bin/env python3
"""Prove public management and daemon lifecycle wiring on an isolated seed."""
import argparse
import hashlib
import http.client
import importlib.util
import json
from pathlib import Path
import runpy
import subprocess
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("storage_load", ROOT / "scripts/review-storage-load.py")
load = importlib.util.module_from_spec(spec)
spec.loader.exec_module(load)


class OperatorClient(load.Client):
    def rpc(self, method, params):
        # Management can legitimately consume the registered 120-second RTO.
        # This untimed probe does not change the load client's timed boundary.
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=125)
        self.request_id += 1
        headers = {"Authorization":"Bearer " + self.token, "Content-Type":"application/json",
                   "Accept":"application/json, text/event-stream"}
        if self.session:
            headers["Mcp-Session-Id"] = self.session
        try:
            connection.request("POST", "/mcp", json.dumps({"jsonrpc":"2.0", "id":self.request_id,
                "method":method, "params":params}), headers)
            response = connection.getresponse()
            self.session = response.getheader("Mcp-Session-Id") or self.session
            body = response.read().decode()
            if response.status != 200:
                raise RuntimeError("operator MCP HTTP status=" + str(response.status))
            if body.startswith(("event:","data:")):
                body = next(line[5:].strip() for line in body.splitlines() if line.startswith("data:"))
            packet = json.loads(body)
            if packet.get("error"):
                raise RuntimeError(str(packet["error"]))
            return packet["result"]
        finally:
            connection.close()


def graphql_list(lab, run):
    connection = http.client.HTTPConnection("127.0.0.1", lab.port, timeout=15)
    try:
        connection.request("POST", "/graphql", json.dumps({"query":
            'query { reviewHistoryList(runId:"' + run + '",limit:100) }'}),
            {"Content-Type":"application/json", "Authorization":"Bearer " + lab.token})
        response = connection.getresponse()
        value = json.loads(response.read())
        if response.status != 200 or value.get("errors"):
            raise RuntimeError("public GraphQL accepted-list request failed")
        return value["data"]["reviewHistoryList"]
    finally:
        connection.close()


def archived_events(container, store, run):
    # Query the independent database after the worker's commit. Compare
    # actual event identities to the original seed, including both kinds of
    # history. An empty result can never satisfy a nonempty target.
    store = str(uuid.UUID(store))
    run = str(uuid.UUID(run))
    sql = f"""
        SELECT a.event_id
        FROM public.publication_acceptances a
        JOIN public.review_storage_event_archives b USING (store_id,event_id)
        WHERE a.store_id='{store}' AND a.run_id='{run}'
          AND (b.run_id,b.generation,b.candidate_id,b.acceptance_hash,b.request_hash)
              = (a.run_id,a.generation,a.candidate_id,a.manifest_hash,a.request_hash)
          AND b.verified_at_ms IS NOT NULL AND b.manifest_hash IS NOT NULL
          AND b.archive_path IS NOT NULL
          AND (EXISTS (SELECT 1 FROM public.publication_locations l
               WHERE (l.store_id,l.run_id,l.generation,l.candidate_id)
                   = (a.store_id,a.run_id,a.generation,a.candidate_id))
            OR EXISTS (SELECT 1 FROM public.publication_decisions d
               WHERE (d.store_id,d.run_id,d.generation,d.candidate_id)
                   = (a.store_id,a.run_id,a.generation,a.candidate_id)))
        ORDER BY a.event_id
    """
    result = subprocess.run(
        ["docker", "exec", "-i", container, "psql", "-U", "postgres",
         "-d", "review_storage", "-qAt", "-v", "ON_ERROR_STOP=1"],
        input=sql, text=True, check=True, stdout=subprocess.PIPE,
        stderr=subprocess.PIPE, timeout=15)
    return [int(value) for value in result.stdout.splitlines()]


def check(args):
    args.out.mkdir(parents=True, exist_ok=True)
    lab = load.PostgresLab(args.binary, args.postgres_port)
    receipt = {"schema_version":"review_storage_operator_check_v2", "passed":False,
               "binary_sha256":hashlib.sha256(args.binary.read_bytes()).hexdigest()}
    try:
        start = time.monotonic()
        setup = load.restore_accepted_seed(args.accepted_seed, lab)
        receipt["setup"] = setup
        receipt["cold_point"] = lab.recovery_point
        receipt["cold_target_empty"] = True
        lab.start()
        lab.client = OperatorClient(lab.port, lab.token)
        receipt["store_id"] = lab.store_id
        receipt["cold_recovery_seconds"] = time.monotonic()-start
        if receipt["cold_recovery_seconds"] > 120:
            raise RuntimeError("cold recovery exceeded RTO")
        if lab.read("SELECT backend,state FROM review_storage_routes WHERE run_id=?", (setup["run_id"],)) != [
                {"backend":"postgresql_v1","state":"active"}]:
            raise RuntimeError("cold restoration changed placement or release state")
        load.observe_mandatory_list(lab, setup, [])
        receipt["sources_before"] = load.verify_seed_sources(lab, setup)
        page = graphql_list(lab, setup["run_id"])
        if load.item_identity(page["items"]) != setup["accepted_identity_sha256"]:
            raise RuntimeError("GraphQL and MCP mandatory list differ")
        receipt["graphql_item_count"] = len(page["items"])
        # This is the daemon's periodic worker, not a direct call to step().
        # Independently confirm each acceptance whose stored body or
        # decision fragment must be recoverable from the archive.
        remote = "(EXISTS(SELECT 1 FROM review_storage_locations l WHERE l.candidate_id=a.candidate_id) OR EXISTS(SELECT 1 FROM review_storage_decisions d WHERE d.candidate_id=a.candidate_id))"
        receipt["archive_target_count"] = lab.read("SELECT COUNT(*) AS n FROM review_storage_acceptances a WHERE a.run_id=? AND " + remote,
            (setup["run_id"],))[0]["n"]
        if receipt["archive_target_count"] <= 0:
            raise RuntimeError("native archive fixture has no PostgreSQL history")
        store = lab.store_id
        targets = [row["event_id"] for row in lab.read(
            "SELECT event_id FROM review_storage_acceptances a WHERE run_id=? AND " +
            remote + " ORDER BY event_id", (setup["run_id"],))]
        if len(targets) != receipt["archive_target_count"]:
            raise RuntimeError("archive targets changed during inspection")
        load.wait_for(lambda: archived_events(args.postgres_container, store, setup["run_id"]) == targets,
                      timeout=60, description="automatic accepted-event archive")
        receipt["postgres_archive_event_ids"] = targets
        before, = lab.read("""SELECT current_point::text AS receipt FROM public.execution_archive_heads
                            WHERE store_id=? AND pending_point IS NULL""", [store])
        receipt["archive_verified_frontier"] = json.loads(before["receipt"])
        event = targets[-1]
        archive = lab.client.call("review_storage.archive.v1", {"event_id":event})
        if archive.get("archive_verified") is not True:
            raise RuntimeError("public archive did not verify")
        backup = lab.client.call("review_storage.backup.v1", {})
        receipt["backup"] = {key:backup[key] for key in ("backup_id","frontier","manifest_hash")}
        candidates = [row["candidate_id"] for row in lab.read(
            "SELECT DISTINCT candidate_id FROM review_storage_acceptances a WHERE run_id=? AND " + remote, (setup["run_id"],))]
        if not candidates:
            raise RuntimeError("native PostgreSQL acceptance fixture is empty")
        # These private UUIDs belong only to this fresh cold restore. No
        # schema-wide wipe, service-wide mutation or user runtime is addressed.
        ids = ",".join("'" + str(uuid.UUID(value)) + "'" for value in candidates)
        lab.stop(crash=True)
        repair_started = time.monotonic()
        sql = "BEGIN;" + "".join("DELETE FROM " + table + " WHERE candidate_id IN (" + ids + ");"
            for table in ("review_storage_decisions","review_storage_outputs"))
        sql += "WITH removed AS (DELETE FROM review_storage_candidates WHERE candidate_id IN (" + ids + ") RETURNING candidate_id) SELECT COUNT(*) FROM removed;COMMIT;"
        loss = subprocess.run(["docker","exec","-i",args.postgres_container,"psql","-U","postgres",
            "-d","review_storage","-qAt","-v","ON_ERROR_STOP=1"], input=sql, text=True, check=True,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, timeout=15)
        removed = int(loss.stdout.strip())
        if removed != len(candidates):
            raise RuntimeError("physical-loss target did not contain every accepted remote candidate")
        lab.start()
        lab.client = OperatorClient(lab.port, lab.token)
        restored = lab.client.call("review_storage.restore.v1", {"expected_backup_id":backup["backup_id"]})
        if restored.get("restored") is not True or restored.get("missing_generations") != []:
            raise RuntimeError("public restore did not recover the complete accepted fixture")
        load.observe_mandatory_list(lab, setup, [])
        receipt["sources_after"] = load.verify_seed_sources(lab, setup)
        if receipt["sources_after"] != receipt["sources_before"]:
            raise RuntimeError("public accepted source bytes changed across physical loss and restart")
        receipt["repair_seconds"] = time.monotonic()-repair_started
        if receipt["repair_seconds"]>120:
            raise RuntimeError("public restore exceeded RTO")
        lab.stop()
        if lab.process.returncode!=0:
            raise RuntimeError("unclean operator shutdown")
        # A separate authenticated process reopens the chain with the server
        # stopped. The recovery command never reads its authority from there.
        receipt["confirmed_frontier"] = lab.admin("receipt")
        receipt.update(passed=True, auto_archive_verified=True, process_restart_verified=True,
                       physical_loss_candidate_count=removed, public_restore_verified=True)
        return 0
    except Exception as error:
        receipt["error"] = str(error)
        raise
    finally:
        try:
            lab.collect_and_close(args.out)
        except Exception as error:
            receipt.update(passed=False,error=str(error))
            raise
        finally:
            receipt["launches"] = lab.launch_witnesses()
            load.write(args.out / "operator-check.json", receipt)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--postgres-port", type=int, required=True)
    parser.add_argument("--postgres-container", required=True)
    parser.add_argument("--accepted-seed", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    raise SystemExit(check(parser.parse_args()))
