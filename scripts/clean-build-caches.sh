#!/usr/bin/env bash
# Build-cache hygiene for Chainworks Forge.
# Usage: ./scripts/clean-build-caches.sh [--dry-run] [--aggressive] [--protect-worktree NAME]
# Removes stale Cargo targets, gate residuals, and old Xcode DerivedData while preserving active builds.

set -euo pipefail

DRY_RUN=0
AGGRESSIVE=0
PROTECTED_WORKTREES=()
while [[ "$#" -gt 0 ]]; do
    arg="$1"
    case "$arg" in
        --dry-run) DRY_RUN=1 ;;
        --aggressive) AGGRESSIVE=1 ;;
        --protect-worktree=*) PROTECTED_WORKTREES+=("${arg#--protect-worktree=}") ;;
        --protect-worktree)
            shift
            if [[ "$#" -eq 0 || "${1:-}" == --* ]]; then
                echo "error: --protect-worktree requires NAME or --protect-worktree=NAME" >&2
                exit 64
            fi
            PROTECTED_WORKTREES+=("$1")
            ;;
        -h|--help)
            sed -n '2,4p' "$0"
            exit 0
            ;;
        *)
            echo "error: unknown argument: $arg" >&2
            exit 64
            ;;
    esac
    shift
done

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP_BASE="${TMPDIR:-/tmp}/chainworks-test-gates"
WORKTREE_ROOT="$ROOT_DIR/.chainworks/worktrees"
if [[ -f "$ROOT_DIR/scripts/cargo-cache-env.sh" ]]; then
    # shellcheck source=scripts/cargo-cache-env.sh
    source "$ROOT_DIR/scripts/cargo-cache-env.sh"
fi
SHARED_CARGO_TARGET_DIR="${CHAINWORKS_SHARED_CARGO_TARGET_DIR:-$(chainworks_default_cargo_target_dir)}"
# The caller's own checkout. Its folder is pruned last and in parts.
OWN_CARGO_TARGET_DIR="$(chainworks_worktree_cargo_target_dir)"
OWN_GATE_TARGET_ROOT="${CHAINWORKS_GATE_CARGO_TARGET_ROOT:-$OWN_CARGO_TARGET_DIR/gates}"
SHARED_TARGET_MAX_GB="${CHAINWORKS_SHARED_CARGO_TARGET_MAX_GB:-32}"
LOCAL_TARGET_MAX_GB="${CHAINWORKS_LOCAL_CARGO_TARGET_MAX_GB:-8}"
WORKTREE_TARGET_MAX_GB="${CHAINWORKS_WORKTREE_CARGO_TARGET_MAX_GB:-8}"
CARGO_CLEANUP_DEFERRED=0

if [[ -n "${CHAINWORKS_CLEAN_PROTECTED_WORKTREES:-}" ]]; then
    IFS=' :' read -r -a _env_protected_worktrees <<< "${CHAINWORKS_CLEAN_PROTECTED_WORKTREES}"
    PROTECTED_WORKTREES+=("${_env_protected_worktrees[@]}")
fi

say() { [[ "$DRY_RUN" -eq 1 ]] && echo "[dry-run] $*" || echo "$*"; }
delete() { [[ "$DRY_RUN" -eq 1 ]] && echo "[dry-run] rm -rf $1" || rm -rf "$1"; }
du_kib() { [[ -e "$1" ]] && du -sk "$1" 2>/dev/null | awk '{print $1}' || echo 0; }
gb_to_kib() { awk -v gb="$1" 'BEGIN { printf "%.0f\n", gb * 1024 * 1024 }'; }

in_list() {
    local needle="$1" item
    shift
    for item in "$@"; do
        [[ -n "$item" && "$needle" == "$item" ]] && return 0
    done
    return 1
}

load_process_list() {
    if [[ -n "${CHAINWORKS_CACHE_PROCESS_LIST_FILE:-}" ]]; then
        cat "$CHAINWORKS_CACHE_PROCESS_LIST_FILE"
        return $?
    fi
    ps -axo pid=,command= 2>/dev/null
}

