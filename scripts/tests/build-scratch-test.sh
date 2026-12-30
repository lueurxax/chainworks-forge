#!/usr/bin/env bash
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
scratch="$(mktemp -d "${TMPDIR:-/tmp}/cw-scratch-test.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT
mkdir -p "$scratch/tmp"
export TMPDIR="$scratch/tmp"
export CHAINWORKS_GATE_REPORT_ROOT="$scratch/gate-reports"

set +e
"$root/scripts/test-gate.sh" coverage "$scratch/coverage reports" -- bash -c '
    mkdir -p "$CARGO_TARGET_DIR/debug"
    printf "test binary\n" > "$CARGO_TARGET_DIR/debug/fixture"
    test "$CARGO_TARGET_DIR" = "$CHAINWORKS_XCODE_CARGO_TARGET_DIR"
    test "$CARGO_TARGET_DIR" = "$CARGO_LLVM_COV_TARGET_DIR"
    test -r "$CARGO_TARGET_DIR/debug/fixture"
    cp "$CARGO_TARGET_DIR/debug/fixture" "$CHAINWORKS_REPORT_DIR/coverage.txt"
    printf "%s\n" "$CHAINWORKS_RUN_SCRATCH" > "$CHAINWORKS_REPORT_DIR/scratch.path"
    exit 29
'
status=$?
set -e
[[ "$status" == 29 ]]
grep -qx 'test binary' "$scratch/coverage reports/coverage.txt"
[[ ! -e "$(cat "$scratch/coverage reports/scratch.path")" ]]

"$root/scripts/with-build-scratch" gate -- bash -c '
    mkdir -p "$CHAINWORKS_GATE_SCRATCH/build"
    printf "%s\n" "$CHAINWORKS_GATE_SCRATCH" > "$CHAINWORKS_GATE_REPORT_DIR/gate.log"
    touch "$CHAINWORKS_GATE_SCRATCH/build/object"
'
gate_log="$(find "$CHAINWORKS_GATE_REPORT_ROOT" -name gate.log -print)"
[[ -f "$gate_log" && ! -e "$(cat "$gate_log")" ]]
[[ -z "$(ls -A "$TMPDIR")" ]]

mkdir -p "$scratch/bin"
cat > "$scratch/bin/xcodebuild" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
while (($#)); do
    case "$1" in
        -derivedDataPath)
            mkdir -p "$2"
            printf '%s\n' "$2" > "$CHAINWORKS_GATE_REPORT_DIR/derived.path"
            touch "$2/compiler-object"
            shift 2
            ;;
        -resultBundlePath) mkdir -p "$2"; shift 2 ;;
        *) shift ;;
    esac
done
exit 65
EOF
chmod +x "$scratch/bin/xcodebuild"
set +e
PATH="$scratch/bin:$PATH" CHAINWORKS_AUTO_CACHE_CLEANUP=0 \
    CHAINWORKS_SHARED_CARGO_TARGET_DIR="$scratch/shared" \
    "$root/scripts/test-gate.sh" proposal-042-swift >/dev/null
gate_status=$?
set -e
[[ "$gate_status" == 65 ]]
derived_path="$(find "$CHAINWORKS_GATE_REPORT_ROOT" -name derived.path -print)"
[[ -f "$derived_path" && ! -e "$(cat "$derived_path")" ]]
[[ -n "$(find "$CHAINWORKS_GATE_REPORT_ROOT" -name '*.xcresult' -print)" ]]
[[ -z "$(ls -A "$TMPDIR")" ]]

"$root/scripts/test-gate.sh" coverage "$scratch/parallel-a" -- bash -ec '
    touch "$CHAINWORKS_RUN_SCRATCH/first"
    touch "$CHAINWORKS_REPORT_DIR/ready"
    until [[ -e "$1/finished" ]]; do sleep 0.02; done
    test -f "$CHAINWORKS_RUN_SCRATCH/first"
' bash "$scratch/parallel-b" &
first_pid=$!
for attempt in {1..100}; do
    [[ -e "$scratch/parallel-a/ready" ]] && break
    sleep 0.02
done
[[ -e "$scratch/parallel-a/ready" ]]
"$root/scripts/test-gate.sh" coverage "$scratch/parallel-b" -- bash -ec '
    touch "$CHAINWORKS_RUN_SCRATCH/second"
    touch "$CHAINWORKS_REPORT_DIR/finished"
'
wait "$first_pid"
[[ -z "$(ls -A "$TMPDIR")" ]]

# The sccache server serves every build on the machine and outlives this job, so it
# must not keep the job's TMPDIR. Like the real one, the fake server is started by
# the first compile that finds none. It stops after each Cargo call, as when idle.
export SERVER_RUNNING="$scratch/server-running" SERVER_STARTS="$scratch/server-starts"
cat > "$scratch/bin/sccache" <<'EOF'
#!/usr/bin/env bash
[[ -e "$SERVER_RUNNING" ]] && exit 2
touch "$SERVER_RUNNING"
printf '%s\n' "$TMPDIR" >> "$SERVER_STARTS"
EOF
cat > "$scratch/bin/cargo" <<'EOF'
#!/usr/bin/env bash
"$RUSTC_WRAPPER" rustc -vV || true
rm -f "$SERVER_RUNNING"
EOF
chmod +x "$scratch/bin/sccache" "$scratch/bin/cargo"
with_fake_sccache() {
    env -u CHAINWORKS_QUALIFICATION_SESSION_REGISTRIES PATH="$scratch/bin:$PATH" RUSTC_WRAPPER="$scratch/bin/sccache" \
        CHAINWORKS_CARGO_WRAPPER=0 CHAINWORKS_AUTO_CACHE_CLEANUP=0 CHAINWORKS_SHARED_CARGO_TARGET_DIR="$scratch/shared" "$@"
}
expect_server_starts() { # job, number of Cargo calls
    local expected
    expected="$(for ((i = 0; i < $2; i++)); do echo /tmp; done)"
    if [[ "$(cat "$SERVER_STARTS" 2>/dev/null)" != "$expected" ]]; then
        printf '%s started the sccache server with these temporary folders:\n%s\n' "$1" "$(cat "$SERVER_STARTS")" >&2
        exit 1
    fi
    rm -f "$SERVER_STARTS"
}

with_fake_sccache "$root/scripts/cargo-managed" build
expect_server_starts cargo-managed 1
with_fake_sccache "$root/scripts/test-gate.sh" xcode-headless-catalog >/dev/null
expect_server_starts "a gate" 3
set +e
# The daemon build puts the usual tool folders first in PATH. The Cargo wrapper still leads to the fake.
with_fake_sccache env -u CI_XCODE_CLOUD -u CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON CHAINWORKS_CARGO_WRAPPER=1 \
    CHAINWORKS_CARGO_WRAPPER_DIR="$scratch/wrapper" CHAINWORKS_REAL_CARGO="$scratch/bin/cargo" SRCROOT="$root" TARGET_BUILD_DIR="$scratch/app" EXECUTABLE_FOLDER_PATH=MacOS "$root/scripts/embed-control-plane-daemon.sh" >/dev/null 2>&1
embed_status=$?
set -e
[[ "$embed_status" == 65 ]]
expect_server_starts "the daemon build" 1
# A qualification run fails when a process that it started is still alive at the end.
with_fake_sccache env CHAINWORKS_QUALIFICATION_SESSION_REGISTRIES='[]' bash -c \
    'source "$1/scripts/cargo-cache-env.sh" && chainworks_start_sccache_server' bash "$root"
expect_server_starts "a qualification run" 0

printf 'build scratch tests passed\n'
