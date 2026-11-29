# Provider Platform

Stable reference for the multi-provider, settings, diagnostics, and pilot-readiness baseline.

## Purpose

The Rust control plane resolves provider bindings, launches ACP providers, and
records execution and usage. The Swift operator shell presents provider capacity
and readiness from daemon projections.

Related stable docs:

- [provider-binding-truth.md](provider-binding-truth.md)
- [project-workspace-contract.md](project-workspace-contract.md)
- [per-agent-mcp-policy-and-runtime-validation.md](per-agent-mcp-policy-and-runtime-validation.md)
- [acp-runtime-transport.md](acp-runtime-transport.md)

## Supported MVP provider families

The current MVP provider set is normalized into five canonical families for 
consistent capacity management and scheduling:

1. `claude` (aliases: `claude_acp`, `claude_agent`, `claude_agent_acp`)
2. `gemini` (aliases: `gemini_acp`, `gemini_cli`, `gemini_cli_acp`)
3. `codex` (aliases: `codex_acp`, `codex_cli`, `codex_cli_acp`, `openai_codex`)
4. `auggie` (aliases: `auggie_acp`)
5. `junie` (aliases: `junie_acp`)

### Capacity Caps

The control-plane daemon enforces default active-execution caps per provider family to 
prevent saturation and ensure scheduling fairness:

| Family | Default Cap |
|---|---|
| `claude` | 8 |
| `gemini` | 4 |
| `codex` | 10 |
| `auggie` | 1 |
| `junie` | 1 |

System-wide, the daemon enforces a global cap of **20 active agent executions** and 
a per-run cap of **4 active agent executions**. Surplus work remains queued 
(backpressured) rather than failing.

The operator should reason about provider family, configured installation/account, model, effort, capabilities, and current health without needing to care about transport internals.

Runtime transport selection and per-agent MCP policy are adjacent contracts, but they are not owned here:

- transport-family and ACP adapter truth live in [acp-runtime-transport.md](acp-runtime-transport.md),
- per-agent MCP policy and requested/predicted/actual runtime truth live in [per-agent-mcp-policy-and-runtime-validation.md](per-agent-mcp-policy-and-runtime-validation.md).

## Core components

| Component | Responsibility |
|---|---|
| Workflow compiler | Resolve catalog backend profiles and freeze planned bindings |
| ACP adapters | Launch provider sessions and interpret runtime evidence |
| Engine scheduler | Enforce provider capacity and persist execution state |
| Settings | Show provider and scheduler health from control-plane readback |

## Immutable provider bindings

Provider choice must freeze at run start.

Each run stores provider binding snapshot data such as:

- configured provider instance,
- provider family,
- model,
- transport,
- effort,
- adapter version,
- operator override data.

`Run.startOptionsJSON` records run-start overrides.
`Run.providerBindingSnapshotJSON` records the resolved immutable binding.

Default rule:

- no silent provider substitution,
- no hidden model fallback,
- no silent effort downgrade.

If the requested binding cannot be satisfied, the system must block or fail explicitly rather than improvising.

## Run-start overrides

Overrides are narrow on purpose.

Allowed:

- provider family or configured provider selection,
- model,
- effort.

Not allowed:

- permission profile,
- workspace policy,
- agent prompt,
- skill reference,
- output contract.

Overrides apply to the current run only and never mutate YAML/catalog definitions.

## Preflight and diagnostics

The operator should learn about problems before issuing a run command externally. The governed macOS UI provides diagnostic preflight readback but does not host the `Start Run` action.

Preflight categories:

1. Catalog
2. Providers
3. Workspace
4. Permissions
5. Environment

`PreflightReport` exposes:

- overall status,
- configuration source,
- checks,
- warnings,
- blocking issues.

**Diagnostic Gate Semantics (UI Read-only):**
- `pass` -> diagnostic green
- `warn` -> diagnostic amber; external start advised only with caution
- `fail` -> diagnostic red; external start likely to fail

The daemon owns runtime readiness and admission. See the [control-plane reference](rust-control-plane.md) for provider launch and preflight behavior.

## Usage receipts

The control plane records provider usage in a common receipt surface.

Per provider-backed `AgentExecution`, the system records:

- provider family,
- configured provider,
- model,
- effort,
- transport,
- token or billed-unit counts when available,
- cost in cents when available,
- latency,
- actual toolchain mapping diagnostics,
- raw receipt payload for debugging.

This makes cost and performance visible in operator surfaces without discarding provider-specific truth.

## Settings and readiness

The Settings tab shows system readiness, provider capacity, and runtime
diagnostics. See [macOS operator navigation](macos-operator-navigation.md#settings)
for the operator surface.

## Boundaries

This reference intentionally stops at provider/platform readiness.

It does not define:

- repo-backed delivery configuration,
- writable worktree ownership,
- git/release side-effect execution,
- delivery-specific recovery.

Those remain the responsibility of [full-mvp-delivery.md](full-mvp-delivery.md).
