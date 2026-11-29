# P070 Unblocking Decomposition

Date: 2026-09-20. Launch authorized; implementation/release approvals remain separate.

Parent run: `3ebb7bfd-200f-4b5a-bb09-bda6bf96c770`.
Phase 0 beneficiary: `5130f641-768f-45e9-8562-015367637657`.

## Dependency Order

A (rollback), B (inventory), and C (release authority) may start independently.
D starts with a read-only gap map, but final readiness waits for A/B reviewed
integration on an exact shared base and C's supported mappings/confirmed owners.
No scheduler-level cross-run dependency is claimed: existing manual approval
boundaries and explicit operator verification prevent premature admission.
Pending dependencies must not cause repeated provider refinement loops.

The original parent remains owner of HTTP request-correlation extraction.
Do not create a duplicate implementation lane for it. Once A/B/C/D evidence is
ready, the parent still needs a supported revision/review/decomposition
reassessment. Child completion does not authorize automatic unblocking or merge.
The Phase 0 run additionally requires the actual dependency edge to be removed
and fresh review. Historical P106 IDs below are run-local, unrelated to the
repository's OpenCode/Ollama P106.

## Shared Boundaries

Parent: run 3ebb7bfd-200f-4b5a-bb09-bda6bf96c770, idea a7932c0c-8a42-4c3e-b923-1a8ea0c1f82d. Read its current proposal and proposal/decomposition-plan.json under `.chainworks/runs/3ebb7bfd-200f-4b5a-bb09-bda6bf96c770` as read-only source evidence. Historical proposal ID P106 here denotes the parent's request-correlation design, NOT repository P106 OpenCode/Ollama. Do not reuse that number for new checked-in proposals.
User authorized decomposition and launching all child runs to prepare unblocking the parent. Preserve ordinary proposal/implementation/manual-release approval gates; no automatic approvals, merge, remote push, deployment, run cancellation, direct SQLite writes, frozen-snapshot edits, artifact overrides or external side effects. Do not change other runs, P095 preservation, or Green main. Use current canonical agents/workflow and isolated run-owned artifacts/worktrees; preserve all shared dirty work. Tests use scripts/cargo-managed, Swift gates use scripts/test-gate.sh; UI tests remote-only. Keep specs below 2000 physical lines. Do not declare tests/gates executable merely because named in a draft.
Software completion, reviewed integration into a shared base, live proof and parent admission are distinct. Record exact revision, review identity, commit when available, SHA256 evidence and remaining gates; do not invent merge IDs or owners. This child cannot unblock the parent by itself. Required rollout contracts use the actual repository template.

## P070 prerequisite A: neutral rollback-disposition contract

Source candidate: `P106-DECOMP-ROLLBACK-OWNER`.

Extract unchanged RollbackDispositionValidationError, Display implementation, constants, validate_rollback_disposition_v1 and wrap_rollback_disposition_for_readback from graphql-server/src/types/p083.rs into existing domain crate (rollback_disposition module). GraphQL keeps scalar, SDL and presentation/error mapping; MCP tools/runs.rs and reports.rs use the neutral API. Move pure tests, retain boundary tests. Preserve exact behavior, JSON shape, whitelist, validation order and error messages. No new crate, engine/schema changes, permissive validation or architecture waivers. Do not remove graphql-server from MCP Cargo.toml yet: inventory and request-id consumers remain. Read docs/roadmap/2026-09-20-p070-first-architecture-prerequisite.md if available; this inline scope is authoritative even if the note is uncommitted.
Acceptance: characterize valid/invalid/wrapper behavior before extraction; identical outputs/errors afterward; no resolvable graphql_server references in MCP runs.rs/reports.rs; domain has no surface dependencies; focused domain/GraphQL/MCP tests and managed package checks pass. Capture evidence for exact parent base inclusion. Independent of B/C for implementation; shared-source integration occurs only after review.

## P070 prerequisite B: daemon-owned inventory adapter

Source candidate: `P106-DECOMP-INVENTORY-OWNER`.

