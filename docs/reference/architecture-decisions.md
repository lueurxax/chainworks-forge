# Architecture Decisions

This document records the key architecture decisions made during the foundation layer implementation (domain model + YAML DSL parser). Each decision is numbered for traceability.

## ARCH-001: Explicit CodingKeys for snake_case YAML

**Context:** Canonical YAML files use `snake_case` keys (`schema_version`, `backend_profile`). Swift structs use `camelCase` properties. Yams' `YAMLDecoder` does not have a built-in `keyDecodingStrategy` like `JSONDecoder`.

**Decision:** All Codable structures use explicit `CodingKeys` enums to map `snake_case` YAML keys to `camelCase` Swift properties. Types with only single-word keys omit `CodingKeys`.

**Consequence:** Every YAML-facing struct must maintain its `CodingKeys` when fields are added. Parser tests that decode the canonical `examples/` files verify correctness.

## ARCH-002: Single active run per idea

**Context:** The MVP requires `single_active_run_per_idea: true`, but SwiftData's `Idea.runs` relationship is an unconstrained collection. Without protection, concurrent runs for the same idea could be created.

**Decision:** `RunRepository` is the sole approved entry point for creating `Run` instances. It atomically checks for active runs before inserting. `@MainActor` serialization prevents TOCTOU races.

**Consequence:** Direct `Run(...)` construction outside `RunRepository` is a contract violation, enforced by automated codebase scan tests and CI grep guards.

## ARCH-003: Drift detection on Run

**Context:** When YAML files change between app sessions, a resumed run might execute against a different workflow or catalog than it was started with.

**Decision:** `Run` stores drift detection fields: `driftDetectedAt`, `driftDetails`, `driftDecision`. When drift is detected, the run transitions to `.blocked` status until the engineer chooses a `DriftDecision`.

**Consequence:** The drift-review UI is a runtime concern implemented separately. The domain model provides the necessary fields and state transitions.

## ARCH-004: Full snapshot storage, not hash-only

**Context:** SHA-256 hashes detect drift but cannot reconstruct the original definitions for `continueWithOriginal` resume.

**Decision:** `Run` stores full serialized JSON snapshots (`workflowSnapshotJSON`, `catalogSnapshotJSON`) alongside their hashes. Hashes enable quick comparison; snapshots enable resuming with the exact original definitions.

**Consequence:** Run records are larger, but drift recovery is complete. Snapshots are `Data` blobs in SwiftData, not separate models.

## ARCH-005: Integer cents for cost tracking

**Context:** `Double` arithmetic accumulates floating-point precision errors when summing many small agent costs.

**Decision:** All costs are stored as `Int64` minor currency units (cents). `$12.34` is stored as `1234`. Rounding to display format happens only at the presentation layer.

**Consequence:** No precision drift in aggregation. All cost-related code works with integers.

## ARCH-009: Compact workflow CodingKeys

**Context:** `CompactWorkflowMeta` uses the `required_providers` key, which needs explicit `CodingKeys` mapping.

**Decision:** `CompactWorkflowMeta` has `CodingKeys` for `requiredProviders`. Other compact types (`CompactStage`, `CompactGate`) use only single-word keys and omit `CodingKeys`.

## ARCH-010 / ARCH-011: Compact workflow is inspector-only

**Context:** The compact workflow format (`proposal-to-release.yaml`) uses hyphenated agent aliases (`proposal-writer`) that do not match canonical catalog IDs (`proposal_writer`). It also omits execution-critical fields: `AgentTask.task`, inputs, outputs, `Transition.when` expressions, loop counters, scoring rules, and failure policy.

**Decision:** Compact workflows are **inspector-only** in the foundation layer. They:
- Parse into `CompactWorkflowDefinition` (type-safe Codable)
- Display in the Workflow Inspector as "Compact Preview" with a "preview only, not executable" label
- Undergo structural-only validation (unique IDs, needs references, no cycles)
- Are **not** normalized to `WorkflowDefinition`
- Are **not** validated against the agent catalog

**Consequence:** Compact-to-executable compilation (alias resolution, task derivation, IO binding) is deferred to the workflow execution engine implementation.

## ARCH-PA-002: Derived currentStageID

**Context:** Storing `currentStageID` as a persistent field on `Run` creates divergence risk across retries, skips, blocked states, and resume.

**Decision:** `Run.currentStageID` is a computed property derived from `stageExecutions`, not a stored field. Priority: `running` > `waitingApproval` > `blocked` > `ready` > last `completed`.

**Consequence:** Single authoritative source of truth for current stage. No synchronization bugs between a stored field and the execution collection.

## ARCH-PA-003: Single-target enforcement

**Context:** The app is a single Xcode target organized by folders, not separate Swift modules/packages. `internal` access control does not provide a real boundary.

**Decision:** Enforcement of the `RunRepository` contract is automated, not structural:
1. `@MainActor` serialization prevents races
2. `testNoDirectRunConstruction` recursively scans all `.swift` files for unauthorized `Run(` construction
3. CI grep guard blocks direct insertion at commit time

**Consequence:** Honest about the limitation. Automated checks catch violations early without over-claiming structural enforcement.

