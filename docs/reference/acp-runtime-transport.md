# ACP runtime transport

The [ACP transport](../../control-plane/crates/acp/src/transport.rs) exchanges JSON-RPC messages with provider subprocesses over stdio. The [provider adapters](../../control-plane/crates/acp/src/adapters) own launch and session configuration. Run scheduling, approvals, artifact settlement and recovery belong to the [engine](workflow-execution-engine.md).

Agents select a backend profile. The [compiler](../../control-plane/crates/workflow/src/compiler.rs) resolves the provider and model against the catalog and freezes the binding with the run. Read the [binding contract](provider-binding-truth.md) to distinguish the selected profile from the provider recorded for a particular attempt, including a historical fallback. See [MCP policy](per-agent-mcp-policy-and-runtime-validation.md) for permission and readiness rules.

## Bounded input handoff (P049 slice)

The Rust task prompt builder uses a lossless artifact handoff, not summarization
or silent truncation. System instructions, frozen mission/skill authority,
output contracts, task instructions, and the proposal writer's current backlog
authority remain inline. Backlog authority and its input snapshot are derived
from the same bounded capture when building a task. Dispatch still appends the
current backlog authority after a historical retry prompt.

- At most 24 KiB of materialized artifact context is inline in aggregate. The
  builder reduces this budget when mandatory context exceeds 24 KiB, reserving
  16 KiB of the final 64 KiB ceiling for runtime contracts and retry additions.
- Other existing UTF-8 input artifacts are copied in full to
  `<effective-cwd>/.chainworks/input-snapshots/<run-id>/<sha256>.data`.
  Effective cwd follows the actual ACP worktree strategy, including `meta_only`.
- The first-line `CHAINWORKS_INPUT_MANIFEST_V1` JSON records logical name,
  absolute snapshot path, byte count, SHA-256, and run ownership. It is persisted
  with the work-item prompt. `ExecutionRequest.input_manifest` retains the
  structured binding when a repair replaces the prompt; it survives request
  serialization. Continuations recover it from the exact original run/stage/
  execution-owned invocation, not a nearby stage or a guessed latest prompt;
  missing or ambiguous provenance fails closed. No raw input content is copied
  to runtime failure diagnostics.
- Publication uses a private temporary file, sync, mode `0400`, and an atomic
  no-overwrite hard link. Directory-relative opens reject symlinks, nonregular
  files, foreign-owned directories, and group/world-writable directories.
  A matching digest reuses the sealed snapshot; it never overwrites a revision.
- Acquisition is bounded at 16 MiB per source and 64 MiB per task; the manifest
  admits at most 128 references and 64 MiB in total. Unsupported/non-UTF-8,
  nonregular, unreadable, or concurrently changed sources fail closed. Missing
  or empty source inputs retain the existing path-only behavior, not a fabricated
  snapshot, except during historical retry rehydration described below.
  A missing *referenced snapshot* always fails admission.
- After all runtime/retry additions, manager `execute`, `start_session`, and
  `prompt_session`, and provider-session resurrection attach enforce
  **64 KiB of UTF-8 prompt bytes**, including metadata,
  and validate reference ownership, read-root containment, permissions, byte
  count, and digest before adapter lookup, session launch, or prompt reuse.
  An irreducibly large mandatory prompt is rejected, never trimmed.
  Resurrection validates the actual continuation prompt and recovered input
  binding before creating the attach process, not only before the later send.

Admission failures persist an `input_context_preflight` runtime receipt and
`input_context_preflight_failed` supervision classification. They are not
provider timeouts, transport errors, quota events, or missing-output failures.
They must not launch a provider or trigger automatic contract-output/provider
fallback, including an escalation ledger carrying an older trigger. The failed
stage still settles through the normal work-queue/AdvanceRun path for operator
inspection.

Source acquisition/publication failures during prompt construction use the
existing durable prompt-finalization failure record and block the stage/run
before that task is enqueued. They do not leave an empty running stage waiting
for a provider invocation that was never created.

### Historical Targeted Retry Rehydration

