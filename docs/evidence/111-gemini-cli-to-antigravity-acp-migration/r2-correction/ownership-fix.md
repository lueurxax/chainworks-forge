# P111 REL-002 correction

Baseline `16aaf4ee7a7613293601cdb9b1591869b28bd97c` in the `codex/p111-antigravity` worktree. The independent R2 report identified the status-dependent identity check and the queue completion path. This follow-up exercised that path before changing the executor.

The seventh test case starts the routed macOS reviewer, copies its published review to the UX canonical output during the UX turn, and removes only `agent_id`. With the test change alone, the strict gate exited 1 in 47.28s. The named test failed because `unidentified_sibling_at_ux_path` settled the UX work item as `Completed` instead of `Failed`. The first four fixture cases reached their expected receipts before the failure. [Failing log](ownership-red.log).

The executor now checks whether review bytes were captured when the JSON string identity is unavailable. Captured bytes without a matching string `agent_id` enter the established `ContractInvalid` rejection path. An absent capture keeps its discovery decision, including missing and stale outcomes. The integration case checks the dropped field, the retained sibling summary, and the digest of the candidate. It also checks failed UX work, failed agent execution, invalid settlement, no accepted payload reference or digest, and no UX artifact, including supplemental discovery.

Modified files

- `control-plane/crates/engine/src/executor.rs`
- `control-plane/crates/engine/tests/integration.rs`

Both strict gate runs used this command from the worktree root. The fixture supplies its own thread stack.

```bash
set -o pipefail
export CHAINWORKS_AUTO_CACHE_CLEANUP=0
export CHAINWORKS_P111_OWNERSHIP_CARGO_TARGET_DIR='/Users/user/Library/Caches/Chainworks Forge/cargo-target/gates/p111-r1-ownership'
env -u RUST_MIN_STACK ./scripts/test-gate.sh p111-ownership 2>&1 | tee /private/tmp/p111-r2-rel002-red.log
env -u RUST_MIN_STACK ./scripts/test-gate.sh p111-ownership 2>&1 | tee /private/tmp/p111-r2-rel002-green.log
```

The test substitutes a local ACP child for the provider turn. Production routing, artifact discovery, import, persistence, runtime facts, readback, and queue settlement execute against fixture SQLite and a temporary workspace.

The fixed run exited 0 in 66.75s with exactly one named test passed, zero failed, and zero ignored. The seventh case recorded `contract_invalid`, `rejected`, failed work, and `invalid_required_outputs`, with null accepted digest and null UX artifact. The other six cases matched their previous dispositions. Current UX still settled and the repaired readback reconciled against the exact attempt. Both mismatched owner and mismatched claim-generation assertions passed. The [parsed fixture receipt](ownership-receipts.json) and [passing log](ownership-green.log) are retained here. Patch whitespace validation passed.
