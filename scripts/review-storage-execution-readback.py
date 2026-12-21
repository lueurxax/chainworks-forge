#!/usr/bin/env python3
"""Read source-confined execution receipts after the native matrix, before the owned database is removed.

Call capture_window before each disposal, then capture(matrix_directory). Save its result before checking
verified. The original matrix verdict is independent and can never be replaced by this evidence.
"""
from __future__ import annotations

from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import subprocess
import uuid


# Same read-only query budget and population as the native session collector.
QUERY_SECONDS = 30
TIERS = (10, 1)
COMMANDS = 40
PUBLICATIONS_PER_RUN = 40
SESSION_TABLES = (
    "session_lineages", "session_generations", "session_events", "provider_sessions",
    "provider_cancellation_intents", "session_lineages_legacy",
)
ANSI = re.compile(rb"\x1b\[[0-9;]*m")
SCHEMA = "execution_owner_matrix_v6"
TIMED_OUTPUTS = ("proposal_review_alpha", "proposal_review_beta")


def _digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _tag(key: str) -> str:
    """Match the daemon's bounded SHA-256 journal and work identity fields."""
    return _digest(key.encode())[:16]


# The readback runs after all daemons have stopped. Select exact identities
# from the same statement snapshot as session ownership and completion.
# No invocation payload, object body, search text, token or recipient leaves
# PostgreSQL. The submission and publication requests need not hash alike.
# On these fresh, unrestored stores xmin identifies the inserting transaction
# of each immutable row. The continuation can already have been claimed, so
# compare its durable identity and source instead of its current row version.
EXECUTION_FACTS = """
    'operator_commits', ARRAY(
        SELECT JSON_BUILD_OBJECT(
            'request_id',j.facts->>'request_id','journal_id',j.identity,'run_id',j.facts->>'run_id',
            'type',j.facts->>'command_type','advance',outcome.data->>'advance_work_item_id',
            'approval',outcome.data->>'approval_id','journal_xid',j.xmin::TEXT,'lease_xid',lease.xmin::TEXT,
            'approval_xid',a.xmin::TEXT,'decision',a.facts->>'decision')
          FROM public.publication_guards j
          JOIN public.publication_guards lease ON lease.store_id=j.store_id
           AND lease.relation='control_command_idempotency' AND lease.facts->>'lease_state'='committed'
           AND lease.facts->>'principal_id'=j.facts->>'caller_principal_id'
           AND lease.facts->>'request_id'=j.facts->>'request_id'
          CROSS JOIN LATERAL (SELECT (lease.facts->>'outcome_json')::JSONB AS data) outcome
          LEFT JOIN public.publication_guards a ON a.store_id=j.store_id AND a.relation='control_approvals'
           AND a.identity=outcome.data->>'approval_id' AND a.facts->>'run_id'=j.facts->>'run_id'
           AND a.facts->>'id'=a.identity
         WHERE j.store_id=s.store_id AND j.relation='control_command_journal'
           AND j.facts->>'result_status'='completed' AND j.facts->>'command_type' IN ('ResolveApproval','RetryStage')
           AND ((j.facts->>'command_type'='ResolveApproval' AND lease.facts->>'command'='approvals.resolve'
                  AND outcome.data->>'decision'='approve')
             OR (j.facts->>'command_type'='RetryStage' AND lease.facts->>'command'='stages.retry'
                  AND outcome.data->>'command'='stages.retry'))
           AND j.facts->>'id'=j.identity AND j.identity=outcome.data->>'journal_id'
           AND j.facts->>'request_id'=outcome.data->>'request_id'
           AND (j.facts->>'payload_json')::JSONB->(j.facts->>'command_type')->>'request_id'=outcome.data->>'request_id'
           AND (j.facts->>'payload_json')::JSONB->(j.facts->>'command_type')->>'run_id'=outcome.data->>'run_id'
           AND j.facts->>'run_id'=outcome.data->>'run_id'
         ORDER BY j.identity),
    'advance_queue', ARRAY(
        SELECT json_build_object('id',w.id,'run_id',w.run_id,'queue_rowid',w.queue_rowid,
            'attempt_count',w.attempt_count,'status',w.status)
          FROM public.work_items w
         WHERE w.store_id=s.store_id AND w.kind='advance_run'
         ORDER BY w.id),
    'completed_work', ARRAY(
        SELECT json_build_array(w.id, w.attempt_count)
          FROM public.work_items w
          JOIN public.work_item_completions c
            ON c.store_id=w.store_id AND c.work_item_id=w.id AND c.attempt_count=w.attempt_count
           AND c.kind=w.kind AND c.run_id IS NOT DISTINCT FROM w.run_id
           AND c.stage_id IS NOT DISTINCT FROM w.stage_id
         WHERE w.store_id=s.store_id AND w.status='completed'
         ORDER BY w.id,w.attempt_count),
    'publications', ARRAY(
        SELECT json_build_object(
            'run_id',g.run_id,'agent_execution_id',g.agent_execution_id,
            'stage_execution_id',g.stage_execution_id,'generation',g.generation,
            'work_item_id',o.source_work_item_id,'database_received_at_ms',u.received_at_ms,
            'name_sha256',encode(sha256(convert_to(v.name,'UTF8')),'hex'),'sha256',v.sha256,
            'event_id',a.event_id,'candidate_id',a.candidate_id,'manifest_hash',a.manifest_hash,
            'request_hash',a.request_hash,'accepted_at_ms',a.accepted_at_ms,
            'draft_placement',CASE
              WHEN o.task_payload_json::jsonb->'postgres_draft_names'=jsonb_build_array(v.name)
               AND d.candidate_id=a.candidate_id AND d.body IS NULL AND d.coupled_generation IS NULL AND d.sha256=v.sha256
               AND d.xmin=z.xmin AND l.xmin=z.xmin AND l.candidate_id=d.candidate_id
               AND l.sha256=d.sha256 AND l.size_bytes=d.size_bytes
               AND l.access_scope_id='workflow-output:' || g.run_id || '/' || v.name
               AND b.sha256=l.sha256 AND b.size_bytes=l.size_bytes
               AND octet_length(b.body)=b.size_bytes AND encode(sha256(b.body),'hex')=d.sha256
              THEN 'postgresql_v1'
            END,
            'settlement',json_build_object(
                'run_id',z.run_id,'generation',z.generation,'agent_execution_id',z.agent_execution_id,
                'terminal_agent_execution_id',z.terminal->'facts'->>'agent_execution_id',
                'valid_required_outputs',z.terminal->'facts'->'valid_required_outputs'))
          FROM public.workflow_output_generations g
          JOIN public.workflow_output_submissions u
            USING (store_id,run_id,stage_execution_id,agent_execution_id)
          JOIN public.workflow_output_submission_origins o
            USING (store_id,run_id,stage_execution_id,agent_execution_id)
          JOIN public.workflow_output_versions v
            ON v.store_id=g.store_id AND v.run_id=g.run_id AND v.generation=g.generation
           AND v.sha256=(u.output_hashes_json::jsonb->>v.name)
          JOIN public.publication_acceptances a
            ON a.store_id=g.store_id AND a.run_id=g.run_id AND a.generation=g.generation
           AND a.request_hash=g.request_hash
          JOIN public.publication_candidates p
            ON p.store_id=a.store_id AND p.run_id=a.run_id AND p.candidate_id=a.candidate_id
           AND p.route_epoch=a.route_epoch AND p.manifest_hash=a.manifest_hash
           AND p.request_hash=a.request_hash AND p.state='accepted'
          JOIN public.publication_settlements z
            ON z.store_id=g.store_id AND z.run_id=g.run_id AND z.generation=g.generation
           AND z.agent_execution_id=g.agent_execution_id
           AND z.terminal->'claim'->>'source_work_item_id'=o.source_work_item_id
           AND z.terminal->'facts'->>'agent_execution_id'=g.agent_execution_id
           AND z.terminal->'facts'->>'valid_required_outputs'='true'
           AND z.terminal->'publication'->>'candidate_id'=a.candidate_id
           AND z.terminal->'publication'->>'manifest_hash'=a.manifest_hash
           AND z.terminal->'publication'->>'request_hash'=a.request_hash
           AND z.xmin=g.xmin AND z.xmin=a.xmin AND z.xmin=v.xmin
           AND o.task_payload_json::jsonb->>'submission_receipt_sha256' ~ '^[0-9a-f]{64}$'
           AND o.task_payload_json::jsonb->>'task_name'=u.task_name
           AND u.xmin=o.xmin AND u.expected_generation=g.base_generation AND u.idempotency_key=g.idempotency_key
          LEFT JOIN public.publication_drafts d
            ON d.store_id=g.store_id AND d.run_id=g.run_id AND d.agent_execution_id=g.agent_execution_id AND d.name=v.name
          LEFT JOIN public.publication_locations l
            ON l.store_id=g.store_id AND l.run_id=g.run_id AND l.name=v.name AND l.generation=g.generation
          LEFT JOIN public.review_storage_outputs b
            ON b.candidate_id=l.candidate_id AND b.name=l.name AND b.access_scope_id=l.access_scope_id
          JOIN public.work_item_completions c
            ON c.store_id=g.store_id AND c.run_id=g.run_id AND c.agent_execution_id=g.agent_execution_id
           AND c.work_item_id=o.source_work_item_id AND c.kind='invoke_agent' AND c.xmin=z.xmin
          JOIN public.work_items src
            ON src.store_id=g.store_id AND src.run_id=g.run_id AND src.id=c.work_item_id
           AND src.kind=c.kind AND src.attempt_count=c.attempt_count AND src.status='completed'
           AND src.payload_json::jsonb->>'workflow_output_execution'=g.agent_execution_id
           AND src.payload_json::jsonb->'p058_claimed'->>'agent_execution_id'=g.agent_execution_id
           AND src.payload_json::jsonb->'task_name'=o.task_payload_json::jsonb->'task_name'
           AND src.payload_json::jsonb->'task_inputs'=o.task_payload_json::jsonb->'task_inputs'
           AND src.payload_json::jsonb->'task_outputs'=o.task_payload_json::jsonb->'task_outputs'
           AND src.payload_json::jsonb->'workflow_output_generation'=o.task_payload_json::jsonb->'workflow_output_generation'
          JOIN public.work_items nxt
            ON nxt.store_id=g.store_id AND nxt.run_id=g.run_id AND nxt.kind='advance_run'
           AND nxt.id='advance-after-invoke:' || o.source_work_item_id
           AND nxt.payload_json::jsonb->>'completed_invoke_work_item_id'=o.source_work_item_id
         WHERE g.store_id=s.store_id AND v.name IN ('proposal_review_alpha','proposal_review_beta')
         ORDER BY g.run_id,g.generation,v.name),
    'search_snapshots', ARRAY(
        SELECT json_build_object(
            'run_id',q.run_id,'corpus_hash',q.corpus_hash,'request_hash',q.request_hash,
            'position_sha256',encode(sha256(convert_to(frozen.data->>'position','UTF8')),'hex'),
            'coverage_sha256',encode(sha256(convert_to(frozen.data->>'coverage','UTF8')),'hex'),
            'hit_count',jsonb_array_length(frozen.data->'hits'),
            'references',ARRAY(
                SELECT DISTINCT jsonb_build_array(
                    (src->>'producing_generation')::bigint,
                    encode(sha256(convert_to(src->>'name','UTF8')),'hex'),src->>'source_sha256')
                  FROM jsonb_array_elements(frozen.data->'hits') hit
                  CROSS JOIN LATERAL jsonb_array_elements(hit->'sources') src
                 WHERE hit->>'run_id'=q.run_id AND src->>'run_id'=q.run_id
                   AND src->>'name' IN ('proposal_review_alpha','proposal_review_beta')
                 ORDER BY 1))
          FROM public.review_storage_search_snapshots q
          CROSS JOIN LATERAL (SELECT q.payload_json::jsonb AS data) frozen
         WHERE q.store_id=s.store_id
         ORDER BY q.run_id,q.token)
"""


