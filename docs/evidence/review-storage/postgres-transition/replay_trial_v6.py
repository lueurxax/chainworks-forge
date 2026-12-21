"""Recheck a v6 PostgreSQL rehearsal without starting a service or changing admission.

Run with python3 -B from the source tree used for the trial. The raw recordings,
candidate executable, original tools and original host identity must be available.
"""
from collections import Counter
import json
from pathlib import Path
import runpy
import sys


def verify(ok, reason):
    if not ok:
        raise ValueError(reason)


def replay(gate, expected_receipt):
    here = Path(__file__).resolve().parent
    gate = gate.resolve(strict=True)
    tools = here.parents[3] / "scripts"
    rules = runpy.run_path(str(tools / "review-storage-v6.py"))
    boundary = runpy.run_path(str(tools / "review-storage-execution-boundary.py"))
    fingerprint = runpy.run_path(str(tools / "review-storage-gate.py"))["fingerprint"]
    read, sha = rules["read"], rules["digest"]
    receipt = read(gate/"receipt.json")
    verify(sha(gate/"receipt.json") == expected_receipt,
           "unexpected receipt")
    verify(receipt["source_sha256"] == fingerprint(), "different source")
    verify(receipt["credential_mode"] == "isolated-fixture" and not receipt["production_eligible"],
           "wrong trial type")
    verify(receipt["revision"] == rules["REVISION"] and
           sha(rules["CONTRACT"]) == rules["DECLARATION"] == receipt["declaration_sha256"],
           "wrong revision")
    verify(all(receipt[k] == "pass" for k in ("behavior", "installation", "normalization", "recovery")),
           "incomplete prerequisites")
    verify(receipt["binary_sha256"] == sha(gate/"control-plane"), "changed executable")
    matrix = rules["verify_matrices"](gate, receipt)
    verify(matrix == read(gate/"matrix-replay.json") and sha(gate/"matrix-replay.json") == receipt["matrices_sha256"],
           "matrix or owner result changed")
    result = boundary["assess_final"](gate, receipt)
    verify(result == read(gate/"execution-boundary-final.json") and
           sha(gate/"execution-boundary-final.json") == receipt["execution_sha256"], "execution verdict changed")
    operator = boundary["assess"](gate, receipt)
    verify(operator == read(gate/"execution-boundary.json"), "operator evidence changed")
    for final, proof in ((False, operator), (True, result)):
        verify(boundary["verified_boundary"](proof, final=final) == proof["passed"], "inconsistent decision")
    terminal = None
    if matrix["runtime_failures"]:
        terminal = "native_behavioral_proof_missing: runtime error or timeout"
    elif not matrix["passed"]:
        terminal = "placement_metric_regression"
    else:
        for proof in (operator, result):
            if not proof["passed"]:
                terminal = ", ".join(proof["hold_reasons"])
                break
    verify(receipt["load"] == ("pass" if matrix["passed"] else "fail"), "load status changed")
    if terminal:
        failure = read(gate/"failure.json")
        verify(failure["receipt"] == receipt and failure["error"] == terminal, "wrong terminal verdict")
    else:
        verify(not (gate/"failure.json").exists(), "unexpected failure")
    try:
        rules["verify_qualification"](gate)
    except ValueError as exc:
        verify(str(exc) == "invalid qualification receipt", "wrong reason for refusal")
    else:
        raise ValueError("isolated receipt accepted")
    rows = result["observations"].copy()
    control = rows.pop("denial-control")
    return dict(
        receipt_sha256=sha(gate/"receipt.json"), source_sha256=receipt["source_sha256"],
        binary_sha256=receipt["binary_sha256"], matrix=matrix, execution_sha256=receipt["execution_sha256"],
        execution_reproduced=True, isolated_receipt_refused=True, production_eligible=False,
        revision=receipt["revision"], declaration_sha256=receipt["declaration_sha256"],
        rehearsal="pass" if terminal is None else "hold", terminal_error=terminal,
        trace_complete=result["trace_complete"], diagnostics=result["diagnostics"],
        evidence_errors=result["evidence_errors"], holds=result["hold_reasons"], product_scopes=len(rows),
        control_gaps=control["gaps"], control_missing_in_range=control["missing_in_range"],
        control_files_seen=control["file_probes_detected"],
        product_gaps_by_scope_count=Counter(gap for row in rows.values() for gap in row["gaps"]),
        product_event_counts={k: sum(row[k] for row in rows.values()) for k in (
            "records", "missing_in_range", "missing_while_live", "lifetimes", "descendants",
            "independent_peer_pids", "attempts")},
        product_scopes_with_unclassified_database_files=[
            name for name, row in rows.items() if "unclassified_database_file" in row["gaps"]],
    )


if __name__ == "__main__":
    print(json.dumps(replay(Path(sys.argv[1]), sys.argv[2]), sort_keys=True, indent=2))
