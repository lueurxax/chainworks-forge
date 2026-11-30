# Forge Steward

Steward compares completed runs to detect changes in timing, rework, quality, cost and stability. Start with the observation and baseline windows for the same workflow family and risk class. Project and stack describe the sample. Check the cohort quality and the implicated runs before acting on a recommendation. An inconclusive window needs more eligible observations.

The daemon computes metrics, writes JSON evidence and persists recommendations independently of optional `system_steward` and `steward_auditor` reports. The [analysis pipeline](steward-analysis-system.md#pipeline) identifies the input owner and order of these operations. The [example configuration](../../examples/steward/steward_config.yaml) defines windows and thresholds.

- To understand why an analysis ran, inspect the [trigger semantics](steward-analysis-system.md#trigger-semantics).
- To retrieve metrics, recommendations and linked runs, use the [GraphQL or MCP read contract](steward-analysis-system.md#northbound-read-contract).
- To verify the deterministic pipeline and optional-agent behavior, run `./scripts/test-gate.sh proposal-049`.

[V1 observer design, metric examples and original SwiftData implementation](https://github.com/lueurxax/chainworks-forge/blob/9ef75093fd6f4aa92d2e2e11ab3cb69e85ecbc9f/docs/reference/forge-steward.md).