def _snapshot(container_id: str, stores: set[str]) -> dict:
    """Read only the namespaces named by these daemons. Never export provider identifiers or session bodies."""
    if not re.fullmatch("[0-9a-f]{64}", container_id):
        raise ValueError("expected an owned Docker container id")
    if not stores:
        return {}
    ids = ",".join(sorted(str(uuid.UUID(store)) for store in stores))
    counts = ", ".join(
        f"'{table}', (SELECT count(*) FROM public.{table} WHERE store_id=s.store_id)" for table in SESSION_TABLES
    )
    sql = f"""
        BEGIN READ ONLY;
        SELECT json_build_object(
            'system_identifier', (SELECT system_identifier::text FROM pg_control_system()),
            'store_id', s.store_id, 'import_sha256', s.import_sha256, 'applied_seq', s.applied_seq,
            'session_counts', json_build_object({counts}),
            'linked_runs', ARRAY(SELECT DISTINCT l.run_id FROM public.session_lineages l
                                 JOIN public.session_generations g ON g.store_id=l.store_id AND g.lineage_id=l.id
                                 JOIN public.provider_sessions p ON p.store_id=l.store_id AND p.run_id=l.run_id
                                   AND p.provider_session_id=g.provider_session_id
                                 WHERE l.store_id=s.store_id ORDER BY l.run_id),
            'progress', ARRAY(SELECT json_build_object(
                                 'run_id',p.run_id,'run_status',p.run_status,'current_state',p.current_state,
                                 'completed_at',p.completed_at,'published_at',p.published_at,
                                 'revision',p.revision,'applied_revision',p.applied_revision)
                              FROM public.run_progress p
                              WHERE p.store_id=s.store_id ORDER BY p.run_id),
            'completions', ARRAY(SELECT json_build_object(
                                    'work_item_id',c.work_item_id,'attempt_count',c.attempt_count,
                                    'kind',c.kind,'run_id',c.run_id,'stage_id',c.stage_id,
                                    'agent_execution_id',c.agent_execution_id,'completed_at',c.completed_at,
                                    'receipt_id',c.receipt_id)
                                 FROM public.work_item_completions c
                                 WHERE c.store_id=s.store_id ORDER BY c.work_item_id,c.attempt_count),
            {EXECUTION_FACTS}
        ) FROM public.session_stores s WHERE s.store_id=ANY(string_to_array(:'stores', ',')) ORDER BY s.store_id;
        COMMIT;
    """
    command = ["docker", "exec", "-i", container_id, "psql", "-XqAt", "-v", "ON_ERROR_STOP=1",
               "-v", f"stores={ids}", "-U", "postgres", "-d", "review_storage", "-f", "-"]
    rows = subprocess.check_output(command, input=sql, text=True, timeout=QUERY_SECONDS)
    return {row["store_id"]: row for row in map(json.loads, rows.splitlines())}


