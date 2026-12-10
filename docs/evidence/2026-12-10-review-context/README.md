# Review context — implementation and closeout evidence

The [post-retirement closeout](closeout/README.md) is **CLOSED WITH RETAINED HISTORY**: the fresh `review-context` gate passed **178/0/2** on unchanged source after documentation and runtime-asset relocation. [Canonical implemented behavior](../../reference/review-context.md).

## Accepted implementation regression before closeout

The final semantic gate `./scripts/test-gate.sh review-context` exited **0** on
2026-12-10T18:04:20.737827+02:00. All **177 selected tests passed**, with zero
failures and two intentional ignores, across 25 suite executions.
Counts describe executed harness cases, including three deployment-replacement
phases; they are not a count of unique test functions.

[Verification metadata](verification.json) · [complete gate log](gate.log) ·
[implementation audit R3](../../reviews/113-versioned-review-findings-and-agent-context_IMPLEMENTATION_AUDIT_R3.md)

## Source and actual executable identity

- HEAD: `3993a954a89efd725868b79cc08999b01711721b`.
- Compiled-source fingerprint: `a37ab3dc9d4ceecdf63c7486ebd01e990d2a53421d41b69a938f24d2bed7fa33`.
- 1004 source files, 25,414,554 bytes; 130 files in the scoped specialist inventory.
- Proposal SHA-256: `6b80f3a9bb9c6dd3d983249280db2b56aedc32fc9f9dc4ead7778fc0be6ec22a`.
- [Before](source-before.json) and [after](source-after.json) identities and complete source lists are equal.
- Managed Cargo profile `dev`, four build jobs/four test threads and an 8 MiB Rust test stack.
- Generated directories named exactly `.chainworks` are excluded; real sources/configuration, near-match directories and same-name files remain hashed. Source symlinks are rejected. [Reproduction helper](source-fingerprint.py).

The [actual daemon candidate](runtime/daemon.json) and both actual native
BackgroundExecutor exports ([files](runtime/files.json),
[versioned API](runtime/versioned_api.json)) bind the same compiled source,
shared compiler/configuration fingerprint and debug-assertions setting.
Both transports passed with all **7 ordinary / 8 split inputs**. Their exports
identify the actual test executable. The daemon probe identifies its own
executable. The file-backed A / re-signed packaged A / changed B matrix verifies
that a different executing build cannot reuse the previous admission proof.

## Canonical suite ledger

| Suite | Passed | Failed | Ignored | Evidence |
|---|---:|---:|---:|---|
| `domain` | 2 | 0 | 0 | [log](gate-reports/domain.log) |
| `fragment-selector` | 1 | 0 | 0 | [log](gate-reports/fragment-selector.log) |
| `storage` | 11 | 0 | 0 | [log](gate-reports/storage.log) |
| `side-effect-page` | 1 | 0 | 0 | [log](gate-reports/side-effect-page.log) |
| `native-source-lookup` | 1 | 0 | 0 | [log](gate-reports/native-source-lookup.log) |
| `native-provider-key` | 1 | 0 | 0 | [log](gate-reports/native-provider-key.log) |
| `workflow` | 6 | 0 | 0 | [log](gate-reports/workflow.log) |
| `engine` | 65 | 0 | 1 | [log](gate-reports/engine.log) |
| `input-boundary` | 2 | 0 | 0 | [log](gate-reports/input-boundary.log) |
| `execution-flow` | 7 | 0 | 1 | [log](gate-reports/execution-flow.log) |
| `continuation` | 4 | 0 | 0 | [log](gate-reports/continuation.log) |
| `provider-lifecycle` | 3 | 0 | 0 | [log](gate-reports/provider-lifecycle.log) |
| `quarantine-daemon` | 1 | 0 | 0 | [log](gate-reports/quarantine-daemon.log) |
| `native-receipt` | 1 | 0 | 0 | [log](gate-reports/native-receipt.log) |
| `runtime-proof` | 1 | 0 | 0 | [log](gate-reports/runtime-proof.log) |
| `enrollment` | 2 | 0 | 0 | [log](gate-reports/enrollment.log) |
| `access` | 12 | 0 | 0 | [log](gate-reports/access.log) |
| `evidence-api` | 24 | 0 | 0 | [log](gate-reports/evidence-api.log) |
| `attach-readback` | 7 | 0 | 0 | [log](gate-reports/attach-readback.log) |
| `attach-contract` | 2 | 0 | 0 | [log](gate-reports/attach-contract.log) |
| `side-effect-readback` | 2 | 0 | 0 | [log](gate-reports/side-effect-readback.log) |
| `side-effect-receipt` | 9 | 0 | 0 | [log](gate-reports/side-effect-receipt.log) |
| `timeline` | 8 | 0 | 0 | [log](gate-reports/timeline.log) |
| `routing-regression` | 1 | 0 | 0 | [log](gate-reports/routing-regression.log) |
| `deployment-replacement` | 3 | 0 | 0 | [log](gate-reports/deployment-replacement.log) |
| **Total** | **177** | **0** | **2** | |

