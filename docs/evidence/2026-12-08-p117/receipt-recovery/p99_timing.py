"""Reconstruct approval timing after the run. All SQLite connections are read-only."""

import argparse
from collections import defaultdict
from contextlib import closing
from datetime import datetime, timezone
import hashlib
import json
import math
import re
import sqlite3
import statistics
from pathlib import Path


HERE = Path(__file__).resolve().parent
EPOCH = datetime(1970, 1, 1, tzinfo=timezone.utc)
ANSI = re.compile(r"\x1b\[[0-9;]*m")
WRITE = re.compile(r'operation_name="([^"]+)".*?write_id_hash=([0-9a-f]{16}) queue_wait_ms=(\d+)')
LOCK = re.compile(r'db_operation="command.ResolveApproval" write_lock_wait_ms=(\d+) busy_retries=(\d+)')
HTTP = re.compile(r'http_request\{request_id=([0-9a-f-]{36}) ')
ELAPSED = re.compile(r'elapsed_secs=([\d.eE+-]+)')
DURABLE = {
    "journal_created": "created_at", "approval_handler": "decided_at", "lease_acquired": "acquired_at",
    "lease_committed": "committed_at", "journal_completed": "completed_at",
}


def epoch_ns(value):
    delta = datetime.fromisoformat(value.replace("Z", "+00:00")) - EPOCH
    return (delta.days * 86400 + delta.seconds) * 1_000_000_000 + delta.microseconds * 1000


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def read(path):
    return json.loads(path.read_text())


def ms(ns):
    return round(ns / 1e6, 3)


def stats(values):
    ordered = sorted(values)
    return {"n": len(ordered), "median": round(statistics.median(ordered), 3),
            "p95": round(ordered[math.ceil(.95 * len(ordered)) - 1], 3), "max": round(ordered[-1], 3)}


def sql_phase(line):
    # All request spans are identified by the HTTP response's echoed request ID.
    # Classify only the sequential pre-writer statement groups needed for this probe.
    if "PRAGMA journal_mode = WAL" in line and "PRAGMA foreign_keys = ON" in line:
        return "pool_connection_initialization"
    if "audit_log" in line:
        return "audit"
    if "FROM approvals WHERE id" in line:
        return "approval_lookup"
    if "SELECT principal_id, request_id, command," in line and "FROM command_idempotency" in line:
        return "p083_lookup"
    if "FROM runs WHERE id" in line:
        return "frozen_run_lookup"
    return "other"


def parse_log(path, lo, hi):
    writes, sql = {}, defaultdict(list)
    initialize, publications = [], []
    active_command = None
    with path.open() as stream:
        for raw in stream:
            line = ANSI.sub("", raw)
            if not any(marker in line for marker in ("DbWriter:", "sqlite write lock acquired",
                                                    "new session initialized", "sqlx::query:")):
                continue
            token = line.split(" ", 1)[0]
            if not token[:4].isdigit():
                continue
            at = epoch_ns(token)
            if not lo <= at <= hi:
                continue
            if "DbWriter: executing write" in line or "DbWriter: committed" in line:
                match = WRITE.search(line)
                if match is None:
                    continue
                op, key, queue_ms = match.groups()
                if "DbWriter: executing write" in line:
                    if op == "workflow_outputs.submit":
                        publications.append(at)
                    active_command = key if op == "command.ResolveApproval" else None
                    if active_command:
                        writes[key] = {"writer_start": at, "queue_wait_floor_ms": int(queue_ms)}
                elif op == "command.ResolveApproval" and key in writes:
                    writes[key]["writer_commit"] = at
            elif "sqlite write lock acquired" in line and active_command:
                match = LOCK.search(line)
                if match:
                    writes[active_command].update(lock_acquired=at, lock_wait_floor_ms=int(match[1]),
                                                  busy_retries=int(match[2]))
            elif "new session initialized" in line:
                initialize.append(at)
            elif "sqlx::query:" in line:
                req = HTTP.search(line)
                elapsed = ELAPSED.search(line)
                if req and elapsed:
                    sql[req[1]].append((sql_phase(line), at, round(float(elapsed[1]) * 1e9)))
    return writes, sql, initialize, publications