def _log_bindings(directory: Path) -> tuple[list, list]:
    """Take the command's own enqueue event, excluding nested trace-span fields and unrelated follow-up work."""
    owners, commands = [], []
    native = set()
    with (directory / "daemon.log").open("rb") as stream:
        for line in stream:
            if b"PostgreSQL execution owner admitted" in line:
                found = re.findall(r"store_id=([0-9a-f-]{36}) binding_sha256=([0-9a-f]{64})",
                                   ANSI.sub(b"",line).decode())
                if len(found)!=1:
                    raise ValueError("invalid native execution owner")
                native.update(found)
            if b"Session store migrated to PostgreSQL" in line:
                owners.extend(re.findall(r"store_id=([0-9a-f-]{36}) import_sha256=([0-9a-f]{64})",
                                         ANSI.sub(b"", line).decode()))
            if b"AdvanceRun enqueue committed" in line and b"command_journal_id_hash" in line:
                message = ANSI.sub(b"", line.split(b"AdvanceRun enqueue committed", 1)[1]).decode()
                fields = dict(re.findall(r'(\w+)="?([\w.-]+)', message))
                if fields.get("command_journal_id_hash"):
                    commands.append((fields["command_journal_id_hash"], fields["run_id"], fields["work_item_id_hash"]))
    return owners + sorted(native), commands


