# P111 R1 final review fixes

Worktree `/Users/user/.codex/worktrees/p111-antigravity/chainworks-forge`, baseline `897dd16b28a6c4971caa8f8dade369584fcc6fe5`. Four files edited. The review coordinator owns candidate commit, publication, and R2.

## Changes and failing regressions

| Finding | Before the fix | Change |
| --- | --- | --- |
| HIGH | An incomplete copy of the selected macOS review at the UX canonical output path made the UX work item `Completed` instead of `Failed`. The test failed at the work-item state assertion with Cargo exit 101. | Check a parseable foreign `agent_id` independently of other schema failures, feeding the existing `ContractInvalid` rejection and supplemental-import suppression. The production fixture adds a sixth case by dropping the required `summary` from the selected macOS review. The genuine UX fixture uses its real `ux_designer` role spelling. |
| MEDIUM | The corrected ownership fixture passed all six scenario assertions and failed specifically when switching the fixture's valid runtime fact to `valid_outputs_from_repair`. Cargo exit 101. | Add that existing settlement value to the valid discovery-readback match. The existing accepted bytes, exact execution, artifact path, digest, and closed generation checks govern reconciliation. The test makes the settlement change in temporary SQLite and checks that mismatched artifact ownership and claim generation still give pending readback. |
| LOW | The fake Cargo harness reproduced exit 0 with absent, ignored, failing-summary, malformed, wrong-name, and duplicate-summary output. A nonzero Cargo process was already surfaced. | The dedicated gate checks the exact named libtest pass and one passing summary with one pass, zero failures, and zero ignored. Bash `pipefail` also propagates Cargo failure. The harness accepts the real output shape and rejects all seven negative cases. |

Files changed from baseline

- `control-plane/crates/engine/src/executor.rs`
- `control-plane/crates/db/src/repos/agent_execution_discovery_diagnostics.rs`
- `control-plane/crates/engine/tests/integration.rs`
- `scripts/test-gate.sh`

Source change size is 72 insertions and 12 deletions. The coordinator committed these files as `c125f8d3144979da9011b7da5fc99ee6bdfe9ee0`. The initial corrected fixture run overflowed the default debug-test thread stack. Its log is `/private/tmp/p111-r1-fixwave-identity-green.log`. The dedicated gate now defaults to the existing repository 8 MiB Rust gate stack convention and honors an explicit caller value. An isolated Cargo stand-in observed 8388608 when the variable was unset and 16777216 when the caller supplied that value.

## Commands and evidence

Run from the worktree root unless the code shows a directory change. The RED runs started from their respective test-only regression states. In the second RED the reviewer identity implementation was already fixed.

```bash
cd control-plane
set -o pipefail
export CHAINWORKS_AUTO_CACHE_CLEANUP=0
export CARGO_TARGET_DIR='/Users/user/Library/Caches/Chainworks Forge/cargo-target/gates/p111-r1-ownership'
../scripts/cargo-managed test --locked --offline -p engine --test integration p111_selected_reviewers_settle_only_their_current_declared_output -- --exact --nocapture 2>&1 | tee /private/tmp/p111-r1-fixwave-identity-red.log
RUST_MIN_STACK=8388608 ../scripts/cargo-managed test --locked --offline -p engine --test integration p111_selected_reviewers_settle_only_their_current_declared_output -- --exact --nocapture 2>&1 | tee /private/tmp/p111-r1-fixwave-repair-red.log
```

The same harness command produced RED before the strict gate edit and GREEN afterward. Captures are `/private/tmp/p111-r1-fixwave-gate-red.log` and `/private/tmp/p111-r1-fixwave-gate-final-green.log`.

```bash
bash /private/tmp/p111-r1-fixwave-gate-harness.sh '/Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/scripts/test-gate.sh'
```

```bash
set -e -o pipefail
export CHAINWORKS_AUTO_CACHE_CLEANUP=0 RUST_MIN_STACK=8388608
export CARGO_TARGET_DIR='/Users/user/Library/Caches/Chainworks Forge/cargo-target/gates/p111-r1-ownership'
export CHAINWORKS_P111_OWNERSHIP_CARGO_TARGET_DIR="$CARGO_TARGET_DIR"
./scripts/test-gate.sh p111-ownership 2>&1 | tee /private/tmp/p111-r1-fixwave-canonical-green.log
cd control-plane
../scripts/cargo-managed test --locked --offline -p engine --test integration p111_ -- --nocapture 2>&1 | tee /private/tmp/p111-r1-fixwave-p111-green.log
../scripts/cargo-managed test --locked --offline -p db -p mcp-server --test proposal_053_discovery_diagnostics --test proposal_058_runtime_facts 2>&1 | tee /private/tmp/p111-r1-fixwave-adjacent-green.log
../scripts/cargo-managed test --locked --offline -p engine --test integration p111_ -- --nocapture --test-threads=1 2>&1 | tee /private/tmp/p111-r1-fixwave-p111-serial-green.log
```

The canonical ownership gate passed the named test in 60.88s with zero failures and zero ignored. The incomplete sibling case had failed UX work, `contract_invalid` discovery, and null UX artifact and accepted-byte digest. The valid current UX row completed. Its repaired fact also reconciled, and the repaired readback flagged both mismatched execution ownership and mismatched claim generation. The six cases and repair readback are in `/private/tmp/p111-r1-fixwave-receipts.json`.

The first adjacent two-fixture invocation ran with default libtest concurrency. The repair-denial fixture passed, while the ownership fixture encountered an initial macOS work item still `Pending` instead of `Completed` and exited 101. This preceded its ownership assertions. The log is `/private/tmp/p111-r1-fixwave-p111-green.log`. The serial invocation exited 0 with both fixtures passed, zero failures, and zero ignored in 78.71s.

The focused adjacent readback command exited 0. DB discovery diagnostics passed 4 of 4, DB runtime facts 11 of 11, and MCP runtime facts/report readback 6 of 6, all with zero failures and ignored tests. The compiler reported two dead-code warnings in `mcp-server/src/tools/reports.rs`.

`git diff --check` and `bash -n scripts/test-gate.sh` passed. The test subprocess is a local ACP fixture with real workflow routing, SQLite, discovery, import, and queue settlement. The repair regression verifies readback of a persisted settlement via a targeted fixture update. Account-backed repair, full workspace tests, Swift, UI, and rollout are outside this worker verification.
