#!/usr/bin/env bash
# P042 §7.2 / §7.5 Xcode Run Script phase: builds or copies `control-plane` into
# Contents/MacOS/chainworks-forge-daemon, re-signs for LaunchAgents/SMAppService,
# and stamps GIT_SHA + agents.yaml into the app bundle.

set -euo pipefail

die() {
    local code="$1"
    shift
    echo "error: $*" >&2
    exit "$code"
}

[ -n "${TARGET_BUILD_DIR:-}" ] && [ -n "${EXECUTABLE_FOLDER_PATH:-}" ] || die 64 "this script must run inside an Xcode build phase"
[ -n "${SRCROOT:-}" ] || die 64 "SRCROOT is unset; refusing to guess repo root"

PROFILE="${CONFIGURATION:-Debug}"
case "${PROFILE}" in
    Debug) CARGO_PROFILE_FLAG=""; PROFILE_DIR="debug" ;;
    *)     CARGO_PROFILE_FLAG="--release"; PROFILE_DIR="release" ;;
esac

CONTROL_PLANE_DIR="${SRCROOT}/control-plane"
[ -d "${CONTROL_PLANE_DIR}" ] || die 65 "control-plane directory not found at ${CONTROL_PLANE_DIR}"

PREBUILT_CANDIDATES=()
append_prebuilt_candidate() {
    local candidate="$1" existing
    for existing in "${PREBUILT_CANDIDATES[@]:-}"; do
        [ "${existing}" = "${candidate}" ] && return
    done
    PREBUILT_CANDIDATES+=("${candidate}")
}

if [ -n "${CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON:-}" ]; then
    append_prebuilt_candidate "${CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON}"
fi
if [ -n "${CI_XCODE_CLOUD:-}" ]; then
    for rel in "${PROFILE_DIR}/control-plane" "release/control-plane" "control-plane"; do
        append_prebuilt_candidate "${SRCROOT}/.xcode-cloud/control-plane/${rel}"
    done
fi

SOURCE_BIN=""
for candidate in "${PREBUILT_CANDIDATES[@]:-}"; do
    if [ -n "${candidate}" ] && [ -x "${candidate}" ]; then
        SOURCE_BIN="${candidate}"
        break
    fi
done

for candidate in "$HOME/.cargo/bin" "/opt/homebrew/bin" "/usr/local/bin"; do
    [ -d "$candidate" ] || continue
    PATH="$candidate:$PATH"
done
export PATH

# shellcheck source=scripts/cargo-cache-env.sh
source "${SRCROOT}/scripts/cargo-cache-env.sh"

# Export GIT_SHA before cargo build so Rust option_env!("GIT_SHA") compiles in the literal.
if command -v git >/dev/null 2>&1; then
    GIT_SHA="$(cd "${CONTROL_PLANE_DIR}" && git rev-parse --short HEAD 2>/dev/null || true)"
fi
export GIT_SHA="${GIT_SHA:-dev}"

echo "embed-control-plane-daemon: profile=${PROFILE}"
echo "                           source=${CONTROL_PLANE_DIR}"
echo "                           target=${CARGO_TARGET_DIR}"
echo "                           GIT_SHA=${GIT_SHA}"

if [ -n "${SOURCE_BIN}" ]; then
    echo "embed-control-plane-daemon: using prebuilt daemon ${SOURCE_BIN}"
else
    if ! command -v cargo >/dev/null 2>&1; then
        echo "error: cargo not found on PATH ($PATH)" >&2
        echo "       no prebuilt daemon was found in:" >&2
        if [ "${#PREBUILT_CANDIDATES[@]}" -gt 0 ]; then
            for candidate in "${PREBUILT_CANDIDATES[@]}"; do echo "         - ${candidate}" >&2; done
        else
            echo "         - none configured for this local build" >&2
        fi
        echo "       Xcode Cloud should run ci_scripts/ci_post_clone.sh before xcodebuild" >&2
        echo "       local builds need Rust installed via https://rustup.rs" >&2
        exit 127
    fi
    (
        cd "${CONTROL_PLANE_DIR}"
        chainworks_start_sccache_server
        # shellcheck disable=SC2086
        cargo build ${CARGO_PROFILE_FLAG} --bin control-plane
    )
    SOURCE_BIN="${CARGO_TARGET_DIR}/${PROFILE_DIR}/control-plane"
