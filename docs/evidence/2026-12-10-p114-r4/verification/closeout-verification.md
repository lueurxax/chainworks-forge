# P114 documentation closeout

Decision: **CLOSED WITH RETAINED HISTORY**. Readiness source: [unaltered R4](../../../reviews/114-retained-proposal-drafts-and-targeted-repair_IMPLEMENTATION_AUDIT_R4.md), **Implemented / Ready**, 50/50 atomic requirements implemented. [Current contract](../../../reference/retained-proposal-drafts-and-repair.md). [Archive policy and navigation](../../../reviews/P114-ARCHIVE.md).

The root README, both documentation indexes, current-system baseline and Rust control-plane overview point to the canonical contract. Active P113 and P117 dependencies use that contract. The original proposal and its review directory are absent from `docs/proposals/`; seven original proposal/review/audit files remain byte-identical in `docs/reviews/`. Four short audit pointers preserve frozen v5 evidence links. The completed implementation plans now link to the archived specification and current contract.

## Documentation checks

The bundled closeout helpers were imported without modifying their source. Inventory uses the archived proposal because the active proposal has been retired. The reference sweep covers repository text, excluding generated/runtime/cache roots and reports; its stable-language check targets the canonical owner. The Markdown checker covers the closeout's explicit navigation, dependency, archive and evidence scope. Exact scope, hashes, raw findings and classifications are in [closeout-verification.json](closeout-verification.json).

- Archive SHA-256 verification: **7/7 match**; readiness rows: **50/50 Implemented**.
- P114 link and dependency check: **PASS after classification**; no actionable P114 broken links or active dependencies on the retired proposal.
- Documentation sweep: **PASS after classification**. Remaining hits name retained implementation assets, gate/schema/API identifiers, proof records, archive pointers or historical review/plan records.
- Repository-native proposal-number and ROADMAP-link guard: **PASS**. Executed the exact Python body of `guard_proposal_number_hygiene` from `scripts/test-gate.sh`, without invoking unrelated cache/build/UI gates.
- Scoped `git diff --check`: **PASS**.

The raw Markdown helper reports six findings. Five are adjacent P113 rollout links after its sidecars moved to `docs/evidence/rollout-contract/review-context/`; these were reported to the P113 owner and are outside this closeout. The sixth is R3's existing host-absolute `/private/tmp/p114-audit-r3-gate-20261210.log`: it exists on the verification host, while the helper interprets absolute paths as repository-root paths. The original audit bytes remain preserved. The portable final proof is [canonical.log](canonical.log).

## Verification boundary

This closeout changes documentation only; it does not rerun or relabel the prior source-bound runtime proof. The canonical gate's **170 passed / 0 failed / 6 intentional ignores** and full-workspace limitations remain recorded in [verification.json](verification.json) and the [verification overview](README.md). Historical candidate manifests, original audits, model-study receipts and runtime logs retain their original identities. All 41 existing proof artifacts matched their recorded hashes before adding this documentation record.

`proposal-114|p114` remains the supported historical gate alias. Implementation, migrations, tests, examples and proof assets remain intact. Enrollment remains **HOLD**. The shared dirty checkout and unrelated changes are preserved; no commit, publication, deployment or enrollment change is part of this closeout.