The ignored `usage_child` is a helper launched explicitly by its supervising
SIGKILL/checkpoint test. The PostgreSQL native-settlement case belongs to the
separate `review-storage` gate; physical PostgreSQL/search scope is owned by
P115. Neither ignore substitutes for a required P113 file/API runtime proof.

## Additional fix and data evidence

The [focused proof manifest](focused-manifest.json) retains the targeted logs,
including genuine pre-fix failures where executed. They explain each correction;
the final canonical ledger above is the same-source acceptance evidence.

- [Genuine schema-109 upgrade and bounded legacy verifier](focused/p113-native-pre116-bounded-final.log): 10 focused checks passed across seven historical states. Original request commitments preserve healthy legacy reads and reject missing equal-byte rewrites, absent omissions and contradictory/backfilled records. For 10 inputs/10 generations the actual call used 2,518 SQLite VM steps; for 34/34 it used 7,481. Adding 5,000 unrelated claims and 5,000 versions did not increase either count.
- [P070 controlled scheduling reproduction](focused/p113-p070-drain-scheduled-red.log) and [ordinary four-thread target](focused/p113-p070-drain-final-green.log): the old 100-poll driver could stop before a queued item became eligible. The final test waits under a 240-second deadline and preserves all four transport/decision cases. The exact queued state of the earlier R3e failure was not recorded.
- [Native original-input/retry/index-loss proof](focused/p113-native-origin-semantic-final.log): 11 passed. Covers unpublished/interrupted Build evidence, both paired manifests, direct reused bundle/system-receipt ancestry, Git manual recovery, ordinary provider keys and indexed partner lookup.
- [Partner lookup plans](focused/p113-native-partner-vm.log): 10,000 unrelated partners; bound query 12→12 SQLite VM instructions, with bounded target-filtered historical queries. Truly matching historical candidates still require verification.
- [Atomic diagnostics/MCP](focused/p113-atomic-diag-final-mcp.log) and [GraphQL compatibility](focused/p113-atomic-diag-final-gql.log): 17 passed. Interleaved non-overlapping grants release no detail; adding 3,000 unrelated artifacts and 3,000 generations changes measured lookup work from five to nine 100-instruction intervals.
- [Original execution / later worktree](focused/p113-optional-worktree-green.log) and [immutable artifact preview](focused/p113-complete-artifact-green.log) preserve authorized independent history while denying real source dependencies and detecting corruption beyond the preview.
- [Historical daemon quarantine](focused/p113-quarantine-daemon-combined.log) and [large public upgrade readback](focused/p113-api-upgrade-public-final.log) retain authorized history and stop authoritative writes/provider dispatch.
- [Generated-directory selector regression](focused/p113-source-selector-red.log) failed before the fix and [passed afterward](focused/p113-source-selector-green.log). Independent compile-input inspection found no compiled input in an excluded directory.
- [Read-only frozen-study audit](focused/p113-study-audit-20261210-final.log) rechecked 48 files, 87 raw fragments (largest 1,808 bytes), 30 retrieval files/311 records, eight measured arms and 24 quote outcomes. It did not rerun models or infer semantic correctness from a quote.

The [archive replay](gate-reports/archive-replay.json) verified 48 original
hashes and all four frozen behavior cases. Its 60 input-verification samples
have p95 **53.325 ms**; that harness measurement excludes ACP/provider delivery.
It is separate from the implemented runtime distribution measuring assembly
through confirmed send, including queue time.

No production deployment, live-provider run or admission enablement was
performed. New v1 enrollment remains closed pending its separate successful
native attestation. Earlier canceled gate attempts and stale exports are not
counted as successful regression evidence.
