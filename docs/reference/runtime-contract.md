# Runtime contract

## Starting and continuing a run

The [workflow compiler](../../control-plane/crates/workflow/src/compiler.rs) freezes workflow and catalog inputs for a new run. The engine reads the stored snapshot to continue it. Existing invocations retain their permission, mission and output bindings. See the [engine contract](workflow-execution-engine.md) for transitions, approvals, retry authority and recovery.

The [domain model](domain-model.md) defines distinct lifecycles for runs, stages, agent attempts, system tasks, approvals and side effects. The [PostgreSQL execution store](review-storage.md) holds these records and their projections. The operator app reads state through the daemon.

## Artifacts and workspaces

Artifacts belong to their producing run and attempt. The metadata records the location and provenance of content stored on disk. A retry must preserve evidence from the original attempt.

The [workspace isolation contract](per-run-workspace-isolation.md) defines the run root and write boundaries. The [side-effect ledger](domain-model.md#sideeffect-rust-only) tracks external effects through settlement. Recovery must reconcile outstanding effects before replay.

## Bounded artifact discovery

The system uses a bounded discovery model to minimize startup latency and ensure artifact integrity.

- **Meta-root Bounding**: Discovery is restricted to the run-owned meta-root.
- **Canonical Materialization and Exact-path Reads**: Declared required outputs are primarily returned through `CHAINWORKS_OUTPUT`; after validation, the engine materializes them to canonical paths. Exact-path reads are bounded compatibility readback, not a requirement that write-enabled agents directly write run artifacts.
- **Pre-Prompt Metadata**: Metadata is captured per-execution to ensure freshness.
- **Engine-owned Settlement**: The engine discovery pipeline settles artifacts based on typed expected outputs and discovery decisions.

## Operator decisions and providers

Approval stages persist the outstanding decision. Retry eligibility and limits follow the frozen run policy and durable attempt evidence. Consult [execution truth and recovery](execution-truth-and-recovery.md) for interruption handling, and the [ACP transport](acp-runtime-transport.md#implemented-transport-families) for live adapters and historical identities.

[First runtime specification and SwiftData storage design](https://github.com/lueurxax/chainworks-forge/blob/9ef75093fd6f4aa92d2e2e11ab3cb69e85ecbc9f/docs/reference/runtime-contract.md).
