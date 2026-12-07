# P111 cleanup checkpoint

Initial source revision: `07afcae0cdf022daf799341c4e2b38d098dfc660`; reviewed correction: `90de9a4dd`. This revision follows deletion `b69efda93` and its evidence-only follow-up `3ec4d9974`. It contains no Antigravity implementation. The default workflow still fails admission at the first deliberately unbound former-provider role.

## Verification

- 83 focused workflow, ACP and engine checks passed, including P051, provider rejection, shared transport, Xcode pool, historical replay, P058 and P061 fixtures.
- Six P079 GraphQL tests passed, including legacy raw identity after ordinary projection rebuild, future identifiers and genuine Fixture mapping.
- Canonical `scripts/test-gate.sh p111-swift` passed 36 tests in two suites: version-2 local/import settings, failure preservation and historical Swift readback. The settings tests first reproduced the prior behavior in eight failing tests (78 issues).
- The focused Swift run used the supported prebuilt-daemon override with the daemon produced by the cleanup build (SHA-256 `6b6d381cb05d995ecd23ff57d658b39ddef7a7f17321e91a2042dfeab33f4490`). These tests exercise settings and DTOs, not provider execution. The restored matched build must rebuild the daemon from its final revision.
- An earlier Swift attempt lost generated build files before tests ran. Subsequent gates used isolated temporary directories and disabled automatic cache cleanup for those invocations.
- The settings RED build produced `p111-settings-20261207-194641-DerivedData/Build/Products/Debug/Chainworks Forge.app`. The production and test-bundle `agents.yaml` resources matched their respective source files byte for byte. The catalogs, packaged LaunchAgent plist and bundle filenames contained no retired identifiers. The app and embedded daemon binaries contained none of the six scanned retired signatures covering environment keys, adapter identity and source path, npm package and CLI launch command. The later actor-isolation compile error was confined to `Proposal079ContractRepairReadbackTests.swift` in the Swift test target and was fixed before the passing combined run. The scan establishes the contents of the RED build product only.
- All 102 published SQL migrations are byte-identical to the deployed baseline. The new Antigravity migration belongs to restoration.
- `git diff --check` and edited-file syntax/format checks passed. Positive default workflow admission fails with `Agent 'proposal_reviewer_ux' references unknown backend_profile ''`, as required for this checkpoint.

## Restoration verification follow-up

Task 4 must update `control-plane/crates/workflow/tests/codex_planned_variant.rs`. `canonical_production_escalations_preserve_role_bindings_and_bounded_attempts` currently requires three backend tiers followed by a pause in every chain. Assert the required terminal pause and attempt bounds for each restored policy shape.

## Managed hosts

On the developer Mac, the npm-owned Gemini CLI package and executable were removed, known executable locations and PATH no longer resolve it, no retired Forge launch overrides remain, and the shared account directory was preserved. The outgoing app/daemon were already absent; no active retired invocation or lease required cancellation. Current settings contain zero providers and were copied before any migration. Forge's daemon/restart labels remain disabled through maintenance. Historical session rows were preserved; no durable process-fate receipt was invented.

After the operator started the approved test Mac, strict direct SSH succeeded. Its canonical checkout has unrelated dirty work and is preserved. No Gemini CLI installation, executable/package copy, live Forge process or active Gemini invocation was found. No remote uninstall was required. It has no installed Forge app or loaded Forge supervisor. A separate unloaded P036 proof launcher targets a missing script; it was left unchanged. UI verification will use an explicitly named isolated remote checkout.

## Scope and retained identifiers

The existing generic unsupported-provider resolution handles any old opaque frozen binding. No dedicated retirement queue hold, new permission enforcement, effective model attestation, replacement alias or billing fallback was added. Raw settings migration and rejection/history fixtures retain retired strings solely for removal and readback.

## Retained matches

This inventory checks the contents and names of tracked files and delivery-relevant untracked files for `gemini`, `GOOGLE_AI`, `GOOGLE_API_KEY`, `GEMINI_CLI`, and `@google/generative`, case-insensitively. The settings and typed readback workers own their respective migration and historical diagnostic inventories. Ignored `.superpowers/sdd` dispatch briefs and audit diffs are coordination artifacts outside the delivered application and repository diff.

