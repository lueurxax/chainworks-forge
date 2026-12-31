#!/usr/bin/env bash
# Shared Cargo cache policy for Chainworks Forge build scripts.
#
# Source this file from scripts that invoke Cargo from Xcode, test gates,
# or agent worktrees. It keeps Rust build products under one bounded cache
# root, in a separate folder for each checkout, and enables sccache when it is
# installed without making it a hard dependency.
#
# Checkouts must not share a target folder. Cargo names workspace crates by
# their path inside the workspace and compares file times, so it accepts
# another checkout's build of the same crate as fresh.

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    echo "error: scripts/cargo-cache-env.sh must be sourced, not executed" >&2
    exit 64
fi

# Always this file's checkout: an inherited root may belong to another one.
# zsh has no BASH_SOURCE and names the sourced file in $0.
chainworks_cargo_cache_repo_root="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")/.." && pwd)"
export CHAINWORKS_CARGO_CACHE_REPO_ROOT="$chainworks_cargo_cache_repo_root"

chainworks_default_cargo_target_dir() {
    if [[ -n "${HOME:-}" ]]; then
        printf '%s\n' "${HOME}/Library/Caches/Chainworks Forge/cargo-target"
    else
        printf '%s\n' "${chainworks_cargo_cache_repo_root}/control-plane/target/xcode-shared"
    fi
}

chainworks_worktree_cargo_target_dir() {
    local root digest name
    root="$(cd "${chainworks_cargo_cache_repo_root}" && pwd -P)"
    digest="$(printf '%s' "${root}" | { shasum -a 256 || sha256sum || cksum; } 2>/dev/null | tr -cd '[:alnum:]' | cut -c1-12)"
    name="$(basename "${root}" | LC_ALL=C tr -c 'A-Za-z0-9._\n-' '-' | cut -c1-40)"
    printf '%s/worktrees/%s-%s\n' "${CHAINWORKS_SHARED_CARGO_TARGET_DIR%/}" "${name}" "${digest}"
}

# Tells clean-build-caches.sh which checkout owns the folder, when it was last
# used and which processes still use it. An interactive shell is not recorded:
# it would hold the folder for as long as the terminal stays open.
chainworks_claim_worktree_cargo_target_dir() {
    local dir="$1"
    mkdir -p "${dir}/.users" 2>/dev/null || return 0
    [[ -s "${dir}/.checkout" ]] || (cd "${chainworks_cargo_cache_repo_root}" && pwd -P) > "${dir}/.checkout"
    touch "${dir}/.checkout"
    [[ $- == *i* ]] || : > "${dir}/.users/$$"
}

chainworks_default_sccache_dir() {
    if [[ -n "${HOME:-}" ]]; then
        printf '%s\n' "${HOME}/Library/Caches/Chainworks Forge/sccache"
    else
        printf '%s\n' "${chainworks_cargo_cache_repo_root}/control-plane/target/sccache"
    fi
}

chainworks_default_cargo_wrapper_dir() {
    if [[ -n "${HOME:-}" ]]; then
        printf '%s\n' "${HOME}/Library/Caches/Chainworks Forge/bin"
    else
        printf '%s\n' "${chainworks_cargo_cache_repo_root}/control-plane/target/bin"
    fi
}

chainworks_path_has_dir() {
    local needle="$1"
    local part
    IFS=':' read -r -a _chainworks_path_parts <<< "${PATH:-}"
    for part in "${_chainworks_path_parts[@]:-}"; do
        if [[ "$part" == "$needle" ]]; then
            unset _chainworks_path_parts
            return 0
        fi
    done
    unset _chainworks_path_parts
    return 1
}

