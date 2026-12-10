#!/usr/bin/env bash
# A and B share a DB, source checkout and dependency graph. Only final-target
# code generation changes. The executable path comes from Cargo's artifact.
set -euo pipefail
root="$(cd "$(dirname "$0")/../.." && pwd)"
scratch="$(mktemp -d)"
trap 'rm -rf "$scratch"' EXIT
cd "$root/control-plane"
export CHAINWORKS_DEPLOYMENT_FIXTURE_DB="$scratch/state.sqlite"
for phase in issue replace; do
    setting=yes
    if [[ "$phase" == replace ]]; then setting=no; fi
    "$root/scripts/cargo-managed" rustc --profile test -p db --test review_context_deployment \
        --message-format=json-render-diagnostics -- -C "debug-assertions=$setting" > "$scratch/artifacts"
    executable="$(python3 - "$scratch/artifacts" <<'PY'
import json, sys
with open(sys.argv[1]) as stream:
    artifacts = [json.loads(line) for line in stream if line.startswith('{')]
[path] = [item['executable'] for item in artifacts
          if item.get('target', {}).get('name') == 'review_context_deployment' and item.get('executable')]
print(path)
PY
)"
    CHAINWORKS_DEPLOYMENT_FIXTURE_PHASE="$phase" "$executable" --ignored --nocapture --exact exercise_deployment
    if [[ "$phase" == issue && "$(uname -s)" == Darwin ]]; then
        cp "$executable" "$scratch/packaged"
        /usr/bin/codesign --force --sign - --identifier chainworks.fixture.packaged "$scratch/packaged"
        CHAINWORKS_DEPLOYMENT_FIXTURE_PHASE=packaged "$scratch/packaged" --ignored --nocapture --exact exercise_deployment
    fi
done
