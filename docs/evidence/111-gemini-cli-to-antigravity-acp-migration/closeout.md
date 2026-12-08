# Provider replacement closeout

**Decision: CLOSED WITH RETAINED HISTORY.** This historical record closes the documentation for P111. The implemented system is described by the reference owners below. It does not use this record or retired proposal files as a runtime contract.

## Readiness and retained history

The final implementation audit R3 reports **Implemented / Ready** on `31682cc851848f0d1669b72db449d62e01dab574`, with runtime source `2291f08cab669370ccf678660a3b9a91fefacf13`: 47 implemented requirements and three explicit exclusions. Blocking findings from R1 and R2 are closed. UI-002 remains an optional wording note. Current gate, installed-build and preservation proof is indexed in the [correction closure](r2-correction-closure.md); earlier receipts remain unchanged.

Exact R1, R2 and R3 reports are retained in Git revision `92b50b3cc0a52dc211f6f73e3ba1282c2ec97274`. The report paths at that revision are `docs/proposals/111-gemini-cli-to-antigravity-acp-migration_IMPLEMENTATION_AUDIT_R1.md`, `_R2.md` and `_R3.md` with the same full stem. Retrieve the final report with:

```bash
git show 92b50b3cc0a52dc211f6f73e3ba1282c2ec97274:docs/proposals/111-gemini-cli-to-antigravity-acp-migration_IMPLEMENTATION_AUDIT_R3.md
```

The R3 SHA-256 is `3d4517816f92b6906a63a7a7befc8f84b6581e5b3c149b5a8b04209b223f1182`. The proposal and two proposal-review files were already retired at `fc296db96`; their accepted specification is available at `46cc685bd:docs/proposals/111-gemini-cli-to-antigravity-acp-migration.md`. This closeout removes the three report files from the active proposal tree after verifying their Git blobs against the original bytes.

## Canonical documentation owners

| Behavior | Owner |
|---|---|
| Supported families, account setup, installation diagnostics and settings migration | [Provider platform](../../reference/provider-platform.md) |
| agy launch, account guards, configuration sequence and capacity | [ACP runtime](../../reference/acp-runtime-transport.md#antigravity-account-and-launch) |
| Current model/effort assignments, terminal escalation and frozen history | [Provider binding truth](../../reference/provider-binding-truth.md) |
| Review attribution, accepted artifact ownership and settled readback | [Artifact discovery and settlement](../../reference/artifact-discovery-and-settlement-optimization.md#per-execution-proposal-reviews) |
| Unknown/raw repair families and forward persistence migration | [Output contracts and recovery](../../reference/output-contracts-failure-evidence-and-recovery.md#p079-graphql-and-mcp-readback) |
| Local and remote proof commands | [Test gates](../../reference/test-gates.md) |

The docs index, reference index and current-system baseline point to these owners. Root README setup/provider links were checked and already matched them. P112 now refers directly to the implemented ACP and frozen MCP contracts; its deferred permissions work remains independent. Historical implementation plans point to this record and the stable owners.

## Retained aliases and proof assets

`p111-catalog`, `p111-settings`, `p111-swift`, `p111-ownership` and `p111-ui` are retained historical gate aliases. The gate reference documents their current behavior. Migration `103_p111_antigravity_repair_family.sql`, named Rust/Swift tests, the captured historical-repair SQL fixture and all evidence manifests remain implementation/proof assets. They are not retirement candidates.

The original dirty checkout remains a preserved source copy; no unrelated file, staged change, DB, runtime state or worktree is changed by this closeout. The closeout target is `codex/p111-antigravity`. No source, tests, schemas, configuration, migrations or scripts change, and no integration into another branch or external publication occurs.

## Documentation verification

The approved remote Mac passed `./scripts/test-gate.sh guardrails` on the exact closeout documentation commit `301278c014b15ca309d4fd56d6af171a6d52de93`. The local attempt refused to start because the installed GUI was open; no application shutdown or gate override was used. The remote proof used a temporary clean checkout, then removed only that owned checkout and transfer bundle. The existing remote checkout remained clean on its original revision. [Gate receipt](closeout/guardrails.json) · [Gate log](closeout/guardrails.log)

All 271 local link targets in changed/new documentation resolved. The bundled global link helper reported the same 40 findings before and after closeout, confined to three unrelated documents; it is not claimed globally clean. The documentation sweep's remaining P111 matches were reviewed as immutable evidence, explicitly historical plans, documented gate aliases, and implementation/test/fixture identifiers. No active proposal artifact or downstream dependency remains in the closeout target. Frozen planned-binding terminology still describes current request intent.

The original dirty checkout, all 48 prior manifest entries and the runtime/source/test/configuration tree remain unchanged. The final documentation review and `git diff --check` pass. Full builds and UI suites were already accepted by R3 and were not rerun for these documentation edits. [Verification receipt](closeout/verification.json) · [Proof hashes](closeout/SHA256SUMS)
