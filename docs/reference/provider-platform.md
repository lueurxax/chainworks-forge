# Provider Platform

Stable reference for provider settings, setup and daemon diagnostics.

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

Live admission and capacity management use three canonical provider families:

1. `claude` (aliases: `claude_acp`, `claude_agent`, `claude_agent_acp`)
2. `antigravity` (aliases: `antigravity_acp`, `antigravity_cli_acp`)
3. `codex` (aliases: `codex_acp`, `codex_cli`, `codex_cli_acp`, `openai_codex`)

Existing Auggie and Junie runs and receipts retain their recorded provider
identities for readback. Live execution for those providers is retired.

### Capacity Caps

The control-plane daemon enforces default active-execution caps per provider family to
prevent saturation and ensure scheduling fairness:

| Family | Default Cap |
|---|---|
| `claude` | 8 |
| `antigravity` | 4 |
| `codex` | 10 |

System-wide, the daemon enforces a global cap of **20 active agent executions** and
a per-run cap of **4 active agent executions**. Surplus work remains queued
(backpressured) rather than failing.

The operator should reason about provider family, configured installation/account, model, effort, capabilities, and current health without needing to care about transport internals.

Runtime transport selection and per-agent MCP policy are adjacent contracts, but they are not owned here:

- transport-family and ACP adapter truth live in [acp-runtime-transport.md](acp-runtime-transport.md),
- per-agent MCP policy and requested/predicted/actual runtime truth live in [per-agent-mcp-policy-and-runtime-validation.md](per-agent-mcp-policy-and-runtime-validation.md).

## Antigravity account setup

Install `agy` for the user who runs the Chainworks daemon, then run
`agy acp --login` as that user. The login command exits after sign-in.
The daemon starts ACP sessions using that account. Credentials remain in the
Antigravity account store.

Set `CHAINWORKS_ANTIGRAVITY_ACP_BINARY` to an absolute executable path
when the daemon needs a specific installation. Otherwise it searches for
`agy` in its inherited PATH, then in `~/.local/bin`, `~/.cargo/bin`, and
standard system and package-manager directories. Relative paths resolve
against the daemon's working directory before it starts a provider
session. System Readiness reads executable availability and the selected
path from the authenticated daemon status. ACP session startup verifies
account access and model selection. [ACP transport](acp-runtime-transport.md) · [Catalog assignments](provider-binding-truth.md#current-catalog-admission)

## Core components

| Component | Responsibility |
|---|---|
| Workflow compiler | Resolve catalog backend profiles and freeze planned bindings |
| ACP adapters | Launch provider sessions and interpret runtime evidence |
| Engine scheduler | Enforce provider capacity and persist execution state |
| Settings | Show provider and scheduler health from control-plane readback |

## Retained provider settings compatibility

The Swift app retains the data and migration boundary needed to read existing
`provider-settings.json` and settings packages. These settings preserve local
preferences; the Rust daemon owns live provider selection, launch, capacity and
usage. The removed Swift provider execution stack, provider wizard and provider
health registry are not runtime authorities.

The settings package API remains programmatic. The current Settings surface does
not expose an import/export workflow. Package exports omit secret values and
retain credential placeholders for validation on import.

Standard app startup opens `provider-settings.json` in Application Support before
daemon registration. Raw version-0 and version-1 JSON is migrated before family
decoding: retired Gemini rows, dangling preferences and obsolete imported
credential placeholders are removed while other providers and UUIDs survive.
Validated cleanup atomically persists version 2; later saves and exports retain
the marker. Imported compatibility packages apply the same cleanup to nested
provider settings before secret validation. Failures preserve the original bytes
and show a persistent diagnostic alongside the operator shell. Daemon
registration, Runs and history remain available.

## Installation health

Settings → System Readiness reads
`daemonStatus.antigravityInstallation { path available }` from the authenticated
daemon. Diagnostic detail shows the selected executable. An unavailable status
read renders Unknown. The daemon shares that resolver between health and
dispatch. [ACP launch](acp-runtime-transport.md#antigravity-account-and-launch)
owns launch and account validation.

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