is_cargo_running() {
    local processes ignored_pid="${CHAINWORKS_CACHE_IGNORE_PID:-}"
    processes="$(load_process_list)" || return 0 # Unknown visibility means active.
    printf '%s\n' "$processes" |
        awk -v self="$$" -v ignored="$ignored_pid" '
            $1 == self || (ignored != "" && $1 == ignored) { next }
            # Consume all input to avoid SIGPIPE under pipefail.
            /(^|[\/[:space:]])cargo[[:space:]]+(test|build|check|clippy|run|bench|doc|rustc)([[:space:]]|$)/ { found = 1 }
            /(^|[\/[:space:]])rustc([[:space:]]|$)/ { found = 1 }
            END { exit(found ? 0 : 1) }
        '
}

load_active_tmp_paths() {
    local processes path
    ACTIVE_TMP_PATHS=()
    processes="$(load_process_list)" || return 1
    while IFS= read -r path; do
        [[ -n "$path" ]] || continue
        ACTIVE_TMP_PATHS+=("$path")
    done < <(
        printf '%s\n' "$processes" |
            awk -v base="$TMP_BASE/" '/xcodebuild/ { for (i = 1; i <= NF; i++) if (index($i, base) == 1) print $i }' |
            sort -u
    )
}

target_root_over_budget() {
    [[ -d "$1" ]] && [[ "$(du_kib "$1")" -gt "$(gb_to_kib "$2")" ]]
}

clean_incremental_under() {
    [[ -d "$1" ]] || return 0
    local incremental
    while IFS= read -r incremental; do
        [[ -d "$incremental" ]] || continue
        say "removing Cargo incremental cache $incremental"
        delete "$incremental"
    done < <(find "$1" -path '*/debug/incremental' -type d -prune 2>/dev/null)
}

clean_target_pressure() {
    local target_root="$1" max_gb="$2" label="$3" size_kib max_kib
    [[ -d "$target_root" ]] || return 0
    size_kib="$(du_kib "$target_root")"
    max_kib="$(gb_to_kib "$max_gb")"
    [[ "$size_kib" -le "$max_kib" ]] && return 0
    say "$label Cargo target is above pressure budget (${size_kib} KiB > ${max_kib} KiB); cleaning incremental caches"
    clean_incremental_under "$target_root"
}

list_oldest_child_dirs() {
    find "$1" -mindepth 1 -maxdepth 1 -type d -print0 2>/dev/null | xargs -0 ls -dtr 2>/dev/null
}

prune_child_dirs_until_budget() {
    local budget_root="$1" child_root="$2" max_gb="$3" label="$4" child
    [[ -d "$budget_root" && -d "$child_root" ]] || return 0
    if [[ "$DRY_RUN" -eq 1 ]]; then
        while IFS= read -r child; do
            [[ -n "$child" && -d "$child" ]] || continue
            say "$label is above pressure budget; removing oldest reusable Cargo target $child"
            delete "$child"
        done < <(list_oldest_child_dirs "$child_root")
        return 0
    fi
    while target_root_over_budget "$budget_root" "$max_gb"; do
        child="$(list_oldest_child_dirs "$child_root" | head -n 1 || true)"
        [[ -n "$child" && -d "$child" ]] || break
        say "$label is above pressure budget; removing oldest reusable Cargo target $child"
        delete "$child"
    done
}

prune_specific_dirs_until_budget() {
    local budget_root="$1" max_gb="$2" label="$3" candidate
    shift 3
    [[ -d "$budget_root" ]] || return 0
    for candidate in "$@"; do
        target_root_over_budget "$budget_root" "$max_gb" || return 0
        [[ -d "$candidate" ]] || continue
        say "$label is above pressure budget; removing reusable Cargo target $candidate"
        delete "$candidate"
    done
}

worktree_target_in_use() {
    local user pid
    for user in "$1"/.users/*; do
        [[ -e "$user" ]] || continue
        pid="${user##*/}"
        [[ "$pid" != "$$" && "$pid" != "${CHAINWORKS_CACHE_IGNORE_PID:-}" ]] || continue
        kill -0 "$pid" 2>/dev/null && return 0
        [[ "$DRY_RUN" -eq 1 ]] || rm -f "$user"
    done
    return 1
}

