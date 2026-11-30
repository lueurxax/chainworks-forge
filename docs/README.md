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
- [roadmap/](roadmap) — dated roadmap updates and planning context
- [roadmap/2026-05-06-main-roadmap-update.md](roadmap/2026-05-06-main-roadmap-update.md) — current sequencing update after the latest `main` stabilization work
- [roadmap/2026-08-30-agent-mission-context-and-skills-hardening-program.md](roadmap/2026-08-30-agent-mission-context-and-skills-hardening-program.md) — bounded proposal sequence for deferred Agent Skills and eval hardening

Earlier implementation plans remain available in Git. See
[P024 run surfaces](https://github.com/lueurxax/chainworks-forge/blob/ffce8f65b7e2b025e3f5e60dd34c9b97bd2d7d77/docs/superpowers/plans/2026-04-03-proposal-024-implementation.md),
[P033 ACP-only transport](https://github.com/lueurxax/chainworks-forge/blob/ffce8f65b7e2b025e3f5e60dd34c9b97bd2d7d77/docs/superpowers/plans/2026-04-10-p033-goose-removal-implementation.md),
[P047 session reuse and cancellation](https://github.com/lueurxax/chainworks-forge/blob/ffce8f65b7e2b025e3f5e60dd34c9b97bd2d7d77/docs/superpowers/plans/2026-04-15-p047-session-reuse-and-cancellation-settlement.md).

The following historical designs and plans have current implementation references.

- ACP final-output extraction is documented in [Structured Output Envelopes and Contract Validation](reference/structured-output-envelope-and-contract-validation.md). The original [design](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/specs/2026-05-05-tolerant-chainworks-output-extraction-design.md) and [implementation plan](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/plans/2026-05-05-tolerant-chainworks-output-extraction.md) record the proposed parser behavior and regression cases.
- P081 was retired after its R8 audit. The [boundary and authorization contract](reference/boundary-first-api-auth-contract.md) owns the implemented matrix. The earlier proposal-blocker [design](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/specs/2026-05-09-p081-proposal-blockers-design.md) and [implementation plan](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/plans/2026-05-09-p081-proposal-blockers.md) cover the pre-implementation review.
- The [Agent Skills runtime reference](reference/skill-resolution-and-runtime-integration.md) covers the merged security and pre-push migration and its provider-free gate. The original [design](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/specs/2026-08-29-security-prepush-review-skills-design.md) and [implementation plan](https://github.com/lueurxax/chainworks-forge/blob/d5a4f53e2de8ca83b3899a4adedd7006b408f4f4/docs/superpowers/plans/2026-08-29-security-prepush-review-skills.md) distinguish deterministic proof from optional observation on a later run.

Current implementation audits for open proposals include
[P037 R2](proposals/037-acp-execution-supervision-and-idle-watchdog_IMPLEMENTATION_AUDIT_R2.md) and
[P077 R6](proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R6.md).
Earlier revisions remain available in Git.

- P037 [R1](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/037-acp-execution-supervision-and-idle-watchdog_IMPLEMENTATION_AUDIT_R1.md)
- P077 [R1](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R1.md), [R2](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R2.md), [R3](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R3.md), [R4](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R4.md), [R5](https://github.com/lueurxax/chainworks-forge/blob/8196204054ed8f6208153d36acddabfc5715dbb7/docs/proposals/077-bounded-implementation-closeout-readiness-gates_IMPLEMENTATION_AUDIT_R5.md)

For offline lookup, take the commit and original path from an archive link and
run `git show '<commit>:<path>'` from the repository.

## Features

The canonical source of truth for implemented behavior is [`reference/`](reference). High-signal entry points grouped by feature area:

### Foundations

- [reference/domain-model.md](reference/domain-model.md) — Daemon-owned records, status types, artifact provenance, mediation, side effects and operator projections
- [reference/yaml-dsl-parser.md](reference/yaml-dsl-parser.md) — YAML workflow and agent catalog parsing and validation
- [reference/architecture-decisions.md](reference/architecture-decisions.md) — Architectural decision log

### Execution engine

- [reference/blocked-run-carry-forward.md](reference/blocked-run-carry-forward.md) - Preserved blocked-run material, independent successor review, source fences and admission boundaries

- [reference/workflow-execution-engine.md](reference/workflow-execution-engine.md) — Frozen graph, queue and execution owners, transition authority, quality-gate boundary routing, side effects and lead mediation
- [reference/artifact-discovery-and-settlement-optimization.md](reference/artifact-discovery-and-settlement-optimization.md) — Bounded discovery, settlement pipeline, and pre-prompt metadata
- [reference/runtime-contract.md](reference/runtime-contract.md) — Frozen run snapshots, state machines, artifact model
- [reference/execution-truth-and-recovery.md](reference/execution-truth-and-recovery.md) — Terminal outcomes, durable execution-truth ownership, command idempotency, shutdown recovery, manual identity holds, atomic transition settlement, cursor-driven resume, recovery precedence, durable side-effect reconciliation, and startup recovery progress
- [reference/rust-control-plane.md](reference/rust-control-plane.md) — Rust + SQLite daemon: architecture, crate layout, persistence, side-effect ledger, targeted retry authority, retry payload recovery, boundaries, capacity-aware scheduling, DbWriter gateway, write serialization, evidence spooling, provider toolchain homes, and generated-state housekeeping
- [reference/escalation-policies.md](reference/escalation-policies.md) — Configurable escalation policies, durable tier advancement, readback shape, macOS read surface, rollout gate, and release-proof boundary

### Agents, skills, and MCP

- [reference/skill-resolution-and-runtime-integration.md](reference/skill-resolution-and-runtime-integration.md) — Default-on mission context, frozen Agent Skills, copy validation, and runtime injection
- [reference/per-agent-mcp-policy-and-runtime-validation.md](reference/per-agent-mcp-policy-and-runtime-validation.md) — Per-agent MCP intent, runtime validation, persisted MCP truth
- [reference/failed-stage-evidence-delivery-preflight-and-mcp-resolution.md](reference/failed-stage-evidence-delivery-preflight-and-mcp-resolution.md) — Failed-stage evidence, delivery preflight, MCP resolution
- [reference/agent-work-continuation.md](reference/agent-work-continuation.md) — Agent work continuation API contracts: `agents.continue_work` / `agents.continuation_status` / `agents.continuation_candidates` MCP commands, GraphQL read-only continuation status/candidate/history/metrics surfaces, and materialized request/response and artifact JSON Schemas

### ACP transport and sessions

- [reference/acp-runtime-transport.md](reference/acp-runtime-transport.md) — ACP transport contract, adapter families (Claude, Gemini, Codex), runtime selection, historical Junie canary evidence, and capacity management
- [reference/bounded-tool-output-and-safe-search-policy.md](reference/bounded-tool-output-and-safe-search-policy.md) — Runtime-owned safe-search policy: generated-root denylist, typed preflight denial, provider wrapper caps, output-budget classification, quarantine behavior, and `runtime.health.toolOutputGuard` readback
- [reference/acp-runtime-transport.md#toolchain-cache-mapping](reference/acp-runtime-transport.md#toolchain-cache-mapping) — Provider toolchain cache mapping: Xcode/Go isolation, environment redirection, and exclusive serialization
- [reference/xcode-mcp-bridge-pool.md](reference/xcode-mcp-bridge-pool.md) — Brokered Xcode MCP leases, host-user Xcode boundary, shim dispatch, runtime observations, and broker health
- [reference/xcode-headless-runtime.md](reference/xcode-headless-runtime.md) - Headless preparation, trusted-project admission, canonical gates, operator diagnostics and production transition
- [reference/session-lineage-reuse-and-operator-reset.md](reference/session-lineage-reuse-and-operator-reset.md) — Session reuse, invocation-owner keys, binding fingerprints, context budget, checkpoint rehydration, operator reset
- [reference/live-provider-execution-slice.md](reference/live-provider-execution-slice.md) — Operating live providers, reading attempt evidence and historical fallback

### Outputs, contracts, and feedback

- [reference/structured-output-envelope-and-contract-validation.md](reference/structured-output-envelope-and-contract-validation.md) — Named envelopes, contract binding, validation, and durable failure evidence
- [reference/output-contracts-failure-evidence-and-recovery.md](reference/output-contracts-failure-evidence-and-recovery.md) — Catalog-backed output contracts, quality-gate blocker boundary contracts/readback, implementation self-assessment and handoff, P088 code-writer completion freshness/receipt recovery, failed-stage evidence, staged repair settlement, and narrow recovery
- [reference/implementation-closeout-readiness.md](reference/implementation-closeout-readiness.md) — Active closeout readiness authority, state-9 release routing, readback, rollout evidence, and retained gate aliases
- [reference/managed-temporary-artifact-inventory.md](reference/managed-temporary-artifact-inventory.md) — Read-only and dry-run-only managed temporary artifact inventory slice, GraphQL/MCP/report readback, ByteCountString validation, path redaction contract, and scanner boundaries
- [reference/proposal-loop-feedback-fidelity-and-rereview.md](reference/proposal-loop-feedback-fidelity-and-rereview.md) — Review-corpus fidelity, backlog carry-forward, targeted rereview
- [reference/context-strategy-and-experiment-framework.md](reference/context-strategy-and-experiment-framework.md) — Strategy-profile freezing, handoff compilation, normalized telemetry

### Run control, delivery, and release

- [reference/run-control.md](reference/run-control.md) — Stop/cancel, two-phase cancellation settlement, terminal-history rules
- [reference/release-gate.md](reference/release-gate.md) — Manual release gate: post-approval execution, native git/publish, delivery receipts
- [reference/auto-retry-observation-ledger.md](reference/auto-retry-observation-ledger.md) — Observe-only auto-retry ledger, known-issue catalog, MCP readback, and rollup tooling
- [reference/executable-rollout-gate-template.md](reference/executable-rollout-gate-template.md) — `rollout_contract_v1` / `rollout_contract_check_v1` / `operator_readback_v1` schemas, run-start preflight contract, and retained historical alias self-contract
- [reference/full-mvp-delivery.md](reference/full-mvp-delivery.md) — Repo-backed delivery slice: worktrees, implementation loop, manual release, assessment and handoff
- [proposals/064-run-worktree-main-sync-and-cross-run-knowledge-transfer.md](proposals/064-run-worktree-main-sync-and-cross-run-knowledge-transfer.md) — Run worktree main sync and cross-run knowledge transfer (Phase 0 contract freeze)
- [reference/project-workspace-contract.md](reference/project-workspace-contract.md) — Idea-owned workspace and frozen run project contract
- [reference/provider-binding-truth.md](reference/provider-binding-truth.md) — Frozen provider/model truth, Codex planned-variant admission/dispatch/readback, shared UI labels, and provenance
- [reference/mvp-sign-off.md](reference/mvp-sign-off.md) — Benchmark, recovery/export, launch-gate sign-off

### Operator experience

- [reference/ui-action-boundary.md](reference/ui-action-boundary.md) — Governed SwiftUI action boundary: GraphQL reads/subscriptions plus approval mutations; non-approval operations are MCP-only
- [reference/boundary-first-api-auth-contract.md](reference/boundary-first-api-auth-contract.md) — P081 Boundary-First API and Auth Contract Matrix: caller classes, transports, allowed actions, deny behavior, audit, idempotency, and rollout phases
- [reference/swift-macos-boundary-contract.md](reference/swift-macos-boundary-contract.md) — P081 SwiftUI boundary contract: accessibility parity, approval-attempt idempotency, macOS commands, redaction envelope, window state, and native critical alert delivery
- [reference/operator-experience.md](reference/operator-experience.md) — Operator shell baseline, backpressure visibility, and host interruption labels
- [reference/p031-operator-write-path-guide.md](reference/p031-operator-write-path-guide.md) — External workflow mapping for removed governed thin UI write controls; the `p031` filename is a retained gate alias
- [reference/query-projections-and-client-consumption-contract.md](reference/query-projections-and-client-consumption-contract.md) — Canonical GraphQL projection read contract for the thin macOS client
- [reference/thin-client-read-model-affordance-contract.md](reference/thin-client-read-model-affordance-contract.md) — Thin-client affordance contract: GraphQL-driven UI state, actionability, and fallback copy
- [reference/macos-operator-navigation.md](reference/macos-operator-navigation.md) — Consolidated macOS operator navigation, Runs workbench, Ideas read-first surface, Definitions, Settings System Readiness, stage-grouped parallel agent Timeline lanes, metrics, and retained proof aliases
- [reference/run-surface-information-architecture-and-artifact-hierarchy.md](reference/run-surface-information-architecture-and-artifact-hierarchy.md) — Segmented run shells, focused timeline, artifact hierarchy
- [reference/live-workflow-map.md](reference/live-workflow-map.md) — Workflow topology and agent-activity surface
- [reference/artifact-content-rendering.md](reference/artifact-content-rendering.md) — Unified read-only markdown/JSON rendering
- [reference/provider-platform.md](reference/provider-platform.md) — Multi-provider/settings/diagnostics baseline and capacity caps
- [reference/idea-lifecycle.md](reference/idea-lifecycle.md) — Archive/restore lifecycle for ideas
- [reference/ui-quality-and-polish.md](reference/ui-quality-and-polish.md) — UI readability, accessibility, shared status semantics
- [reference/design-system-and-brand-application.md](reference/design-system-and-brand-application.md) — Forge token lane, brand assets, visual rollout

### System health

- [reference/forge-steward.md](reference/forge-steward.md) — Interpreting Steward cohorts, recommendations, triggers and readback
- [reference/steward-analysis-system.md](reference/steward-analysis-system.md) — Rust Steward: frozen cohort owners, deterministic analysis, triggers

### Testing

- [reference/test-suite-architecture.md](reference/test-suite-architecture.md) — Swift and Rust suite ownership, gate selection, fixtures and remote UI proof
- [reference/test-gates.md](reference/test-gates.md) — Layered fast/UI/focused/full gates
- [reference/p041-generated-artifact-schemas.md](reference/p041-generated-artifact-schemas.md) — Versioned schemas for server parity runtime artifacts, publication rows, and work products
- [reference/recovery-retry-state-machine-test-matrix.md](reference/recovery-retry-state-machine-test-matrix.md) — Canonical P082 recovery/retry state-machine matrix, reason-code vocabulary, readback schemas, lane placement, and `proposal-082|p082` proof gate ownership
- [reference/agent-ui-test-execution.md](reference/agent-ui-test-execution.md) — Agent-facing UI execution rules

### Risk analysis

- [reference/workspace-isolation-risk.md](reference/workspace-isolation-risk.md) — Workspace-bound execution risk and guardrails

## Active Proposals

Design intent and work-in-progress lives under [`proposals/`](proposals). When a proposal reaches implemented/ready status, its content is folded into `reference/` and the proposal file is retired.

- Jev imported drafts: [P107 review-finding triage](proposals/107-jev-review-finding-triage-and-shadow-evaluation.md), [P108 supplementary context reranking](proposals/108-jev-supplementary-context-reranking.md), [P109 advisory semantic lint](proposals/109-jev-advisory-proposal-semantic-lint.md). Shared [overview and research](proposals/jev/README.md); sequencing is in [Roadmap](ROADMAP.md#parked--conditional).

- [Proposal 106: Local Model Execution via OpenCode ACP and Ollama](proposals/106-local-model-execution-via-opencode-acp-and-ollama.md) - Draft / deferred; opt-in local execution design only, implementation not authorized.

- [Proposal 110: Agent Evidence Automation](proposals/110-agent-evidence-automation/README.md) - Draft design only; implementation, owner decisions, and acceptance cases remain open.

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

- [brand/](brand) — brand assets and guidelines
