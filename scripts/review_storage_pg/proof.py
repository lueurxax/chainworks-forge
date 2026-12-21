"""PostgreSQL outage verification for the isolated P115 fixture."""
from __future__ import annotations
import ast
from collections import Counter
import json
import time
from types import ModuleType
from . import native, require, session

EXECUTION_TABLES = ("run_progress", "work_item_completions")

PUBLICATION_TABLES = (
    "workflow_output_objects", "workflow_output_generations", "workflow_output_versions",
    "workflow_output_absences", "workflow_output_submissions", "workflow_output_submission_origins",
    "workflow_output_recovery_sources", "workflow_output_input_provenance",
    "workflow_output_approval_link_intents", "workflow_output_proofs", "workflow_approval_versions",
    "workflow_diagnostics", "publication_candidates", "publication_candidate_objects",
    "publication_acceptances", "publication_locations", "publication_decisions",
)

SNAPSHOT_TABLES = ("review_storage_search_snapshots", "review_storage_search_continuations")

AUTHORITY_TABLES = ("execution_frontiers", "work_items", "publication_settlements", "publication_guards",
                    "publication_changes", "publication_drafts", *PUBLICATION_TABLES, *SNAPSHOT_TABLES)

POLL_SECONDS = 0.25

def _prove_live(snapshot: dict, run: str) -> None:
    """A completed run needs both kinds of receipt and an actual session-bound provider execution."""
    rows = [row for row in snapshot["work_item_completions"] if row["run_id"] == run and row["completed_at"]]
    require({"advance_run", "invoke_agent"}.issubset(row["kind"] for row in rows), "missing live completion kind")
    agents = {row["agent_execution_id"] for row in snapshot["provider_sessions"] if row["run_id"] == run}
    require(any(row["kind"] == "invoke_agent" and row["agent_execution_id"] and row["agent_execution_id"] in agents
                for row in rows), "completed invocation does not own its provider session")
    invocation, = [row for row in rows if row["kind"] == "invoke_agent"]
    execution = invocation["agent_execution_id"]
    require(execution and invocation["attempt_count"] == 1, "provider invocation was retried")
    origin, = [row for row in snapshot["workflow_output_submission_origins"] if row["run_id"] == run]
    submission, = [row for row in snapshot["workflow_output_submissions"] if row["run_id"] == run]
    generation, = [row for row in snapshot["workflow_output_generations"]
                   if row["run_id"] == run and row["agent_execution_id"] is not None]
    require(execution == origin["agent_execution_id"] == submission["agent_execution_id"]
            == generation["agent_execution_id"] and origin["source_work_item_id"] == invocation["work_item_id"]
            and generation["stage_execution_id"] == submission["stage_execution_id"] == origin["stage_execution_id"],
            "publication not owned by the exact completed provider claim")
    output, = [row for row in snapshot["workflow_output_versions"]
               if row["run_id"] == run and row["name"] == "proposal_review_alpha"]
    acceptance, = [row for row in snapshot["publication_acceptances"]
                   if row["run_id"] == run and row["generation"] == generation["generation"]]
    candidate, = [row for row in snapshot["publication_candidates"]
                  if row["run_id"] == run and row["candidate_id"] == acceptance["candidate_id"]]
    settlement, = [row for row in snapshot["publication_settlements"]
                   if row["run_id"] == run and row["agent_execution_id"] == execution]
    location, = [row for row in snapshot["publication_locations"]
                 if row["run_id"] == run and row["generation"] == output["generation"] and row["name"] == output["name"]]
    draft, = [row for row in snapshot["publication_drafts"]
              if row["run_id"] == run and row["agent_execution_id"] == execution]
    require(draft["body"] is None and draft["coupled_generation"] is None
            and draft["candidate_id"] == location["candidate_id"] == candidate["candidate_id"]
            and draft["sha256"] == location["sha256"] == output["sha256"]
            and draft["size_bytes"] == location["size_bytes"] and draft["name"] == output["name"]
            and json.loads(origin["task_payload_json"])["postgres_draft_names"] == [output["name"]],
            "review draft was not replaced by a single verified reference to the accepted PostgreSQL body")
    terminal = settlement["terminal"]
    require(settlement["generation"] == generation["generation"]
            and terminal["claim"]["source_work_item_id"] == invocation["work_item_id"]
            and terminal["publication"]["manifest_hash"] == candidate["manifest_hash"]
            and terminal["publication"]["request_hash"] == generation["request_hash"]
            and terminal["facts"]["valid_required_outputs"] is True,
            "missing or mismatched native publication")
    require(output["generation"] == generation["generation"] and candidate["state"] == "accepted"
            and output["sha256"] == json.loads(submission["output_hashes_json"])[output["name"]]
            and candidate["manifest_hash"] == acceptance["manifest_hash"]
            and candidate["request_hash"] == acceptance["request_hash"] == generation["request_hash"]
            and candidate["route_epoch"] == acceptance["route_epoch"]
            and json.loads(acceptance["receipt_json"])["candidate_id"] == candidate["candidate_id"],
            "published generation missing its accepted candidate or receipt")

