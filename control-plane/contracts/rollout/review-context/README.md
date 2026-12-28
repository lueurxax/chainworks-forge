# Review-context rollout fixtures

These files are normative synthetic inputs and expected results for the registered `review-context` gate. The [rollout declaration](rollout-contract.json) defines the gate command, fixture paths, hold conditions and operator readback contract.

- `operator-readback.fixture.json` specifies the valid-contract `pass/release` response and the package/count projection shared by run report, MCP, release receipt and the matching GraphQL projection.
- `failure-cases.fixture.json` specifies source loss, denied cached evidence, incomplete split input, independent decisions, replay, and existing-run behavior.

Static sidecar lint checks the declaration and fixture paths. The gate executes these cases against the relevant control-plane owners and compares actual readback projections with these expected results. Runtime receipts and observed results are recorded separately.

`verified_item_count` is the current verified-item gauge at the accepted reviewed revision. `reopened_item_count` counts deduplicated reopen transitions in that reviewed revision. Historical cumulative totals are separate. A reviewer submits `verified` or `open` criterion results. An omitted criterion remains `unverified`; a verified-to-open transition produces the reopen event.

See [Review context](../../../../docs/reference/review-context.md) for implemented behavior. Existing metric names, cutover revision and test identifiers retain their original wire values. Frozen approved payloads that name the retired sidecar path resolve to this canonical declaration only when that legacy asset is absent from their workspace. Existing workspace-owned sidecars retain authority, and unsafe or unreadable legacy paths do not trigger fallback. No second declaration is maintained here.
