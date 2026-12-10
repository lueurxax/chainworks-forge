# P114 implementation audit R2

10 December 2026. Working-tree implementation; code verification complete on the final source copy. **Default enrollment: HOLD.** This audit supersedes the R1 implementation checkpoint; the active proposal is retained because promotion conditions did not pass.

## Implementation

The opt-in versioned-API refinement path now owns immutable source manifests and private revisions, exact grant scopes and atomic bundle patches, durable receipts, check evidence, source/claim/input authority, provider-send fencing and recovery, strict current-pass coverage, P079 diagnostics and SQLite acceptance. The compiler changes only `proposal_writer/refine_proposal`. Initial drafting remains on its original contract.

Recovery preserves the original root, selected child and spent budget across consecutive restarts. A received response is reconciled without resending; a missing response or transport failure keeps the original send unresolved. A malformed amendment UUID is rejected and its bounded diagnostic can be carried into the next permitted attempt, without rewriting identity or weakening grant checks. The diagnostic reader requires the current claim and exact selected parent.

Registered semantic checks bind the two exact original P070-R14 findings, immutable source rows, implementation plus delegated canonical-validator identity, and all three output hashes. Every candidate rechecks earlier passing conditions. Unknown findings stay with independent review. An explicit accepted-generation file exporter provides immutable manifests and pinned readers; native targeted file transport remains denied.

## Behavioral verification

The final isolated-source `proposal-114` gate passed **99 tests, 0 failures**, with 2 ignored subprocess helpers actually invoked by passing parent tests. [Receipt](../evidence/2026-12-09-p114/final-behavioral-gate.json), [log](../evidence/2026-12-09-p114/final-behavioral-gate.log). All listed P114 source/test files and the complete repair-dispatch block match the working tree exactly by SHA-256. The final original working-checkout gate also passed **99/99**, with the same unchanged feature-file hashes: [receipt](../evidence/2026-12-09-p114/final-working-tree-gate.json), [log](../evidence/2026-12-09-p114/final-working-tree-gate.log).

| Proof slice | PASS |
|---|---:|
| Frozen workflow binding | 6 |
| DB revisions, scope, replay, current authority, recovery, unknown sends and durable rejected responses | 23 |
| Atomic multi-output scope | 1 |
| Coverage and bounded sensitive diagnostics | 13 |
| Repair planner, prompt and malformed-envelope diagnostics | 11 |
| Registered semantic checks and predicate provenance | 9 |
| Copied-source revocation | 1 |
| File export and crossing readers | 7 |
| Four physical SIGKILL file-control cut points and file-mode admission rejection | 5 |
| Actual executor, recovery, source changes, semantic patches and UUID rejection/retry | 17 |
| Acceptance replay bridge | 3 |
| MCP routing and authorization | 3 |

Observed red-before-green regressions include mutable original-task lookup, reset source/budget on repeated recovery, unchanged-generation absent-input readset delivery, unknown transport outcome after restart, and missing exact UUID diagnostics in the second request. Independent source audits found and resolved the crash/reconciliation, manifest and semantic-check provenance issues. Formatting, scoped whitespace, shell syntax and rollout declaration positive/negative/parity checks passed.

## Model checks and quality

All **16 v5 author arms** completed: 17 sent requests and 17 durable responses, 0 unknown outcomes. The original source/binary/protocol receipts remain immutable. The new UUID diagnostics and transport-error correction were verified after v5; its negative results were not retuned or rewritten.

- Four exact format amendments were accepted on their first calls. Full regeneration exhausted 2 attempts per case because of unrelated JSON changes. On the primary 3 cases, charged time including the common historical prefix was 979.05 s for amendments and 2578.99 s for full regeneration.
- The external-wait heldout was corrected by full regeneration; automatic amendment declined without an appropriate grant. The grouped-source-link heldout also declined automatic repair and full regeneration was rejected.
- P070-R14 substantive replies twice copied a malformed run UUID. Both were rejected, leaving the original private bytes; other 3 cases had no suitable registered checker and made 0 automatic content calls.

The local model grader completed 3 candidates with 6 requests; all failed exact quote/pointer validation after the permitted repeat. It stopped at a completed-candidate boundary. The remaining 28 local model assessments were not run. [Protocol deviation](../evidence/2026-12-09-p114/grader-protocol-deviation.json) and primary `blind_checks_complete=false` are retained; invalid responses never become semantic grades.

A separate independent blinded audit completed **all 31 candidate labels using 23 unique neutral packets**. Reviewers received no arm mapping, timing, implementation or prior grades. The unchanged original rubric, exact ID sets, relative pointers, literal quotations and all-three-output evidence passed validation. It is supplemental, not substituted into the registered local-model results. [Full audit](../evidence/2026-12-09-p114/independent-blind-audit.json).

On the primary 3 cases, the retained baseline and substantive arm both score 1 full / 12 partial / 1 unresolved. Additional full fixes: **0**; the previous full is preserved. Substantive charged time 936.66 s exceeds the historical links control 848.62 s. Historical timing is labeled historical and the original failed fourth control is preserved separately. Conditions for default enrollment therefore fail independently of the local grader's reliability.

## Limits and admission

Production providers with advisory-only restrictions are refused before dispatch. Native recovery proof uses the real executor with deterministic enforced fixture permissions, and SIGKILL terminates owned test subprocesses. Existing production escalation holds remain authoritative. File-control proof covers allowlisted private staging, SQLite generation/index acceptance and pinned test consumer adapters; production legacy/review/reconciliation readers were not migrated.

The four-channel rollout fixture proves schema/parity shape only. Live production permission enforcement, metrics/readback admission and complete checker engineering-time accounting remain release conditions; none is inferred from passing fixtures. Gate and pinned-binary preparation were measured separately (263.66 s and 77.81 s for v5); unmeasured engineering time was not treated as zero. No daemon rollout, default enrollment, proposal retirement, commit or push was performed.

Concurrent P113/P115 changes repeatedly interrupted shared compilation. Test-only cache deletion was traced to adjacent cache-maintenance behavior, then repaired by its owner. Final verification used the canonical leased scratch protocol. Earlier broad DB/workflow failures and one existing detached projection teardown panic are preserved in R1/logs; they are not reported as passing full-workspace regression coverage.

Evidence and reproduction: [P114 report](../evidence/2026-12-09-p114/README.md), [canonical behavior](../reference/retained-proposal-drafts-and-repair.md), [durable trace/source archives](../evidence/2026-12-09-p114/durable-trace.json).
