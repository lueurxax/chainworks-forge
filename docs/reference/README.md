# Reference

Implementation-oriented reference docs for Chainworks Forge.

If you need a current-head orientation first, start with [current-system-baseline.md](current-system-baseline.md). Its code-derived inventory names the implementation owners to check when behavior landed outside proposal closeout; then read the relevant subsystem documents below.

## Foundation Layer

- [domain-model.md](domain-model.md) — Daemon-owned records, status types, artifact provenance, mediation, side effects and operator projections
- [yaml-dsl-parser.md](yaml-dsl-parser.md) — YAML parsing, validation (10 check categories), compact workflow normalization, provenance hashing, verification scaffold
- [architecture-decisions.md](architecture-decisions.md) — Key AD decisions: CodingKeys, single-active-run, drift detection, snapshot storage, integer cost, derived currentStageID, and **owner-aware execution identity**

## Execution Engine

- [blocked-run-carry-forward.md](blocked-run-carry-forward.md) - Fenced historical sources, independent successors, preserved inputs, fresh approval and default-disabled admission

- [workflow-execution-engine.md](workflow-execution-engine.md) — Frozen graph, queue and execution owners, transition authority, quality-gate boundary routing, side effects and lead mediation
- [Versioned workflow API and human publications](versioned-workflow-api-and-human-files.md) — Accepted generations, proof streams, recipient checks and the P117 verification boundary.
- [artifact-discovery-and-settlement-optimization.md](artifact-discovery-and-settlement-optimization.md) — Bounded discovery, review attribution, settlement ownership and pre-prompt metadata
- [runtime-contract.md](runtime-contract.md) — Frozen run snapshots, state machines, artifact model, storage boundaries, resume/retry rules, and **mediation-owned execution identity**
- [execution-truth-and-recovery.md](execution-truth-and-recovery.md) — Canonical terminal outcomes, durable execution-truth ownership, command idempotency, shutdown recovery, manual identity holds, atomic transition settlement, cursor-driven resume, stage-owned recovery evidence, approval restore, runtime binding truth, host interruption, **side-effect reconciliation**, **mediation settlement**, and startup recovery progress readback
- [skill-resolution-and-runtime-integration.md](skill-resolution-and-runtime-integration.md) — Default-on mission context, strict frozen Agent Skills, copied-invocation authority, runtime injection, and operator readback
- [per-agent-mcp-policy-and-runtime-validation.md](per-agent-mcp-policy-and-runtime-validation.md) — Per-agent MCP profiles, requested/predicted/actual/denied truth, runtime validation, and MCP telemetry
- [failed-stage-evidence-delivery-preflight-and-mcp-resolution.md](failed-stage-evidence-delivery-preflight-and-mcp-resolution.md) — Rust failed-stage evidence packets, delivery preflight, execution-time MCP resolution, ACP `mcpServers`, and northbound readback
- [acp-runtime-transport.md](acp-runtime-transport.md) — ACP transport contract, runtime selection, adapter families (Claude, Codex, Antigravity), persisted runtime truth, historical Junie canary evidence, provider toolchain cache mapping, and capacity management
- [structured-output-envelope-and-contract-validation.md](structured-output-envelope-and-contract-validation.md) — Named ACP output envelopes, canonical contract binding, validation modes, normalized artifact identity, and durable validation-failure evidence
- [output-contracts-failure-evidence-and-recovery.md](output-contracts-failure-evidence-and-recovery.md) — Catalog-backed output contracts, canonical artifact-contract transition truth, quality-gate blocker boundary contracts/readback, implementation self-assessment and handoff, generated run-state projection, failed-stage evidence, same-run retry truth, historical completion-boundary subtypes, staged repair settlement, declarative Tier 1 enforcement, and bounded proposal compaction
- [implementation-closeout-readiness.md](implementation-closeout-readiness.md) — Active closeout readiness authority, state-9 release routing, GraphQL/MCP/macOS readback, rollout evidence, and retained gate aliases
- [p077-rollout-dependency-evidence.md](p077-rollout-dependency-evidence.md) — Retained historical alias evidence file for closeout readiness dependency checklist, rollout metric ledger, expansion decision fields, and rollback evidence contract
- [session-lineage-reuse-and-operator-reset.md](session-lineage-reuse-and-operator-reset.md) — Reusable session lineage, invocation owner keys, binding fingerprints, reuse policy taxonomy, live ACP session ownership, context budget evaluation, checkpoint rehydration, and shell-owned per-agent reset
- [context-strategy-and-experiment-framework.md](context-strategy-and-experiment-framework.md) — Frozen strategy profiles, handoff compilation, lazy evidence, normalized strategy telemetry, and shell-owned recommendation output
- [proposal-loop-feedback-fidelity-and-rereview.md](proposal-loop-feedback-fidelity-and-rereview.md) — Review-corpus bundle ownership, score-lift backlog, writer coverage, targeted rereview, and proposal-growth discipline for the live proposal loop
- [xcode-mcp-bridge-pool.md](xcode-mcp-bridge-pool.md) — Brokered Xcode MCP leases, host-user Xcode boundary, shim dispatch, runtime observations, broker health, and retained bridge-pool gate aliases
- [xcode-headless-runtime.md](xcode-headless-runtime.md) - Headless authority, project trust, canonical gates and operator transition procedures

