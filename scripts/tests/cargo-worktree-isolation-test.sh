#!/usr/bin/env bash
# Two checkouts must never build into, or clean up, each other's Cargo output.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
SCRATCH="$(cd "$(mktemp -d "${TMPDIR:-/tmp}/chainworks-worktree-isolation.XXXXXX")" && pwd -P)"
trap 'rm -rf "$SCRATCH"' EXIT
mkdir -p "$SCRATCH/home" "$SCRATCH/tmp"

export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$SCRATCH/home" TMPDIR="$SCRATCH/tmp/"
export CHAINWORKS_AUTO_CACHE_CLEANUP=0 CHAINWORKS_CARGO_SCCACHE=off CARGO_NET_OFFLINE=true
unset CHAINWORKS_CARGO_CACHE_REPO_ROOT CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR CHAINWORKS_SHARED_CARGO_TARGET_DIR \
    CHAINWORKS_GATE_CARGO_TARGET_ROOT CHAINWORKS_XCODE_CARGO_TARGET_DIR CHAINWORKS_CARGO_WRAPPER_DIR \
    CHAINWORKS_CARGO_WRAPPER CHAINWORKS_ALLOW_LOCAL_CARGO_TARGET_DIR CHAINWORKS_CACHE_IGNORE_PID RUSTC_WRAPPER
SHARED="$HOME/Library/Caches/Chainworks Forge/cargo-target"

fail() { printf 'cargo worktree isolation: %s\n' "$*" >&2; exit 1; }

for checkout in one two; do
    crate="$SCRATCH/$checkout/repo/control-plane/crates/domain"
    mkdir -p "$crate/src" "$SCRATCH/$checkout/repo/scripts"
    cp "$ROOT_DIR"/scripts/{cargo-cache-env.sh,cargo-managed,with-build-scratch,maybe-clean-build-caches.sh,clean-build-caches.sh} \
        "$SCRATCH/$checkout/repo/scripts/"
    printf '[workspace]\nresolver = "2"\nmembers = ["crates/*"]\n' > "$SCRATCH/$checkout/repo/control-plane/Cargo.toml"
    printf '[package]\nname = "domain"\nversion = "0.1.0"\nedition = "2021"\n' > "$crate/Cargo.toml"
    printf 'fn main() { println!("%s"); }\n' "$checkout" > "$crate/src/main.rs"
done
ONE="$SCRATCH/one/repo"
TWO="$SCRATCH/two/repo"

# Prints the default target and the folder of a named gate target, one per line.
targets() {
    local shell="$1" checkout="$2"
    "$shell" -c 'cd "$1" && source scripts/cargo-cache-env.sh && printf "%s\n" "$CARGO_TARGET_DIR" "$(chainworks_gate_cargo_target_dir target/gate)"' \
        "$shell" "$checkout" 2>/dev/null
}

one="$(targets bash "$ONE")"
two="$(targets bash "$TWO")"
[[ "$(wc -l <<< "$one")" -eq 2 && "$one" == "$SHARED/worktrees/"* ]] || fail "unexpected targets: $one"
[[ -z "$(comm -12 <(sort <<< "$one") <(sort <<< "$two"))" ]] || fail "checkouts share a target: $one / $two"
[[ "$(targets bash "$ONE")" == "$one" ]] || fail "targets are not stable between runs"
if command -v zsh >/dev/null 2>&1; then
    [[ "$(targets zsh "$ONE")" == "$one" ]] || fail "zsh and bash resolve different targets"
fi

# An environment exported by one checkout must not leak into the other.
inherited="$(source "$ONE/scripts/cargo-cache-env.sh" && targets bash "$TWO")"
[[ "$inherited" == "$two" ]] || fail "checkout two inherited targets of checkout one: $inherited"

# The daemon gives every agent the same three roots.
agent_targets() {
    CARGO_TARGET_DIR="$SHARED/agents" CHAINWORKS_SHARED_CARGO_TARGET_DIR="$SHARED/agents" \
        CHAINWORKS_GATE_CARGO_TARGET_ROOT="$SHARED/agents/gates" targets bash "$1"
}
agent_one="$(agent_targets "$ONE")"
[[ "$agent_one" == "$SHARED/agents/worktrees/"* ]] || fail "unexpected agent targets: $agent_one"
[[ -z "$(comm -12 <(sort <<< "$agent_one") <(agent_targets "$TWO" | sort))" ]] || fail "agent checkouts share a target"

