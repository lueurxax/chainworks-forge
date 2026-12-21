"""PostgreSQL outage verification for the isolated P115 fixture."""
from __future__ import annotations
import ast
from collections import Counter
import json
import subprocess
import uuid
from . import native, owners, require, session

METHOD = "approvals.resolve"

DECISION = "granted"

RESPONSE_SCHEMA = "p083_lifecycle_response_v1"

STORAGE_UNAVAILABLE = -32009

FIRST_NORMAL_XID = 3

NO_RELEASE = {"observed_scope_count": 0, "peer_events": 0, "staged_outputs": 0}

ONE_RELEASE = {"observed_scope_count": 1, "peer_events": 3, "staged_outputs": 1}

def refuse(lab: object, request: dict) -> dict:
    """Issue the offline approval exactly once and keep its failure separate from state readback."""
    try:
        lab.client.call(METHOD, request)
    except RuntimeError as error:
        packet = ast.literal_eval(str(error))
        message = packet["message"]
        require(packet["code"] == STORAGE_UNAVAILABLE
                and message == packet["data"]["code"] == "storage_unavailable"
                and packet["data"]["retryable"] is True, "unexpected offline approval error")
        return {"error": message, "reply_sha256": session._hash(packet)}
    raise RuntimeError("offline approval returned a success response")

def submit(lab: object, request: dict) -> str:
    """A retry or replay must acknowledge the original request rather than assigning a new one."""
    reply = lab.client.call(METHOD, request)
    require(reply == {"schema_version": RESPONSE_SCHEMA, "request_id": request["caller_request_id"],
                      "status": "accepted"}, "approval acknowledgement differs from requested command")
    return session._hash(reply)

def local_control(lab: object, run: str, request: dict) -> dict:
    """Read the actual approval and its pending or committed local command records independently."""
    key = request["caller_request_id"]
    approval_id = request["approval_id"]
    return {
        "approval": lab.read("SELECT id,run_id,stage_id,decision,requested_at,decided_at FROM approvals "
                             "WHERE run_id=? AND id=?", (run, approval_id)),
        "stage": lab.read("SELECT id,run_id,stage_id,stage_type,status,completed_at FROM stage_executions "
                          "WHERE run_id=? AND stage_id=?", (run, "ready")),
        "journal": lab.read("SELECT id,request_id,command_type,result_status FROM command_journal "
                            "WHERE request_id=? OR (run_id=? AND command_type=?) ORDER BY id",
                            (key, run, "ResolveApproval")),
        "leases": lab.read("SELECT request_id,lease_generation,lease_state FROM command_idempotency "
                           "WHERE request_id=? ORDER BY lease_generation", (key,)),
        "aliases": lab.read("SELECT request_id FROM command_request_aliases "
                            "WHERE request_id=? OR canonical_request_id=?", (key, key)),
        "approval_keys": lab.read("SELECT request_id FROM approval_mutation_idempotency "
                                  "WHERE approval_id=? OR request_id=?", (approval_id, key)),
        "admissions": session._digests({"rows": lab.read(
            "SELECT admission_id,run_id,recipient_json,policy_version,sources_json,admitted_at,"
            "recipient_shape_valid,confined_graph_json FROM review_source_release_admissions WHERE run_id=? AND json_extract(recipient_json,'$.kind')=?",
            (run, "agent"))})["rows"],
    }