def durable_times(conn, request_id, run_id):
    rows = conn.execute("""SELECT j.id, j.created_at, j.completed_at, d.acquired_at, d.committed_at,
                   d.expires_at,d.outcome_json,a.decided_at
            FROM command_journal j JOIN command_idempotency d ON d.request_id=j.request_id
            JOIN approvals a ON a.id=json_extract(j.payload_json,'$.ResolveApproval.approval_id')
            WHERE j.request_id=? AND j.run_id=? AND j.command_type='ResolveApproval'
              AND j.result_status='completed' AND d.principal_id=j.caller_principal_id
              AND d.command='approvals.resolve' AND d.lease_state='committed'
              AND a.run_id=j.run_id AND a.decision IN ('approved','granted')""", (request_id, run_id)).fetchall()
    assert len(rows) == 1, (request_id, len(rows))
    row = rows[0]
    assert json.loads(row["outcome_json"])["journal_id"] == row["id"]
    # ResolveApproval captures the handler's 'now' before the three P083 reads.
    assert epoch_ns(row["expires_at"]) - epoch_ns(row["decided_at"]) == 300_000_000_000
    marks = {name: epoch_ns(row[column]) for name, column in DURABLE.items()}
    return row["id"], marks


def refine_sql(statements, marks):
    events = [e for e in statements if e[1] < marks["writer_start"]]
    foreground = [e for e in events if e[0] != "pool_connection_initialization"]
    assert [s for s, _, _ in foreground] == ["audit"] * 8 + ["approval_lookup"] + ["p083_lookup"] * 3 + ["frozen_run_lookup"]
    marks.update(first_audit_start_estimate=foreground[0][1] - foreground[0][2], audit_reads_done=foreground[7][1],
                 approval_lookup_done=foreground[8][1], p083_reads_done=foreground[11][1],
                 frozen_run_lookup_done=foreground[12][1])
    return {phase: ms(sum(duration for s, _, duration in events if s == phase)) for phase in set(s for s, _, _ in events)}


