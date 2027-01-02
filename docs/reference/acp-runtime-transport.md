# ACP runtime transport

The [ACP transport](../../control-plane/crates/acp/src/transport.rs) exchanges JSON-RPC messages with provider subprocesses over stdio. The [provider adapters](../../control-plane/crates/acp/src/adapters) own launch and session configuration. Run scheduling, approvals, artifact settlement and recovery belong to the [engine](workflow-execution-engine.md).

Agents select a backend profile. The [compiler](../../control-plane/crates/workflow/src/compiler.rs) resolves the provider and model against the catalog and freezes the binding with the run. Read the [binding contract](provider-binding-truth.md) to distinguish the selected profile from the provider recorded for a particular attempt, including a historical fallback. See [MCP policy](per-agent-mcp-policy-and-runtime-validation.md) for permission and readiness rules.

## Bounded input handoff (P049 slice)

An agent gets its inputs from the database, in the request itself. Forge does not write
input files and does not point an agent at one.

- The prompt carries the instructions, output contracts, mission and skill context and
  the current backlog authority.
- Each accepted input travels as its own ACP text block,
  `{"forge_workflow_input": {name, generation, sha256, content}}`. External waits of a
  review travel the same way as `forge_review_external_waits`.
- A prompt is at most 64 KiB of UTF-8. A request admits at most 128 input records,
  16 MiB each and 64 MiB in total. A larger request is rejected, never trimmed.
- Every record is checked against its digest before the adapter is looked up, a session
  starts or a prompt is reused. A request with records may not declare output paths.

A failed check saves a runtime receipt with the phase `input_context_preflight` and the
classification `input_context_preflight_failed`. No provider starts, and no provider
fallback follows. The failed stage settles in the ordinary way for the operator.

### Targeted retry of a large prompt

`stages.retry` with `agent_execution_id` measures the copied prompt together with the
current backlog authority. When it is over 64 KiB, Forge rebuilds the prompt from the
task in the frozen run plan before the retry transaction creates a stage. It must find
exactly one task by source stage, task name and agent, with the same inputs and outputs.
The current approval rejection and workflow-conflict instruction come from their
records. The rebuilt prompt leaves a 16 KiB reserve for runtime additions.
`p049_prompt_rehydration` records the size and digest of the replaced prompt and the
size of the new one. The source work item does not change.

The command rejects the retry without creating an attempt when the plan is missing, the
task is ambiguous or its mandatory instructions are still too large. Code-writer,
mediation and `selected_outputs_from` tasks are not rebuilt.

Focused proof, from `control-plane/`:

```bash
../scripts/cargo-managed test -p acp --lib input_context
../scripts/cargo-managed test -p engine --lib p049_
../scripts/cargo-managed test -p engine --test integration p049_
```

## Catalog-owned runtime profiles

Runtime profile intent is stored in the agent catalog, not invented in view code or machine-local settings.

The [agent catalog](../../examples/agents/agents.yaml) declares these runtime-profile fields:

- `capability_class`
- `adapter_family`
- `requires`
- `transport_kind`
- `mcp_realization_path`

Current repo-backed runtime profiles are:

| Runtime profile | Adapter family | Capability class | Transport kind | MCP realization |
|---|---|---|---|---|
| `claude_agent_acp` | `claude_agent_acp` | `operator_grade` | `acp_stdio` | `acp_native` |
| `antigravity_cli_acp` | `antigravity_cli_acp` | `control_capable` | `acp_stdio` | `acp_native` |
| `codex_acp` | `codex_acp` | `operator_grade` | `acp_stdio` | `acp_native` |

`RuntimeProfile.requires` is a normative capability map — it gates launch, startup preflight, and MCP-policy reconciliation. Profiles that are known but missing required capabilities block run execution via the deterministic readiness contract. Disabled, configured, and unavailable states remain distinct in operator-facing surfaces (not collapsed into a single message path).

## Implemented transport families

### ACP-native adapters

The Rust control plane owns live ACP subprocess execution. Provider adapters
are normalized into three live provider families for capacity management and
backpressure:

- `ClaudeAgentAdapter` (canonical: `claude`)
- `AntigravityAdapter` (canonical: `antigravity`)
- `CodexAdapter` (canonical: `codex`)

