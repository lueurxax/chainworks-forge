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

printf 'build scratch tests passed\n'