chainworks_find_real_cargo() {
    local explicit="${CHAINWORKS_REAL_CARGO:-}"
    local wrapper_dir="${CHAINWORKS_CARGO_WRAPPER_DIR:-$(chainworks_default_cargo_wrapper_dir)}"
    local wrapper_path="${wrapper_dir%/}/cargo"
    if [[ -n "$explicit" && -x "$explicit" && "$explicit" != "$wrapper_path" ]]; then
        printf '%s\n' "$explicit"
        return 0
    fi

    local part candidate
    IFS=':' read -r -a _chainworks_path_parts <<< "${PATH:-}"
    for part in "${_chainworks_path_parts[@]:-}"; do
        [[ -n "$part" ]] || continue
        if [[ "$part" == "$wrapper_dir" ]]; then
            continue
        fi
        candidate="${part%/}/cargo"
        if [[ -x "$candidate" ]]; then
            printf '%s\n' "$candidate"
            unset _chainworks_path_parts
            return 0
        fi
    done
    unset _chainworks_path_parts

    command -v cargo 2>/dev/null || true
}

chainworks_effective_sccache_dir() {
    local candidate="${SCCACHE_DIR:-$(chainworks_default_sccache_dir)}"
    if [[ -n "${SCCACHE_DIR:-}" ]]; then
        printf '%s\n' "${candidate}"
        return 0
    fi

    # sccache uses a Unix socket under SCCACHE_DIR. Provider runtimes can set a
    # long isolated HOME path, and macOS rejects socket paths near SUN_LEN.
    local socket_path="${candidate%/}/sccache.sock"
    if (( ${#socket_path} < 100 )); then
        printf '%s\n' "${candidate}"
        return 0
    fi

    local uid
    uid="$(id -u 2>/dev/null || printf 'unknown')"
    printf '/tmp/chainworks-sccache-%s\n' "${uid}"
}

chainworks_sccache_compiler_path() {
    local sysroot
    sysroot="$(rustc --print sysroot 2>/dev/null || true)"
    if [[ -n "${sysroot}" && -x "${sysroot}/bin/rustc" ]]; then
        printf '%s\n' "${sysroot}/bin/rustc"
        return 0
    fi
    command -v rustc 2>/dev/null || true
}

chainworks_sccache_can_wrap_rustc() {
    local compiler_path
    compiler_path="$(chainworks_sccache_compiler_path)"
    if [[ -z "${compiler_path}" ]]; then
        return 1
    fi

    # sccache on macOS also rejects very long compiler paths before Cargo can
    # run tests. Provider-local rustup toolchains live under long temp roots, so
    # auto mode must fail open to plain rustc instead of failing the gate.
    (( ${#compiler_path} < 100 ))
}

# Call this right before Cargo: the server stops when idle. Without a server the
# first compile starts one from the job's TMPDIR. That path is too long for the
# server's socket, and Cargo keeps the error in its target folder. The server also
# keeps its TMPDIR for all later builds, so it must not be a folder of one job.
chainworks_start_sccache_server() {
    # A qualification run fails if a process it started outlives it.
    if [[ "${RUSTC_WRAPPER:-}" == */sccache && -z "${CHAINWORKS_QUALIFICATION_SESSION_REGISTRIES:-}" ]]; then
        TMPDIR=/tmp "${RUSTC_WRAPPER}" --start-server >/dev/null 2>&1 || true
    fi
}

chainworks_gate_cargo_target_root() {
    printf '%s\n' "${CHAINWORKS_GATE_CARGO_TARGET_ROOT:-$(chainworks_worktree_cargo_target_dir)/gates}"
}

chainworks_gate_cargo_target_dir() {
    local requested="${1:-}"
    if [[ -z "${requested}" ]]; then
        chainworks_worktree_cargo_target_dir
        return 0
    fi
    if [[ "${CHAINWORKS_ALLOW_LOCAL_CARGO_TARGET_DIR:-0}" =~ ^(1|true|TRUE|yes|YES)$ ]]; then
        printf '%s\n' "${requested}"
        return 0
    fi

    local suffix=""
    case "${requested}" in
        target)
            suffix="default"
            ;;
        target/*)
            suffix="${requested#target/}"
            ;;
        control-plane/target)
            suffix="default"
            ;;
        control-plane/target/*)
            suffix="${requested#control-plane/target/}"
            ;;
        */control-plane/target)
            suffix="default"
            ;;
        */control-plane/target/*)
            suffix="${requested#*/control-plane/target/}"
            ;;
        *)
            printf '%s\n' "${requested}"
            return 0
            ;;
    esac

    if [[ -z "${suffix}" || "${suffix}" == "." ]]; then
        suffix="default"
    fi

    local safe_suffix
    safe_suffix="$(printf '%s' "${suffix}" | sed -E 's#[/[:space:]]+#-#g; s#[^A-Za-z0-9._-]#_#g; s#^[-.]+##; s#[-.]+$##')"
    if [[ -z "${safe_suffix}" ]]; then
        safe_suffix="default"
    fi
    printf '%s/%s\n' "$(chainworks_gate_cargo_target_root)" "${safe_suffix}"
}

chainworks_install_cargo_wrapper() {
    if [[ "${CHAINWORKS_CARGO_WRAPPER:-1}" =~ ^(0|false|FALSE|off|OFF|no|NO)$ ]]; then
        return 0
    fi

    local real_cargo
    real_cargo="$(chainworks_find_real_cargo)"
    if [[ -z "$real_cargo" || ! -x "$real_cargo" ]]; then
        return 0
    fi

    export CHAINWORKS_REAL_CARGO="$real_cargo"
    export CHAINWORKS_CARGO_WRAPPER_DIR="${CHAINWORKS_CARGO_WRAPPER_DIR:-$(chainworks_default_cargo_wrapper_dir)}"
    mkdir -p "$CHAINWORKS_CARGO_WRAPPER_DIR" 2>/dev/null || return 0

    # Other processes run this file while it is replaced: write a complete copy
    # next to it and rename.
    local wrapper_path="${CHAINWORKS_CARGO_WRAPPER_DIR%/}/cargo" wrapper_tmp
    wrapper_tmp="$(mktemp "${CHAINWORKS_CARGO_WRAPPER_DIR%/}/.cargo.XXXXXX" 2>/dev/null)" || return 0
    cat > "$wrapper_tmp" <<'CHAINWORKS_CARGO_WRAPPER'
#!/usr/bin/env bash
set -euo pipefail

real_cargo="${CHAINWORKS_REAL_CARGO:-}"
if [[ -z "$real_cargo" || ! -x "$real_cargo" ]]; then
  echo "chainworks cargo wrapper: CHAINWORKS_REAL_CARGO is not executable" >&2
  exit 127
fi

cleanup_script="${CHAINWORKS_CARGO_CACHE_REPO_ROOT:-}/scripts/maybe-clean-build-caches.sh"
if [[ -x "$cleanup_script" ]]; then
  CHAINWORKS_CACHE_IGNORE_PID=$$ "$cleanup_script"
fi

if [[ ! "${CHAINWORKS_ALLOW_LOCAL_CARGO_TARGET_DIR:-0}" =~ ^(1|true|TRUE|yes|YES)$ ]]; then
  requested="${CARGO_TARGET_DIR:-}"
  suffix=""
  case "$requested" in
    target)
      suffix="default"
      ;;
    target/*)
      suffix="${requested#target/}"
      ;;
    control-plane/target)
      suffix="default"
      ;;
    control-plane/target/*)
      suffix="${requested#control-plane/target/}"
      ;;
    */control-plane/target)
      suffix="default"
      ;;
    */control-plane/target/*)
      suffix="${requested#*/control-plane/target/}"
      ;;
  esac

  if [[ -n "$suffix" ]]; then
    if [[ -z "$suffix" || "$suffix" == "." ]]; then
      suffix="default"
    fi
    safe_suffix="$(printf '%s' "$suffix" | sed -E 's#[/[:space:]]+#-#g; s#[^A-Za-z0-9._-]#_#g; s#^[-.]+##; s#[-.]+$##')"
    if [[ -z "$safe_suffix" ]]; then
      safe_suffix="default"
    fi
    gate_root="${CHAINWORKS_GATE_CARGO_TARGET_ROOT:-${CHAINWORKS_SHARED_CARGO_TARGET_DIR:-}/gates}"
    if [[ "$gate_root" == "/gates" || -z "$gate_root" ]]; then
      gate_root="${HOME:-/tmp}/Library/Caches/Chainworks Forge/cargo-target/gates"
    fi
    export CARGO_TARGET_DIR="${gate_root}/${safe_suffix}"
    mkdir -p "$CARGO_TARGET_DIR"
  fi