def _publication_key(row: dict) -> tuple:
    return row["run_id"], row["generation"], _digest(row["name"].encode())


def _check_publications(window: dict, facts: dict, invoke_work: dict) -> tuple[dict, int]:
    """Tie every timed generation to its submitted object, acceptance, invocation and native settlement."""
    expected = {_publication_key(row): row for row in window["accepted"]}
    if len(expected) != len(window["accepted"]):
        raise ValueError("duplicate timed output identity")
    runs = {run for run, _, _ in expected}
    by_output = Counter((run, name_hash) for run, _, name_hash in expected)
    if by_output != {(run, _digest(name.encode())): PUBLICATIONS_PER_RUN // len(TIMED_OUTPUTS)
                     for run in runs for name in TIMED_OUTPUTS}:
        raise ValueError("timed publication count differs by run or output")
    seen, events, candidates, settled = set(), set(), set(), set()
    for row in facts["publications"]:
        key = row["run_id"], row["generation"], row["name_sha256"]
        if key not in expected:
            if row["run_id"] in runs:
                raise ValueError("unexpected PostgreSQL publication in timed run")
            continue
        timed = expected[key]
        if window.get("backend") != "postgresql_v1" or row.get("draft_placement") != window["backend"]:
            raise ValueError("private draft or accepted body placement differs from the timed route")
        settlement = row.get("settlement")
        identity = timed["run_id"], timed["generation"], timed["agent_execution_id"]
        if (not settlement or identity in settled
                or (settlement["run_id"], settlement["generation"], settlement["agent_execution_id"]) != identity
                or settlement["terminal_agent_execution_id"] != timed["agent_execution_id"]
                or settlement["valid_required_outputs"] is not True):
            raise ValueError("missing, duplicate or invalid direct PostgreSQL publication settlement")
        settled.add(identity)
        # accepted_at_ms in the window is logged after commit. Its PostgreSQL
        # counterpart records the acceptance insert inside that transaction.
        if (key in seen or row["event_id"] in events or row["candidate_id"] in candidates
                or not row["candidate_id"] or not row["stage_execution_id"] or row["event_id"] <= 0
                or not all(re.fullmatch("[0-9a-f]{64}", row[field]) for field in ("manifest_hash", "request_hash"))
                or row["agent_execution_id"] != timed["agent_execution_id"] or row["sha256"] != timed["sha256"]
                or row["work_item_id"] != invoke_work[(row["run_id"], row["agent_execution_id"])]
                or row["database_received_at_ms"] != timed["database_received_at_ms"]
                or not 0 < row["accepted_at_ms"] <= timed["accepted_at_ms"]):
            raise ValueError("PostgreSQL publication identity, receipt or source work item differs")
        seen.add(key)
        events.add(row["event_id"])
        candidates.add(row["candidate_id"])
    if seen != set(expected):
        raise ValueError(f"PostgreSQL publication coverage {len(seen)}/{len(expected)}")
    return expected, len(settled)