def decode_request(conn, writes, spans, request_id, run_id, clock, http_request_id=None):
    journal_id, marks = durable_times(conn, request_id, run_id)
    key = hashlib.sha256(journal_id.encode()).hexdigest()[:16]
    counts = writes[key]
    marks.update({k: counts[k] for k in ("writer_start", "lock_acquired", "writer_commit")})
    evidence = {"journal_id": journal_id, "writer_id_hash": key,
                "server_epoch_us": {k: t // 1000 for k, t in marks.items()}}
    marks.update(clock)
    fields = [("request_to_journal", "call_start", "journal_created"),
              ("journal_to_handler", "journal_created", "approval_handler"),
              ("handler_to_writer", "approval_handler", "writer_start"),
              ("writer_to_lock", "writer_start", "lock_acquired"),
              ("writer_to_lease", "writer_start", "lease_acquired"),
              ("lease_acquired_to_committed", "lease_acquired", "lease_committed"),
              ("lease_committed_to_journal_completed", "lease_committed", "journal_completed"),
              ("journal_completed_to_writer_commit", "journal_completed", "writer_commit"),
              ("writer_execution", "writer_start", "writer_commit"),
              ("postcommit_to_reply", "writer_commit", "call_end"),
              ("total", "call_start", "call_end")]
    sql_times = {}
    if "request_sent" in marks:
        fields.extend([("client_to_connect", "call_start", "connect_start"),
                       ("tcp_connect", "connect_start", "connect_end"),
                       ("connect_to_last_send", "connect_end", "request_sent"),
                       ("last_send_to_journal", "request_sent", "journal_created"),
                       ("commit_to_headers", "writer_commit", "headers_read"),
                       ("headers_to_body", "headers_read", "body_read"),
                       ("body_to_call_end", "body_read", "call_end")])
    if http_request_id in spans:
        sql_times = refine_sql(spans[http_request_id], marks)
        evidence["sqlx_pre_writer"] = [[phase, at // 1000, elapsed_ns]
                                       for phase, at, elapsed_ns in spans[http_request_id] if at < marks["writer_start"]]
        fields.extend([("last_send_to_first_audit_query_estimate", "request_sent", "first_audit_start_estimate"),
                       ("audit_budget_8_reads", "first_audit_start_estimate", "audit_reads_done"),
                       ("approval_row_lookup", "audit_reads_done", "approval_lookup_done"),
                       ("lookup_to_journal", "approval_lookup_done", "journal_created"),
                       ("p083_3_reads", "approval_handler", "p083_reads_done"),
                       ("lookup_frozen_run", "p083_reads_done", "frozen_run_lookup_done"),
                       ("compile_snapshot_and_admit", "frozen_run_lookup_done", "writer_start")])
    elapsed = {label: ms(marks[end] - marks[start]) for label, start, end in fields}
    facts = {k: counts[k] for k in ("queue_wait_floor_ms", "lock_wait_floor_ms", "busy_retries")}
    if sql_times:
        facts["sqlx_execution_only_ms"] = dict(sorted(sql_times.items()))
    return {"request_id": request_id, "run_id": run_id, "spans_ms": elapsed, **facts, "native_evidence": evidence}


def connect(fixture):
    conn = sqlite3.connect(f"{(fixture / 'control-plane.db').as_uri()}?mode=ro", uri=True)
    conn.row_factory = sqlite3.Row
    return conn


def retry_tail(raw, fixture, zero):
    rows = [r for r in raw["operator"] if r["command"] == "retry"]
    assert len(rows) == 20 and len({r["ordinal"] for r in rows}) == 20
    assert all(r["accepted"] and r["journal_unique"] and r["state_verified"] for r in rows)
    ordered = sorted(rows, key=lambda r: r["latency_ms"])
    row = ordered[math.ceil(.99 * len(ordered)) - 1]
    assert row["latency_ms"] == raw["latencies_ms"]["retry"]["p99"]
    spans = {"request_to_writer": round(row["writer_execution_start_ms"] - row["send_ms"], 3),
             "writer_execution": round(row["writer_commit_ms"] - row["writer_execution_start_ms"], 3),
             "postcommit_to_reply": round(row["reply_ms"] - row["writer_commit_ms"], 3)}
    assert abs(sum(spans.values()) - row["latency_ms"]) <= .002
    with closing(connect(fixture)) as conn:
        durable = conn.execute("""SELECT j.id, j.completed_at, d.acquired_at, d.committed_at, d.outcome_json
            FROM command_journal j JOIN command_idempotency d ON d.request_id=j.request_id
              AND d.principal_id=j.caller_principal_id
            WHERE j.request_id=? AND j.command_type='RetryStage' AND j.result_status='completed'
              AND d.command='stages.retry' AND d.lease_state='committed'""", (row["request_id"],)).fetchall()
    assert len(durable) == 1 and json.loads(durable[0]["outcome_json"])["run_id"] == row["run_id"]
    record = durable[0]
    points = [zero + round(row["writer_execution_start_ms"] * 1e6), epoch_ns(record["acquired_at"]),
              epoch_ns(record["completed_at"]), epoch_ns(record["committed_at"]),
              zero + round(row["writer_commit_ms"] * 1e6)]
    assert points == sorted(points)
    labels = ["writer_to_lease", "lease_to_journal_complete", "journal_to_lease_commit", "lease_commit_to_writer_commit"]
    inner = {name: ms(end - start) for name, start, end in zip(labels, points[:-1], points[1:])}
    assert abs(sum(inner.values()) - spans["writer_execution"]) <= .002
    return {"n": len(rows), "ordinal": row["ordinal"], "same_p99_ordinals": [
                r["ordinal"] for r in ordered if r["latency_ms"] == row["latency_ms"]],
            "request_id": row["request_id"], "run_id": row["run_id"], "p99_ms": row["latency_ms"],
            "journal_id": record["id"], "writer_checkpoints_ms": inner, "spans_ms": spans, "queue_wait_floor_ms": row["queue_wait_ms"],
            "lock_wait_floor_ms": row["lock_wait_ms"], "busy_retries": row["busy_retries"]}


def registered(source, fixture_parent, *, include_retry=False):
    fixtures = {}
    for path in fixture_parent.glob("p117-db-*/completed-operator-window.json"):
        row = read(path)["operator"][0]
        fixtures[row["request_id"]] = path.parent
    windows = []
    tiers = set()
    files = [source] if source.is_file() else sorted(source.glob("load-[123]-?.json"))
    for path in files:
        raw = read(path)
        tiers.add(raw["tier"])
        requests = [r for r in raw["operator"] if r["command"] == "approve"]
        assert len(requests) == 20
        fixture = fixtures[requests[0]["request_id"]]
        zero = round(raw["start_wall_epoch"] * 1e9)
        logs, sql, inits, submits = parse_log(fixture / "daemon.log", zero, zero + 8_000_000_000)
        rows = []
        with closing(connect(fixture)) as conn:
            for r in requests:
                clock = {k: zero + round(r[v] * 1e6) for k, v in (("call_start", "send_ms"), ("call_end", "reply_ms"))}
                hit = decode_request(conn, logs, sql, r["request_id"], r["run_id"], clock)
                durations = hit["spans_ms"]
                assert durations["total"] == r["latency_ms"] and r["accepted"] and r["journal_unique"] and r["state_verified"]
                assert abs(durations["writer_execution"] - (r["writer_commit_ms"] - r["writer_execution_start_ms"])) <= .002
                assert (hit["queue_wait_floor_ms"], hit["lock_wait_floor_ms"], hit["busy_retries"]) == (r["queue_wait_ms"], r["lock_wait_ms"], r["busy_retries"])
                rows.append(dict(ordinal=r["ordinal"], **hit))
        ordered = sorted(rows, key=lambda x: x["spans_ms"]["total"])
        ranks = {f"p{p}": ordered[math.ceil(p * len(rows) / 100) - 1]["ordinal"] for p in (95, 99)}
        first = requests[0]
        assert first["ordinal"] == 0
        windows.append({"window": path.name, "raw_sha256": digest(path), "binary_sha256": raw["binary_sha256"],
                        "mode": raw["mode"], "rank_ordinals": ranks,
                        "first_send_ms": first["send_ms"], "first_reply_ms": first["reply_ms"],
                        "first_peer_initializations_ms": [ms(t-zero) for t in inits if 900 < ms(t-zero) < 1200],
                        "first_provider_finish_ms": min(r["at_ms"] for r in raw["provider_finishes"]),
                        "first_output_submit_writer_start_ms": ms(min(submits) - zero) if submits else None,
                        "rows": rows})
        if include_retry:
            windows[-1]["retry_p99"] = retry_tail(raw, fixture, zero)
    assert tiers in ({1}, {10})
    expected = 1 if source.is_file() else (2 if tiers == {1} else 6)
    assert len(windows) == expected and len({w["binary_sha256"] for w in windows}) == 1
    return {"windows": windows}


def profile(path, fixture_parent):
    source = read(path)
    instances = []
    groups = defaultdict(list)
    paired = defaultdict(dict)
    for inst in source["instances"]:
        fixture = fixture_parent / inst["private_fixture"]
        requests = inst["rows"]
        lo = min(r["mono_ns"]["call_start"] + r["wall_minus_mono_ns"] for r in requests)
        hi = max(r["mono_ns"]["call_end"] + r["wall_minus_mono_ns"] for r in requests)
        logs, sql, _, _ = parse_log(fixture / "daemon.log", lo, hi)
        rows = []
        with closing(connect(fixture)) as conn:
            for r in requests:
                mono = r["mono_ns"]
                clock = {k: t + r["wall_minus_mono_ns"] for k, t in mono.items()}
                hit = decode_request(conn, logs, sql, r["request_id"], r["run_id"], clock, r["http_request_id"])
                assert bool(hit.get("sqlx_execution_only_ms")) == inst["sql_trace"]
                periods = [p for peer in r["peer_rpc_mono_ns"] for p in peer]
                overlaps = sum(min(end, mono["call_end"]) > max(start, mono["call_start"]) for _, start, end in periods)
                assert len(periods) == (4 if r["discover"] else 0)
                row = {**{k: r[k] for k in ("mode", "ordinal", "block", "discover")}, **hit,
                       "overlapping_peer_rpc_count": overlaps}
                rows.append(row)
                group = (inst["sql_trace"], r["mode"], r["discover"])
                groups[group].append(row)
                paired[(inst["sql_trace"], inst["index"], r["block"], r["mode"])][r["discover"]] = hit["spans_ms"]["total"]
        instances.append({"index": inst["index"], "sql_trace": inst["sql_trace"], "rows": rows})
    summaries = []
    for (tracing, mode, discover), rows in sorted(groups.items()):
        spans = {k: stats([r["spans_ms"][k] for r in rows]) for k in rows[0]["spans_ms"]}
        value = {"sql_trace": tracing, "mode": mode, "discover": discover, "spans_ms": spans,
                 "trials_with_peer_rpc_overlap": sum(r["overlapping_peer_rpc_count"] > 0 for r in rows)}
        if discover:
            delta = [v[True] - v[False] for (t, _, _, m), v in paired.items() if t == tracing and m == mode]
            value["discovery_minus_quiet_paired_ms"] = {**stats(delta), "positive": sum(x>0 for x in delta)}
        summaries.append(value)
    return {"source_sha256": digest(path), "binary_sha256": source["binary_sha256"], "summary": summaries, "instances": instances}


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("kind", choices=("registered", "profile"))
    p.add_argument("input", type=Path)
    p.add_argument("output", type=Path)
    p.add_argument("--private-parent", type=Path, default=Path("/private/tmp"))
    p.add_argument("--retry-tail", action="store_true", help="Include the registered retry p99 request's native writer timing")
    a = p.parse_args()
    if a.kind == "registered":
        data = registered(a.input, a.private_parent, include_retry=a.retry_tail)
    else:
        if a.retry_tail:
            p.error("--retry-tail applies to registered windows")
        data = profile(a.input, a.private_parent)
    a.output.write_text(json.dumps(data, indent=2) + "\n")
