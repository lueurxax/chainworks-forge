# P070 First Architecture Prerequisite

Date: 2026-09-20. Status: bounded scope selected; implementation not started.
This note is a work definition, not an implementation approval or proof that
either blocked run may advance.

## First Step

Move the existing rollback-disposition readback wrapper, validator, validation
error type, and their pure tests from `graphql-server` into `domain`.
Both MCP and GraphQL consume that single neutral contract implementation.
This is a behavior-preserving extraction, not a rollback-policy redesign.

## Why This Comes First

- Run `5130f641-768f-45e9-8562-015367637657` requires removal of the direct
  `mcp-server -> graphql-server` dependency before its Phase 0 scope can proceed.
- Run `3ebb7bfd-200f-4b5a-bb09-bda6bf96c770` explicitly identifies the
  rollback-disposition relocation as a separately owned prerequisite in
  `proposal/decomposition-plan.json`.
- Current `mcp-server/src/tools/runs.rs` imports the wrapper and validator;
  `mcp-server/src/tools/reports.rs` imports the validator from GraphQL types.
- These are pure JSON contract functions. Their ownership can change without
  changing DB state, provider execution, or the public API.

Historical candidate `P106-DECOMP-ROLLBACK-OWNER` belongs to the run-local
decomposition evidence. It is not repository P106 (OpenCode/Ollama). Preserve
the historical identifier with its source run; do not rename either artifact.
This prerequisite is also not the roadmap's P070-A invocation/settlement work.

## Owned Boundary

- New `control-plane/crates/domain/src/rollback_disposition.rs`, exported from
  the existing domain library.
- Move `RollbackDispositionValidationError`, its Display implementation,
  validation constants, `validate_rollback_disposition_v1`, and
  `wrap_rollback_disposition_for_readback` without semantic edits.
- Retain GraphQL scalar definitions, SDL, and resolver error mapping in
  `graphql-server/src/types/p083.rs`; import or narrowly re-export the neutral
  contract functions as needed to preserve Rust callers.
- Update only the relevant imports/calls in MCP `tools/runs.rs` and
  `tools/reports.rs`, plus focused tests and directly affected references.
- Keep GraphQL scalar tests at the GraphQL boundary; move pure contract tests
  to domain and retain MCP response/error parity coverage.

## Non-Goals

No engine refactor, schema migration, new crate, endpoint, permissions change,
run retry/cancellation, snapshot rewrite, approval bypass, or deployment.
Do not tighten validation, change error text/order, normalize additional fields,
or alter the wrapper's field whitelist as part of moving code.
Do not remove the Cargo dependency prematurely: inventory and request-id
consumers still need separate work. Do not add an architecture waiver.

## Acceptance

1. Before moving code, capture passing/failing JSON cases and current error
   variants/messages, including missing fields, wrong types, extra properties,
   invalid schema/risk, and wrapper handling of inline values.
2. After extraction, the same fixtures produce identical JSON values and
   validation results. GraphQL schema and MCP response/error behavior do not
   change.
3. MCP `tools/runs.rs` and `tools/reports.rs` no longer reference
   `graphql_server`; domain has no GraphQL/MCP dependency.
4. Focused domain, GraphQL, and MCP tests and package checks pass through
   `scripts/cargo-managed`. Record exact source revision and commands/results;
   distinguish pre-existing failures from regressions. No live-provider or UI
   run is needed to establish this extraction.
5. A reviewed commit/evidence identity can be bound to the historical
   prerequisite in a later supported workflow action. Do not mark the entire
   P070 blocker resolved on the strength of this step alone.

## Subsequent Order

1. This rollback-disposition extraction.
2. Move the temporary-inventory integration adapter to daemon composition,
   preserving exactly one effective installation and readback parity.
3. Extract shared HTTP request-correlation identity/middleware into the
   appropriate neutral boundary under its own bounded scope, preserving
   actual Axum extension type identity.
4. Once every consumer has moved, remove the direct Cargo dependency and prove
   the resulting dependency graph on the exact candidate base.
5. Reconcile each run's remaining prerequisites and review/approval gates.
   Release-authority and freeze-hold evidence for the second run remain
   separate obligations, not automatically satisfied by the code moves.

Source evidence: the two run-owned blocker/decomposition artifacts and current
MCP/GraphQL source inspected on 2026-09-20. No historical snapshot was changed.
