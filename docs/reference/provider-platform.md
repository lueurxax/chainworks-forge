# Provider Platform

Stable reference for provider settings, setup, and diagnostics.

## Purpose

The provider layer is part of the product, not hidden glue.

The app must be able to:

- configure real provider families,
- persist machine-local runtime settings,
- validate the environment before run start,
- freeze provider bindings into the run snapshot,
- normalize receipts and costs,
- and onboard a fresh machine without tribal knowledge.

This document records that implemented baseline as a reference contract.

Related stable docs:

- [provider-binding-truth.md](provider-binding-truth.md)
- [project-workspace-contract.md](project-workspace-contract.md)
- [per-agent-mcp-policy-and-runtime-validation.md](per-agent-mcp-policy-and-runtime-validation.md)
- [acp-runtime-transport.md](acp-runtime-transport.md)

## Supported MVP provider families

The current MVP provider set is normalized into five canonical families for 
consistent capacity management and scheduling:

1. `claude` (aliases: `claude_acp`, `claude_agent`, `claude_agent_acp`)
2. `codex` (aliases: `codex_acp`, `codex_cli`, `codex_cli_acp`, `openai_codex`)
3. `auggie` (aliases: `auggie_acp`)
4. `junie` (alias `junie_acp`)
5. `antigravity` (aliases `antigravity_acp` and `antigravity_cli_acp`)

### Capacity Caps

The control-plane daemon enforces default active-execution caps per provider family to 
prevent saturation and ensure scheduling fairness:

| Family | Default Cap |
|---|---|
| `claude` | 8 |
| `codex` | 10 |
| `auggie` | 1 |
| `junie` | 1 |
| `antigravity` | 4 |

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
The daemon starts ACP sessions using that account. The Swift provider
default uses CLI transport and keeps credentials in the Antigravity
account store.

Set `CHAINWORKS_ANTIGRAVITY_ACP_BINARY` to an absolute executable path
when the daemon needs a specific installation. Otherwise it searches for
`agy` in its inherited PATH, then in `~/.local/bin`, `~/.cargo/bin`, and
standard system and package-manager directories. Relative paths resolve
against the daemon's working directory before it starts a provider
session. System Readiness reads executable availability and the selected
path from the authenticated daemon status. ACP session startup verifies
account access and model selection. [ACP transport](acp-runtime-transport.md) · [Catalog assignments](provider-binding-truth.md#current-catalog-admission)

## Core components

The provider-platform baseline consists of:

| Component | Responsibility |
|---|---|
| `ProviderRegistry` | In-memory runtime registry of configured providers and their latest derived health |
| `ProviderAdapter` layer | Provider-family execution adapters behind the engine boundary |
| `BackendProfileResolverV2` | Resolve catalog backend profiles against configured providers and overrides |
| `AppConfigurationStore` | Persist non-secret machine-local runtime configuration |
| `ProviderSettingsStore` | Persist configured providers and provider preferences |
| `KeychainSecretStore` | Persist secrets outside plain app storage |
| `PreflightService` / diagnostics | Validate provider/platform/workspace readiness before start |
| `SettingsTransferService` | Import/export secret-safe settings packages |
| `SupportBundleExporter` | Export diagnostic bundles distinct from settings transfer |
| `SettingsView` System Readiness segment | Operator-facing health summary for the provider/platform slice (formerly `PilotReadinessView`, now under Settings in the consolidated operator shell) |

## Durable configuration model

Two persisted non-secret stores plus Keychain form the configuration baseline:

1. `AppConfigurationStore`
2. `ProviderSettingsStore`
3. `KeychainSecretStore`

`AppConfiguration` owns:

- `runStorageBasePath`
- `worktreeBasePath`
- `workflowSourcePath`
- `agentCatalogSourcePath`
- `supportBundleExportPath`
- `activeConfigurationSource`

`ProviderSettings` owns:

- configured providers,
- preferred providers by family,
- notification preferences,
- preflight policy.

Secrets never live in YAML or plain app storage.

### Provider settings schema migration

Standard app startup opens `provider-settings.json` in Application Support before daemon registration. Raw version-0 and version-1 JSON is migrated before family decoding: retired Gemini rows, dangling preferences and obsolete imported credential placeholders are removed while other providers and UUIDs survive. Validated cleanup atomically persists version 2; later saves and exports retain the marker. Import applies the same cleanup to nested provider settings before secret validation. Failures preserve the original bytes and show a persistent diagnostic alongside the operator shell. Daemon registration, Runs and history remain available.

## Configuration precedence

Local settings retain machine preferences. Live execution uses daemon-owned catalog resolution and frozen provider bindings; see [provider-binding-truth.md](provider-binding-truth.md).

For local settings, environment variables support initial seeding and explicit development overrides. Daemon executable and capacity overrides follow the [ACP runtime](acp-runtime-transport.md#antigravity-account-and-launch) and [scheduler](rust-control-plane.md#capacity-aware-scheduling) contracts.

The serialized configuration sources are:

- `persisted_settings`
- `seeded_from_env`
- `development_env_override`

Diagnostics and preflight must show which source is active.

## Provider registry and health

Settings → System Readiness reads `daemonStatus.antigravityInstallation { path available }` from the authenticated daemon. Diagnostic detail shows the selected executable. An unavailable status read renders Unknown. The daemon shares that resolver between health and dispatch. [ACP launch](acp-runtime-transport.md#antigravity-account-and-launch) owns launch and account validation.

`ConfiguredProvider` is durable configuration.
`ProviderHealthSnapshot` is derived runtime state.

Health is refreshed:

- on app launch,
- on explicit diagnostics runs,
- before preflight-backed run start,
- after provider settings change.

Health is not treated as persisted truth across relaunch.

The capability model covers:

- streaming,
- tools,
- structured output,
- effort control,
- session resume,
- file editing,
- sandbox hints.

Those capabilities are consumed by:

- diagnostics,
- backend profile validation,
- run-start warnings,
- adapter behavior.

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

Preflight reads from persisted configuration stores, not ad hoc path state.

Preflight consumes ACP-era adapter health, persisted provider configuration, and runtime compatibility truth directly from the provider platform and runtime layers.

## Usage receipts

Providers expose different billing and usage shapes, so the app normalizes them into a common receipt surface.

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

## Settings transfer and support bundles

Settings transfer and support export are separate products.

Settings transfer:

- uses `chainworks-settings.json`,
- includes `transferSchemaVersion`,
- includes app configuration and provider settings,
- never exports secrets,
- carries secret placeholders and remediation on import.

Support bundles:

- are diagnostic exports,
- can include reports, logs, provider verification summary, configuration summary without secrets, artifact index, app version, and adapter versions,
- are not interchangeable with settings transfer.

## Provider setup and readiness surfaces

Provider accounts and CLI installations are set up as the daemon user before execution. [Antigravity account setup](#antigravity-account-setup) describes the replacement provider. Settings → System Readiness shows provider installation and daemon health; diagnostics detail exposes the daemon-selected executable path. The current operator navigation is described in [macos-operator-navigation.md](macos-operator-navigation.md#settings).

## Boundaries

This reference intentionally stops at provider/platform readiness.

It does not define:

- repo-backed delivery configuration,
- writable worktree ownership,
- git/release side-effect execution,
- delivery-specific recovery.

Those remain the responsibility of [full-mvp-delivery.md](full-mvp-delivery.md).