# An explicit target outside the shared cache stays under the caller's control.
explicit="$(CHAINWORKS_XCODE_CARGO_TARGET_DIR="$SCRATCH/explicit" targets bash "$ONE" | head -n 1)"
[[ "$explicit" == "$SCRATCH/explicit" ]] || fail "explicit target was replaced by $explicit"

# Sources of the second checkout are older than the first build, so Cargo's
# mtime check alone would call that build fresh.
if command -v cargo >/dev/null 2>&1; then
    for request in "" target/gate; do
        for checkout in one two; do
            built="$(cd "$SCRATCH/$checkout/repo/control-plane" && CARGO_TARGET_DIR="$request" ../scripts/cargo-managed run --quiet -p domain)"
            [[ "$built" == "$checkout" ]] || fail "checkout $checkout ran the build of $built (request '${request}')"
        done
    done
else
    printf 'cargo is unavailable; skipped the two-checkout build\n' >&2
fi

# The wrapper is replaced by rename: a reader keeps the complete old file.
WRAPPER="$HOME/Library/Caches/Chainworks Forge/bin/cargo"
targets bash "$ONE" >/dev/null
before="$(ls -i "$WRAPPER")"
targets bash "$ONE" >/dev/null
[[ -x "$WRAPPER" && "$(ls -i "$WRAPPER")" != "$before" ]] || fail "cargo wrapper was rewritten in place"
[[ "$(ls -A "$(dirname "$WRAPPER")")" == cargo ]] || fail "cargo wrapper left temporary files"

# Cleanup: vanished checkouts go first, then the least recently used folders.
# Folders used by a live process stay.
fill() { # folder, checkout, last use
    mkdir -p "$1/debug" "$1/.users"
    dd if=/dev/zero of="$1/debug/blob" bs=1048576 count=4 2>/dev/null
    printf '%s\n' "$2" > "$1/.checkout"
    touch -t "$3" "$1/.checkout"
}
clean() {
    CHAINWORKS_CACHE_PROCESS_LIST_FILE="$SCRATCH/processes" CHAINWORKS_CARGO_WRAPPER=0 \
        CHAINWORKS_SHARED_CARGO_TARGET_MAX_GB="$1" "$ONE/scripts/clean-build-caches.sh" >/dev/null
}
printf '1 /sbin/launchd\n' > "$SCRATCH/processes"
rm -rf "$SHARED"
fill "$SHARED/worktrees/vanished" "$SCRATCH/removed" 202601050000
fill "$SHARED/agents/worktrees/old" "$TWO" 202601010000
fill "$SHARED/worktrees/active" "$TWO" 202601020000
fill "$SHARED/worktrees/recent" "$TWO" 202601030000
: > "$SHARED/worktrees/active/.users/$$"

clean 1
[[ ! -e "$SHARED/worktrees/vanished" ]] || fail "cleanup kept the folder of a removed checkout"
[[ -d "$SHARED/agents/worktrees/old" && -d "$SHARED/worktrees/recent" ]] || fail "cleanup pruned below the budget"
clean 0.01
[[ ! -e "$SHARED/agents/worktrees/old" ]] || fail "cleanup kept the least recently used folder"
[[ -d "$SHARED/worktrees/recent" ]] || fail "cleanup pruned more than the budget requires"
clean 0
[[ ! -e "$SHARED/worktrees/recent" ]] || fail "cleanup kept an idle folder above the budget"
[[ -f "$SHARED/worktrees/active/debug/blob" ]] || fail "cleanup removed a folder that is in use"
rm "$SHARED/worktrees/active/.users/$$"
clean 0
[[ ! -e "$SHARED/worktrees/active" ]] || fail "cleanup kept a folder after its last user exited"

printf 'cargo worktree isolation tests passed\n'
