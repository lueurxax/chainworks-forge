"""Durable outcome checks and atomic records shared by the native operator trials."""
import json
import math

OPERATIONS = {"approve": "ResolveApproval", "retry": "RetryStage"}


def save(path, obj):
    temp = path.with_suffix(".writing")
    temp.write_text(json.dumps(obj, separators=(",", ":"), allow_nan=False) + "\n")
    temp.replace(path)


def percentile(series, p):
    return sorted(series)[math.ceil(len(series) * p / 100) - 1] if series else None


def verify(fixture, case, name):
    rows = fixture.read("SELECT id,command_type,result_status FROM command_journal WHERE request_id=?",
                        (case["args"]["caller_request_id"],))
    correct = len(rows) == 1 and rows[0]["command_type"] == OPERATIONS[name] and rows[0]["result_status"] == "completed"
    if name == "approve":
        decisions = fixture.read("SELECT decision FROM approvals WHERE id=?", (case["args"]["approval_id"],))
        domain_ok = len(decisions) == 1 and decisions[0]["decision"] in ("approved", "granted")
    else:
        attempts = fixture.read("SELECT status,attempt_number FROM stage_executions WHERE run_id=? ORDER BY attempt_number",
                                (case["run"],))
        domain_ok = len(attempts) == 2 and attempts[0]["status"] == "skipped" and attempts[1]["attempt_number"] == 2
    return correct, domain_ok, rows[0]["id"] if correct else None
