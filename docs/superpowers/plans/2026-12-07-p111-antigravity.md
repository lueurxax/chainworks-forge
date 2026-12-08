# P111 implementation plan

Historical implementation plan. Execution is complete; current behavior is owned by the [ACP runtime](../../reference/acp-runtime-transport.md), [provider platform](../../reference/provider-platform.md), [provider bindings](../../reference/provider-binding-truth.md) and [artifact settlement](../../reference/artifact-discovery-and-settlement-optimization.md). Readiness and retained proof are indexed by the [closeout record](../../evidence/111-gemini-cli-to-antigravity-acp-migration/closeout.md). The checklists below preserve the original plan.

> For agentic workers: use `superpowers:subagent-driven-development` for execution and task reviews. The parent owns host maintenance and final integration.

**Goal:** Retire Gemini CLI completely, prove removal, then restore every affected Forge assignment with Antigravity.
**Architecture:** Keep existing ACP transport, runtime ownership, catalog compilation and frozen MCP semantics. Replace the provider at those existing boundaries.
**Tech stack:** Rust, Swift/SwiftUI, SQLite, YAML, shell.
**Historical spec:** `46cc685bd:docs/proposals/111-gemini-cli-to-antigravity-acp-migration.md`. Implemented behavior and acceptance are recorded in the [restoration checkpoint](../../evidence/111-gemini-cli-to-antigravity-acp-migration/restoration-checkpoint.md).

## Global Constraints

- Strict order: deletion commit; cleanup commit while affected workflows remain broken; only then Antigravity implementation.
- Zero pilots, Gemini aliases, compatibility adapters or fallback to another billable backend after Antigravity attempts.
- No dedicated old-Run retirement blocking; no effective model/effort/mode verification; no new permission enforcement. P112 is independent and deferred.
- Preserve unrelated work, historical identities, artifacts, frozen MCP policy, existing restricted-repair gates and all published SQL migration bytes.
- Host maintenance follows P111 lifecycle controls and process-fate evidence before executable removal. Preserve shared Antigravity-owned state in `~/.gemini/`.
- Rust uses `scripts/cargo-managed`; Swift uses `scripts/test-gate.sh`; UI automation runs only on the approved remote host. Release push/upload acceptance uses simulated side effects.
- No shared-branch push or real release side effects in this implementation task. Prepare the matched installation and evidence locally.

## Review Focus

Deletion completeness and stage order; non-destructive settings migration; historical raw identity; real launch/auth behavior; MCP capability before lease; terminal escalation; existing coverage preserved.

### Task 1: Delete the provider

**Files:** Rust Gemini adapter/registry/domain families; Swift Gemini adapter/provider enum/registry/default entry; production `examples/agents/agents.yaml`; deletion checkpoint evidence.
**Interfaces:** Intentionally leaves references and missing catalog bindings for Task 2. No replacement integration.

- [ ] Delete `control-plane/crates/acp/src/adapters/gemini.rs`, its registration/module, Rust provider family/aliases/executable override, and Gemini-only family enumeration entries.
- [ ] Delete `Chainworks Forge/Providers/GeminiACPProviderAdapter.swift`, its registration, `.geminiACP` enum case and default settings entry.
- [ ] Remove Gemini runtime/backend profile definitions from the production catalog; leave missing bindings visible for this checkpoint.
- [ ] Do not add Antigravity implementation, substitute aliases, switches or placeholder adapters.
- [ ] Parent inventories/stops managed hosts and removes owned CLI packages. Do not mutate host state from this worker.
- [ ] Record an expected build or catalog-start failure against the deletion commit. Include approved P111/P112 docs and this plan if still uncommitted. Commit subject: `Remove Gemini CLI provider before replacement`.
- [ ] Verify `git diff --check`; run managed Cargo check or a focused compiler proof and capture failure. Intentional red is required here, not a task defect.

### Task 2: Clean dependencies and settings

**Files:** Remaining provider references in Rust/Swift, YAML, tests, scripts, packaging and active docs; ProviderSettings.swift, ProviderSettingsStore.swift, SettingsTransferService.swift; GraphQL repair types and Swift repair DTOs; cleanup evidence.
**Interfaces:** Removes all executable Gemini paths and prepares generic historical readback. Affected assignments remain incomplete until Task 3/4.