def source_release(snapshot: dict, run: str, expected: dict) -> dict:
    """Verify the fixture's single reviewer's authorization for the exact Idea and current policy version."""
    admissions = _admissions(snapshot, run)
    require(admissions and session._digests({"rows": admissions})["rows"] == expected,
            "provider source admission missing or different from the projected receipt")
    origin, = [row for row in snapshot["workflow_output_submission_origins"] if row["run_id"] == run]
    principal = {"kind": "agent", "run_id": run, "role_id": "alpha",
                 "stage_execution_id": origin["stage_execution_id"], "agent_execution_id": origin["agent_execution_id"]}
    idea = _row(snapshot, "runs", id=run)["facts"]["idea_id"]
    policy = _row(snapshot, "review_source_access_policies", run_id=run)["facts"]["version"]
    for row in admissions:
        require(row["recipient_shape_valid"] == 1 and json.loads(row["recipient_json"]) == principal and row["policy_version"] == policy
                and json.loads(row["sources_json"]) == [{"type": "idea_seed", "run_id": run, "idea_id": idea}]
                and row["admitted_at"], "wrong provider, source or policy in the authorization receipt")
    return {**expected, "policy_version": policy}

def versions(container: str, store: str, request: dict, stage: str) -> list:
    """Read transaction identities for the actual command, approval and idempotency rows in one snapshot."""
    sql = """
        BEGIN READ ONLY;
        SELECT json_build_object('relation', relation, 'identity', identity, 'facts', facts,
                                 'store_id', store_id, 'xid', xmin::text)
          FROM public.publication_guards
         WHERE store_id=:'store' AND (
                (relation IN ('control_approvals','approvals') AND identity=:'approval')
             OR (relation IN ('control_stage_executions','stage_executions') AND identity=:'stage')
             OR (relation IN ('control_command_journal','control_command_idempotency')
                 AND facts->>'request_id'=:'request'));
        COMMIT;
    """
    lines = subprocess.check_output(
        ["docker", "exec", "-i", container, "psql", "-XqAt", "-v", "ON_ERROR_STOP=1",
         "-v", "store=" + str(uuid.UUID(store)), "-v", "approval=" + str(uuid.UUID(request["approval_id"])),
         "-v", "request=" + str(uuid.UUID(request["caller_request_id"])), "-v", "stage=" + str(uuid.UUID(stage)),
         "-U", "postgres",
         "-d", "review_storage", "-f", "-"], input=sql, text=True, timeout=native.QUERY_TIMEOUT)
    return list(map(json.loads, lines.splitlines()))