`stages.retry` with `agent_execution_id` checks the copied invocation after
adding current proposal-backlog authority. If that historical flat prompt
exceeds 64 KiB, it rebuilds the prompt from the verified frozen run-plan task
before the retry transaction creates a stage or enqueues provider work.
It resolves exactly one task by source stage, task name, and agent; persisted
input/output lists must agree with that task. Current artifacts are captured
again, with no missing/empty/path-only substitute, and the existing bounded
builder retains system/mission/skill instructions and all output contracts.
The current approval rejection and applicable workflow-conflict instruction
are reconstructed from their durable records. Declared outputs are regenerated
from frozen task authority; retry identity, escalation/fallback metadata, and
operator-instruction bindings continue through the existing retry path.
The original work item is unchanged. `p049_prompt_rehydration` records the
replaced prompt's size/digest (including appended backlog context), replacement
size, and frozen-task authority. Rehydrated prompts must leave the 16-KiB
runtime reserve intact (at most 48 KiB before dispatch additions). Before the
retry transaction, the command also budgets the current dispatch backlog,
validated operator instruction, and runtime output contract using the executor's
actual renderers, UUID-sized future execution/session identifiers, and a
conservative 128-byte session-disposition allowance. A projected final prompt
over 64 KiB rejects the command; its admitted size is recorded as
`projected_final_prompt_bytes`. Actual ACP admission still applies after late
operator instructions and runtime contracts, including source changes between
scheduling and dispatch.

No frozen plan, missing/ambiguous task, inconsistent task inputs/outputs,
unavailable required source, or irreducibly oversized mandatory instructions
rejects the command without creating a retry attempt. Already manifest-bound
prompts are not rehydrated, so retry cannot bypass a failed snapshot binding.
Code-writer source-context reconstruction, dynamic fan-out payloads and
`selected_outputs_from` aggregation tasks, owner-only states, and mediation
contexts are outside this bounded rehydration path and
fail closed when oversized. Normal bounded retries and repair/continuation
bindings keep their existing behavior. This does not automatically retry a run
or establish that prompt size was the sole cause of its previous failure.

The reference is lossless input availability, not proof that a provider reasoned
over every byte. The prompt requires full snapshot reads and verification and
prohibits broader permission requests. No provider permissions are expanded.
Read-only content-addressed publication and preflight checks do not provide a
lifetime filesystem sandbox against a hostile process running as the same OS
user; such a process can change ownership-controlled files after admission.
Snapshots must remain available for their run and pending retries/continuations;
this slice adds no independent cleanup or strategy-profile service.

Focused proof, from `control-plane/`:

```bash
../scripts/cargo-managed test -p acp --test input_pressure
../scripts/cargo-managed test -p engine --lib p049_
../scripts/cargo-managed test -p engine --test integration p049_
../scripts/cargo-managed test -p daemon --test proposal_086_mcp_continuation_live_reuse -- --test-threads=1
```

This is a partial P049 implementation; the proposal's
strategy MCP tools, pressure registry, simulation, and automatic adaptation are
not implemented by this slice. A successful fixture is not a live-provider
acceptance claim or authorization to retry a blocked run.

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

#### Bounded Discovery and DiscoveryFilesystem

Broad filesystem discovery is not part of the pre-`initialize` path. Instead of implicit inference from the entire repository or worktree, the system uses a bounded discovery model:

- **DiscoveryFilesystem Ownership**: Shared discovery value-types and filesystem logic live in `domain::discovery`, while policy construction remains engine-owned.
- **Bounded Discovery**: Discovery is restricted to the run meta-root and explicitly declared expected output paths.
- **Pre-Prompt Metadata**: Metadata capture is now a per-execution, per-prompt-turn step for both fresh and reused sessions.
- **Settlement Pipeline**: An engine-owned pipeline settles discovered artifacts based on typed expected outputs and discovery decisions.

[Historical app transport protocol, selection path and proof inventory](https://github.com/lueurxax/chainworks-forge/blob/9ef75093fd6f4aa92d2e2e11ab3cb69e85ecbc9f/docs/reference/acp-runtime-transport.md).
