"""Reconstruct registered operator outcomes from a finished P117 native load fixture."""
import argparse
from bisect import bisect_left
from collections import Counter, defaultdict
from contextlib import closing
from datetime import datetime
import hashlib
import json
import math
from pathlib import Path
import re
import sqlite3


ANSI = re.compile(r"\x1b\[[0-9;]*m")
DISPATCH = re.compile(r"Processing work item item_id=(\S+) kind=(\w+)")
WRITE = re.compile(
    r'DbWriter: (executing write|committed) operation_name="([^"]+)" '
    r'lane="coalesced_projection" write_id_hash=(\w+) queue_wait_ms=(\d+)'
)
RUN_KEYS = {
    "projections.rebuild_run_summary": "run_summary:upsert",
    "projections.refresh_run_list_readbacks": "run_list_readbacks",
    "projections.rebuild_stage_summaries": "stage_summaries",
    "projections.rebuild_approval_inbox": "approval_inbox",
    "projections.upsert_artifact_index_entry": "artifact_index",
    "projections.rebuild_artifact_noise_summary": "artifact_noise",
}
DOMAIN_COMMIT = re.compile(r'DbWriter: committed operation_name="(runs.mark_completed|approvals.insert)"')
COLUMNS = [
    "window", "command", "ordinal", "run_id", "request_id", "journal_id", "approval_id",
    "source_stage_execution_id", "outcome_stage_execution_id", "first_work_id", "second_work_id",
    "send_to_reply_ms", "reply_to_first_claim_ms", "first_claim_to_second_created_ms",
    "second_created_to_second_claim_ms", "last_claim_to_outcome_ms", "send_to_outcome_ms",
    "outcome_to_logged_sql_commit_ms", "first_queue_dispatches", "second_queue_dispatches",
]


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sole(items, label):
    items = list(items)
    require(len(items) == 1, f"{label}: expected exactly one, found {len(items)}")
    return items[0]


def utc_us(text):
    timestamp = datetime.fromisoformat(text.replace("Z", "+00:00"))
    require(timestamp.utcoffset() is not None, f"UTC offset missing in {text}")
    return round(timestamp.timestamp() * 1_000_000)