def _check_search(window: dict, facts: dict, expected: dict) -> dict:
    """Reconstruct the first visible hit for each publication from the actual returned search positions."""
    observed = window["review_observations"]
    snapshots = {(row["run_id"], row["position_sha256"]): row for row in facts["search_snapshots"]}
    if len(snapshots) != len(facts["search_snapshots"]):
        raise ValueError("ambiguous PostgreSQL search position")
    visible, positions = {}, set()
    for sample in observed["search"]:
        position = sample["run_id"], _digest(sample["position"].encode())
        snapshot = snapshots.get(position)
        if (not snapshot or snapshot["hit_count"] != sample["hit_count"]
                or snapshot["coverage_sha256"] != _digest(sample["coverage"].encode())
                or not all(re.fullmatch("[0-9a-f]{64}", snapshot[field]) for field in ("request_hash", "corpus_hash"))):
            raise ValueError("PostgreSQL search position, coverage or hit count differs")
        positions.add(position)
        for generation, name_hash, source_hash in snapshot["references"]:
            key = sample["run_id"], generation, name_hash
            if key not in expected or expected[key]["sha256"] != source_hash:
                raise ValueError("PostgreSQL search hit has an unrecognized source")
            visible.setdefault(key, sample["observed_at_ms"])
    lag = {_publication_key(row): row["first_visible_at_ms"] for row in observed["projection_lag"]}
    if (len(lag) != len(observed["projection_lag"]) or set(visible) != set(expected) or visible != lag):
        raise ValueError(f"PostgreSQL search source or first visibility mismatch ({len(visible)}/{len(expected)})")
    return {"verified_search_positions": len(positions), "verified_search_publications": len(visible)}