## Control Plane

- [review-storage.md](review-storage.md) — Managed PostgreSQL for execution and review history, publication, source-authorized search, backup, cold recovery and admission checks
- [immutable-human-approval-presentations.md](immutable-human-approval-presentations.md) — Saved approval material: exact versions, reads, decisions with retry, Files and Approvals, and the handoff to implementation
- [rust-control-plane.md](rust-control-plane.md) — Rust + PostgreSQL local control-plane daemon: architecture, crate layout, workflow engine, ACP transport, persistence model, side-effect ledger, targeted retry authority and retry payload recovery, boundary shape, configuration, capacity-aware scheduling, DbWriter gateway, write serialization, evidence spooling, provider toolchain homes, **mediation settlement**, and generated-state housekeeping
- [escalation-policies.md](escalation-policies.md) — Configurable agent escalation chains, policy definition, runtime behavior, and operational controls
- [local-daemon-lifecycle-supervision-and-packaging.md](local-daemon-lifecycle-supervision-and-packaging.md) — Local daemon lifecycle, supervision, health/readiness, packaged-mode paths, PostgreSQL startup safety, failed-serve behavior, diagnostics, and packaging proof lanes
- [managed-temporary-artifact-inventory.md](managed-temporary-artifact-inventory.md) — Read-only, dry-run-only managed temporary artifact inventory slice: architecture, DTO schema, ByteCountString representation, path redaction, test root override, and scanner bounds (retained `proposal-089-temp-inventory|p089-temp-inventory` gate aliases)
- [mcp-northbound-control-plane-server.md](mcp-northbound-control-plane-server.md) — Bearer auth, caller-scoped capability filtering, full current MCP capability registry, per-command audit journaling, **mixed inbox (stage approvals + mediation confirmations)**, and `journal_id` surfacing on MCP + GraphQL northbound surfaces
- [agent-work-continuation.md](agent-work-continuation.md) — Agent work continuation API contracts: `agents.continue_work` / `agents.continuation_status` / `agents.continuation_candidates` MCP commands, read-only GraphQL continuation status/candidate/history/metrics surfaces, and materialized JSON Schemas under [`p086/schemas/`](p086/schemas) for canonical request/response envelopes and continuation artifacts
- [auto-retry-observation-ledger.md](auto-retry-observation-ledger.md) — Observe-only auto-retry ledger, known-issue catalog, MCP readback, rollup tooling, and retained proof-gate aliases
- [bounded-tool-output-and-safe-search-policy.md](bounded-tool-output-and-safe-search-policy.md) — Runtime tool-output budgets, safe-search preflight denial, generated-root denylist, typed failure classification, session quarantine, and `runtime.health` guard readback (retained `proposal-096|p096` gate alias)
- [ui-action-boundary.md](ui-action-boundary.md) — Governed SwiftUI action boundary: GraphQL reads/subscriptions, downloads of saved material and approval mutations; non-approval operations are MCP-only
- [per-run-workspace-isolation.md](per-run-workspace-isolation.md) — Per-run meta-root derivation, path resolution, ACP env handoff, worktree exemption, transition/normalization isolation, and legacy fallback semantics
- [query-projections-and-client-consumption-contract.md](query-projections-and-client-consumption-contract.md) — Canonical GraphQL projection read contract for the thin macOS client: implemented surfaces, projection freshness, freshness budgets, subscriptions, backpressure, and downstream UI consumption rules
- [thin-client-read-model-affordance-contract.md](thin-client-read-model-affordance-contract.md) — GraphQL-driven thin-client affordance rows, payload/freshness/actionability mapping, fallback copy, and proof gates
- [boundary-first-api-auth-contract.md](boundary-first-api-auth-contract.md) — Boundary-First API and Auth Contract Matrix: P081 architectural overview, caller classification, policy evaluation, audit, idempotency, and macOS native boundary contracts
- [boundary-first-api-auth-contract.json](boundary-first-api-auth-contract.json) — Boundary-First API and Auth Contract Matrix: executable fixture schema and contract
- [swift-macos-boundary-contract.md](swift-macos-boundary-contract.md) — SwiftUI boundary contract (P081): accessibility parity, stores for approval retries, macOS commands, redaction envelope, window state, and native critical alert delivery

## Live Execution