Shared ACP plumbing lives in `control-plane/crates/acp/src/transport.rs`.
Auggie and Junie provider identities survive in historical records. Their live
adapters are retired.

### Closing a session

The daemon lets an agent leave by itself, in this order:

1. It sends `session/close` and waits up to 2 seconds for the answer.
2. It closes the input of the agent. Agents leave at the end of their input, not
   after `session/close`. The Codex adapter never leaves if its input ends before
   it answered.
3. It waits until the whole process group is gone, up to 5 seconds from the
   start. Claude itself outlives its adapter by two to three seconds and can
   still use the work directory and the files of its session.
4. What is left then gets `SIGTERM`, and `SIGKILL` 2 seconds later. This includes
   commands that the agent left running in its group. After a crash this step
   comes at once: nobody is left to ask.

A close takes 8 seconds at most. Without a model prompt, Claude and Codex took 2
seconds and Antigravity 3.5. A stage that used an agent once is settled after
that close. When the daemon stops, it closes all sessions at the same time and
gives them 5 seconds together. An interrupted close stops the group at once. See
[Agent process end](execution-truth-and-recovery.md#agent-process-end) for what
is recorded.

### Antigravity account and launch

Catalog provider `antigravity_acp` selects runtime profile `antigravity_cli_acp`: `control_capable`, `acp_stdio`, `acp_native`, with streaming and tools required. The daemon resolves `CHAINWORKS_ANTIGRAVITY_ACP_BINARY` or `agy` before changing to the execution root. Bare names select the first executable regular file in inherited PATH, user local/Cargo bin directories, then standard directories. Explicit paths resolve directly. Health, fingerprinting, HTTP capability probing and launch use the same absolute selection.

The daemon user's interactive setup is `agy acp --login`. Runtime launches use `agy acp` in the assigned execution
root and pass the resolved metadata directory using `--add-dir` when it lies
outside that root. HTTP MCP uses `--process-per-session`. The Xcode broker
checks that the same launch specification advertises HTTP before acquiring a lease.

The adapter uses the daemon user's normal account state. It reads
`~/.gemini/antigravity-cli/settings.json`. It rejects `modelProvider: gemini`
and requires `useG1Credits` to be absent or false. It removes `GEMINI_API_KEY`, `GOOGLE_API_KEY`, and
`AGY_ADC_AUTH` from the process environment. The operator signs in with the
approved subscription. The adapter sends the configured model and
`thought_level` in that order after `session/new`. A rejection fails the
assignment before the prompt. Active Antigravity executions share a
family cap of four by default, configurable via
`CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_ANTIGRAVITY`.

### Bounded Tool Output And Safe Search

The ACP transport consults the runtime-owned safe-search policy before granting
provider permission for broad shell discovery. Repo/worktree-root `rg` and
`find` commands are denied with the typed
`tool_output_budget_preflight_denied` error unless they narrow the search path
or include the complete generated/build-root denylist. This denial happens
before output reaches provider context and does not quarantine the session.

Provider-local activity monitoring and Codex wrapper output markers classify
escaped unbounded output as `tool_output_budget_exceeded` or
`codex_unbounded_tool_output` before generic provider fallback. Those failures
poison the provider session and require fresh-session retry. The durable policy,
denylist, wrapper caps, failure codes, quarantine behavior, and health readback
are specified in
[bounded-tool-output-and-safe-search-policy.md](bounded-tool-output-and-safe-search-policy.md).

The retired Junie canary archive (retained in Git history) preserved the
native strict JSON and ACP structured-output observations, including historical
`code_writer` preflight, launch and settlement receipts. The
[P090 fixture gate](test-gates.md#proposal-090p090) checks their readback contract
and provider-neutral completion handling without a live provider.

When an invocation declares `requires_xcode_host_execution` or
`xcode_shim_injection_signal`, the engine treats that as a brokered `xcode` MCP
requirement before ACP startup. This forces Xcode MCP lease acquisition and
warm-up to happen before the provider subprocess receives the task; if the
broker or registry is unavailable, the invocation fails closed before the agent
is launched.

Runtime provider subprocesses start with cwd set to the active execution root:
the run worktree for explicit `dedicated` or `shared_implementation_worktree`
strategies, including read-only work. A missing required worktree is an error
before a new, reused or resurrected provider session is admitted. Legacy
write-enabled requests without an explicit required strategy use the worktree
when present and retain the repository fallback when it is absent; other
legacy read-only requests use `workspace_root`.

The domain root selector is shared by engine session policy, provider process
and `session/new` setup, Claude transcript lookup, and the
Xcode shim grant. Engine Xcode MCP context uses that effective root and cannot
retain a stale registry root instead. All provider launches use the shared root
selector; the retired Junie cwd/cache preflight no longer changes it.
The headless Xcode route additionally
pins root/project filesystem identities, prepares before session-policy reuse,
and commits an invocation-scoped binding before provider startup. It requires
separate project trust and explicit frozen read/gate capabilities. This is
routing and cooperative authority for trusted projects, not filesystem
confinement. See [headless runtime](xcode-headless-runtime.md).

### Provider session-store capture

When the engine preserves provider-native session-store evidence for failed
settlement, the ACP session layer stages provider files and finalizes them into
the app-support session-store archive. For Claude, finalization refreshes the
staged copy from the live native store by `provider_session_id` immediately
before archiving. This prevents a long final
assistant response from being archived a few JSONL lines behind the terminal
response that the engine actually settled.

Session-store archives are forensic evidence, not the primary output channel.
The primary channel remains the terminal ACP completion text and extracted
`CHAINWORKS_OUTPUT`; when session-store recovery supplies a final response, the
engine still applies the same declared-output extraction, validation, and repair
rules described in
[structured-output-envelope-and-contract-validation.md](structured-output-envelope-and-contract-validation.md).

Permission auto-grant prefers provider-declared read-only allowlist options
before falling back to one-shot approval. This preserves autonomous operation
without repeatedly exercising fragile terminal approval round-trips for safe
read-only commands such as `cat`, `ls`, and `grep`.

If an ACP session fails by idle/progress timeout after provider progress and the
runtime receipt's final events include streamed text or a diff update, the
engine records the failure as a recoverable handoff gap instead of an ordinary
provider timeout. The persisted runtime facts use
`failure_kind = missing_required_outputs`,
`supervision_classification = recoverable_handoff_gap_after_provider_progress`,
and `transport_error_code = ACP_HANDOFF_IDLE_AFTER_DIFF`. Permission waits still
win first: an ungranted permission request remains classified as
`waiting_on_permission_roundtrip`.

The Swift app process does not spawn live ACP providers. It reads durable run
truth through GraphQL and disk-backed artifacts, and its local transport factory
rejects live ACP adapter families.

#### Toolchain Cache Mapping

The ACP layer manages the isolation of toolchain-specific build and cache roots, including Xcode DerivedData and Go caches. This section is the stable owner for provider-launched toolchain cache mapping behavior.

- **Environment Redirection**: ACP adapters derive the appropriate toolchain root based on the agent's `toolchain_cache_policy` and session/run scope. They publish `CHAINWORKS_TOOLCHAIN_HOME` and `TOOLCHAIN_HOME` and apply family-specific redirection (e.g., `-derivedDataPath` for Xcode, `GOCACHE` for Go).
- **Cargo Targets**: Every launch gets the Cargo target folder of the checkout that the agent builds. The folder is chosen before the capability fingerprint is recorded, so the capability probe and the launch use the same one. See [build cache lifecycle](test-gates.md#build-cache-lifecycle).
- **Exclusive Serialization**: For run-scoped Xcode work, the host-executor path acquires an exclusive per-run lease to prevent concurrent mutation of the same DerivedData root.
- **Diagnostics**: Adapters capture setup and mapping metadata, stored as `actualToolchainMappingDiagnostics` on the execution record.
- **Apple Read Adapter**: Swift operator-facing consumers decode toolchain mapping truth through `ToolchainMappingReadAdapter` to ensure consistent handling of frozen-snapshot compatibility and legacy sentinels.

#### No output discovery on disk

Forge does not look for results in the workspace, the worktree or the run folder. A
result arrives in the final `CHAINWORKS_OUTPUT` object or through
`workflow_outputs.submit`. A file with the name of a declared output has no effect.

[Historical app transport protocol, selection path and proof inventory](https://github.com/lueurxax/chainworks-forge/blob/9ef75093fd6f4aa92d2e2e11ab3cb69e85ecbc9f/docs/reference/acp-runtime-transport.md).