def _check_control(commands: list, commits: list, advances: list) -> int:
    """Bind the original request and the command-specific wake to one PostgreSQL transaction."""
    selected = {(r["request_id"], r["journal_id"], r["run_id"]): r for r in commands}
    seen = set()
    for row in commits:
        key = (row["request_id"], row["journal_id"], row["run_id"])
        if key not in selected:
            continue
        command = selected[key]
        xid = row["journal_xid"]
        if (key in seen or not isinstance(xid, str) or not xid.isdigit() or int(xid) < 3
                or xid != row["lease_xid"] or not row["advance"]
                or (_tag(key[1]), key[2], _tag(row["advance"])) not in advances):
            raise ValueError("unverified control transaction or continuation")
        if command["command"] == "approve":
            if (row["type"] != "ResolveApproval" or row["approval"] != command["target_approval_id"]
                    or row["approval_xid"] != xid or row["decision"] != "granted"):
                raise ValueError("approval committed separately or for a different request")
        elif command["command"] != "retry" or row["type"] != "RetryStage" or row["approval"] is not None:
            raise ValueError("unverified retry")
        seen.add(key)
    if len(seen) != COMMANDS:
        raise ValueError(f"PostgreSQL control ownership {len(seen)}/{COMMANDS}")
    return len(seen)


def _check_window(window: dict, facts: dict, enqueues: list) -> dict:
    """Compare final progress with committed operator effects and prove each timed invocation and advance."""
    accepted = window["accepted"]
    timed = {(row["run_id"], row["agent_execution_id"]) for row in accepted}
    runs = {run for run, _ in timed}
    sources = window["review_observations"]["setup"]
    proof = sources["public_source_verification"]
    if (sources["accepted_item_count"] != 12 or proof["count"] != 15
            or proof["observed_sha256"] != proof["expected_sha256"]):
        raise ValueError("review source evidence incomplete")
    if (len(runs) != window["concurrency"] or len(timed) != len(accepted)
            or len(timed) != len(runs) * PUBLICATIONS_PER_RUN or not runs.issubset(facts["linked_runs"])):
        raise ValueError("publication or session coverage incomplete")

    def identities(rows: list) -> set:
        return {(row["request_id"], row["journal_id"], row["run_id"]) for row in rows}

    commands, effects = window["commands"], window["effects"]
    if (len(commands) != COMMANDS or len(effects) != COMMANDS or len(identities(commands)) != COMMANDS
            or identities(commands) != identities(effects) or not all(row["accepted"] is True for row in commands)
            or not all(row["verified"] is True for row in effects) or window["errors"]):
        raise ValueError("operator commands or effects incomplete")
    progress = {row["run_id"]: row for row in facts["progress"]}
    if (len(progress) != len(facts["progress"]) or not runs.issubset(progress)
            or any(row["revision"] <= 0 or row["applied_revision"] != row["revision"] for row in progress.values())):
        raise ValueError("run progress missing or unapplied")
    for effect in effects:
        row = progress.get(effect["run_id"])
        if not row or (row["run_status"], row["current_state"], row["completed_at"]) != (
                effect["status"], effect["current_state"], effect["completed_at"]):
            raise ValueError("PostgreSQL progress differs from the verified operator effect")

    receipts = facts["completions"]
    if (len({row["receipt_id"] for row in receipts}) != len(receipts)
            or len({(row["work_item_id"], row["attempt_count"]) for row in receipts}) != len(receipts)):
        raise ValueError("duplicate completion identity")
    completed = {tuple(row) for row in facts["completed_work"]}
    if len(completed) != len(facts["completed_work"]):
        raise ValueError("duplicate PostgreSQL work item or attempt")
    invokes, invoke_work = Counter(), {}
    advances = Counter()
    for row in receipts:
        if not row["receipt_id"] or not row["completed_at"] or row["attempt_count"] <= 0:
            continue
        if (row["work_item_id"], row["attempt_count"]) not in completed:
            raise ValueError("completion missing a matching completed PostgreSQL work item")
        if row["kind"] == "invoke_agent":
            invokes[row["run_id"], row["agent_execution_id"]] += 1
            invoke_work[row["run_id"], row["agent_execution_id"]] = row["work_item_id"]
        if row["kind"] == "advance_run":
            advances[row["run_id"], _tag(row["work_item_id"])] += 1
    if any(invokes[key] != 1 for key in timed):
        raise ValueError("timed publication lacks exactly one completed invocation")
    journals = {(_tag(row["journal_id"]), row["run_id"]) for row in commands}
    matched = [(journal, run, work) for journal, run, work in enqueues if (journal, run) in journals]
    if (len(matched) != COMMANDS or {(journal, run) for journal, run, _ in matched} != journals
            or len({work for _, _, work in matched}) != COMMANDS
            or any(advances[run, work] != 1 for _, run, work in matched)):
        raise ValueError("command advance lacks exactly one completed work item")
    committed = _check_control(commands, facts["operator_commits"], matched)
    expected, direct = _check_publications(window, facts, invoke_work)
    search = _check_search(window, facts, expected)
    return {**search, "verified_operator_commits": committed, "verified_publications": len(timed), "verified_operator_advances": len(matched),
            "verified_direct_settlements": direct,
            "verified_queue_attempts": len(timed) + len(matched),
            "verified_operator_effects": len(effects), "timed_runs": sorted(runs)}


