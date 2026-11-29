# Proposal 106: Local Model Execution via OpenCode ACP and Ollama

| Field | Value |
|---|---|
| Date | 2026-09-19 |
| Status | Draft / Deferred; implementation not authorized |
| Author | Engineering |
| Depends on | ACP runtime transport, provider platform, frozen RunPlan snapshots, per-agent MCP policy, output contracts |
| Target state | An opt-in OpenCode ACP provider executes selected agents using local Ollama models, without Claude Code or a cloud model dependency. |
| Goal | Preserve the option of local agent execution without changing existing provider defaults or starting implementation now. |

## 1. Intent and Current Evidence

The operator requested a proposal only. No installation, model download,
runtime reconfiguration, implementation, or workflow run is authorized by this
document. Reopening implementation requires a separate operator decision.

Chainworks already owns ACP subprocess transport and provider-specific adapters.
Run lifecycle, transitions, approvals, artifact validation, and recovery remain
control-plane responsibilities. The inspected current adapter implementation
does not include OpenCode. Supporting another ACP agent therefore requires
integration work; sharing a wire protocol is not proof of compatibility.

OpenCode documents a native `opencode acp` subprocess endpoint using JSON-RPC
over stdio. Ollama documents an OpenCode integration using its local
OpenAI-compatible HTTP endpoint. These are upstream capabilities, not evidence
that the combined path has passed a Chainworks run.

The development host was observed to have an Apple M5 Pro, 48 GiB memory,
Ollama 0.32.5, and installed local models including Qwen3 8B. This is a dated
feasibility observation, not a supported-hardware promise or a model selection.
Advertised tool support does not establish reliable agent behavior.

## 2. Proposed Direction

```text
Chainworks control plane
  -> existing ACP transport
  -> OpenCode agent (opencode acp)
  -> local Ollama HTTP API
  -> explicitly selected local model
```

ACP connects Chainworks to an agent, not directly to a model inference server.
OpenCode owns the model/tool interaction loop. Ollama owns model inference.
Chainworks remains the authority for orchestration and acceptance of outputs.
Neither Claude Code nor its API compatibility layer is required on this path.

Introduce an explicit OpenCode provider/adapter identity through the existing
provider platform. Do not disguise it as Claude, reuse a Claude-specific
session contract, or implement a separate orchestrator. The exact catalog
fields and persisted/API enum additions require a later contract review;
this draft does not declare a currently valid configuration schema.

### Alternatives

| Approach | Tradeoff | Disposition |
|---|---|---|
| OpenCode ACP + Ollama | Native ACP agent with documented local inference integration; requires adapter qualification. | Preferred direction. |
| Claude ACP + Ollama | May reuse an existing adapter but adds Claude harness and Anthropic API compatibility assumptions. | Not the preferred local path. |
| Direct Ollama API inside Chainworks | Removes the external agent but makes Chainworks implement tool execution and the agent loop; it is not direct ACP. | Out of scope. |

## 3. Bounded Scope and Invariants

- Opt-in for new runs and explicitly selected agents. Existing cloud profiles
  and already-frozen runs retain their behavior.
- Freeze the selected provider, model identity, relevant configuration, and
  capability evidence through existing snapshot/drift mechanisms. Resolve a
  mutable model tag to its observed digest; never silently accept replacement
  weights on resume. Define exact persistence fields before implementation.
- Qualify supported ACP initialization, session creation, model selection,
  streaming, cancellation, process exit, and timeout behavior. Do not infer
  resume, session resurrection, or restricted repair support from ACP alone.
- Preserve existing worktree selection, input-manifest ownership, bounded
  prompt handling, artifact paths, and output-contract validation. An agent's
  success message is not proof of a successful stage.
- Apply the selected agent's MCP and permission policy. OpenCode's inherited
  user/project configuration must not silently enable additional tools,
  plugins, providers, credentials, or MCP servers. Unsupported enforcement
  blocks admission; prompt instructions are not a sandbox.
- Keep local inference local: explicitly select a loopback Ollama endpoint
  and a locally available model. No cloud fallback or automatic download.
  Local inference alone does not make shell tools, MCP, web access, telemetry,
  or plugins offline; a fully offline claim requires separately verified
  network restrictions and configuration isolation.
