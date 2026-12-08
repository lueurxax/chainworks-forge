# Live provider execution

For a new run, select a backend profile from the [agent catalog](../../examples/agents/agents.yaml). The supported live provider families are Claude, Codex and Antigravity. The Rust workflow compiler freezes the binding with the run. The engine schedules the invocation and the ACP adapter launches the subprocess. The macOS app presents the resulting state and evidence.

| Operator question | Where to look |
| --- | --- |
| Which profile was selected and which adapter handled this attempt? | [Provider binding and execution truth](provider-binding-truth.md) |
| What does the subprocess receive, and which tool results can it return? | [ACP transport, bounded handoff and capture](acp-runtime-transport.md) |
| Which directories can the agent use? | [Per-run workspace isolation](per-run-workspace-isolation.md) |
| Can an attempt reuse its session or resume after interruption? | [Session lineage, reuse and reset](session-lineage-reuse-and-operator-reset.md) |
| How does output become a validated artifact? | [Structured output envelope](structured-output-envelope-and-contract-validation.md) |
| What happens when a provider fails? | [Execution truth and recovery](execution-truth-and-recovery.md) |

Older reports can contain Auggie or Junie. For eligible historical Junie code-writer failures, the [fallback policy](../../control-plane/crates/engine/src/provider_health_fallback.rs) selects the Claude builder profile. The original attempt keeps its recorded identity.

Use the [proposal workflow](../../examples/workflows/full-mvp-live.yaml) to inspect its stage and approval boundaries. The [gate catalog](test-gates.md) distinguishes deterministic fixture proof from runs that exercise a live provider.

[First Swift live-provider slice and its original proof scope](https://github.com/lueurxax/chainworks-forge/blob/9ef75093fd6f4aa92d2e2e11ab3cb69e85ecbc9f/docs/reference/live-provider-execution-slice.md).