def _report(directory: Path, snapshots: dict, bindings: dict) -> dict:
    """Report partial evidence as incomplete. Never infer empty ownership from an unavailable server."""
    windows, failures = {}, []
    names = set(bindings)
    registration = directory / "registration.json"
    # The registered lane determines population even for partial evidence.
    pairs = tuple(range(1,11))
    expected = [f"{tier}-{pair}-P" for tier in TIERS for pair in pairs]
    config = json.loads(registration.read_bytes())
    expected_total = sum(TIERS) * len(pairs) * PUBLICATIONS_PER_RUN
    if (directory.name != "load" or config.get("schema_version") != "review_storage_matrix_registration_v6"
            or config.get("schedule") != expected or names != set(expected)):
        failures.append("incomplete or unexpected matrix")
    seen = set()
    for name, (owners, enqueues) in bindings.items():
        raw = (directory / name / "window.json").read_bytes()
        record = {"window_sha256": _digest(raw)}
        windows[name] = record
        try:
            if len(owners) != 1:
                raise ValueError("missing or ambiguous migration identity")
            owner, imported = owners[0]
            window = json.loads(raw)
            instance = window.get("physical_postgresql_instance")
            if instance is not None:
                if not name.endswith("-P") or window["backend"] != "postgresql_v1":
                    raise ValueError("unexpected physical server assignment")
                if instance != window["review_observations"]["setup"]["store_instance"]["database_id"]:
                    raise ValueError("reader and server instance differ")
                if owner != window["postgresql_owner"]:
                    raise ValueError("reader and execution owner differ")
                if imported != _digest(f"forge-postgresql-execution-v1:{owner}".encode()):
                    raise ValueError("incorrect PostgreSQL genesis binding")
                facts = snapshots.get(instance)
                if not facts or facts["store_id"] != owner or facts.get("instance") != instance:
                    raise ValueError("physical PostgreSQL evidence missing")
            else:
                raise ValueError("unbound PostgreSQL instance")
            if not facts or facts["import_sha256"] != imported:
                raise ValueError("session owner missing or inconsistent")
            record["postgres"] = facts
            kinds = Counter(row["kind"] for row in facts["completions"])
            record["counts"] = {**facts["session_counts"], "run_progress": len(facts["progress"]),
                                "work_item_completions": len(facts["completions"]), "by_kind": dict(kinds)}
            if int(name.split("-")[0]) != window["concurrency"]:
                raise ValueError("tier differs from workload")
            summary = _check_window(window, facts, enqueues)
            if seen.intersection(summary["timed_runs"]):
                raise ValueError("repeated run across windows")
            seen.update(summary["timed_runs"])
            record.update(summary)
        except (ValueError, KeyError, TypeError) as error:
            failures.append(f"{name} {error}")
    native = [s for s in snapshots.values() if "instance" in s]
    if native:
        seeds = {row["seed_seal"] for row in native}
        if (len(native)!=len(TIERS)*len(pairs) or len(seeds)!=1
                or len({row["store_id"] for row in native})!=1
                or len({row["instance"] for row in native})!=len(native)):
            failures.append("PostgreSQL seed or physical target identity differs")
    if len(snapshots) != len(names) or len(native) != len(snapshots) or len({row["import_sha256"] for row in native}) != 1:
        failures.append("session namespace reused, missing or imported from a different seed")
    verified = sum(row.get("verified_publications", 0) for row in windows.values())
    if verified != expected_total:
        failures.append(f"timed PostgreSQL publication coverage {verified}/{expected_total}")
    direct = sum(row.get("verified_direct_settlements", 0) for row in windows.values())
    if direct != expected_total:
        failures.append(f"direct PostgreSQL settlement coverage {direct}/{expected_total}")
    series = {}
    for arm in sorted({name[-1] for name in names}):
        for tier in TIERS:
            count = sum(windows.get(f"{tier}-{pair}-{arm}", {}).get("verified_direct_settlements", 0)
                        for pair in pairs)
            expected = tier * len(pairs) * PUBLICATIONS_PER_RUN
            series[f"{tier}-{arm}"] = count
            if count != expected:
                failures.append(f"{tier}-{arm} direct PostgreSQL settlement coverage {count}/{expected}")
    return {"schema_version": SCHEMA, "windows": windows, "failures": failures,
            "verified_publications": verified, "verified_direct_settlements": direct,
            "direct_settlements_by_series": series, "verified": not failures}


