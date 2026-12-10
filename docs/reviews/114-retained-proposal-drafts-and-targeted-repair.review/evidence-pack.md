# P114 proposal evidence

| Field | Value |
|---|---|
| Proposal | [Retained proposal drafts and targeted repair](../114-retained-proposal-drafts-and-targeted-repair.md) |
| Reviewed proposal md5 | `7b4df94789ceee3eee80c36d5ec3ff3f` |
| Earlier reviewed proposal md5 | `2cd7cc01cc640b9ffc852e68430b57dc` |
| Mode and date | `proposal-readiness`, 2026-12-09 |
| Source | Current local working tree, including local P117 source and archived evidence |
| Router | `proposal-review-router` |

References below are relative to the repository root. Facts were read from local files on the review date. The new proposal describes proposed behavior. Recorded experiment results retain their original scope. Confidence in the listed source observations is High unless indicated otherwise.

## Proposal and adjacent contracts

| ID | Source | Observation |
|---|---|---|
| DOC-01 | P114, “Решение” and “Ревизия черновика и адресная правка” | The unit is `refine_proposal`. The engine retains the three original output bodies. A separate proposed `workflow_outputs.amend_draft.v1` creates immutable children and compares the private tip, parent hashes, review pass, pinned inputs, active claim and server-issued grant. The root submission retains its existing replay rule. |
| DOC-02 | P114, “Принятие комплекта и файловый контроль” and acceptance table | API settlement accepts the selected revision with execution and work-item completion. The optional atomic file control stages durable immutable files, commits the manifest in SQLite, exports the pointer and reconciles it from SQLite on restart. Readers pin a numeric generation or immutable export root. |
| DOC-03 | [P117](../117-versioned-forge-api-without-intermediate-files.md), “Контракт API Forge” | Run snapshots select transport. Accepted commands replay the original result, changed content under a reused key and stale inputs conflict, and operations pin accepted versions. |
| DOC-04 | [P113](../113-versioned-review-findings-and-agent-context.md), “Данные и права” | Coverage is per backlog item within a review pass. An item can have multiple source findings. Author disposition, external owner/resume condition and independent verification have separate owners. |
| DOC-05 | [Executable rollout gate](../../reference/executable-rollout-gate-template.md), “When to fill this in” and “Contract 1” | A behavior-changing proposal needs its own rollout declaration before implementation is scheduled. A sidecar is supported. Gate commands are declarative, fixtures must exist, and decision readback includes hold conditions and rollback. |
| DOC-06 | P114, “Ревизия черновика и адресная правка” and [RFC 6902](https://www.rfc-editor.org/rfc/rfc6902#section-4.1) | P114 binds correction permission to a defect and fields, additionally to logical item identity for coverage. Sequential array operations shift element positions. The engine re-resolves item identity and checks the resulting difference. |
| DOC-07 | P114, “Проверка покрытия перед принятием” | A task-specific check counts all occurrences in four dispositions, holds on an inaccessible required backlog, preserves wait ownership and source links, and keeps independent verification separate. Initial drafting retains two outputs and no backlog requirement. |
| DOC-08 | P114, “Восстановление до нового вызова автора” | A new opt-in API snapshot freezes the actual writer with its write bit false and an enforced provider boundary. Missing enforcement stops dispatch. The engine stages before validation, restores eligible durable drafts before dispatch and holds old write-enabled snapshots with unaccounted writes for reconciliation. |
| DOC-09 | P114, “Диагностика, возвращаемая автору” and “Допуск и отключение” | Reflected values are sanitized and bounded using P079. The rollout sidecar describes additive storage, a prospective behavioral gate and synthetic hold readback. Started runs retain their frozen mode when new admission is disabled. |

## Baseline and prior artifacts

| ID | Status | Source and applicability |
|---|---|---|
| BASE-01 | Partially refreshed | `.review-baselines/current-system-baseline.md` is an intake baseline. Current ACP ownership, private submission and settlement were checked in `docs/reference/current-system-baseline.md`, `docs/reference/output-contracts-failure-evidence-and-recovery.md` and the affected Rust paths below. |
| ART-01 | Reused | The previous P114 review examined hash `2cd7cc01cc640b9ffc852e68430b57dc` and recorded P1-01–04 and P2-05–07. The user requested corrections to all seven. Their dispositions are recorded in [the updated review](proposal-readiness-review.md). |

## Current owners

| ID | Source | Observation |
|---|---|---|
| MAP-01 | `control-plane/Cargo.toml`, `examples/workflows/full-mvp-live.yaml` state 5, `examples/agents/agents.yaml` agent `proposal_writer` | Rust owns execution. The refinement task declares three outputs and review inputs. The stock writer uses `PROPOSAL_WRITE`, `meta_only` and `write_enabled: true`. |
| MAP-02 | `control-plane/crates/engine/src/executor.rs`, `materialize_validated_discovery_decisions` and `read_direct_file_ref_output`, `orchestrator.rs` file approval snapshot | The file executor materializes output paths sequentially. A direct-file manifest must match its declared path. The file approval snapshot reads the artifact path. |
| MAP-03 | `executor.rs` around 12549–12594 and 12746–12824, `workflow_records.rs` function `interrupted_submission` | Stage retry loads previous `retained_draft/*`. Pre-dispatch restart recovery has a `!worktree_write_enabled` guard and can skip the provider after revalidating an interrupted submission. |
| MAP-04 | `executor.rs` functions `proposal_writer_backlog_alignment_issues_from_outputs` and `proposal_writer_backlog_alignment_issues` | The current alignment check detects unknown IDs. An unreadable file backlog logs a skip. The agent-name guard is `proposal_writer`. |
| MAP-05 | `workflow/src/compiler.rs` around 1247–1271, `engine/src/orchestrator.rs` invocation payload, `engine/src/executor.rs` around 11793 | The compiler derives the write bit from catalog policy. The invocation carries that bit, and the executor reads it. P114's task-specific opt-in binding is proposed work. |
| MAP-06 | `executor.rs` around 16101–16110, 18333–18350, 18434–18461 and 18548–18555 | File materialization precedes the transaction that can reject an interrupted attempt. API acceptance and index updates occur in the execution settlement transaction. |
| MAP-07 | `examples/workflows/full-mvp-live.yaml` initial drafting and dynamic review, `executor.rs` `ProposalWriterBacklogContext` | Initial drafting declares two outputs with no backlog. Reviewers consume proposal and coverage together. The current alignment context stores the pass and sets of IDs and ID families. |

## Data, authority and experiments

| ID | Source | Observation |
|---|---|---|
| DATA-01 | `db/migrations/101_p117_workflow_outputs.sql`, `db/src/repos/workflow_outputs/submissions.rs`, `engine/src/workflow_records.rs` | The schema stores one immutable private submission per run/execution. Identical replay succeeds. Changed content or another key on the same execution conflicts. The retry loader selects an older draft by run, stage, agent and task. |
| DATA-02 | `db/src/repos/workflow_outputs.rs`, `commit_prepared_tx` and `check_base` | A transaction commits an output set and checks changed inputs/destinations. Intervening unrelated writes may coexist. |
| AUTH-01 | `mcp-server/src/tools/workflow_outputs.rs` and `db/src/repos/workflow_outputs/submissions.rs` | Current submit accepts complete UTF-8 output strings. It checks operator class, run scope, submit capability, active claim and pinned generation. The read resource exposes accepted versions. |
| AUTH-02 | `docs/reference/p079-repair-prompt-template.md`, reflected-error and settlement sections, `output-contracts-failure-evidence-and-recovery.md` | Same-session repair requires enforceable restrictions. Reflected fragments have 2,048-byte individual and 8,192-byte aggregate caps, untrusted fences and marker replacement. Ordinary evidence presentation is summarized or redacted. |
| OPS-01 | `docs/evidence/2026-12-08-p117/receipt-recovery/candidate-28e0660b08a6/archive-verification.json` restarts, `native-cutover/archive.py`, `common.py` and `peer.py` | Two API crash cases record one writer call and one generation with matching bytes. The replay uses `writer/refine_archived_proposal` without worktree policy and stages full output strings before the provider returns. Each file arm records three calls and a blocked result. |
| OPS-02 | Same archive under `p070_r4_coverage` and `p070-r4-repair-retry.json` | The old response covers eight of nine items. The corrected archive covers nine with deferred `P070-OBSROLL-R4-003`. Proposal and summary hashes match across correction. |
| OPS-03 | `native-cutover/p070_r4_repair_retry.py` and the archived validation failure | The fixture seeds the 8/9 bundle, deliberately submits a wrong-pass coverage object missing required fields, and counts the corrected 9/9 after publication. |
| OPS-04 | `docs/evidence/rollout-contract/p114-rollout-contract.json` and its readback/negative fixtures | The declaration describes planned `proposal-114|p114`, additive storage, seven holds and rollback. The readback is a synthetic `fail/hold` across four lanes. The negative declaration omits required hold conditions. |
| PROD-01 | [Archived measurements](../../evidence/2026-12-07-agent-data/README.md#acceptance) and `measurements.json` | Three common passes give 904.30 s with a new reviewer and ordinary retry, 901.71 s with the same reviewer and a textual criterion, 782.61 s with the targeted check, 762.49 s with retained draft alone, and 848.62 s for the link-only control. Full/partial/unresolved counts are respectively 1/12/1, 1/13/0 and 2/11/1 for the first three arms. |

## Fingerprint

| Type | Tags | Evidence IDs and observable basis | Confidence |
|---|---|---|---|
| Stack | `rust-backend`, `shared-api` | MAP-01, DATA-01, AUTH-01. The engine, repository and Forge operations own the change. | High |
| Surface | `architecture`, `state-management`, `persistence`, `concurrency`, `background-work` | DOC-01–02, DOC-08, MAP-01–03, DATA-01–02. Revisions, competing patches and recovery are named. | High |
| Surface | `api-contract`, `auth`, `security-boundary` | DOC-01, DOC-06, DOC-08–09, AUTH-01–02. Grants, private delivery and provider restrictions are specified. | High |
| Surface | `rollout`, `rollback`, `telemetry`, `performance-hot-path` | DOC-09, OPS-04, PROD-01. A new-run choice and paired elapsed-time decision are explicit. | Medium |
| Risk | `idempotency`, `data-loss`, `backward-compatibility`, `availability-sensitive`, `security-sensitive` | DOC-01–02, DOC-06–09, MAP-02–03, AUTH-01–02. Replay, interruption, legacy consumers and authorized patching are named. | High |
| Risk | `operability-sensitive`, `latency-sensitive` | DOC-09, OPS-04, PROD-01. Holds, diagnostics and timing govern admission. | Medium |

The original `premise-contradicted` tag concerned trial-arm attribution. P114 now assigns each result to the corresponding arm in PROD-01.

## Evidence limits

| ID | Evidence available | Scope |
|---|---|---|
| GAP-01 | OPS-01 and PROD-01 record archived-provider recovery and a selected quality improvement. | The stock-policy crash and held-out comparisons are future implementation acceptance cases. |
| GAP-02 | DATA-01 and AUTH-01 define today's complete-value submission. DOC-01 specifies a new amendment operation. | Amendment, task-specific binding, coverage enforcement and atomic file export are proposed behavior. |
| GAP-03 | OPS-04 defines the declaration and synthetic hold surfaces. | Planned aliases need registration and behavioral proof during implementation. Runtime rollout remains held pending those results. |
