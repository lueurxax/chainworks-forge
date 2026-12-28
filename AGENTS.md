# Chainworks Forge

Chainworks Forge runs YAML-defined agent workflows from an idea through approvals to a durable report. Operators use the macOS SwiftUI app in `Chainworks Forge/`. The Rust daemon in `control-plane/` owns live orchestration, PostgreSQL persistence, GraphQL/MCP boundaries and ACP provider processes. New runs use Antigravity, Claude or Codex. Old reports retain their provider identities. Eligible historical Junie code-writer retries resolve Claude from the frozen catalog.

## Build and test

- Use `./scripts/test-gate.sh list` to choose a Swift or proposal gate. Use the gate script for Xcode tests. `fast` is the default development gate, `guardrails` checks source without building, `build` compiles, and `full` is the sign-off gate.
- Run UI tests and the full sign-off gate on an approved remote Mac. For example, `ssh test@SMacBook.local "cd '/Users/test/chainworks-remote' && ./scripts/test-gate.sh ui-smoke"`. Follow the host and source preparation rules in [UI test execution](docs/reference/agent-ui-test-execution.md) and [test gates](docs/reference/test-gates.md).
- Use the managed Cargo cache for all Rust work. From `control-plane/` run `../scripts/cargo-managed build`, `../scripts/cargo-managed test` or `../scripts/cargo-managed test -p engine <name>`. For an interactive shell, source `scripts/cargo-cache-env.sh` at the repository root first. A worktree-local target requires an explicit one-off cache diagnosis and `CHAINWORKS_ALLOW_LOCAL_CARGO_TARGET_DIR=1`.
- The P027 regression gate is `./scripts/test-gate.sh proposal-027`. Open `Chainworks Forge.xcodeproj` with Xcode 26.3 or later. The deployment minimum is macOS 26.2.

## Where to work

| Change | Owning source |
| --- | --- |
| Workflow compilation, snapshots and YAML | `control-plane/crates/workflow/`, [workflow example](examples/workflows/full-mvp-live.yaml), [agent catalog](examples/agents/agents.yaml) |
| Commands, transitions and work-queue execution | `control-plane/crates/engine/src/{command_handler,orchestrator,executor}.rs` |
| Output discovery and settlement | `control-plane/crates/engine/src/executor/output_discovery.rs` |
| Provider launches and JSON-RPC transport | `control-plane/crates/acp/src/adapters/`, `control-plane/crates/acp/src/transport.rs` |
| Storage, authorization and wire contracts | `control-plane/crates/{db,auth,domain,graphql-server,mcp-server}/` |
| macOS operator views and readback | `Chainworks Forge/Views/`, `Chainworks Forge/Engine/Readback/` |

Engine integration scenarios live under `control-plane/crates/engine/tests/integration/`. Their test target is `integration` and existing exact-name selectors work.

## Runtime contracts

- Freeze workflow, catalog, provider bindings and path templates at run start. Preserve the explicit drift decision on resume. Keep one active run per idea and create live runs through the daemon start command. [Architecture decisions](docs/reference/architecture-decisions.md)
- Read accepted versions and the active artifact index from PostgreSQL. For file-backed outputs, resolve paths against the frozen artifact map. Treat exported indexes as projections. [Workflow execution](docs/reference/workflow-execution-engine.md)
- Handle ACP permission requests by method before matching terminal response IDs. Preserve the transport's permission policy, including selection of the first permitted `allow_once` option. Codex uses an isolated runtime home. Goose remains a migration concern. [ACP transport](docs/reference/acp-runtime-transport.md)
- SwiftUI reads and subscribes through GraphQL. Its mutations are `approveApproval` and `rejectApproval`. Other operator commands use external MCP. [UI action boundary](docs/reference/ui-action-boundary.md)
- Keep same-session output repair fail-closed for advisory-only production providers. Preserve historical evidence, bounded recovery and redaction. [Output repair and recovery](docs/reference/output-contracts-failure-evidence-and-recovery.md)
- See the [Rust control plane](docs/reference/rust-control-plane.md) for startup and the local GraphQL/MCP endpoints. The [storage reference](docs/reference/review-storage.md) covers managed PostgreSQL, recovery and the isolated `review-storage` gate. MCP uses the bearer token configured in `.mcp.json`.

## Proposals and evidence

Before proposal work, read [the proposal instructions](docs/proposals/AGENTS.md). Read [the documentation index](docs/README.md) or [the implemented baseline](docs/reference/current-system-baseline.md) for the relevant subsystem. Implemented behavior belongs in `docs/reference/` and active design in `docs/proposals/`; temporary gate evidence is retired after implementation closeout (retained in Git history) and must not be referenced by code or tests. Retire an Implemented/Ready proposal into its reference, keeping its history in Git.

Measure active proposals and designs with `wc -l`. At 2,000 physical lines, stop substantive edits and readiness review until the document is decomposed. Reviewers treat this as a scope blocker. An over-limit file may receive only corrections needed for the split.

Keep the parent as an index of the problem, shared invariants, dependency order, cheapest useful hypothesis test, minimal acceptance criteria and child links. Give each independent contract, migration, UI slice, proof or rollout phase its own scope, acceptance criteria, gate and lifecycle. The limit applies to active designs. Generated evidence, implementation audits and canonical references have separate purposes.