def _bindings(directory: Path) -> dict:
    """Only final window files count. Earlier partial traces have a different contract."""
    return {path.parent.name: _log_bindings(path.parent) for path in sorted(directory.glob("*-*-?/window.json"))}


def bind_server(window, seen):
    """Each window owns a fresh PostgreSQL cluster before and after restart."""
    server = window["postgres_before"].get("system_identifier")
    if (not isinstance(server, str) or not re.fullmatch(r"[1-9][0-9]{0,19}", server)
            or window["postgres_after"].get("system_identifier") != server):
        raise ValueError("missing or changed PostgreSQL server during collection")
    tag = ("physical_server", server)
    if tag in seen:
        raise ValueError("reused PostgreSQL server across windows")
    seen.add(tag)
    return server


def window_owner(directory, window):
    path = directory / "postgresql-owner.json"
    if path.is_symlink():
        raise ValueError("indirect owner record")
    facts = json.loads(path.read_bytes())
    if facts.get("system_identifier") != bind_server(window, set()):
        raise ValueError("different owner server after shutdown")
    if window.get("physical_postgresql_instance") is not None:
        if facts["seed_seal"] != window["review_observations"]["setup"]["store_instance"]["accepted_snapshot_sha256"]:
            raise ValueError("different cold recovery witness")
    else:
        raise ValueError("unexpected physical server assignment")
    return facts


def capture_window(container_id, directory):
    """Read the isolated server directly after shutdown, before disposing of it."""
    window = json.loads((directory / "window.json").read_bytes())
    [(owner, imported)], _ = _log_bindings(directory)
    facts = _snapshot(container_id, {owner})[owner]
    if facts["import_sha256"] != imported or facts["system_identifier"] != bind_server(window, set()):
        raise ValueError("different owner server or seed after shutdown")
    if window.get("physical_postgresql_instance") is not None:
        instance = str(uuid.UUID(window["physical_postgresql_instance"]))
        actual = subprocess.check_output(["docker","exec",container_id,"psql","-XqAtw","-U","postgres",
            "-d","review_storage","-c","SELECT current_setting('chainworks.test_instance')"],text=True,timeout=10).strip()
        if instance != actual or owner != window["postgresql_owner"]:
            raise ValueError("cold target changed during collection")
        facts.update(instance=instance,seed_seal=window["review_observations"]["setup"]["store_instance"]["accepted_snapshot_sha256"])
    with (directory / "postgresql-owner.json").open("x") as stream:
        stream.write(json.dumps(facts, sort_keys=True) + "\n")


def capture(directory: Path) -> dict:
    """Never fill an absent per-window record using an earlier shared cluster."""
    bindings = _bindings(directory)
    snapshots, seen = {}, set()
    for name in bindings:
        home = directory / name
        window = json.loads((home / "window.json").read_bytes())
        bind_server(window, seen)
        facts = window_owner(home, window)
        snapshots[facts["instance"]] = facts
    return _report(directory, snapshots, bindings)


def verify(directory: Path, report: dict) -> None:
    """Recheck the sealed evidence offline against every window, journal enqueue and store binding."""
    if report.get("verified") is not True or report != capture(directory):
        raise ValueError("unverified execution owner evidence")