# Folders of the other checkouts: `cargo-cache-env.sh` creates one per checkout.
clean_worktree_targets() {
    local owner dir checkout
    local -a idle=()
    while IFS= read -r owner; do
        [[ -n "$owner" ]] || continue
        dir="${owner%/.checkout}"
        [[ "$dir" != "$OWN_CARGO_TARGET_DIR" ]] || continue
        if worktree_target_in_use "$dir"; then
            say "keeping Cargo target in use $dir"
            continue
        fi
        checkout="$(cat "$owner" 2>/dev/null || true)"
        if [[ -n "$checkout" && ! -d "$checkout" ]]; then
            say "removing Cargo target of removed checkout $checkout"
            delete "$dir"
            continue
        fi
        idle+=("$dir")
    done < <(ls -tr "$SHARED_CARGO_TARGET_DIR"/worktrees/*/.checkout "$SHARED_CARGO_TARGET_DIR"/agents/worktrees/*/.checkout 2>/dev/null)
    prune_specific_dirs_until_budget "$SHARED_CARGO_TARGET_DIR" "$SHARED_TARGET_MAX_GB" "shared Cargo target" ${idle[@]+"${idle[@]}"}
}

clean_orphan_target_dirs() {
    [[ -d "$1" ]] || return 0
    local entry name
    for entry in "$1"/*; do
        [[ -d "$entry" ]] || continue
        name="$(basename "$entry")"
        case "$name" in
            debug|release|doc|tmp|xcode-local|xcode-shared|sccache|llvm-cov|llvm-cov-target|coverage|reports) continue ;;
        esac
        say "removing orphan target dir $entry"
        delete "$entry"
    done
}

clean_worktree_adhoc_target_dirs() {
    [[ -d "$1" ]] || return 0
    local entry name
    for entry in "$1"/target-* "$1"/control-plane/target-*; do
        [[ -d "$entry" ]] || continue
        name="$(basename "$entry")"
        case "$name" in target-debug|target-release) continue ;; esac
        say "removing worktree ad-hoc target dir $entry"
        delete "$entry"
    done
}

report_dir_size() {
    local path="$1" label="$2"
    [[ -d "$path" ]] || return 0
    echo "$label"
    du -sh "$path" 2>/dev/null || true
}

# 1. Cargo target dirs
TARGET_ROOT="$ROOT_DIR/control-plane/target"
if is_cargo_running; then
    CARGO_CLEANUP_DEFERRED=1
    say "cargo build/test is running; skipping Cargo target cleanup"
else
    clean_orphan_target_dirs "$TARGET_ROOT"
    clean_target_pressure "$TARGET_ROOT" "$LOCAL_TARGET_MAX_GB" "local"
    prune_specific_dirs_until_budget "$TARGET_ROOT" "$LOCAL_TARGET_MAX_GB" "local Cargo target" \
        "$TARGET_ROOT/debug" "$TARGET_ROOT/release"

    clean_target_pressure "$SHARED_CARGO_TARGET_DIR" "$SHARED_TARGET_MAX_GB" "shared"
    # Folders that belonged to no particular checkout. Raw agent Cargo commands
    # and checkouts with older scripts still build there.
    prune_child_dirs_until_budget "$SHARED_CARGO_TARGET_DIR" "$SHARED_CARGO_TARGET_DIR/gates" "$SHARED_TARGET_MAX_GB" "shared Cargo target"
    prune_specific_dirs_until_budget "$SHARED_CARGO_TARGET_DIR" "$SHARED_TARGET_MAX_GB" "shared Cargo target" \
        "$SHARED_CARGO_TARGET_DIR/agents/debug" "$SHARED_CARGO_TARGET_DIR/agents/release" \
        "$SHARED_CARGO_TARGET_DIR/agents/gates" "$SHARED_CARGO_TARGET_DIR/debug" "$SHARED_CARGO_TARGET_DIR/release"
    clean_worktree_targets
    if ! worktree_target_in_use "$OWN_CARGO_TARGET_DIR"; then
        prune_child_dirs_until_budget "$SHARED_CARGO_TARGET_DIR" "$OWN_GATE_TARGET_ROOT" "$SHARED_TARGET_MAX_GB" "shared Cargo target"
        prune_specific_dirs_until_budget "$SHARED_CARGO_TARGET_DIR" "$SHARED_TARGET_MAX_GB" "shared Cargo target" \
            "$OWN_CARGO_TARGET_DIR/debug" "$OWN_CARGO_TARGET_DIR/release"
    fi

    if [[ -d "$WORKTREE_ROOT" ]]; then
        for worktree in "$WORKTREE_ROOT"/*; do
            [[ -d "$worktree" ]] || continue
            worktree_name="$(basename "$worktree")"
            if in_list "$worktree_name" "${PROTECTED_WORKTREES[@]:-}"; then
                say "keeping protected worktree target caches $worktree_name"
                continue
            fi
            clean_worktree_adhoc_target_dirs "$worktree"
            clean_orphan_target_dirs "$worktree/control-plane/target"
            clean_target_pressure "$worktree/control-plane/target" "$WORKTREE_TARGET_MAX_GB" "worktree $worktree_name"
        done
    fi
fi

# 2. Swift gate residuals
if [[ -d "$TMP_BASE" ]]; then
    if load_active_tmp_paths; then
        for pat in "*-DerivedData" "proposal-0*-target" "p*-regression-target" "p*-readloop-targeted-DerivedData"; do
            # shellcheck disable=SC2086
            for stale in "$TMP_BASE"/${pat}; do
                [[ -e "$stale" ]] || continue
                if in_list "$stale" "${ACTIVE_TMP_PATHS[@]:-}"; then
                    say "keeping active xcodebuild path $stale"
                    continue
                fi
                say "removing stale Swift gate residual $stale"
                delete "$stale"
            done
        done
    else
        say "process visibility is unavailable; skipping Swift gate residual cleanup"
    fi
fi

# 3. Xcode DerivedData (keep newest)
DD_ROOT="$HOME/Library/Developer/Xcode/DerivedData"
if [[ -d "$DD_ROOT" ]]; then
    NEWEST_DD="$(ls -dt "$DD_ROOT"/Chainworks_Forge-* 2>/dev/null | head -n 1 || true)"
    for entry in "$DD_ROOT"/Chainworks_Forge-*; do
        [[ -d "$entry" && "$entry" != "$NEWEST_DD" ]] || continue
        say "removing stale Xcode DerivedData $entry"
        delete "$entry"
    done
fi

# 4. --aggressive: incremental + release
if [[ "$AGGRESSIVE" -eq 1 ]]; then
    if is_cargo_running; then
        CARGO_CLEANUP_DEFERRED=1
        say "cargo build/test is running; skipping aggressive target cleanup"
    else
        for rel_msg in \
            "debug/incremental:removing target/debug/incremental (regenerates on next cargo run)" \
            "release:removing target/release (only used by packaging lane / Xcode Release)"; do
            rel="${rel_msg%%:*}"
            msg="${rel_msg#*:}"
            if [[ -d "$TARGET_ROOT/$rel" ]]; then
                say "$msg"
                delete "$TARGET_ROOT/$rel"
            fi
        done
    fi
fi

# 5. Summary
if [[ -d "$TARGET_ROOT" ]]; then echo ""; fi
report_dir_size "$TARGET_ROOT" "control-plane/target final size:"
report_dir_size "$SHARED_CARGO_TARGET_DIR" "shared Cargo target final size:"
report_dir_size "$SHARED_CARGO_TARGET_DIR/worktrees" "per-checkout Cargo targets final size:"
report_dir_size "$TMP_BASE" "chainworks-test-gates final size:"
if [[ -d "$DD_ROOT" ]]; then
    echo "Xcode DerivedData Chainworks_Forge final size:"
    du -sh "$DD_ROOT"/Chainworks_Forge-* 2>/dev/null | tail -n 1 || true
fi

if [[ "$CARGO_CLEANUP_DEFERRED" -eq 1 &&
    "${CHAINWORKS_CACHE_REQUIRE_CARGO_MAINTENANCE:-0}" =~ ^(1|true|TRUE|yes|YES)$ ]]; then
    exit 75
fi
