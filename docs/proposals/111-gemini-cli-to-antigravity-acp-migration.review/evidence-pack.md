# P111 self-review evidence

Review date 2026-12-07. Mode `proposal-readiness`. Input revision `c1c81a06`.
The working tree contains unrelated edits. This review owns P111 and its review records.

Scope update 2026-12-07: the operator removed dedicated old-Run blocking and effective model/effort/mode verification from P111, and moved new permission enforcement to independent [P112](../112-acp-role-permission-enforcement.md). Original reviewer routing below describes the earlier review; the current dispositions are in the review record.

## Evidence and scope

| ID | Source | Observed fact |
|---|---|---|
| DOC-01 | [P111](../111-gemini-cli-to-antigravity-acp-migration.md) | Removal, cleanup and restoration are ordered implementation checkpoints. |
| DOC-02 | User instructions in this chat | Full irreversible replacement, removal first, intentional breakage and cleanup before adding agy. |
| DOC-03 | Subsequent user instructions in this chat | No dedicated old-Run blocking or effective-configuration verification in P111. New permission enforcement is separate P112 work and does not gate the replacement. |
| BASE-01 | [Intake baseline](../../../.review-baselines/current-system-baseline.md) | Stale transport and provider inventory. Its Goose description is superseded by current source. |
| BASE-02 | [System baseline](../../reference/current-system-baseline.md) | Rust owns live ACP execution. Swift consumes execution evidence and owns local settings. Affected slices refreshed against source. |
| MAP-01 | [Rust workspace](../../../control-plane/Cargo.toml), [provider family](../../../control-plane/crates/domain/src/provider.rs), [capacity](../../../control-plane/crates/engine/src/capacity.rs) | Typed dispatch family and capacity defaults own provider admission. |
| MAP-02 | [ACP transport](../../../control-plane/crates/acp/src/transport.rs), [adapter registry](../../../control-plane/crates/acp/src/manager.rs) | Shared JSON-RPC session/configuration machinery and provider-specific launch registration. |
| MAP-03 | [Settings store](<../../../Chainworks Forge/Providers/ProviderSettingsStore.swift>), [configured provider](<../../../Chainworks Forge/Providers/ConfiguredProvider.swift>) | Raw settings migrations precede typed decode. Load failure can seed defaults and overwrite settings. |
| MAP-04 | [Executor](../../../control-plane/crates/engine/src/executor.rs) | Escalation reads the frozen catalog. Override copies provider, model, effort and execution limits. |
| DATA-01 | [Agent catalog](../../../examples/agents/agents.yaml), [escalation reference](../../reference/escalation-policies.md) | Six Gemini profiles, role permissions, artifact contracts and P058 tier selectors define the change surface. |
| DATA-02 | [Binding reference](../../reference/provider-binding-truth.md), [execution truth](../../reference/execution-truth-and-recovery.md) | Frozen provenance, cancellation, process ownership and unresolved side effects govern retirement. |
| AUTH-01 | [MCP policy](../../reference/per-agent-mcp-policy-and-runtime-validation.md), [output recovery](../../reference/output-contracts-failure-evidence-and-recovery.md) | Requested tools and enforced capabilities are distinct. Restricted repair remains capability gated. |
| OPS-01 | [Test gates](../../reference/test-gates.md), [UI execution policy](../../reference/agent-ui-test-execution.md) | Canonical build/test entry points and remote-only UI tests. |
| OPS-02 | [Daemon lifecycle](../../reference/local-daemon-lifecycle-supervision-and-packaging.md), [cancellation](../../../control-plane/crates/engine/src/cancellation.rs) | App/LaunchAgent supervision can restart workers. Cancellation closes sessions asynchronously and persists its settlement separately from command acknowledgement. |
| DATA-03 | [GraphQL stage types](../../../control-plane/crates/graphql-server/src/types/stage.rs), [Swift repair DTOs](<../../../Chainworks Forge/Engine/Readback/OutputContractRepair/OutputContractRepairEvidence.swift>) | GraphQL unknown provider/adapter values currently become Fixture. Swift already has unknown diagnostic storage. |
| DATA-04 | [Typed settings](<../../../Chainworks Forge/Providers/ProviderSettings.swift>), [settings import](<../../../Chainworks Forge/Support/SettingsTransferService.swift>) | The typed store omits the raw migration marker. Import validates secret placeholders before replacing settings. |
| MAP-05 | [Command handler](../../../control-plane/crates/engine/src/command_handler.rs), [recovery](../../../control-plane/crates/engine/src/recovery.rs) | Retry and startup catchup enqueue work. The original review proposed a new retirement hold; DOC-03 withdraws that requirement. |
| DATA-05 | [DB migration owner](../../../control-plane/crates/db/src/migrate.rs) | SQLx embeds and validates shipped migration history. Editing old migrations would break upgrade/replay consistency. |

Prior P111 review artifacts were absent at intake. The earlier builder check predates the full-removal decision.

## Original fingerprint and reviewer routing

| Tags | Evidence |
|---|---|
| rust-backend, macos, apple-client, shared-api, cross-stack | MAP-01, MAP-02, MAP-03 |
| architecture, persistence, migration, concurrency, background-work | MAP-01, MAP-03, MAP-04, DATA-02 |
| api-contract, auth, security-boundary, rollout | MAP-02, AUTH-01, DOC-01 |
| backward-compatibility, data-loss, idempotency, availability-sensitive, operability-sensitive | MAP-03, MAP-04, DATA-02, DOC-01 |

Five reviewer perspectives cover the affected seams.

| Selected reviewer | Assignment | Evidence |
|---|---|---|
| rust_arch_reviewer | Parent checks provider admission, runtime settings and shared transport contracts. | MAP-01, MAP-02 |
| apple_arch_reviewer | Independent check of settings migration, decoding and operator setup. | MAP-03 |
| api_contract_reviewer | Independent check of ACP, YAML bindings, tools and acceptance. | MAP-02, DATA-01, AUTH-01 |
| chainworks_execution_truth_reviewer | Independent check of old Runs, process retirement, queue and replay. | MAP-04, DATA-02 |
| observability_rollout_reviewer | Parent checks removal checkpoints, cleanup completeness and final evidence. | DOC-01, OPS-01 |

The repo-local reviewer instructions are used for each perspective. Dedicated Rust reliability work overlaps the execution-truth reviewer and Rust architecture check. The security perspective is covered at the ACP/auth boundary by API review. UI/UX reviewers would overlap provider-state review without a new navigation or layout design. Product and performance review have no additional evidenced scope. This selection uses the configured five-reviewer cap.

## Review boundaries

The deletion-first decision is fixed by DOC-02, and current scope follows DOC-03. Live probes from the prior task establish only the protocol observations stated in P111. The original review checked source, contracts and the proposal. Implementation evidence belongs to step 3. No new external research was needed for the source-backed findings. No original finding may reintroduce a withdrawn or deferred requirement into P111 acceptance.

State coverage, completeness and resolved findings are recorded in [the review](proposal-readiness-review.md).
