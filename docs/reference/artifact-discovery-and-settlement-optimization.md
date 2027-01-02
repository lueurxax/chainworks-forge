# Agent Output Settlement

Stable reference for how Forge takes the results of an agent, settles them and shows what it decided.

## Where results come from

An agent returns its declared outputs in the final `CHAINWORKS_OUTPUT` object, in named block envelopes of its reply, or
through `workflow_outputs.submit`. The accepted bytes are stored in the database. Forge does not read a result from the
workspace, the worktree or the run folder, and no workflow option, retry parameter or operator command changes that. See
[ACP runtime transport](acp-runtime-transport.md#no-output-discovery-on-disk) for the transport and
[structured output envelopes](structured-output-envelope-and-contract-validation.md) for the formats.

One output can have at most 10 MiB. An undeclared, repeated or larger output is refused.

## Agent output settlement

`AgentOutputSettlement` is the outcome for one agent execution.

| Settlement Value | Meaning |
|---|---|
| `none` | No outputs were expected or discovered. |
| `valid_outputs_from_completed_execution` | All required outputs were found and are contract-valid. |
| `valid_outputs_from_failed_execution` | Outputs were found and valid, but the execution itself failed. |
| `valid_outputs_from_repair` | The existing repair path supplied valid required outputs. |
| `missing_required_outputs` | One or more required outputs were not found. |
| `invalid_required_outputs` | Required outputs were found but failed contract validation. |
| `ignored_late_outputs` | Outputs arrived after the source claim was closed or superseded. |

## Discovery diagnostics

Each row of `agent_execution_discovery_diagnostics` holds a `DiscoveryDiagnosticsV1` payload. GraphQL, MCP and the run
report read it together with the runtime facts of the execution.

- A task without declared outputs writes a row with the ACP startup and prompt durations and no decisions.
- A row can also hold `OutputDiscoveryDecision` records, the state of expected outputs before the prompt and the limits of
  a folder scan. These fields are read-only: the current runtime does not write them.

The macOS app reads these diagnostics only through the
[GraphQL read contract](query-projections-and-client-consumption-contract.md).

## Per-execution proposal reviews

A `proposal_review_v1` reply must contain a string `agent_id` matching the routed reviewer. A missing, non-string, unparseable or foreign identity fails output validation, so the review never becomes a record. A reply that names an undeclared output, repeats one, or is too large fails the attempt as `missing_required_outputs`. In both cases the stage keeps the reason in its validation failure record and the source claim closes. The [review ownership gate](test-gates.md#p111-ownership-and-p111-ui) verifies attribution and settlement.

Parallel proposal reviews share the same contract ID. They retain individual artifacts and closed source-generation claims per execution. For an accepted ordinary review, discovery readback reconciles valid runtime facts, including `valid_outputs_from_repair`, with the exact artifact path and SHA-256, matching Run, stage, execution and agent, and the closed claim for the baseline session generation. Readback remains pending when this ownership proof is missing or disagrees. Contracts with a run-wide active generation continue to use that generation for reconciliation.

## Current implementation owners

- `control-plane/crates/acp/src/transport.rs`
- `control-plane/crates/engine/src/workflow_records.rs`
- `control-plane/crates/engine/src/executor.rs`
- `control-plane/crates/domain/src/discovery.rs`
- `control-plane/crates/db/src/repos/agent_execution_discovery_diagnostics.rs`

## Verification baseline

- `control-plane/crates/db/tests/proposal_053_discovery_diagnostics.rs`
- `control-plane/crates/acp/tests/integration.rs`