- [live-provider-execution-slice.md](live-provider-execution-slice.md) — Operating live providers, reading attempt evidence and historical fallback
- [operator-experience.md](operator-experience.md) — Read-only operator shell baseline: Runs workbench, reports, recovery guidance, comparison, artifact inspection, notifications, **mediation resolution**, backpressure visibility, and host interruption labels
- [p031-operator-write-path-guide.md](p031-operator-write-path-guide.md) — External workflow mapping for removed governed thin UI write controls; the `p031` filename is a retained gate alias
- [macos-operator-navigation.md](macos-operator-navigation.md) — Consolidated macOS operator navigation, Runs workbench, Ideas read-first surface, Definitions, Settings System Readiness, stage-grouped parallel agent Timeline lanes, metrics, and retained proof aliases
- [run-surface-information-architecture-and-artifact-hierarchy.md](run-surface-information-architecture-and-artifact-hierarchy.md) — Segmented run shells, pane routing, Files, focused timeline, canonical artifact hierarchy, and metadata-demotion continuity
- [artifact-content-rendering.md](artifact-content-rendering.md) — Unified rendering contract for read-only markdown and JSON artifacts
- [provider-platform.md](provider-platform.md) — Provider setup and settings: account authentication, daemon-owned installation diagnostics, durable settings migration, receipts, and capacity caps
- [design-system-and-brand-application.md](design-system-and-brand-application.md) — Forge token lane, bounded brand assets, and shell/run/setup/recovery visual adoption
- [p077-closeout-readiness-ui-evidence.md](p077-closeout-readiness-ui-evidence.md) — Retained historical alias evidence file for closeout-readiness token, contrast, diagnostic, focus, recovery, and accessibility proof
- [ui-quality-and-polish.md](ui-quality-and-polish.md) — UI readability, bounded accessibility, shared status semantics, and owner-surface proof contract
- [run-control.md](run-control.md) — Stop vs archive boundary, two-phase cancellation settlement, operator-visible `cancelling`/`cancelled` truth, northbound reader split
- [release-gate.md](release-gate.md) — Manual release gate: post-approval task execution, N-phase ordering, native deterministic git/publish, canonical release artifacts, **durable side-effect ledger**, and `delivery_receipt` settlement
- [executable-rollout-gate-template.md](executable-rollout-gate-template.md) — `rollout_contract_v1` / `rollout_contract_check_v1` / `operator_readback_v1` schemas, run-start preflight contract, security/path/authorization guidance, and retained historical alias self-contract
- [project-workspace-contract.md](project-workspace-contract.md) — `requires_project_access`, idea-owned workspace root, frozen run workspace contract
- [provider-binding-truth.md](provider-binding-truth.md) — Frozen provider/model truth, byte-pinned Codex planned variants, new-Run admission, best-effort effort dispatch, GraphQL readback, shared UI labels, provenance, and mismatch handling
- [idea-lifecycle.md](idea-lifecycle.md) — Active vs archived idea contract, archive/restore eligibility, cross-surface truth
- [live-workflow-map.md](live-workflow-map.md) — Run-detail topology, state vocabulary, handoff counters, loop/fallback visibility
- [full-mvp-delivery.md](full-mvp-delivery.md) — Repo-backed `Full MVP Live` slice: frozen delivery config, dedicated worktree, implementation loop, manual release, implementation self-assessment, and handoff routing
- [mvp-sign-off.md](mvp-sign-off.md) — Benchmark, replayable `GO/HOLD`, export hub, approval relaunch, and current-head sign-off contract
- [current-system-baseline.md](current-system-baseline.md) — Current-head subsystem map and reusable baseline for review and planning work

## Test Strategy

- [test-suite-architecture.md](test-suite-architecture.md) — Swift and Rust suite ownership, gate selection, fixtures and remote UI proof
- [test-gates.md](test-gates.md) — Layered local and CI execution gates, gate ownership, crash-aware runner behavior
- [p041-generated-artifact-schemas.md](p041-generated-artifact-schemas.md) — Versioned schemas for server parity runtime artifacts, publication rows, and work products
- [p031-p041-parity-evidence.json](p031-p041-parity-evidence.json) — Promoted reference snapshot for server parity evidence
- [recovery-retry-state-machine-test-matrix.md](recovery-retry-state-machine-test-matrix.md) — Canonical P082 recovery/retry scenarios, reason-code vocabulary, nested readback schemas, lane placement, fail-closed side-effect behavior, late-output quarantine, startup-requeue exhausted held state, cancel-then-late-output, observability thresholds, and `proposal-082|p082` gate ownership
- [agent-ui-test-execution.md](agent-ui-test-execution.md) — How agents should run preview review, focused XCUITest, and app-launched UI proof flows

## System Health

- [forge-steward.md](forge-steward.md) — Interpreting Steward cohorts, recommendations, triggers and readback
- [steward-analysis-system.md](steward-analysis-system.md) — Rust Steward implementation: frozen cohort owners, deterministic analysis, active-catalog IO, triggers, persistence, and northbound readback

## Risk Analysis

- [workspace-isolation-risk.md](workspace-isolation-risk.md) — Workspace-bound execution risk, failure modes, guardrails

- [retained-proposal-drafts-and-repair.md](retained-proposal-drafts-and-repair.md) — Opt-in private refinement history, bounded amendments and atomic accepted bundle publication
- [review-context.md](review-context.md) — Frozen review sources, criterion decisions and controlled admission
