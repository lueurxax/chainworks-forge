#!/usr/bin/env bash
# Promote runtime P041 parity evidence into tracked docs/reference snapshots.
# Usage: ./scripts/parity/promote-p041-reference.sh [--repo-root <path>]
# Exit 0 = promoted or already matching; Exit 1 = promotion refused.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --repo-root) ROOT_DIR="$2"; shift 2 ;;
    *) echo "Unknown argument: $1" >&2; exit 1 ;;
  esac
done

RUNTIME_ROW="$ROOT_DIR/control-plane/target/parity/publication/current/p031-phase-0-manifest-row.json"
RUNTIME_DETAIL="$ROOT_DIR/control-plane/target/parity/publication/current/p031-p041-parity-evidence.json"
REFERENCE_DETAIL="$ROOT_DIR/docs/reference/p031-p041-parity-evidence.json"
REQUIRED_ROW_SCHEMA="p031-phase-0-runtime-manifest-row.v1"
REQUIRED_DETAIL_SCHEMA="p031-p041-parity-evidence.v1"
READY_STATUS="ready_same_tree_verified"

command -v python3 &>/dev/null || { echo "promote-p041-reference: python3 required" >&2; exit 1; }
for kind_path in "row:$RUNTIME_ROW" "detail:$RUNTIME_DETAIL"; do
  kind="${kind_path%%:*}"; p="${kind_path#*:}"
  if [[ ! -f "$p" ]]; then
    echo "promote-p041-reference: runtime $kind not found at $p" >&2
    echo "  Run './scripts/test-gate.sh proposal-041' on a clean tree first." >&2
    exit 1
  fi
done

python3 - "$RUNTIME_ROW" "$RUNTIME_DETAIL" "$REFERENCE_DETAIL" \
         "$REQUIRED_ROW_SCHEMA" "$REQUIRED_DETAIL_SCHEMA" "$READY_STATUS" "$ROOT_DIR" <<'PY'
import hashlib, json, subprocess, sys
from pathlib import Path

row_path, detail_path, ref_path = Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3])
req_row_schema, req_detail_schema, ready_status, repo_root = sys.argv[4:8]
row, detail = json.loads(row_path.read_text()), json.loads(detail_path.read_text())
PFX = "promote-p041-reference"


def fail(msg):
    sys.exit(f"{PFX}: {msg}")


def require_non_empty_string(value, field_name):
    if not isinstance(value, str) or not value.strip():
        fail(f"{field_name} is required for ready_same_tree_verified")
    return value


def require_git_output(args, label):
    try:
        return subprocess.check_output(args, stderr=subprocess.DEVNULL, text=True, cwd=str(repo_root))
    except (subprocess.CalledProcessError, FileNotFoundError):
        fail(f"refusing to promote; live git {label} could not be proven")


def validate_ready_provenance(label, prov, live_commit, live_tree, live_lines, live_sha):
    if not isinstance(prov, dict):
        fail(f"{label}.provenance must be an object")
    commit_sha = require_non_empty_string(prov.get("commit_sha"), f"{label}.provenance.commit_sha")
    tree_id = require_non_empty_string(prov.get("tree_id"), f"{label}.provenance.tree_id")
    status_sha = require_non_empty_string(prov.get("status_snapshot_sha256"), f"{label}.provenance.status_snapshot_sha256")
    line_count = prov.get("status_snapshot_line_count")
    if prov.get("tree_clean") is not True:
        fail(f"{label}.provenance.tree_clean must be true")
    if line_count != 0:
        fail(f"{label}.provenance.status_snapshot_line_count must be 0, got {line_count}")
    if commit_sha != live_commit:
        fail(f"refusing to promote; {label}.provenance.commit_sha ({commit_sha[:12]}) does not match live HEAD ({live_commit[:12]})")
    if tree_id != live_tree:
        fail(f"refusing to promote; {label}.provenance.tree_id ({tree_id[:12]}) does not match live HEAD^{{tree}} ({live_tree[:12]})")
    if line_count != live_lines:
        fail(f"refusing to promote; {label}.provenance.status_snapshot_line_count ({line_count}) does not match live git status line count ({live_lines})")
    if status_sha != live_sha:
        fail(f"refusing to promote; {label}.provenance.status_snapshot_sha256 does not match live git status")


if row.get("schema_version") != req_row_schema:
    fail(f"row schema_version mismatch: expected {req_row_schema}, got {row.get('schema_version')}")
if detail.get("schema_version") != req_detail_schema:
    fail(f"detail schema_version mismatch: expected {req_detail_schema}, got {detail.get('schema_version')}")
if row.get("validation_status") != ready_status:
    fail(f"refusing to promote; row.validation_status is '{row.get('validation_status')}', not '{ready_status}'")

for rkey, dkey in (
    ("validation_status", "overall_status"),
    ("publication_state", "publication_state"),
    ("publication_generation_id", "publication_generation_id"),
):
    if row.get(rkey) != detail.get(dkey):
        fail(f"row.{rkey} != detail.{dkey}; runtime artifacts are inconsistent")

live_commit = require_git_output(["git", "rev-parse", "HEAD"], "HEAD").strip()
live_tree = require_git_output(["git", "rev-parse", "HEAD^{tree}"], "HEAD^{tree}").strip()
live_status = require_git_output(["git", "status", "--porcelain=v1", "--untracked-files=all"], "status snapshot")
live_lines = sum(1 for line in live_status.splitlines() if line)
live_sha = hashlib.sha256(live_status.encode()).hexdigest()
if live_lines != 0:
    fail("refusing to promote; live git status is not clean")

row_prov, detail_prov = row.get("provenance", {}), detail.get("provenance", {})
for field in ("commit_sha", "tree_id", "tree_clean", "status_snapshot_sha256", "status_snapshot_line_count"):
    if row_prov.get(field) != detail_prov.get(field):
        fail(f"row.provenance.{field} != detail.provenance.{field}; runtime artifacts are inconsistent")
validate_ready_provenance("row", row_prov, live_commit, live_tree, live_lines, live_sha)
validate_ready_provenance("detail", detail_prov, live_commit, live_tree, live_lines, live_sha)

gen_id = row.get("publication_generation_id")
if ref_path.is_file() and json.loads(ref_path.read_text()) == detail:
    print(f"{PFX}: reference snapshot already matches runtime generation {gen_id} (no-op)")
    sys.exit(0)

ref_path.parent.mkdir(parents=True, exist_ok=True)
ref_path.write_text(json.dumps(detail, indent=2) + "\n")
print(f"{PFX}: promoted generation {gen_id} to {ref_path}")
PY