def fingerprint(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def ranked(values, p):
    return sorted(values)[math.ceil(p * len(values) / 100) - 1]


def union_us(intervals):
    total = 0
    right = -1
    for start, end in sorted(intervals):
        require(start <= end, "reversed interval")
        total += max(0, end - max(start, right))
        right = max(right, end)
    return total


def projection_keys(run_ids):
    result = {}
    for run_id in run_ids:
        for operation, suffix in RUN_KEYS.items():
            key = f"run:{run_id}:projection:{suffix}".encode()
            digest = hashlib.sha256(key).hexdigest()[:16]
            require(digest not in result, "duplicate projection-key digest")
            result[digest] = (run_id, operation)
    return result


def parse_trace(path, items):
    keys = projection_keys({w["run_id"] for w in items.values() if w["run_id"]})
    dispatch, active = {}, {}
    per_run, full, commits = defaultdict(list), defaultdict(list), defaultdict(list)
    flush, last_claim = [], None
    with path.open(errors="replace") as stream:
        require("P042 paths resolved mode=test" in ANSI.sub("", next(stream)), "expected test daemon")
        for raw in stream:
            if not any(token in raw for token in ("Processing work item", "work_items.claim_next",
                       "Full projection rebuild complete", "coalesced_projection", "runs.mark_completed",
                       "approvals.insert", "CoalescingFlush: draining all entries")):
                continue
            line = ANSI.sub("", raw).strip()
            epoch = utc_us(line.split(" ", 1)[0])
            if 'sqlite write transaction committed db_operation="work_items.claim_next"' in line:
                last_claim = epoch
            elif "Processing work item" in line:
                item, kind = DISPATCH.search(line).groups()
                require(item not in dispatch and items[item]["kind"] == kind, f"unexpected dispatch {item}")
                if kind != "invoke_agent":
                    require(last_claim is not None and last_claim <= epoch, f"missing claim for {item}")
                dispatch[item] = (epoch, last_claim if kind != "invoke_agent" else None)
                last_claim = None
            elif "Full projection rebuild complete run_id=" in line:
                full[line.split("run_id=", 1)[1]].append(epoch)
            elif "CoalescingFlush: draining all entries" in line:
                flush.append(epoch)
            elif matched := DOMAIN_COMMIT.search(line):
                commits[matched[1]].append(epoch)
            elif matched := WRITE.search(line):
                verb, operation, digest, wait = matched.groups()
                if operation not in RUN_KEYS:
                    continue
                run_id, expected = keys[digest]
                require(operation == expected, "mismatched writer operation")
                if verb == "executing write":
                    require(digest not in active, "overlapping executions on a writer key")
                    active[digest] = (epoch - int(wait) * 1000, epoch)
                else:
                    per_run[run_id].append((*active.pop(digest), epoch))
    require(flush, "missing projection flush trace")
    require(all(w["id"] in dispatch for w in items.values() if w["status"] == "completed"),
            "completed fixture work without a matching executor dispatch")
    return dispatch, per_run, full, commits, flush


def fixture_roots(parent, selected):
    """Only index isolated load-fixture receipts. A match requires every request and run ID."""
    roots = selected or parent.glob("p117-db-*")
    indexed = defaultdict(list)
    for root in roots:
        root = root.resolve()
        marker = root / "completed-operator-window.json"
        if not root.name.startswith("p117-db-") or not marker.is_file():
            continue
        data = json.loads(marker.read_text())
        key = tuple(sorted((r["request_id"], r["run_id"]) for r in data["operator"]))
        indexed[key].append((root, data["start_wall_epoch"]))
    return indexed


def work_class(item, operators):
    owner = operators.get(item["run_id"], "workload")
    phase = item["payload"].get("reason") or item["kind"]
    return f"{owner}/{phase}"


def compare_fifo(items, dispatch):
    """Compare actual intervening claims with SQLite's (scheduled_at, rowid) ordering."""
    coordination = [
        (w, dispatch[w["id"]][1], (w["scheduled_at"], w["rowid"]))
        for w in items.values() if w["kind"] != "invoke_agent" and w["id"] in dispatch
    ]
    result = {}
    for target, claimed, order in coordination:
        ready = utc_us(target["created_at"])
        ahead = [(w, key) for w, t, key in coordination if ready <= t < claimed]
        result[target["id"]] = {
            "coordination_items_served_before_target": len(ahead),
            "later_ordered_items_served_first": sum(key > order for _, key in ahead),
            "oldest_preceding_item_age_at_target_creation_ms": max(
                (ready - utc_us(w["scheduled_at"]) for w, _ in ahead), default=0) / 1000,
        }
    return result


def scheduler_account(begin, end, items, operators, trace):
    dispatch, per_run, full, _, flush = trace
    queue, executing, slots = [], [], []
    owned_us, queue_us, started = Counter(), Counter(), Counter()
    in_flight = None
    full_count = 0
    for item_id, (start, _) in dispatch.items():
        w = items[item_id]
        label = work_class(w, operators)
        if begin <= start < end:
            started[label] += 1
        if w["kind"] == "invoke_agent" or start >= end:
            continue
        stop = utc_us(w["completed_at"]) if w["completed_at"] else end
        left, right = max(begin, start), min(end, stop)
        if left >= right:
            continue
        slots.append((left, right))
        owned_us[label] += right - left
        if start < begin < stop:
            in_flight = {"work_id": item_id, "run_id": w["run_id"], "class": label,
                         "remaining_slot_ms": (stop - begin) / 1000}
        rid = w["run_id"]
        full_count += sum(left <= t < right for t in full[rid])
        slot_waits = []
        for enqueued, execution, commit in per_run[rid]:
            if enqueued < right and execution > left:
                slot_waits.append((max(left, enqueued), min(right, execution)))
            if execution < right and commit > left:
                executing.append((max(left, execution), min(right, commit)))
        queue.extend(slot_waits)
        queue_us[label] += union_us(slot_waits)
    owned = sum(owned_us.values())
    require(owned == union_us(slots), "overlapping inline coordination tasks")
    waited = union_us(queue)
    wait_and_exec = union_us(queue + executing)
    ticks = [t for t in flush if begin <= t < end]
    deltas = [b - a for a, b in zip(ticks, ticks[1:])]
    return {
        "reply_to_registered_outcome_ms": (end - begin) / 1000,
        "dispatches_started": dict(sorted(started.items())),
        "work_already_processing_at_reply": in_flight,
        "serial_slot_occupancy_ms": {k: v / 1000 for k, v in sorted(owned_us.items())},
        "slot_run_projection_queue_union_ms_by_class": {k: v / 1000 for k, v in sorted(queue_us.items())},
        "elapsed_partition_ms": {
            "slot_run_projection_writer_queue_union": waited / 1000,
            "slot_run_projection_tx_outside_queue_union": (wait_and_exec - waited) / 1000,
            "other_time_inside_serial_slots": (owned - wait_and_exec) / 1000,
            "time_between_serial_slots": (end - begin - owned) / 1000,
        },
        "serial_slots_touched": len(slots),
        "slot_run_projection_queue_intervals": len(queue),
        "slot_run_full_rebuilds_completed": full_count,
        "daemon_nonempty_periodic_flushes": len(ticks),
        "flush_gap_p50_ms": ranked(deltas, 50) / 1000 if deltas else None,
        "flush_gap_p95_ms": ranked(deltas, 95) / 1000 if deltas else None,
    }


def workload_progress(data, items, dispatch, outcome_us):
    zero = round(data["start_wall_epoch"] * 1_000_000)
    at_ms = (outcome_us - zero) / 1000
    counts = sorted(data["accepted_count_samples"] + data["drain_accepted_count_samples"])
    finishes = data["provider_finishes"]
    result = {
        "p95_approve_outcome_ms_from_window_start": at_ms,
        "registered_publications": len(data["publications"]),
        "wave_0_last_provider_finish_ms_from_window_start": max(
            e["at_ms"] for e in finishes if e["stage"] == "wave_0"),
        "provider_finishes_at_approve_outcome": sum(e["at_ms"] <= at_ms for e in finishes),
        "accepted_count_samples_at_edges": [
            max((s for s in counts if s[0] <= at_ms), default=None),
            min((s for s in counts if s[0] > at_ms), default=None),
        ],
    }
    if data["waves"] > 1:
        wave_one = [w for w in items.values() if w["kind"] == "invoke_agent" and w["stage_id"] == "wave_1"]
        first = min(wave_one, key=lambda w: dispatch[w["id"]][0])
        first_start = dispatch[first["id"]][0]
        result.update(
            wave_1_first_dispatched_work_id=first["id"],
            wave_1_first_dispatched_run_id=first["run_id"],
            wave_1_first_created_ms_from_window_start=(min(utc_us(w["created_at"]) for w in wave_one) - zero) / 1000,
            wave_1_first_dispatch_ms_from_window_start=(first_start - zero) / 1000,
            wave_1_first_dispatched_item_queue_ms=(first_start - utc_us(first["created_at"])) / 1000,
        )
    return result


def read_command(db, window, command, outcome, run_items, trace, start_times):
    rid, request, kind = command["run_id"], command["request_id"], command["command"]
    require(command["accepted"] and outcome["verified"] and outcome["command"] == kind,
            f"unverified {request}")
    journal = sole(db.execute(
        "SELECT * FROM command_journal WHERE run_id=? AND request_id=?", (rid, request)), request)
    name = {"approve": "ResolveApproval", "retry": "RetryStage"}[kind]
    require(journal["command_type"] == name and journal["result_status"] == "completed", f"bad journal {request}")
    payload = json.loads(journal["payload_json"])[name]
    require(payload["run_id"] == rid and payload["request_id"] == request, f"bad journal payload {request}")
    require(all(w["kind"] == "advance_run" and w["attempt_count"] == 1 and w["status"] == "completed"
                for w in run_items), f"unexpected work or repeated attempt {rid}")
    stages = list(db.execute("SELECT * FROM stage_executions WHERE run_id=?", (rid,)))
    source = sole((s for s in stages if s["stage_id"] == kind and s["attempt_number"] == 1), rid)
    run = db.execute("SELECT status,current_state,completed_at FROM runs WHERE id=?", (rid,)).fetchone()
    dispatch, _, _, commits, _ = trace
    first = run_items[0]
    if kind == "approve":
        require(len(run_items) == 2, f"expected two approval advances {rid}")
        second = run_items[1]
        approval = sole(db.execute("SELECT * FROM approvals WHERE run_id=? AND id=?",
                                   (rid, payload["approval_id"])), request)
        terminal = sole((s for s in stages if s["stage_id"] == "operator_done"), rid)
        require(approval["decision"] == "granted" and source["status"] == terminal["status"] == "completed"
                and approval["decided_at"] == source["completed_at"] == first["created_at"]
                and first["payload"] == {"run_id": rid}, f"first advance did not match resolved gate {rid}")
        require(second["payload"] == {"run_id": rid, "reason": "state_transition", "from": kind,
                                     "to": "operator_done"} and terminal["stage_type"] == "end"
                and tuple(run) == ("completed", "operator_done", outcome["followthrough_utc"])
                and terminal["completed_at"] == run["completed_at"], f"unexpected end state {rid}")
        effect = utc_us(run["completed_at"])
        commit_operation = "runs.mark_completed"
    else:
        require(len(run_items) == 1, f"expected one targeted retry advance {rid}")
        second = None
        target = first["payload"]
        authority = sole(db.execute(
            "SELECT * FROM retry_stage_execution_authorities WHERE run_id=? AND source_command_journal_id=?",
            (rid, journal["id"])), request)
        terminal = sole((s for s in stages if s["id"] == target["target_stage_execution_id"]), rid)
        approval = sole(db.execute("SELECT * FROM approvals WHERE run_id=? AND stage_id='retry' AND decision='requested'",
                                   (rid,)), request)
        require(target["reason"] == "operator_full_stage_retry" and target["run_id"] == rid
                and target["retry_authority_id"] == authority["id"] and target["source_stage_execution_id"] == source["id"]
                and target["source_work_item_id"] == authority["source_retry_work_item_id"] == first["id"]
                and authority["target_stage_execution_id"] == terminal["id"] and terminal["attempt_number"] == 2
                and terminal["status"] == run["status"] == "waiting_approval" and run["current_state"] == "retry"
                and approval["requested_at"] == outcome["followthrough_utc"], f"unlinked retry gate {rid}")
        effect = utc_us(approval["requested_at"])
        commit_operation = "approvals.insert"
    zero = round(window["start_wall_epoch"] * 1_000_000)
    send = zero + round(command["send_ms"] * 1000)
    reply = zero + round(command["reply_ms"] * 1000)
    first_claim = dispatch[first["id"]][1]
    last = second or first
    last_claim = dispatch[last["id"]][1]
    require(utc_us(first["created_at"]) <= utc_us(journal["completed_at"]) <= reply <= first_claim <= effect,
            f"unexpected clock order {rid}")
    require(abs((effect - send) / 1000 - outcome["from_send_ms"]) < .005
            and abs((effect - reply) / 1000 - outcome["after_reply_ms"]) < .005,
            f"timing disagrees with public evidence {rid}")
    # Each operator's final serial work slot has one matching native commit.
    written = sole((t for t in commits[commit_operation] if effect <= t < utc_us(last["completed_at"])), request)
    def ahead(a, b):
        return bisect_left(start_times, b) - bisect_left(start_times, a)

    created = utc_us(second["created_at"]) if second else None
    if second:
        require(first_claim < created <= utc_us(first["completed_at"]) <= last_claim,
                f"unexpected transition timing {rid}")
    return {
        "command": kind, "ordinal": command["ordinal"], "run_id": rid, "request_id": request,
        "journal_id": journal["id"], "approval_id": approval["id"], "source_stage_execution_id": source["id"],
        "outcome_stage_execution_id": terminal["id"], "first_work_id": first["id"],
        "second_work_id": second["id"] if second else None,
        "send_to_reply_ms": (reply - send) / 1000, "reply_to_first_claim_ms": (first_claim - reply) / 1000,
        "first_claim_to_second_created_ms": (created - first_claim) / 1000 if second else None,
        "second_created_to_second_claim_ms": (last_claim - created) / 1000 if second else None,
        "last_claim_to_outcome_ms": (effect - last_claim) / 1000, "send_to_outcome_ms": (effect - send) / 1000,
        "outcome_to_logged_sql_commit_ms": (written - effect) / 1000,
        "first_queue_dispatches": ahead(reply, first_claim),
        "second_queue_dispatches": ahead(created, last_claim) if second else None,
        "overlap_first_job_after_second_created_ms": (utc_us(first["completed_at"]) - created) / 1000 if second else None,
        "final_work_completion_after_registered_outcome_ms": (utc_us(last["completed_at"]) - effect) / 1000,
        "reply_us": reply, "effect_us": effect,
    }


def reconstruct(path, roots):
    data = json.loads(path.read_text())
    key = tuple(sorted((r["request_id"], r["run_id"]) for r in data["operator"]))
    root, epoch = sole(roots[key], f"{path.name} matching private fixture")
    require(epoch == data["start_wall_epoch"], "archived and fixture epoch disagree")
    log, database = root / "daemon.log", root / "control-plane.db"
    outputs = {r["run_id"]: r for r in data["operator_followthrough"]}
    operators = {r["run_id"]: r["command"] for r in data["operator"]}
    require(len(key) == len(set(key)) == len(operators) == len(outputs), "unexpected duplicate/missing targets")
    with closing(sqlite3.connect(f"{database.as_uri()}?mode=ro", uri=True)) as db:
        db.row_factory = sqlite3.Row
        db.execute("PRAGMA query_only=ON")
        db.execute("BEGIN")
        items, by_run = {}, defaultdict(list)
        for row in db.execute("SELECT rowid, * FROM work_items ORDER BY created_at,rowid"):
            item = dict(row)
            item["payload"] = json.loads(item.pop("payload_json"))
            items[item["id"]] = item
            by_run[item["run_id"]].append(item)
        trace = parse_trace(log, items)
        starts = sorted(t for t, _ in trace[0].values())
        rows = [read_command(db, data, cmd, outputs[cmd["run_id"]], by_run[cmd["run_id"]], trace, starts)
                for cmd in data["operator"]]
        operator_slots = ",".join("?" for _ in operators)
        operator_agents = db.execute(
            "SELECT count(*) FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id "
            f"WHERE s.run_id IN ({operator_slots})", tuple(operators)).fetchone()[0]
    fifo = compare_fifo(items, trace[0])
    operator_items = [w["id"] for rid in operators for w in by_run[rid]]
    summary = {
        "window": path.name, "binary_sha256": data["binary_sha256"], "tier": data["tier"], "waves": data["waves"],
        "start_wall_epoch": epoch, "verified_commands": len(rows), "fixture": root.name,
        "sha256": {p.name: fingerprint(p) for p in (path, log, database, Path(str(database) + "-wal"))
                   if p.is_file()},
        "operator_agent_executions": operator_agents,
        "fifo_operator_advances_checked": len(operator_items),
        "operator_advances_overtaken_by_later_ordered_coordination": sum(
            fifo[i]["later_ordered_items_served_first"] > 0 for i in operator_items),
        "command_p95": {},
    }
    claim_delays = [start - claim for start, claim in trace[0].values() if claim is not None]
    summary["max_claim_commit_to_item_id_marker_ms"] = max(claim_delays) / 1000
    for kind in ("approve", "retry"):
        subset = sorted((r for r in rows if r["command"] == kind), key=lambda r: r["send_to_outcome_ms"])
        selected = subset[math.ceil(.95 * len(subset)) - 1]
        witness = {k: v for k, v in selected.items() if not k.endswith("_us")}
        witness["fifo_from_each_item_creation"] = [
            fifo[i] for i in (selected["first_work_id"], selected["second_work_id"]) if i]
        witness["scheduler"] = scheduler_account(selected["reply_us"], selected["effect_us"], items, operators, trace)
        summary["command_p95"][kind] = witness
        if kind == "approve":
            summary["workload_at_approve_p95"] = workload_progress(data, items, trace[0], selected["effect_us"])
    for row in rows:
        row["window"] = path.name
    return summary, [[r[k] for k in COLUMNS] for r in rows]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("windows", nargs="+", type=Path, help="load-N-A/F.json from the same registered candidate")
    parser.add_argument("--fixture-parent", type=Path, default=Path("/private/tmp"))
    parser.add_argument("--fixture", type=Path, action="append", help="limit discovery to these private fixture roots")
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args()
    roots = fixture_roots(args.fixture_parent, args.fixture)
    windows, records = [], []
    require(len({w.name for w in args.windows}) == len(args.windows), "use a separate report for light controls")
    for path in sorted(args.windows):
        summary, rows = reconstruct(path, roots)
        windows.append(summary)
        records.extend(rows)
    require(len({w["binary_sha256"] for w in windows}) == 1, "one candidate required per report")
    report = {
        "metric": "Registered UTC outcome is runs.completed_at for approve or fresh attempt-2 approvals.requested_at for retry.",
        "clock": "Client anchors come from start_wall_epoch plus monotonic offsets. UTC SQL and daemon log times are microsecond timestamps. work_items.started_at stores a due cutoff and is excluded.",
        "claim": "Logged successful claim_next SQL commit immediately before the exact item_id dispatch. First queue begins at client reply. Second queue begins at the approve-to-operator_done work item's stored created_at.",
        "projection_accounting": "Half-open intervals clipped to each serial non-invoke task's Processing and stored completed_at. Match six projection operations to that slot's run via the writer key SHA-256 prefix. Union logged integer-ms queue waits; count transaction wall time only outside that union. Slot-owning run may also have concurrent callers. Global and unrelated projection keys are excluded. Remaining wall time includes other writes, inter-dispatch gaps and sub-ms truncation.",
        "rank": "Per-window nearest-rank p95 of send-to-registered-outcome, retaining every command below.",
        "windows": windows, "record_columns": COLUMNS,
    }
    # Keep one searchable line per joined command underneath the expanded p95 evidence.
    prefix = json.dumps(report, indent=2, allow_nan=False).removesuffix("\n}")
    args.out.write_text(prefix + ',\n  "records": [\n' +
                        ",\n".join("    " + json.dumps(row, separators=(",", ":"), allow_nan=False) for row in records) +
                        "\n  ]\n}\n")


if __name__ == "__main__":
    main()
