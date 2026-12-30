# Chainworks Forge

<p align="center">
  <img src="docs/brand/render/chainworks-forge-readme-hero.png" alt="Chainworks Forge brand hero" width="920" />
</p>

Chainworks Forge is a local-first macOS app for running engineering workflows with agents. A **Run** starts with an idea and a YAML workflow. It freezes the workflow, catalog, provider bindings and artifact paths so an operator can trace a review, approval or retry back to the inputs that produced it.

The project grew out of coordinating agents through Goose. Today the Rust daemon runs **Claude Code, Codex and Antigravity** through ACP. Older reports retain their original provider identities. Eligible historical Junie code-writer retries can use the Claude profile from the frozen catalog. [Live provider execution](docs/reference/live-provider-execution-slice.md)

## What the app does

Use **Ideas** to inspect a request and find its runs. **Definitions** shows the workflow and agent catalog. **Runs** shows stage progress, pending approvals, files for people, artifacts, failure evidence and the final report. **Settings** covers provider setup, diagnostics and system readiness. The app reads daemon projections through GraphQL and can approve or reject a stage. For the implementation approval it opens [saved material](docs/reference/immutable-human-approval-presentations.md) from the daemon, checks it and sends the decision for that exact version. Other operator actions, including starting a run, use authenticated MCP tools. [Operator write paths](docs/reference/p031-operator-write-path-guide.md)

To see what a run can do, follow the proposal, review, implementation and release stages in the [full workflow](examples/workflows/full-mvp-live.yaml). Each task names an agent from the [catalog](examples/agents/agents.yaml), which defines its backend profile, permissions and expected outputs. The engine selects transitions from the frozen graph, commits state in [PostgreSQL](docs/reference/review-storage.md) and uses the artifact transport frozen for the run. [Workflow execution](docs/reference/workflow-execution-engine.md)

## Installation and local setup

Use macOS 26.2 or later and Xcode 26.3 or later. The build uses the repository's [pinned Rust toolchain](rust-toolchain.toml). For a live run, install and configure the ACP runtime for the chosen provider. [Provider setup](docs/reference/provider-platform.md)

```sh
git clone https://github.com/lueurxax/chainworks-forge.git "Chainworks Forge"
cd "Chainworks Forge"
./scripts/test-gate.sh build
open "Chainworks Forge.xcodeproj"
```

Sign in with `agy acp --login` as the daemon user for Antigravity. [Account setup](docs/reference/provider-platform.md#antigravity-account-setup)

Run the app from Xcode and open **Settings** to check readiness. The packaged daemon [installs and manages PostgreSQL](docs/reference/review-storage.md#native-configuration-and-credentials) for execution and recovery. For startup, GraphQL and MCP access, see the [Rust control-plane guide](docs/reference/rust-control-plane.md).

## Test gates

| Task | Command |
| --- | --- |
| List gates and choose a proposal-specific check | `./scripts/test-gate.sh list` |
| Build and run the fast Swift suite | `./scripts/test-gate.sh fast` |
| Check project structure and test selectors | `./scripts/test-gate.sh guardrails` |
| Run a Rust crate's tests from `control-plane/` | `../scripts/cargo-managed test -p engine` or `../scripts/cargo-managed test -p db` |

UI smoke and full sign-off run on the approved remote macOS host. Prepare the matching revision there before collecting evidence. [Gate catalog](docs/reference/test-gates.md) · [Remote UI test execution](docs/reference/agent-ui-test-execution.md)

## Repository layout

| Area | Responsibility |
| --- | --- |
| [SwiftUI app](Chainworks%20Forge) | Operator views, local YAML inspection, GraphQL readback and approval actions |
| [Rust workspace](control-plane) | Workflow compilation, execution, PostgreSQL storage, provider sessions and API boundaries |
| [Examples](examples/README.md) | Workflow YAML, agent catalog and configuration |
| [Documentation](docs/README.md) | Implemented contracts, proposals and verification evidence |

## Current status

[Versioned review findings and agent context](docs/reference/review-context.md) provide immutable review sources, independent criterion decisions, complete refinement inputs, source-authorized readback and controlled v1 enrollment. The semantic proof gate is `review-context`.

The [implemented baseline](docs/reference/current-system-baseline.md) links each subsystem to its contract. For an interrupted run, start with [execution truth and recovery](docs/reference/execution-truth-and-recovery.md). For missing or malformed agent output, see [output contracts and failure evidence](docs/reference/output-contracts-failure-evidence-and-recovery.md). For delivery and release, consult [MVP sign-off](docs/reference/mvp-sign-off.md). Planned work lives in the [roadmap](docs/ROADMAP.md).

## Brand assets

The [brand directory](docs/brand) holds rendered PNG assets; HTML/CSS/JSX/MD brand prototype sources are archived at [3dc91e088/docs/brand](https://github.com/lueurxax/chainworks-forge/tree/3dc91e088504cee81510d40f468ecef246bf0913/docs/brand) (canonical design kit: [design kit v1](docs/reference/chainworks_forge_design_kit_v1.md) and [brand application](docs/reference/design-system-and-brand-application.md)). The macOS target uses the [app icon set](Chainworks%20Forge/Assets.xcassets/AppIcon.appiconset).

Retained proposal drafts and targeted repair are implemented as an opt-in Rust path. See the [canonical contract](docs/reference/retained-proposal-drafts-and-repair.md). Rollout enrollment remains HOLD.
