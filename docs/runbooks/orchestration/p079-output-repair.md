# Reading output repair records (P079)

Earlier builds tried to repair the output files of a failed agent attempt and recorded each try. Forge now stores results in the database and has no repair lane, so new runs have no such records. Use this page to read the records of earlier runs.

## Where to look

- Run report and MCP `reports.get`: the `output_contract_repair` object of the agent execution.
- GraphQL: `AgentExecution.outputContractRepair`.
- macOS app: the read-only run inspector.

## What the fields mean

- `status` is the outcome of the try. `recovered` means a repaired result was accepted. `blocked`, `failed`, `cancelled` and `skipped` mean the original failure stayed unresolved.
- `initial_failure_class` and `initial_failure_subtype` say why the first answer was rejected.
- `final_output_settlement` says how the outputs were settled.
- `recommended_next_action` is the advice that was recorded at that time.

All values are listed in the [output contract reference](../../reference/output-contracts-failure-evidence-and-recovery.md#outputcontractrepairv1-schema-enums-detail).

## What to do when an output fails now

Open the failed stage and read its validation evidence. Retry the agent with `stages.retry`. The rejected values are available to the new attempt as a private draft together with the names of the missing fields. A run that kept its results in files cannot be continued. Start a new run instead.
