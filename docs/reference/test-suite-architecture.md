# Test suite architecture

Choose a gate by the behavior changed. `./scripts/test-gate.sh list` shows the available gates. The [gate reference](test-gates.md) records their scope, prerequisites and host requirements.

| Change | First check | What it exercises |
| --- | --- | --- |
| Repository layout, scripts or test selection | `./scripts/test-gate.sh guardrails` | Source and gate invariants |
| Operator app or Swift read models | `./scripts/test-gate.sh fast` | Build and selected Swift unit/runtime suites |
| Rust domain, DB or engine | `../scripts/cargo-managed test -p <crate>` from `control-plane` | Crate unit tests, integration targets and doc tests |
| User interaction | Remote `ui-smoke` or the applicable proposal gate | The running app through XCUITest |

## Swift tests

The [unit target](../../Chainworks%20ForgeTests) uses Swift Testing suites, `#expect` for checks and `#require` for values needed by later assertions. Use `@MainActor` for main-actor models and `.serialized` when tests share mutable state. Suite tags are declared in [TestTags.swift](../../Chainworks%20ForgeTests/TestTags.swift).

[TestSupport.swift](../../Chainworks%20ForgeTests/TestSupport.swift) resolves the repository root for file-based checks. [TimelineFixtures.swift](../../Chainworks%20ForgeTests/TimelineFixtures.swift) supplies synthetic timelines. Suites for GraphQL readbacks, process support and daemon lifecycle exercise their own boundary inputs and failures.

The gate script owns the default test selectors. The opt-in `USE_TEST_PLANS=1` path reads [Xcode test plans](../../TestPlans). When moving a suite, check both entry points and verify that its cases actually ran.

## UI and daemon boundaries

[XCUITest screens](../../Chainworks%20ForgeUITests) encapsulate navigation and queries for the ideas list, start-run screen, approval inbox and run progress. Use the [remote macOS UI protocol](agent-ui-test-execution.md) for app-launched proof.

In Rust, persistence scenarios live with [DB](../../control-plane/crates/db/tests), workflow scenarios with [engine](../../control-plane/crates/engine/tests), and transport scenarios with [ACP](../../control-plane/crates/acp). Use a proposal gate when the proof spans the daemon, API and app. A zero-test selector gives no evidence about the scenario.

[Historical Swift suite inventory and mock lanes](https://github.com/lueurxax/chainworks-forge/blob/9ef75093fd6f4aa92d2e2e11ab3cb69e85ecbc9f/docs/reference/test-suite-architecture.md).