Move only McpTempArtifactInventoryBackend newtype and its implementation of GraphQL TempArtifactInventoryBackend from mcp-server/src/tools/temp_artifacts.rs into daemon composition. GraphQL retains trait and install/readback semantics; MCP retains unchanged inventory_preview/core inventory behavior; daemon delegates to it and installs one effective backend before serving. Inspect current installer around daemon/src/main.rs and all trait users. No inventory feature expansion, cleanup/delete operations, new schema or trait generalization.
Acceptance: readback/error behavior, request arguments/auth scope, disabled/empty/error paths and inventory results match baseline; tests prove exactly one effective backend installation; MCP inventory code no longer references graphql_server, daemon/package checks pass. Do not remove MCP's GraphQL Cargo dependency until all other consumers are extracted. Independent of A/C; do not touch parent request-id extraction.

## P070 prerequisite C: release authority and evidence mapping

Source candidate: `P106-DECOMP-RELEASE-AUTHORITY`.

Evidence/research/documentation only, no production code changes. Read parent release_closure_contract, especially R1-R4 vs post-admission D1/D2/D3, and current docs/reference/implementation-closeout-readiness.md plus actual schemas/tools. Establish supported authoritative records, exact field names/types, existing authorized write/readback/regeneration operations for support and restoration results. Determine governed-gate applicability to this parent from actual authority, not existence of generic names. Map accountable release/host operators to confirmed identities; do not assign a person or fabricate consent. Missing owner/unsupported carrier is an explicit operator decision, not an excuse for new APIs or invented fields.
Deliver supported mapping/evidence, unknowns and a concise decision request where needed. No live mutation exercises, support observations, revert, or generated claims of successful runtime proof without separate authorization. Do not execute proposal-042 or any release/restoration command merely because the old proposal names it; verify current gate semantics read-only. Preserve accepted-risk lineage without waivers. This lane can begin before A/B. If existing contracts cannot express requirements, return a bounded discrepancy report rather than an endless refinement loop or implementation escalation.

## P070 prerequisite D: reconcile decomposition and freeze readiness

Source candidate: `P106-DECOMP-FREEZE-HOLD-RECONCILIATION`.

Evidence/reconciliation/documentation only; do not edit parent's files, run state, frozen snapshots, authoritative indexes or approvals. Start now by mapping the parent prior generation 79e92819-fcce-4687-bedd-0c1612169ff4:53733e98-a17f-4f7f-8251-930275ce8b35 to current candidate IDs only where evidence proves correspondence. Build a bounded readiness packet referencing sibling A rollback, B inventory and C release authority; this packet is advisory evidence, not a new authoritative tracker/schema.
Final readiness DEPENDS ON reviewed A/B results integrated into an exact common base and supported C mappings/confirmed owners. Verify actual ancestor relationships, evidence hashes, source census (only request-correlation imports may remain), fresh exact-byte review requirements including macOS, and existing S2-S6 order / S7 admission. Do not infer readiness from siblings being started, software-complete or waiting approval. Preserve unresolved identities explicitly; never fill missing fields with placeholders presented as valid.
Deliver initial gap map without polling/spinning/provider loops while dependencies are pending; stop at existing approval/dependency boundary. Complete final evidence only after actual inputs exist and follow-up is authorized. Identify supported parent revision/review/resume operations; if none exists, report it instead of using direct DB/artifact edits. Do not duplicate the parent's HTTP request-correlation implementation. Keep all four original candidate IDs and source references in the packet.

## Launch Records

Recorded after MCP readback. No child run has been declared complete.

| Lane | Idea | Run |
|---|---|---|
| rollback | `a8af7a89-f51c-427c-8cb2-abb9110c0723` | `b0e74a3e-877e-4b6a-8b46-d0c0b587d094` |
| inventory | `f8c2c0a3-8584-4d92-87a9-a2d1ce590dd4` | `2478fbf5-3eb8-4e9d-b805-8b463edf5345` |
| release | `88f16918-5b97-462b-a6df-064239def5ac` | `0d3908d4-b551-47f3-bbb4-eb881ffebac4` |
| reconcile | `22d8c302-1cd2-43f9-b74e-7af0278e76de` | `4520fcf0-373b-4a4a-9654-9aefffea8630` |
