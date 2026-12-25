#!/usr/bin/env bash
set -euo pipefail
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"
# The canonical wrapper also owns the run scratch and persistent report directory.
# Replace only its implicit scratch target, preserving explicit shared targets.
requested="${CHAINWORKS_XCODE_CARGO_TARGET_DIR:-${CARGO_TARGET_DIR:-}}"
if [[ -n "${CHAINWORKS_GATE_SCRATCH:-}" && "$requested" == "$CHAINWORKS_GATE_SCRATCH/cargo-target" ]]; then
    requested=""
fi
source "$ROOT_DIR/scripts/cargo-cache-env.sh"
export CHAINWORKS_XCODE_CARGO_TARGET_DIR="${requested:-${CHAINWORKS_SHARED_CARGO_TARGET_DIR%/}/p117}"
export CARGO_TARGET_DIR="$CHAINWORKS_XCODE_CARGO_TARGET_DIR"
exec python3 -E -B "$ROOT_DIR/scripts/p117-gate.py" "$@"