fi

exec "$real_cargo" "$@"
CHAINWORKS_CARGO_WRAPPER
    if ! chmod 755 "$wrapper_tmp" || ! mv -f "$wrapper_tmp" "$wrapper_path"; then
        rm -f "$wrapper_tmp"
        return 0
    fi

    if ! chainworks_path_has_dir "$CHAINWORKS_CARGO_WRAPPER_DIR"; then
        export PATH="${CHAINWORKS_CARGO_WRAPPER_DIR}:${PATH:-}"
    fi
}

# CHAINWORKS_SHARED_CARGO_TARGET_DIR is the cache root shared by all checkouts.
# Nothing is built in the root itself. A local target remains available as an
# explicit escape hatch for one-off diagnosis.
_chainworks_effective_root="${SRCROOT:-${chainworks_cargo_cache_repo_root}}"
_chainworks_is_worktree=0
if [[ "${_chainworks_effective_root}" == *"/.chainworks/worktrees/"* ]]; then
    _chainworks_is_worktree=1
fi
_chainworks_shared_root_given="${CHAINWORKS_SHARED_CARGO_TARGET_DIR:-}"
export CHAINWORKS_SHARED_CARGO_TARGET_DIR="${CHAINWORKS_SHARED_CARGO_TARGET_DIR:-$(chainworks_default_cargo_target_dir)}"
_chainworks_worktree_target="$(chainworks_worktree_cargo_target_dir)"