fi
[ -x "${SOURCE_BIN}" ] || die 65 "expected daemon binary not found at ${SOURCE_BIN}"

DEST_DIR="${TARGET_BUILD_DIR}/${EXECUTABLE_FOLDER_PATH}"
DEST_BIN="${DEST_DIR}/chainworks-forge-daemon"
mkdir -p "${DEST_DIR}"
cp "${SOURCE_BIN}" "${DEST_BIN}"
chmod +x "${DEST_BIN}"

# Re-sign Contents/MacOS auxiliary daemon with the app's identity for SMAppService LWCR.
if [ -n "${EXPANDED_CODE_SIGN_IDENTITY:-}" ] && [ "${EXPANDED_CODE_SIGN_IDENTITY}" != "-" ]; then
    CODESIGN_ARGS=(--force --sign "${EXPANDED_CODE_SIGN_IDENTITY}" --timestamp=none --generate-entitlement-der)
    [ "${ENABLE_HARDENED_RUNTIME:-NO}" = "YES" ] && CODESIGN_ARGS+=(--options=runtime)
    echo "embed-control-plane-daemon: signing with ${EXPANDED_CODE_SIGN_IDENTITY_NAME:-identity}"
    /usr/bin/codesign "${CODESIGN_ARGS[@]}" "${DEST_BIN}"
else
    echo "embed-control-plane-daemon: no code-sign identity (ad-hoc signature kept)"
fi

echo "embed-control-plane-daemon: bundled daemon sha ${GIT_SHA}"

BUNDLED_SHA_RESOURCE_DIR="${TARGET_BUILD_DIR}/${UNLOCALIZED_RESOURCES_FOLDER_PATH:-${CONTENTS_FOLDER_PATH:-Contents}/Resources}"
mkdir -p "${BUNDLED_SHA_RESOURCE_DIR}"
/bin/bash "${SRCROOT}/scripts/review-storage-embed-postgresql.sh" \
    "${BUNDLED_SHA_RESOURCE_DIR}/ForgePostgreSQL" "${EXPANDED_CODE_SIGN_IDENTITY:--}"
printf '%s\n' "${GIT_SHA}" > "${BUNDLED_SHA_RESOURCE_DIR}/bundled-daemon-build-sha.txt"

BUNDLED_AGENT_CATALOG="${SRCROOT}/examples/agents/agents.yaml"
[ -f "${BUNDLED_AGENT_CATALOG}" ] || die 65 "packaged daemon agent catalog missing at ${BUNDLED_AGENT_CATALOG}"
cp "${BUNDLED_AGENT_CATALOG}" "${BUNDLED_SHA_RESOURCE_DIR}/agents.yaml"

BUNDLED_LAUNCH_AGENT_PLIST="${TARGET_BUILD_DIR}/${CONTENTS_FOLDER_PATH:-Contents}/Library/LaunchAgents/com.chainworks.forge.daemon.plist"
if [ -f "${BUNDLED_LAUNCH_AGENT_PLIST}" ]; then
    pb() { /usr/libexec/PlistBuddy -c "$1" "${BUNDLED_LAUNCH_AGENT_PLIST}"; }
    pb 'Print :EnvironmentVariables' >/dev/null 2>&1 || pb 'Add :EnvironmentVariables dict'
    if pb 'Print :EnvironmentVariables:GIT_SHA' >/dev/null 2>&1; then
        pb "Set :EnvironmentVariables:GIT_SHA ${GIT_SHA}"
    else
        pb "Add :EnvironmentVariables:GIT_SHA string ${GIT_SHA}"
    fi
else
    echo "warning: embedded LaunchAgent plist not found at ${BUNDLED_LAUNCH_AGENT_PLIST}; GIT_SHA will not be stamped into launchd environment" >&2
fi

echo "embed-control-plane-daemon: ok → ${DEST_BIN}"