| File | Matching lines | Purpose |
| --- | --- | --- |
| `control-plane/crates/acp/src/manager.rs` | 2104 | Registry rejection test covering the four retired spellings. |
| `control-plane/crates/db/migrations/021_scheduler_backpressure_foundation.sql` | 11, 12, 13, 14, 30 | Immutable published scheduler migration. Fresh replay and upgrade checksums still use the published bytes. |
| `control-plane/crates/db/migrations/095_p079_output_contract_repair.sql` | 18, 19 | Immutable published repair migration. Its CHECKs retain historical storage compatibility. |
| `control-plane/crates/db/src/repos/evidence_spool_refs.rs` | 2191 | Test-only opaque historical evidence producer label. |
| `control-plane/crates/db/src/repos/work_items.rs` | 8389, 8390 | Test-only historical retry provenance carried as opaque JSON in a terminal settlement fixture. |
| `control-plane/crates/db/tests/proposal_079_output_contract_repair.rs` | 129, 130, 217 | Checks readback of stored historical repair identity through SQLite. |
| `control-plane/crates/domain/src/discovery.rs` | 2043 | Directory exclusion for bounded artifact discovery. The name only rejects a directory from scanning. |
| `control-plane/crates/domain/src/toolchain_diagnostics.rs` | 574, 580 | Test-only raw diagnostic provider identifier. |
| `control-plane/crates/graphql-server/src/types/session.rs` | 715, 770, 959, 962 | Redaction allowlists for historical session/model diagnostics. They preserve bounded known historical strings in readback. |
| `control-plane/crates/graphql-server/tests/proposal_046_session_graphql.rs` | 4014 | Secret redaction regression for the Google API key prefix. |
| `control-plane/crates/graphql-server/tests/proposal_066_migration_drill.rs` | 236 | Historical toolchain diagnostics migration fixture. |
| `control-plane/crates/graphql-server/tests/proposal_066_toolchain_mapping.rs` | 456, 492 | Tests that an opaque stored diagnostic provider identifier survives GraphQL readback. |
| `control-plane/crates/workflow/tests/fixtures/agent_context/security_prepush_catalog_v2.json` | 139, 218, 486, 1352, 1428, 1465, 1604, 1893, 1897, 1898, 1899, 1903, 1907, 1908, 1909, 1913, 1917, 1918, 1919, 1923, 1927, 1928, 1929, 1933, 1937, 1938, 1939, 1943, 1947, 1948, 1949, 2641, 2644, 2681, 2684, 2721, 2724, 2761, 2764, 2780, 2785, 2789, 2792, 2841, 2844, 2881, 2884, 2921, 2924, 2961, 2964, 3001, 3004, 3020, 3029, 3032, 3572, 3573 | Immutable snapshot from the original skill migration. Tests reject the recorded unsupported provider and use an in-memory supported fixture for independent replay of the two historical inline skills. |
| `docs/evidence/029-mcp-northbound-control-plane-server/gate-proposal-029-mcp.2026-04-18.clean.log` | 1268, 1269, 1279 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/042-local-daemon-lifecycle/proposal-042-gate-20260420T063230Z.log` | 2108, 2130, 2302, 2714, 2717, 2723, 2729, 2735, 2741, 2747, 2753, 2759, 2765, 2771, 2777, 2783, 2789, 2793, 2797, 2798, 2801, 2805, 2809, 2813, 2816, 2819, 2823, 2826, 2829, 2833, 2836, 2839, 2843, 2846, 2849, 2853, 2856, 3198, 3230, 5576, 5588, 5591, 5594, 5604, 5616, 5619, 5622, 5632, 5644, 5647, 5650, 5660, 5687, 5690, 5693, 5703, 5715, 5718, 5721, 5731, 5746, 5749, 5752 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/051-shared-xcode-mcp-bridge-pool/dogfood-agents.yaml` | 6, 9, 55, 57, 73, 74, 75, 76, 145, 146, 147, 149, 166, 167, 169 | Exact archived P051 dogfood input. Removed from active test execution and outside packaged resources. |
| `docs/evidence/051-shared-xcode-mcp-bridge-pool/dogfood-signoff.md` | 61, 69, 70, 96, 97, 113, 114, 122, 123, 124, 125, 136, 144, 153, 157, 179, 180, 183, 192, 195, 273, 274, 276 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/051-shared-xcode-mcp-bridge-pool/dogfood-workflow.yaml` | 3, 4, 8, 17, 36, 38, 39, 43, 49 | Exact archived P051 dogfood input. Removed from active test execution and outside packaged resources. |
| `docs/evidence/083/metrics/all-operational-label-domains-bounded.fixture.json` | 12 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/111-gemini-cli-to-antigravity-acp-migration/deletion-checkpoint.md` | 1, 3, 7, 11, 20, 21, 22 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/acp-dependency-audit-2026-09-27.md` | 20, 38, 72, 86, 135, 136 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/junie-acp-direct-probe/2026-05-02.md` | 160, 181, 191 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/p049-bounded-input-handoff-2026-09-07.md` | 92, 93, 147 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/p095-quota-terminal-replay-2026-09-29.md` | 179, 180 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/rollout-contract/operator-readback/p079-output-repair-full-surface.fixture.json` | 16, 17, 55, 56, 110, 111, 178, 179, 255, 256, 310, 311, 365, 366 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/rollout-contract/p079/migration/p079_v1-policy-flags-absent-rowset.fixture.json` | 21, 22 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/xcode-headless-completion-verification-2026-09-20.json` | 704, 705, 1256, 1257 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/xcode-headless-i1-offline-2026-09-19.json` | 27 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/xcode-headless-journal-verification-2026-09-20.json` | 60, 61, 811, 812, 910, 911 | Archived command output, verification record, or readback fixture. |
| `docs/evidence/xcode-headless-trusted-runtime-verification-2026-09-20.json` | 904, 905 | Archived command output, verification record, or readback fixture. |
| `docs/proposals/111-gemini-cli-to-antigravity-acp-migration.md` | 1, 7, 8, 10, 14, 16, 20, 24, 34, 38, 40, 48, 50, 58, 62, 63, 64, 65, 66, 67, 73, 77 | P111 removal/replacement specification or review evidence. |
| `docs/proposals/111-gemini-cli-to-antigravity-acp-migration.review/evidence-pack.md` | 12, 21 | P111 removal/replacement specification or review evidence. |
| `docs/proposals/111-gemini-cli-to-antigravity-acp-migration.review/proposal-readiness-review.md` | 32, 37 | P111 removal/replacement specification or review evidence. |
| `docs/proposals/112-acp-role-permission-enforcement.md` | 9, 13, 15, 49 | Historical design evidence. The removed adapter source link pins commit 3993a954a89efd725868b79cc08999b01711721b. |
| `docs/ps/chainworks-forge-mvp.md` | 47, 66, 89, 134 | Original product design. The header now points readers to the current provider platform. |
| `docs/ps/target_state_rust_acp_graphql_mcp.md` | 157 | Original architecture design. The header now points readers to the current provider platform. |
| `docs/reference/provider-binding-truth.md` | 121, 142, 144, 156, 158, 171, 180, 181 | Clearly dated historical model-allocation decisions and citations. |
| `docs/research/chainworks_core_idea.md` | 227, 230 | Original product research. The header now points readers to the current provider platform. |
| `docs/research/goose_swiftui_agent_architecture_research.md` | 4, 129, 183, 266, 476, 477, 492, 840 | Historical architecture research. |
| `docs/superpowers/plans/2026-12-07-p111-antigravity.md` | 5, 8, 13, 16, 26, 29, 30, 31, 34, 40, 47, 57, 84 | P111 implementation plan and checkpoint evidence instructions. |
| `docs/superpowers/specs/2026-08-27-agent-mission-context-skills-evals-production-hardening-backlog.md` | 5160, 5367 | Deferred non-normative source inventory marked as preserved historical design. |

Other-worker files with matches at inventory time: `Chainworks Forge/Providers/ProviderSettingsStore.swift`, `Chainworks ForgeTests/P111ProviderSettingsMigrationTests.swift`, `Chainworks ForgeTests/Proposal079ContractRepairReadbackTests.swift`, `control-plane/crates/graphql-server/src/schema.rs`.

## Settings and readback inventories

- `Chainworks Forge/Providers/ProviderSettingsStore.swift`: retired raw spellings are the one-way version-2 removal list; no deleted Swift provider enum is reconstructed.
- `Chainworks ForgeTests/P111ProviderSettingsMigrationTests.swift`: local/import version-0/version-1 removal, secret-placeholder cleanup, atomic failure retention and saved-copy forward recovery fixtures.
- `Chainworks ForgeTests/Proposal079ContractRepairReadbackTests.swift`: historical raw provider/adapter identity and diagnostic round trips.
- `control-plane/crates/graphql-server/src/schema.rs`: historical SQLite repair rows, queried after ordinary projection rebuild. Known Fixture remains distinct from unknown provider identity.

The runtime worker inventory above was captured before the final settings/readback edits. These four files complete its listed ownership exclusions. Full command output is retained in the execution workspace and temporary gate logs; no credentials or user settings contents are embedded in this record.

## Review closure

Independent runtime/catalog review passed. Settings/readback review found dangling preference/credential references and case-folding of raw unknown identities. Correction `90de9a4dd` removes orphan references while retaining every surviving provider credential, and matches raw family IDs exactly. Joint regression RED reported 3 failed and 33 passed; the corrected canonical `p111-swift` gate passed all 36 tests. Scoped re-review accepted both findings with no remaining blocking issue. Antigravity implementation had not begun at this checkpoint.