if [[ -n "${CHAINWORKS_XCODE_CARGO_TARGET_DIR:-}" ]]; then
    export CARGO_TARGET_DIR="${CHAINWORKS_XCODE_CARGO_TARGET_DIR}"
elif [[ -n "${_chainworks_shared_root_given}" ]]; then
    export CARGO_TARGET_DIR="${_chainworks_worktree_target}"
elif [[ "${_chainworks_is_worktree}" == "1" && "${CHAINWORKS_WORKTREE_LOCAL_CARGO_TARGET:-0}" =~ ^(1|true|TRUE|yes|YES)$ ]]; then
    # Escape hatch only. This is intentionally not the default because the
    # bounded cleanup of the shared root does not reach it.
    export CARGO_TARGET_DIR="${_chainworks_effective_root}/control-plane/target/xcode-local"
elif [[ -z "${CARGO_TARGET_DIR:-}" ]]; then
    export CARGO_TARGET_DIR="${_chainworks_worktree_target}"
fi

# A gate root inside the shared root comes from the daemon or from another
# checkout's environment. Only a root outside it is a caller's own choice.
case "${CHAINWORKS_GATE_CARGO_TARGET_ROOT:-}" in
    ""|"${CHAINWORKS_SHARED_CARGO_TARGET_DIR%/}"/*)
        export CHAINWORKS_GATE_CARGO_TARGET_ROOT="${_chainworks_worktree_target}/gates"
        ;;
esac
chainworks_claim_worktree_cargo_target_dir "${_chainworks_worktree_target}" || true
unset _chainworks_shared_root_given _chainworks_worktree_target
export CARGO_INCREMENTAL="${CHAINWORKS_CARGO_INCREMENTAL:-${CARGO_INCREMENTAL:-0}}"
mkdir -p "${CARGO_TARGET_DIR}"

_chainworks_sccache_mode="${CHAINWORKS_CARGO_SCCACHE:-auto}"
case "${_chainworks_sccache_mode}" in
    0|false|FALSE|off|OFF|no|NO)
        ;;
    *)
        if [[ -z "${RUSTC_WRAPPER:-}" ]] && command -v sccache >/dev/null 2>&1; then
            if [[ ! "${_chainworks_sccache_mode}" =~ ^(auto|AUTO)?$ ]] || chainworks_sccache_can_wrap_rustc; then
                export SCCACHE_DIR="$(chainworks_effective_sccache_dir)"
                export SCCACHE_CACHE_SIZE="${SCCACHE_CACHE_SIZE:-20G}"
                mkdir -p "${SCCACHE_DIR}"
                export RUSTC_WRAPPER="$(command -v sccache)"
            fi
        fi
        ;;
esac
unset _chainworks_sccache_mode

chainworks_install_cargo_wrapper