def _search(lab: object, load: ModuleType, run: str) -> dict:
    """Exercise a real cursor on the multi-item seed and retain only digests of the authorized responses."""
    request = {"run_id": run, "query": "item", "language": "auto", "limit": 1}

    def complete() -> dict | None:
        page = lab.client.call("review_history.search.v1", request)
        return page if page["coverage"] == "complete" else None

    first = load.wait_for(complete, timeout=session.STARTUP_SECONDS, interval=POLL_SECONDS,
                          description="seed review search coverage")
    require(first["total"] > 1 and len(first["hits"]) == 1 and first["next_cursor"],
            "registered review corpus produced no continuation")
    continuation = dict(request, cursor=first["next_cursor"])
    second = lab.client.call("review_history.search.v1", continuation)
    require(first["total"] == second["total"] and first["position"] == second["position"]
            and second["coverage"] == "complete" and len(second["hits"]) == 1
            and first["hits"][0]["segment_id"] != second["hits"][0]["segment_id"]
            and all(page["hits"][0]["run_id"] == run for page in [first, second]),
            "continuation returned a different or repeated page")
    return {"resume": continuation, "position": first["position"], "total": first["total"],
            "pages_sha256": session._hash([first, second])}

def _search_receipt(snapshot: dict, search: dict) -> dict:
    """Bind the public first cursor to a unique, unexpired PostgreSQL corpus with stripped snippets."""
    token = search["resume"]["cursor"]
    cursor, = [row for row in snapshot["review_storage_search_continuations"] if row["token"] == token]
    corpus, = [row for row in snapshot["review_storage_search_snapshots"] if row["token"] == cursor["snapshot_token"]]
    frozen = json.loads(corpus["payload_json"])
    require(cursor["page_offset"] == 1 and corpus["run_id"] == search["resume"]["run_id"]
            and corpus["expires_at_ms"] == frozen["expires_at_ms"] > int(time.time() * 1000)
            and frozen["position"] == search["position"] and frozen["coverage"] == "complete"
            and len(frozen["hits"]) == search["total"] and all(hit["snippet"] == "" for hit in frozen["hits"]),
            "search is not backed by a current PostgreSQL snapshot")
    return {"pages_sha256": search["pages_sha256"], "total": search["total"], "cursor_sha256": session._hash(cursor),
            "snapshot_sha256": session._hash(corpus), "expires_at_ms": corpus["expires_at_ms"]}

def _search_refusal(lab: object, search: dict) -> str:
    """A PostgreSQL outage cannot turn a durable cursor into a locally served or fabricated page."""
    try:
        lab.client.call("review_history.search.v1", search["resume"])
    except RuntimeError as error:
        packet = ast.literal_eval(str(error))
        require(packet["code"] == -32009 and packet["message"] == packet["data"]["code"] == "storage_unavailable"
                and packet["data"]["retryable"] is True, "unexpected outage search error")
        return session._hash(packet)
    raise RuntimeError("continued search while PostgreSQL was unavailable")

def _journal(lab: object, run: str, request: dict) -> dict:
    """Retain the exact approval and command identity while excluding the command payload."""
    rows = lab.read(
        "SELECT j.id,j.run_id,j.request_id,j.command_type,j.result_status,j.completed_at,"
        "a.id AS approval_id,a.decision,a.decided_at FROM command_journal j "
        "JOIN approvals a ON a.run_id=j.run_id AND a.id=json_extract(j.payload_json,'$.ResolveApproval.approval_id') "
        "WHERE j.request_id=? AND j.run_id=?", (request["caller_request_id"], run))
    require(len(rows) == 1 and rows[0]["approval_id"] == request["approval_id"]
            and rows[0]["command_type"] == "ResolveApproval" and rows[0]["result_status"] == "completed"
            and rows[0]["decision"] in ("approved", "granted"), "approved command journal missing")
    return rows[0]

def _verify_recovery(before: dict, after: dict, pending: list, blocked: str, hold: dict | None) -> None:
    """Require every committed row and queued intent exactly once, with monotonic per-run progress."""
    for name in (*native.TABLES, "workflow_output_generations", "workflow_output_versions",
                 "workflow_output_submissions", "workflow_output_submission_origins", "publication_acceptances",
                 "publication_settlements", "publication_drafts", *SNAPSHOT_TABLES):
        require(Counter(map(session._hash, before[name])) <= Counter(map(session._hash, after[name])),
                f"committed {name} rows changed after daemon recovery")
    require(after["session_stores"][0]["applied_seq"] >= before["session_stores"][0]["applied_seq"],
            "session sequence regressed")
    require(after["execution_frontiers"][0]["applied_seq"] >= before["execution_frontiers"][0]["applied_seq"],
            "execution sequence regressed")
    recovered = after["work_item_completions"]
    expected = [*before["work_item_completions"], *[dict(row, store_id=after["session_stores"][0]["store_id"])
                                                   for row in pending]]
    require(Counter(map(session._hash, expected)) <= Counter(map(session._hash, recovered)),
            "missing or altered durable completion")
    if hold is None:
        require(not any(row["run_id"] == blocked and row["kind"] == "invoke_agent" for row in recovered),
                "failed provider reported as completed")
    progress = {row["run_id"]: row for row in after["run_progress"]}
    for previous in before["run_progress"]:
        current = progress.get(previous["run_id"])
        require(current and current["revision"] >= previous["revision"]
                and (current["revision"] > previous["revision"] or current == previous),
                "progress disappeared or changed without a new revision")
