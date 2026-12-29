# P117 rollout declaration and acceptance fixtures

These are design expectations for the remaining P117 work. They are not runtime
receipts or results of E1–E4 and DB1–DB3.

- [Declaration](rollout-contract.json): the proposal's `rollout_contract_v1` sidecar.
- [Operator readback](operator-readback.fixture.json): the expected declaration
  preflight result on run report, MCP, release receipt and GraphQL.
- [Cases](failure-cases.fixture.json): synthetic inputs and expected outcomes for
  the future native gate, including full-cutover hold conditions.

A valid declaration yields `pass/release` for implementation planning. The fixture
keeps `p117_full_cutover_status=hold` and the behavioral gate `not_run`. The shipped
`full-mvp-live` default remains `versioned_api`; existing runs retain their frozen
transport. Closing a proof gate does not rewrite either setting.

Run the existing static validator from the repository root:

```bash
./scripts/lint-rollout-contract control-plane/contracts/rollout/versioned-workflow-api/rollout-contract.json
```

The validator checks declaration shape, safe commands and fixture paths. The
`proposal-117` and `p117` aliases now select the native behavior gate in
`scripts/test-gate.sh`; its [test-gate reference](../../../../docs/reference/test-gates.md#proposal-117p117)
describes the actual owners and report format. The gate must exercise all four
readback lanes, including lossless camelCase GraphQL projection. This directory
remains a declaration and a set of design expectations, not runtime evidence.

Full cutover additionally requires the proposal's E1–E4 and DB1–DB3 trials with
the complete supported workflow/profile matrix and real provider adapters. File
observation must include descendants, arbitrary temporary names and restarts;
external delivery must be independently confirmed. A missing proof, active legacy
file-exchange run or failed relative latency comparison keeps full cutover on hold.

Runtime holds apply to the affected operation: an unreadable required version
pauses its dependent step, an authorization denial reveals no protected material,
and an unknown external effect awaits reconciliation. Rollback closes new
experimental admissions while preserving accepted data and frozen active modes.
P115 storage/search and P116 approval-presentation acceptance retain their owners.