def committed(snapshot: dict, local: dict, journal: dict, request: dict, transaction_rows: list) -> dict:
    """Bind the ACK to an exact authorization decision, idempotent result, command and completed advance."""
    run = journal["run_id"]
    key = request["caller_request_id"]
    approval_id = request["approval_id"]
    _check_subset(journal, {"approval_id": approval_id, "request_id": key, "command_type": "ResolveApproval",
                            "decision": DECISION, "result_status": "completed"}, "settled command")
    require(journal["completed_at"] and journal["decided_at"], "incomplete command timestamps")
    require(local["journal"] == [{name: journal[name] for name in ("id", "request_id", "command_type", "result_status")}]
            and local["leases"] == [{"request_id": key, "lease_generation": 1, "lease_state": "committed"}]
            and not local["aliases"] and not local["approval_keys"], "unexpected local command or lease history")
    command = _row(snapshot, "control_command_journal", request_id=key)
    _check_subset(command["facts"], {name: journal[name] for name in (
        "id", "request_id", "run_id", "command_type", "result_status", "completed_at")}, "command journal")
    require(command["identity"] == journal["id"], "journal key differs from committed identity")
    payload = json.loads(command["facts"]["payload_json"])["ResolveApproval"]
    _check_subset(payload, {"run_id": run, "stage_id": "ready", "approval_id": approval_id,
                            "decision": "approved", "request_id": key}, "ResolveApproval")
    selected, = local["approval"]
    stage, = local["stage"]
    decision = _row(snapshot, "control_approvals", id=approval_id)
    guard = _row(snapshot, "approvals", id=approval_id)
    _check_subset(selected, {"id": approval_id, "run_id": run, "stage_id": "ready",
                             "decision": DECISION, "decided_at": journal["decided_at"]}, "local approval")
    _check_subset(decision["facts"], selected, "committed approval")
    _check_subset(guard["facts"], {k: v for k, v in selected.items() if k != "requested_at"}, "approval guard")
    _check_subset(stage, {"run_id": run, "stage_id": "ready", "stage_type": "manual_gate",
                          "status": "completed", "completed_at": journal["decided_at"]}, "approved stage")
    stage_guard = _row(snapshot, "stage_executions", id=stage["id"])
    stage_record = _row(snapshot, "control_stage_executions", id=stage["id"])
    _check_subset(stage_guard["facts"], stage, "stage")
    _check_subset(stage_record["facts"], stage, "control stage")
    lease = _row(snapshot, "control_command_idempotency", request_id=key)
    principal = command["facts"]["caller_principal_id"]
    require(principal and json.loads(lease["identity"]) == [principal, key, 1], "incorrect lease owner")
    intent = {"command": METHOD, "approval_id": approval_id, "decision": request["resolution"]}
    _check_subset(lease["facts"], {"principal_id": principal, "command": METHOD, "lease_state": "committed",
                                   "lease_generation": 1, "intent_hash": session._hash(intent)}, "command lease")
    require(lease["facts"]["committed_at"] and lease["facts"]["failure_code"] is None, "incomplete approval lease")
    outcome = json.loads(lease["facts"]["outcome_json"])
    _check_subset(outcome, {"approval_id": approval_id, "request_id": key, "journal_id": journal["id"],
                            "run_id": run, "stage_id": "ready", "decision": request["resolution"]}, "approval outcome")
    advance = outcome["advance_work_item_id"]
    work, = [row for row in snapshot["work_items"] if row["id"] == advance]
    _check_subset(work, {"run_id": run, "kind": "advance_run", "status": "completed", "stage_id": None,
                         "attempt_count": 1, "created_at": journal["decided_at"]}, "approved work")
    require(json.loads(work["payload_json"]) == {"run_id": run}, "approval work payload changed")
    receipt, = [row for row in snapshot["work_item_completions"] if row["work_item_id"] == advance]
    _check_subset(receipt, {"run_id": run, "kind": "advance_run", "attempt_count": 1}, "approval receipt")
    require(receipt["completed_at"] and receipt["receipt_id"], "approval advance missing completion")
    xid = _transaction(transaction_rows, [command, decision, guard, lease, stage_guard, stage_record])
    return {"request_id": key, "approval_id": approval_id, "journal_id": journal["id"], "run_id": run,
            "control_xid": xid, "control_sha256": session._hash(sorted(map(session._hash, transaction_rows))),
            "advance_work_item_id": advance, "receipt_id": receipt["receipt_id"],
            "run_work": session._digests({name: [row for row in snapshot[name] if row["run_id"] == run]
                                          for name in ("work_items", "work_item_completions")})}

def check_release(lab: object, snapshot: dict, state: dict, command: dict) -> None:
    """Match the exact advance to one enqueue event and one observed execution of the test provider."""
    run = command["run_id"]
    _, enqueues = owners._log_bindings(lab.root)
    advances = [item for journal, owner, item in enqueues if journal == owners._tag(command["journal_id"]) and owner == run]
    require(advances == [owners._tag(command["advance_work_item_id"])], "unexpected advance notifications")
    invoke, = [row for row in snapshot["work_item_completions"]
               if row["run_id"] == run and row["kind"] == "invoke_agent"]
    execution = invoke["agent_execution_id"]
    require(execution and [item["id"] for item in snapshot["work_items"]
                           if item["run_id"] == run and item["kind"] == "invoke_agent"] == [invoke["work_item_id"]]
            and [row["agent_execution_id"] for row in snapshot["provider_sessions"] if row["run_id"] == run] == [execution]
            and [(row["id"], row["stage_id"], row["status"]) for row in state["agents"] if row["run_id"] == run]
            == [(execution, "review", "completed")], "provider claim, completion or execution changed")
    events = [event for event in lab.log_events() if event["run_id"] == run]
    require(Counter(event["type"] for event in events) == Counter(("begin", "submit", "finish"))
            and all(event["agent_execution_id"] == execution for event in events)
            and session._release_counts(lab, run) == ONE_RELEASE, "expected exactly one provider submission")