## Canonical serialization for provenance hashing

**Context:** Dictionary types like `[String: WorkflowState]` produce non-deterministic key ordering in JSON serialization, causing false drift detection.

**Decision:** `DefinitionHasher.canonicalEncoder` uses:
- `.sortedKeys` — lexicographic key ordering for deterministic output
- `.withoutEscapingSlashes` — consistent slash handling
- `.iso8601` — deterministic date encoding

**Consequence:** Same object always produces the same JSON bytes and the same SHA-256 hash. Verified by tests that encode the same object 100 times.

## ARCH-031: Thin GraphQL-Only UI Rewrite

**Context:** The macOS operator app traditionally read from SwiftData and issued commands through multiple paths (MCP, local services). This created ambiguity about the source of truth and allowed the UI to become a second control plane.

**Decision:** The current macOS UI stop-state is a thin, GraphQL-only read client.
1. Governed SwiftUI surfaces render workflow truth from server-owned GraphQL projections only.
2. The stop-state UI is read-only for non-approval commands: no MCP writes, no non-approval GraphQL mutations, no local mutation fallback.
3. Every removed write control (Start, Cancel, Retry, Resolve Approval) is replaced with diagnostic guidance and identifiers for external workflows.
4. UI state is limited to presentation, server-derived caches, read-refresh state, and freshness handling.

**Consequence:** Single authoritative read plane (GraphQL). Non-approval operational commands move outside the macOS UI to validated MCP workflows. The UI action boundary defines the target action boundary: SwiftUI remains GraphQL-only, approval decisions are the only allowed GraphQL mutations, and all non-approval commands remain MCP-only. Static guards and a machine-readable UI inventory enforce this boundary.

**Current scope.** The [UI action boundary](ui-action-boundary.md) allows two approval mutations. The app reads the [bytes of saved material](immutable-human-approval-presentations.md#reads) from the same daemon over authenticated HTTP and saves a decision on disk for retry. GraphQL remains the only source of workflow state.

## ARCH-037: Owner-aware execution identity

**Context:** Agent executions traditionally assumed stage-ownership. Lead-mediated conflicts require their own agent executions without creating synthetic stages.

**Decision:** Migrate `AgentExecution` to a general owner model with `ownerKind` and `ownerID`. Support `stage_execution` and `lead_conflict_mediation` owners.

**Consequence:** All persistence, quota, retry, artifact, and cost paths must key off durable owner identity. `stageExecutionID` becomes nullable. This enables mediation-owned executions to reuse the same infrastructure as stage-owned executions.

## ARCH-038: Implementation Handoff Status

**Context:** Runs entering implementation (Phase A/B) need to track engine-owned handoff truth separately from simple stage status.

**Decision:** Use `ImplementationHandoffStatus` to track engine-owned handoff truth (`ready`, `blocked_before_code`, `running`).

**Consequence:** Handoff remains engine-owned and deterministic, independent of advisory agent hints.

## ARCH-072: Governed GraphQL Approval Mutations

**Context:** ARCH-031 established a strictly read-only macOS UI. While this ensured a clean boundary, it forced operators to use a separate terminal for every approval gate resolution, even when the UI was already the primary inspection surface.

**Decision:** The thin macOS UI boundary is expanded to include a single governed mutation path for human gate resolution.
1. SwiftUI may resolve pending stage approvals via two specific GraphQL mutations: `approveApproval` and `rejectApproval`.
2. All other operational commands (Start, Cancel, Retry, Reset, Compact, etc.) remain prohibited in the UI and must use MCP/CLI.
3. The server-side routing matrix is the canonical authority for which mutations are allowed for the `ui_operator` principal.
4. The UI remains a "thin client": it renders server-published truth and performs only these governed mutations.

**Consequence:** Improved operator experience for the most common human-in-the-loop action without expanding the UI into a general command-and-control plane. The thin UI boundary is now "read-side and human-gate mutation consumer".

## ARCH-041: Fail-Closed Server Parity Harness and Runtime Publication

**Context:** Thin-client acceptance depends on parity evidence that must be deterministic, same-tree correct, and safe to rerun without stale state or surviving descendants producing false positives.

**Decision:** Implement a generation-scoped, fail-closed parity harness with authoritative runtime publication.
1. **Generation Isolation:** Every rerun creates a new `publication_generation_id` and isolated `target/parity/work/<gen_id>/` roots.
2. **Fail-Closed Ownership:** The harness uses a `parity-control` root with PID + birth-time lease records. Ambiguous or stale owners park in `blocked_manual_recovery` instead of reclaiming optimistically.
3. **Runtime Authority:** The canonical thin-client acceptance switch is the runtime row at `target/parity/publication/current/p031-phase-0-manifest-row.json`, not a tracked doc snapshot.
4. **Provenance Enforcement:** Readiness requires that published `commit_sha` and `tree_id` exactly match the live checkout at evaluation time.

**Consequence:** Same-tree reruns are idempotent and safe. Dirty trees cannot produce ready evidence. Operators have one source of truth for parity readiness that is inherently tied to the current checkout.