- [ ] Search tracked and delivery-relevant untracked files for retired aliases, profile IDs, executable overrides and CLI instructions. Remove old retry/quota/timeout/fallback behavior, dangling bindings/tiers/selectors, mocks and obsolete tests. Preserve shared ACP contract tests by using an existing supported fixture/provider.
- [ ] Implement version-2 raw settings cleanup before typed decoding for local files and nested imported providerSettings. Cover version 0 conversions without deleted enums, retired entries/UUID references/secret placeholders, marker persistence, atomic validated cleanup, idempotency and fail-preserving original bytes/current settings without seeded-default overwrite.
- [ ] Add generic unknown repair provider/adapter typed readback with raw identity; update GraphQL and Swift together. Retired IDs may survive only as historical raw data/removal fixtures, never Fixture substitution.
- [ ] Preserve every published SQL migration byte. Do not add Antigravity source/config yet.
- [ ] Use meaningful test-first settings/readback tests and appropriate focused gates. Record expected incomplete default catalog behavior.
- [ ] Produce cleanup inventory: each retained match has a file and allowed purpose. Prove zero install/configure/select/launch paths for Gemini, including shipped/package copies, with parent host evidence.
- [ ] Commit cleanup separately and record its hash before restoration begins.

### Task 3: Restore Rust runtime and persistence with Antigravity

**Files:** ACP adapter/manager/launch spec/transport, domain family and repair types, engine receipts/capacity, GraphQL values, new SQL migration and focused Rust tests.
**Interfaces:** New family `antigravity`, catalog `antigravity_acp`, runtime profile `antigravity_cli_acp`; existing config/MCP/capacity contracts reused.

- [ ] Add family to complete scheduler set with cap 4 and existing `CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_ANTIGRAVITY` loading; retain global/per-Run limits.
- [ ] Resolve `CHAINWORKS_ANTIGRAVITY_ACP_BINARY` or `agy`; launch `agy acp` in execution root, metadata `--add-dir` where needed, `--process-per-session` for client HTTP MCP. Probe/dispatch use the same effective spec; HTTP capability gates Xcode lease.
- [ ] Verify current CLI auth behavior. Require signed-in account; reject direct Gemini API-key mode, strip its credentials from child env and disable metered Cloud fallback. Do not invent flags.
- [ ] Forward model and `thought_level` through shared session setup; keep existing permission and restricted-repair capability behavior.
- [ ] Add a forward db migration admitting `antigravity` to both repair family CHECK fields, preserving historical event IDs, leases/fallback references, indexes/integrity; 095 unchanged. Domain/receipt writer must retain real family.
- [ ] Test fresh/upgrade databases and atomic event+lease insert with true identity; launch options, absent credentials, quota, cancellation, denied tools, invalid output and concurrency caps through existing focused fixtures.
- [ ] Run focused managed Cargo suites; commit restoration runtime separately.

### Task 4: Restore Swift setup and complete catalog

**Files:** Swift adapter/provider setup and health, production catalog, relevant fixtures/docs/gates.
**Interfaces:** Swift health identifies same installation as daemon. All five profiles use account-offered explicit model+effort; no independent old assignments survive.

- [ ] Register Antigravity provider in Swift setup and defaults/required providers. Reuse account setup; no API-key UI.
- [ ] Restore runtime profile: adapter family `antigravity_cli_acp`, `control_capable`, `acp_stdio`, `acp_native`, required streaming/tools.
- [ ] Restore review/docs/prepush/builder/ops profiles with explicit account-offered model+effort; record options evidence with revision. Delete unused reasoning profile.
- [ ] Restore all direct bindings and all escalation chains; terminal pause immediately follows allowed Antigravity attempts, including builder chains with different primaries. Keep deterministic router and frozen MCP routing.
- [ ] Verify all five config paths, reviewers/docs/prepush artifacts, UX seeded defect, real builder escalation from claude_builder_high with frozen Xcode-only brokered XcodeRead; separate explicit Context7 fixture; simulated release side effects and human approvals.
- [ ] Commit Swift/catalog restoration and update applicable reference/setup documents.

### Task 5: Verify whole replacement and installation cutover

**Files:** Focused P111 proof gate/fixtures where needed, implementation evidence/audit, packaging/install instructions and matched outputs.
**Interfaces:** Parent owns final host operations and all retained history/settings.

- [ ] Run focused Rust suites and Swift `fast`, `proposal-051`, `proposal-058`, `proposal-061`; remote UI gate on approved host. Repair failures on Antigravity path.
- [ ] Prove expired credentials, quota, cancellation/late-output/process-fate receipts, denied tools, invalid artifacts and unrelated Run progress.
- [ ] Exercise local/import settings cases and fresh/upgrade historical readback through GraphQL/MCP/reports/Swift/projection rebuild. Record evidence limits accurately.
- [ ] Exercise old-app installation fixture: old process gone, launch entries disabled, premigration copy retained; matched app/daemon/catalog installed before first restored launch; recovery from accidental old settings overwrite uses saved copy plus new v2 migration.
- [ ] Verify Gemini absent on managed execution hosts and shipped payloads. Complete actual matched local cutover with existing lifecycle controls; do not perform real push/upload.
- [ ] Independent whole-branch review, address findings, record exact commits/checks and any genuine external blocker. Do not label completion when required proof remains missing.