- Expose redacted diagnostics distinguishing missing executable, unavailable
  endpoint/model, ACP incompatibility, context/resource exhaustion, tool-policy
  rejection, timeout, and invalid output. Reuse existing error semantics where
  possible rather than inventing a parallel failure taxonomy.
- Bound local concurrency initially to one active local invocation and retain
  existing cancellation/watchdog controls. Any cross-run admission mechanism
  must be specified before implementation, not assumed from Ollama queuing.

## 4. Models and Resource Constraints

No model is mandated by this proposal. Qwen3-Coder 30B is a coding-oriented
candidate, not an approved default. Its roughly 19 GB download size is not
total runtime memory: context/KV cache, agent processes, Xcode, and concurrent
workloads consume additional memory.

Ollama's OpenCode documentation currently specifies a context window of at
least 64k. Verify the actual model's supported and configured context before
choosing a probe. Do not assume the installed Qwen3 8B satisfies this condition
or force an unsupported context merely to avoid downloading another model.
Chainworks' UTF-8 prompt-byte limits and model token-context limits are distinct.

Model choice must follow measured tool-use reliability, valid artifact output,
latency, and peak memory on representative bounded tasks. Do not route critical
reviews or replace all existing agents based on model size or advertised tools.

## 5. Cheapest Future Hypothesis Test

Only after separate authorization, test this question: can a pinned OpenCode
version backed exclusively by local Ollama complete one bounded Chainworks ACP
invocation with enforced tools and valid outputs?

1. Record versions, model digest, context configuration, and isolated effective
   configuration; verify no cloud credentials or fallback are required.
2. In a disposable workspace, perform an ACP handshake, read a fixture, and
   produce one contract-valid artifact using an explicitly permitted tool.
3. Exercise a denied tool, cancellation, unavailable Ollama, missing model,
   malformed output, and process failure. Verify bounded termination and
   truthful failure reporting without downloads or cloud fallback.
4. Record effective MCP tools, model identity, output validation, elapsed time,
   and peak memory without retaining secrets or raw private prompts.
5. Stop and evaluate evidence. A standalone probe is not production acceptance
   and does not authorize integration or routing changes.

## 6. Future Acceptance and Rollback

Before implementation readiness, specify adapter registration, catalog/schema
compatibility, frozen identity/drift fields, permission enforcement, local
admission ownership, operator readback, and unsupported session capabilities.
If these grow into independent workstreams, split child proposals first.

Production acceptance would require focused adapter/transport tests and a
controlled end-to-end run proving artifact validation and stage readback.
Negative tests must cover inherited configuration leakage, denied capabilities,
model drift, cancellation, and local resource failure. Existing provider
regressions must remain green under the repository's canonical test gates.

Rollout remains opt-in. Rollback disables new OpenCode dispatch; affected
in-flight runs stop or block through existing lifecycle controls. Never rewrite
a frozen run to another model/provider as an implicit rollback or fallback.

## 7. Non-Goals and Deferred Decisions

- No implementation plan, Worker assignment, installation, benchmark, or model
  download in this proposal-authoring task.
- No custom agent loop, model training, automatic routing, automatic fallback,
  distributed inference, remote Ollama endpoint, or model marketplace UI.
- No changes to the separate Xcode headless MCP work. Using that MCP through
  OpenCode would require its own capability/policy proof, not assumed parity.
- Open questions for reopening: supported OpenCode version, enforceable config
  isolation, required ACP extensions, model/context choice, and acceptable
  latency/memory budgets. These block implementation readiness, not drafting.

## 8. References

Repository contracts:

- [ACP runtime transport](../reference/acp-runtime-transport.md)
- [Provider platform](../reference/provider-platform.md)
- [Per-agent MCP policy](../reference/per-agent-mcp-policy-and-runtime-validation.md)
- [Output contracts and recovery](../reference/output-contracts-failure-evidence-and-recovery.md)
- [ACP adapters](../../control-plane/crates/acp/src/adapters/mod.rs)

Upstream documentation consulted on 2026-09-19; recheck before implementation:

- [OpenCode ACP support](https://opencode.ai/docs/acp/)
- [Ollama integration with OpenCode](https://docs.ollama.com/integrations/opencode)
- [Qwen3-Coder model family](https://ollama.com/library/qwen3-coder)