def _row(snapshot: dict, relation: str, **fields: object) -> dict:
    """Require one exact guard in the store observed by the workload."""
    store = snapshot["session_stores"][0]["store_id"]
    matches = [row for row in snapshot["publication_guards"] if row["relation"] == relation
               and all(row["facts"][key] == value for key, value in fields.items())]
    require(len(matches) == 1 and matches[0]["store_id"] == store, f"wrong {relation} guard cardinality or store")
    row = matches[0]
    if "id" in fields:
        require(row["identity"] == fields["id"], f"incorrect {relation} identity")
    return row

def _check_subset(row: dict, fields: dict, label: str) -> None:
    """Compare only contract fields, retaining the full row digest for subsequent replay checks."""
    require(all(row[key] == value for key, value in fields.items()), f"unexpected {label} fields")

def _admissions(snapshot: dict, run: str) -> list:
    """Return only the provider handoffs for this run, preserving multiplicity and original receipt bytes."""
    records = []
    for row in snapshot["publication_guards"]:
        if row["relation"] != "control_review_source_release_admissions" or row["facts"]["run_id"] != run:
            continue
        facts = row["facts"]
        require(row["identity"] == facts["admission_id"], "release admission key mismatch")
        if json.loads(facts["recipient_json"])["kind"] == "agent":
            records.append(facts)
    return records

def _transaction(rows: list, expected: list) -> str:
    """Check immutable receipt, decision, idempotency and approval guard versions on the fresh trial store."""
    xids = {row["xid"] for row in rows}
    require(len(xids) == 1, "control rows span multiple PostgreSQL transactions")
    xid, = xids
    require(int(xid) >= FIRST_NORMAL_XID and Counter(session._hash(row) for row in rows)
            == Counter(session._hash(dict(row, xid=xid)) for row in expected),
            "PostgreSQL command or its creating transaction changed")
    return xid


def pending(local: dict, snapshot: dict, run: str, request: dict) -> None:
    """Require the original live gate on both sides before attempting any retry."""
    require(not any(local[name] for name in ("journal", "leases", "aliases", "approval_keys")),
            "unacknowledged approval left a local command record")
    approval, = local["approval"]
    stage, = local["stage"]
    _check_subset(approval, {"id": request["approval_id"], "run_id": run, "stage_id": "ready",
                             "decision": "requested", "decided_at": None}, "pending approval")
    _check_subset(stage, {"run_id": run, "stage_id": "ready", "status": "waiting_approval",
                          "stage_type": "manual_gate", "completed_at": None}, "pending stage")
    _check_subset(_row(snapshot, "control_approvals", id=approval["id"])["facts"], approval, "control approval")
    _check_subset(_row(snapshot, "approvals", id=approval["id"])["facts"],
                  {key: value for key, value in approval.items() if key != "requested_at"}, "approval")
    _check_subset(_row(snapshot, "stage_executions", id=stage["id"])["facts"], stage, "stage")
    _check_subset(_row(snapshot, "control_stage_executions", id=stage["id"])["facts"], stage, "control stage")
    require(not _admissions(snapshot, run) and local["admissions"] == session._digests({"rows": []})["rows"],
            "authorization admitted before challenge")
    for row in snapshot["publication_guards"]:
        if row["relation"] in ("control_command_journal", "control_command_idempotency",
                               "control_command_request_aliases", "control_approval_mutation_idempotency"):
            require(row["facts"].get("request_id") != request["caller_request_id"]
                    and row["facts"].get("canonical_request_id") != request["caller_request_id"],
                    "request already present in PostgreSQL")
