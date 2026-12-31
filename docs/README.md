# Docs Index

Repository documentation for Chainworks Forge.

## Start Here

If you are new to the repo, read these in order:

1. [../README.md](../README.md) — product summary, setup, test gates, and current status
2. [research/chainworks_core_idea.md](research/chainworks_core_idea.md) — product vision and positioning
3. [ps/chainworks-forge-mvp.md](ps/chainworks-forge-mvp.md) — MVP scope and requirements
4. [reference/current-system-baseline.md](reference/current-system-baseline.md) — current-head subsystem map
5. [reference/README.md](reference/README.md) — implemented-system reference index
6. [../examples/README.md](../examples/README.md) — runnable YAML examples and presets

## Planning and Roadmap

- [ROADMAP.md](ROADMAP.md) — short active sequencing index
- [roadmap/](https://github.com/lueurxax/chainworks-forge/tree/3dc91e088504cee81510d40f468ecef246bf0913/docs/roadmap) — archived dated roadmap updates and planning context
- [roadmap/2026-05-06-main-roadmap-update.md](https://github.com/lueurxax/chainworks-forge/blob/3dc91e088504cee81510d40f468ecef246bf0913/docs/roadmap/2026-05-06-main-roadmap-update.md) — archived historical May 2026 sequencing and June status note
- [roadmap/2026-08-30-agent-mission-context-and-skills-hardening-program.md](https://github.com/lueurxax/chainworks-forge/blob/3dc91e088504cee81510d40f468ecef246bf0913/docs/roadmap/2026-08-30-agent-mission-context-and-skills-hardening-program.md) — archived bounded proposal sequence for deferred Agent Skills and eval hardening

Historical [P113/P114 reviews and audits](https://github.com/lueurxax/chainworks-forge/tree/3dc91e088504cee81510d40f468ecef246bf0913/docs/reviews), [plans and specs](https://github.com/lueurxax/chainworks-forge/tree/3dc91e088504cee81510d40f468ecef246bf0913/docs/superpowers), [incident notes](https://github.com/lueurxax/chainworks-forge/tree/3dc91e088504cee81510d40f468ecef246bf0913/docs/incidents), and the [Nov 29 repository-size study](https://github.com/lueurxax/chainworks-forge/blob/3dc91e088504cee81510d40f468ecef246bf0913/docs/research/2026-11-29-repository-size-and-agent-context.md) are archived at `3dc91e088504cee81510d40f468ecef246bf0913`.

Earlier implementation plans remain available in Git. See
[P024 run surfaces](https://github.com/lueurxax/chainworks-forge/blob/ffce8f65b7e2b025e3f5e60dd34c9b97bd2d7d77/docs/superpowers/plans/2026-04-03-proposal-024-implementation.md),
[P033 ACP-only transport](https://github.com/lueurxax/chainworks-forge/blob/ffce8f65b7e2b025e3f5e60dd34c9b97bd2d7d77/docs/superpowers/plans/2026-04-10-p033-goose-removal-implementation.md),
[P047 session reuse and cancellation](https://github.com/lueurxax/chainworks-forge/blob/ffce8f65b7e2b025e3f5e60dd34c9b97bd2d7d77/docs/superpowers/plans/2026-04-15-p047-session-reuse-and-cancellation-settlement.md),
[P111 Antigravity migration](https://github.com/lueurxax/chainworks-forge/blob/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/superpowers/plans/2026-12-07-p111-antigravity.md),
and [P111 R1 closure](https://github.com/lueurxax/chainworks-forge/blob/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/superpowers/plans/2026-12-08-p111-r1-closeout.md).

The following historical designs and plans have current implementation references.

- ACP final-output extraction is documented in [Structured Output Envelopes and Contract Validation](reference/structured-output-envelope-and-contract-validation.md). The original [design](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/specs/2026-05-05-tolerant-chainworks-output-extraction-design.md) and [implementation plan](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/plans/2026-05-05-tolerant-chainworks-output-extraction.md) record the proposed parser behavior and regression cases.
- P081 was retired after its R8 audit. The [boundary and authorization contract](reference/boundary-first-api-auth-contract.md) owns the implemented matrix. The earlier proposal-blocker [design](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/specs/2026-05-09-p081-proposal-blockers-design.md) and [implementation plan](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/plans/2026-05-09-p081-proposal-blockers.md) cover the pre-implementation review.
- The [Agent Skills runtime reference](reference/skill-resolution-and-runtime-integration.md) covers the merged security and pre-push migration and its provider-free gate. The original [design](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/specs/2026-08-29-security-prepush-review-skills-design.md) and [implementation plan](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/plans/2026-08-29-security-prepush-review-skills.md) distinguish deterministic proof from optional observation on a later run.

Open implementation audits for unretired proposals (both currently hold `Partial` conformance / `Not Ready` readiness pending full remote UI regression proof) include
[P037 R2](https://github.com/lueurxax/chainworks-forge/blob/b07ff5317a3ae33683ba027d2f3a3cbe0a60c113/docs/proposals/037-acp-execution-supervision-and-idle-watchdog_IMPLEMENTATION_AUDIT_R2.md) and
[P077 R6](https://github.com/lueurxax/chainworks-forge/blob/b07ff5317a3ae33683ba027d2f3a3cbe0a60c113/docs/proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R6.md).
Earlier revisions remain available in Git.

- P037 [R1](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/037-acp-execution-supervision-and-idle-watchdog_IMPLEMENTATION_AUDIT_R1.md)
- P077 [R1](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R1.md), [R2](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R2.md), [R3](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R3.md), [R4](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R4.md), [R5](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R5.md)

For offline lookup, take the commit and original path from an archive link and
run `git show '<commit>:<path>'` from the repository.

The [September engineering reports](https://github.com/lueurxax/chainworks-forge/blob/b07ff5317a3ae33683ba027d2f3a3cbe0a60c113/docs/evidence/september-2026-engineering-reports.md) index the original Xcode, run-triage and recovery verification records.

The [P111 proof archive](https://github.com/lueurxax/chainworks-forge/blob/b07ff5317a3ae33683ba027d2f3a3cbe0a60c113/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/historical-proof-archive.md) locates the original migration and R1 receipts, their retained manifests, and offline verification instructions. Final R2 and main-integration receipts remain pinned in Git alongside the full historical structural snapshot and its offline checksum workflow.

## Features

The [reference index](reference/README.md) lists implemented subsystems and their contracts. Use these entry points for a particular task.

[PostgreSQL execution and review storage](reference/review-storage.md) describes the managed installation, durable commands, recovery and authorized search. Temporary qualification trial reports were retired to Git history after implementation.

### Foundations

Start with the [domain types, YAML and architecture decisions](reference/README.md#foundation-layer).

### Execution engine

Use the [execution index](reference/README.md#execution-engine) for the frozen workflow, retries, recovery, side effects and workspace isolation.

### Agents, skills, and MCP

See [skill resolution](reference/skill-resolution-and-runtime-integration.md) for what enters an invocation and the [control-plane index](reference/README.md#control-plane) for external tool access.

### ACP transport and sessions

The [transport contract](reference/acp-runtime-transport.md) covers provider setup for an invocation, bounded handoff and session evidence. It also documents [toolchain cache mapping](reference/acp-runtime-transport.md#toolchain-cache-mapping). Current live providers are Claude, Codex and Antigravity. See [account setup and settings migration](reference/provider-platform.md) and [frozen catalog assignments](reference/provider-binding-truth.md).

### Outputs, contracts, and feedback

Read the [output and recovery contract](reference/output-contracts-failure-evidence-and-recovery.md) for validation, partial outputs, repair evidence and compatibility.

[Versioned review findings and agent context](reference/review-context.md) covers immutable review sources, independent decisions, complete refinement inputs, exact evidence, recipient authorization and controlled admission. Temporary closeout trial evidence was retired to Git history after implementation.

### Run control, delivery, and release

Consult [repo-backed delivery](reference/full-mvp-delivery.md) and [sign-off](reference/mvp-sign-off.md) before publishing. [P064](https://github.com/lueurxax/chainworks-forge/blob/3dc91e088504cee81510d40f468ecef246bf0913/docs/proposals/064-run-worktree-main-sync-and-cross-run-knowledge-transfer.md) describes the design for main synchronization and cross-run knowledge transfer.

### Operator experience

The [live execution index](reference/README.md#live-execution) covers the Runs workbench, approvals, reports and provider diagnostics.

### System health

The [system health references](reference/README.md#system-health) explain Steward cohorts, triggers and recommendations.

### Testing

Choose a [test gate](reference/test-gates.md) or find the relevant [verification protocol](reference/README.md#test-strategy).

### Risk analysis

See [workspace isolation risk](reference/workspace-isolation-risk.md) for write boundaries and their checks.

## Active Proposals

Design intent and work-in-progress lives under [`proposals/`](proposals). When a proposal reaches implemented/ready status, its content is folded into `reference/` and the proposal file is retired.

- Jev imported drafts: [P107 review-finding triage](https://github.com/lueurxax/chainworks-forge/blob/3dc91e088504cee81510d40f468ecef246bf0913/docs/proposals/107-jev-review-finding-triage-and-shadow-evaluation.md), [P108 supplementary context reranking](https://github.com/lueurxax/chainworks-forge/blob/3dc91e088504cee81510d40f468ecef246bf0913/docs/proposals/108-jev-supplementary-context-reranking.md), [P109 advisory semantic lint](https://github.com/lueurxax/chainworks-forge/blob/3dc91e088504cee81510d40f468ecef246bf0913/docs/proposals/109-jev-advisory-proposal-semantic-lint.md). Shared [overview and research](https://github.com/lueurxax/chainworks-forge/blob/3dc91e088504cee81510d40f468ecef246bf0913/docs/proposals/jev/README.md); sequencing is in [Roadmap](ROADMAP.md#parked--conditional).

- [Proposal 106: Local Model Execution via OpenCode ACP and Ollama](https://github.com/lueurxax/chainworks-forge/blob/3dc91e088504cee81510d40f468ecef246bf0913/docs/proposals/106-local-model-execution-via-opencode-acp-and-ollama.md) - Draft / deferred; opt-in local execution design only, implementation not authorized.

- [Proposal 110: Agent Evidence Automation](https://github.com/lueurxax/chainworks-forge/blob/b07ff5317a3ae33683ba027d2f3a3cbe0a60c113/docs/proposals/110-agent-evidence-automation/README.md) - Draft design only (`PASS_DESIGN_COHERENCE_ONLY`, not implementation-ready); implementation, owner decisions (`OPEN D1–D6`), and 38 `NOT_RUN_PROPOSED` acceptance cases remain open.

- [P112 — Enforce role permissions for ACP execution](https://github.com/lueurxax/chainworks-forge/blob/3dc91e088504cee81510d40f468ecef246bf0913/docs/proposals/112-acp-role-permission-enforcement.md) — Deferred security work extracted from P111; independent of the Antigravity replacement.

- P116 is implemented: [immutable human approval presentations](reference/immutable-human-approval-presentations.md).

- [P117 — Replace intermediate workflow files with versioned data through the Forge API](proposals/117-versioned-forge-api-without-intermediate-files.md) combines the implemented [review-context contract](reference/review-context.md), retained drafts, [review storage](reference/review-storage.md) and [saved approval presentations](reference/immutable-human-approval-presentations.md). New `full-mvp-live` runs use the versioned transport from `idea_brief`. The [Files view](reference/immutable-human-approval-presentations.md#files-and-approval-ui) lists the material published for people and opens it on demand. Temporary default-preset replay and ten-run measurement artifacts were retired to Git history.

- [P118 — Operator study of saved material and retention policy](proposals/118-human-presentation-operator-study-and-retention-policy.md) is active. It has a [protocol](proposals/118-control-artifacts/operator-study-protocol.md) and no results yet.

- [P119 — Search latency and production admission](proposals/119-postgresql-execution-admission.md) covers search performance, a physical macOS restart and upgrades that change the daemon signature.

The durable thin UI boundary lives in [`reference/query-projections-and-client-consumption-contract.md`](reference/query-projections-and-client-consumption-contract.md). New macOS UI proposals should depend on that reference contract and the UI action boundary, not on retired proposal text.

## Examples

Runnable agent catalogs and workflow presets live under [`../examples`](../examples):

- [../examples/README.md](../examples/README.md)
- [../examples/agents/agents.yaml](../examples/agents/agents.yaml)
- [../examples/workflows/workflow.yaml](../examples/workflows/workflow.yaml)
- [../examples/workflows/full-mvp-live.yaml](../examples/workflows/full-mvp-live.yaml)

## Research and Product

- [research/chainworks_core_idea.md](research/chainworks_core_idea.md) — product vision and positioning
- [Goose and SwiftUI prototype study](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/research/goose_swiftui_agent_architecture_research.md) — historical architecture research. See the [ACP runtime contract](reference/acp-runtime-transport.md) for current behavior.
- [ps/chainworks-forge-mvp.md](ps/chainworks-forge-mvp.md) — MVP problem statement

## Brand

- [brand/](brand) — rendered PNG assets; HTML/CSS/JSX/MD brand prototype sources are archived at [3dc91e088/docs/brand](https://github.com/lueurxax/chainworks-forge/tree/3dc91e088504cee81510d40f468ecef246bf0913/docs/brand) (canonical design kit: [chainworks_forge_design_kit_v1.md](reference/chainworks_forge_design_kit_v1.md) and [design-system-and-brand-application.md](reference/design-system-and-brand-application.md))

- [retained-proposal-drafts-and-repair.md](reference/retained-proposal-drafts-and-repair.md) — Opt-in private refinement history, bounded amendments and atomic accepted bundle publication
