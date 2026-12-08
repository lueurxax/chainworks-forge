# P111 Implementation Audit R1

## 0. Metadata and verdict

| Field | Value |
|---|---|
| Proposal | `/Users/user/Documents/Chainworks Forge/docs/proposals/111-gemini-cli-to-antigravity-acp-migration.md`; SHA-256 `9f0348d0bb2b590a0eab68365e230c4edb95717df10776a8e1a68f42f127c3c3` |
| Proposal state | **Replaced/retired in the implementation branch**. Supplied preserved-workspace copy still says Draft; its bytes match `46cc685bd:docs/proposals/111-gemini-cli-to-antigravity-acp-migration.md`. |
| Audit mode | `auto`, proposal-anchored conformance plus specialist implementation review |
| Implementation target | `codex/p111-antigravity`, `/Users/user/.codex/worktrees/p111-antigravity/chainworks-forge` |
| Audited Git SHA | `fc296db96c6fd88f2df42263d63290e937c90838` |
| Compare base | `f430d755592f8d21403361f85ac549b39b8d56bd`, inferred installed baseline from the implementation handoff; no compare base explicitly supplied in this audit request |
| Working tree | Audited implementation tree clean before and after verification |
| Input/report workspace | `/Users/user/Documents/Chainworks Forge`, preserved dirty branch `preserve/pre-project-trust-main-20260921` at `3993a954…`; its unrelated edits are **not** the implementation target and were not audited or modified |
| Target selection | Inferred from the immediately preceding P111 implementation handoff. The supplied path locates the specification/report, not an instruction to treat the preserved pre-P111 checkout as the implemented branch. |
| Platform/product scope | **macOS** SwiftUI control plane + **Rust service/worker/API/data/rollout**, cross-stack ACP/YAML/GraphQL/MCP; no iOS/Go scope |
| Timestamp | `2026-12-08T11:44:54+02:00` (`Asia/Nicosia`) |
| Report | `111-gemini-cli-to-antigravity-acp-migration_IMPLEMENTATION_AUDIT_R1.md`; exactly one new audit report; no implementation or prior artifact edits |

- **Overall Conformance: Partial.** 44 requirements Implemented, 1 Partially Implemented, 2 Not Verifiable, 3 explicitly Out of Scope; none classified Missing.
- **Overall Implementation Readiness: Not Ready for an unqualified P111 closeout.** Two explicit acceptance tails remain unproven; a strict rollout-order requirement is only partially satisfied. This is not a claim that agy dispatch or the installed application is generally broken.
- **Reviewer Selection Reuse: Not reused as automatic routing/approval.** The proposal is retired and implementation adds an authenticated broker compatibility surface. Four applicable prior reviewer IDs overlap the freshly routed set; all passes below were performed anew. Prior review is context, not implementation proof.
- **Audit confidence: Medium overall; High for inspected code/schema and observed evidence facts.** Missing acceptance evidence limits the roll-up.
- **Same-tree canonical regression: Passed** on `fc296db96` during this audit. Green gates do not substitute for the two unexecuted acceptance scenarios.
- **Highest-risk blockers:** `REL-001` UX sibling/stale-attempt isolation proof; `READY-001` historical repair opened through Swift. `OPS-001` records the qualified pre-publication sequencing gap.

The earlier implementation-authored `Implemented / Ready` checkpoint is retained unchanged and is not accepted as an independent audit verdict. Its positive implementation evidence remains useful. This report supersedes that readiness conclusion for this audit, not the historical source or the user's explicit P111/P112 scope decisions.

## 1. Prior review and current routing

Prior artifacts read: supplied proposal's `.review/evidence-pack.md` and `.review/proposal-readiness-review.md`. Prior selected IDs: `rust_arch_reviewer`, `apple_arch_reviewer`, `api_contract_reviewer`, `chainworks_execution_truth_reviewer`, `observability_rollout_reviewer`. Prior F1/F3/F4/F6 address settings durability, process cutoff, raw history and cleanup. F2 retirement hold was withdrawn; F5 role enforcement moved to P112. Those withdrawals remain authoritative.

Registry and overrides loaded: skill `assets/implementation-reviewer-registry.yaml`, repo `.codex/reviewers/chainworks-execution-truth.yaml`, `.codex/review-router.yaml` and the matching repo-local `.codex/agents/*.md`. No implementation-audit-specific override file was found. Five selected reviewer profiles respect the hard cap:

| Selected reviewer | Performed lens / operator | Why selected and completed pass |
|---|---|---|
| `rust_security_reviewer` | Independent security pass | New subprocess/account/env handling, unsafe access check, authenticated MCP parser changes, historical readback privacy. Pass, no confirmed SEC finding. |
| `chainworks_execution_truth_reviewer` | Independent reliability/execution truth; secondary bounded performance rubric | Frozen bindings, retry/queue/cancel/process/lease truth and artifact attribution; capacity/index/query bounds. REL-001 proof gap; no new runtime defect or performance regression established. |
| `apple_arch_reviewer` | Independent cross-stack architecture; explicit macOS UI/UX secondary rubrics | Local persistence/import/startup, daemon-owned health, Swift raw identities, changed diagnostic/menu guards. Architecture Pass; UI evidence limitation recorded. Parent also inspected Rust manager/startup/persistence ownership seams. |
| `api_contract_reviewer` | Independent API/schema/consumer compatibility | ACP options, family aliases, GraphQL UNKNOWN/raw, Swift DTOs, reports, projection rebuild and SQL upgrade contract. Pass, no confirmed API defect. |
| `observability_rollout_reviewer` | Parent's manual operations/rollout pass | Ordered deletion/cleanup, migration guard/backup, runtime installation, package absence, proof provenance, canonical gates and chronology. OPS-001 plus shared acceptance-proof limits. |

**Rejected close alternatives:** standalone `rust_arch_reviewer` displaced by mandatory independent security at the five-profile cap; cross-stack architecture was explicitly retained through the Apple architecture pass and parent's Rust boundary inspection. Standalone `rust_reliability_reviewer`/`rust_performance_reviewer` overlap the custom execution-truth reviewer plus explicit reliability/performance rubrics. Separate macOS UI and Apple UX profiles overlap the explicit secondary platform lenses in the scoped Apple pass. iOS/Go lack target evidence. Product/pilot/metric experimentation is excluded by the user's replacement decision and has no independent KPI contract here. No missing mandatory lens was silently accepted as a risk.

## 2. Contract and primary implementation flows

Locked decisions: remove Gemini first, keep the affected path broken through cleanup, then restore every affected assignment with agy; no compatibility alias, pilot, Gemini rollback or alternate billable spillover. Rust owns live execution; Swift owns local preferences/readback. Existing frozen MCP and restricted repair/resurrection authority stay intact. Versioned settings and immutable SQL/history must survive removal.

Primary flows:
1. Stop/identify outgoing work and supervision → deletion/failure checkpoint → cleanup/allowlist → matched forward-only replacement.
2. Load/import v0/v1 settings → pre-decode cleanup → durable v2 or preserved original/error → normal operator shell and daemon registration.
3. Compile current catalog → account-backed agy model/effort selection → role output validation/retry/escalation → terminal pause on exhausted agy attempts.
4. Admit concurrent work → cancel/interrupt/quarantine late output → settle process/lease truth while unrelated work progresses.
5. Upgrade v102→103 and read historical Gemini through server, reports/projections and Swift without relabeling identities.

Acceptance is evidence-bearing: all reviewers/docs/prepush, UX seeded defect **and anti-sibling settlement**, actual engine builder switch/brokered XcodeRead, separate Context7 grant, human-approved simulated releases, negative failures, settings/history upgrade/readback, required gates and matched publication. The word “real” in builder acceptance is not converted into an unstated requirement to bill a real Claude primary or require a native Apple upstream: actual engine transition, actual agy and production broker route are proven, with simulated peers explicitly bounded.

## 3. Evidence index and provenance

`I` below means the **audited implementation root**, not the preserved input workspace. `E` means `I/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/`. Line ranges are explanatory references; source trees are pinned by the metadata SHA.

| ID | Direct evidence / owner |
|---|---|
| E00 | [Supplied P111](</Users/user/Documents/Chainworks Forge/docs/proposals/111-gemini-cli-to-antigravity-acp-migration.md>), numbered lines 1–78; exact hash above |
| E01 | Git history/diffs: `f430d755 → b69efda93 → 6b293712 → d20923776 → fc296db96`; deletion parent/ancestry and no added Antigravity code before cleanup directly checked |
| E03 | [Deletion checkpoint](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/deletion-checkpoint.md>) |
| E04 | [Cleanup checkpoint](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/cleanup-checkpoint.md>) |
| E05 | [Antigravity adapter](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/control-plane/crates/acp/src/adapters/antigravity.rs>), shared `adapters/mod.rs`, `manager.rs`, `domain/src/provider.rs` |
| E06 | [Production catalog](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/examples/agents/agents.yaml>): runtime profile at560; five backend profiles at718–775; direct bindings and terminal policy chains |
| E07 | [ProviderSettingsStore](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/Chainworks Forge/Providers/ProviderSettingsStore.swift>) and `ProviderSettings.swift` |
| E08 | [Settings migration/startup tests](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/Chainworks ForgeTests/P111ProviderSettingsMigrationTests.swift>) |
| E09 | [SettingsTransferService](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/Chainworks Forge/Support/SettingsTransferService.swift>) |
| E10 | [Migration103](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/control-plane/crates/db/migrations/103_p111_antigravity_repair_family.sql>), `db/src/migrate.rs`, `db/tests/proposal_079_output_contract_repair.rs` |
| E11 | [App startup](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/Chainworks Forge/Chainworks_ForgeApp.swift>), `AntigravityACPProviderAdapter.swift`, `SettingsView.swift`, GraphQL `daemonStatus.antigravityInstallation` |
| E12 | [Restoration evidence](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/restoration-checkpoint.md>), `installed-host/`, `remote-ui/`, signed-bundle and verification receipts |
| E13 | [GraphQL repair types](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/control-plane/crates/graphql-server/src/types/stage.rs>):697–744,1038–1048,1626–1632; `schema.rs`:10806–10916 rebuild test |
| E14 | [Swift repair evidence](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/Chainworks Forge/Engine/Readback/OutputContractRepair/OutputContractRepairEvidence.swift>):200–274; `P031ThinGraphQLReadBoundary.swift`:3293–3298; `Proposal079ContractRepairReadbackTests.swift`:148–192 |
| E15 | [MCP reports](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/control-plane/crates/mcp-server/src/tools/reports.rs>):899–905,1051–1060; current connector `runs_get`/`reports_get` readback |
| E16 | `E/live/`: role/normalized receipts, selected outputs, Context7, routing, release, builder and capacity/process/shutdown receipts |
| E17 | `daemon/src/main.rs`:908–920,1041; `engine/src/work_queue.rs`:24–37; `db/src/repos/work_items.rs`:4517–4538; `engine/src/cancellation.rs`:506–507 |
| E18 | [Canonical gates](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/scripts/test-gate.sh>): UI smoke selection111–117; named P051/P058/P061 and p111 gates |
| E19 | [Shared ACP transport](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/control-plane/crates/acp/src/transport.rs>):5149–5183; launch/fingerprint/probe owners in `adapters/mod.rs` |
| E20 | `I/control-plane/crates/acp/tests/p111_antigravity.rs`; inspected existing sanitized `/private/tmp/p111-agy-protocol.md` (2026-12-07 account options, no-prompt ACKs, no credential values) |
| E21 | `engine/src/executor.rs`:23329–23351; `engine/src/orchestrator.rs`:8417–8421; frozen policy/capacity tests |
| E22 | `db/src/repos/agent_execution_discovery_diagnostics.rs`:182–230; read-only stopped fixture `file:///private/tmp/p111-live-acceptance/run/db.sqlite?mode=ro`, selected execution/claim/generation rows only |
| E23 | Historical final P051 log `/private/tmp/p111-46cc685bd-proposal-051.log`:3194–3207 and structured xcresult timestamps; cutover JSON timestamps |
| E24 | [P112](</Users/user/.codex/worktrees/p111-antigravity/chainworks-forge/docs/proposals/112-acp-role-permission-enforcement.md>), real independent follow-up artifact; no implementation/audit claim for that work |

The current audit validated **43 manifest entries** across the retained evidence bundles and all **102 previously published SQL files** against the installed baseline. Manifest validity proves retained bytes, not sufficiency of the claim those bytes are used to support. No prior Ready declaration was treated as conformance proof.

## 4. Fingerprint, security gate and specialist coverage

Bundled helpers executed with `--root I --base f430d755… --json`; output was consumed in memory, not written to sidecars. Security helper:162 changed files,610 trigger matches; triggered categories `auth`, `public_ingress`, `parser_boundary`, `secrets_redaction_privacy`, `filesystem_subprocess_boundary`, `dos_resource_limits`, `unsafe_crypto_dependency`. Some hits are documentation/context; actual changed runtime boundaries were manually reviewed. Fingerprint:162 files,654 matches; all seven required lenses below. No dependency manifest/lock change found.

| Triggered surface | Required lens | Completed coverage | Result |
|---|---|---|---|
| ACP child, env/account settings, MCP ingress/parser, raw diagnostics, libc access | Security | Independent Rust security pass; CString lifetime/NUL validity, env removal ordering, auth/callback/tool/body bounds, privacy and constant-schema inputs inspected | Pass; no open SEC findings |
| Retry/cancel/queue/session/process/lease truth | Reliability | Independent execution-truth pass; pending-state CAS and actual cancellation receipts inspected | Runtime logic passes; REL-001 evidence blocker |
| Startup capacity, bounded candidate window, cancellation SQL/indexes, metadata bounds | Performance | Explicit secondary performance rubric; unchanged128 candidate window, startup-only config load, existing Run/status/kind indexes; no new benchmark claim | Pass, static evidence/Medium confidence; no benchmark-run claim |
| GraphQL/MCP/ACP/YAML and Swift consumer parity | API contract | Independent API pass plus current tests/readback | Pass; no API defect |
| Local state, ownership and cross-stack launch/readback boundaries | Architecture | Independent Apple/cross-stack pass plus parent Rust boundary review | Pass; no ARCH defect |
| Settings health/error inset, raw history UI, menu/preview guards | macOS UI/UX | Explicit platform rubrics, current code/unit tests and retained remote smoke | No demonstrated UI defect; UI-001 note and READY-001 acceptance gap |
| SQL upgrade/backup, metrics/health, cutoff/install, proof/gate sequencing | Observability/rollout | Parent manual OPS pass and independent chronology factcheck | OPS-001; positive installed/migration proof retained |

The independent security pass did not inspect credential contents, run attacks/services or invoke account prompts. It found no confirmed SEC issue in the scoped diff. Existing broad ACP permissions are an explicit retained boundary, not a new unperformed security pass or an excuse to add P112 scope.

## 5. Proposal fidelity and residual ownership

**Matches:** ordered provider removal/cleanup; explicit replacement family/profile/catalog; account-only configuration guards; all role bindings and pause order; original frozen MCP; one-way settings durability; true family SQL/history; actual installed matched bundle and process fate; fresh canonical gates.

**Divergences:** the final46 P051 verification followed installation; the former self-closeout understates discovery reconciliation as a separate strict-ownership Boolean. These do not establish an agy implementation crash or a security defect.

**Ambiguities / evidence gaps:** positive isolated reviewer outputs do not exercise selected-sibling/stale-attempt rejection; live historical Swift opening is not in the retained six UI cases. Native Apple peer and real primary failure were simulated and openly recorded; the proposal does not explicitly demand native upstream proof, so that boundary is not manufactured into a failed requirement.

| Residual/deferred item | Owner | Blocks conformance/readiness? |
|---|---|---|
| UX selected-sibling/stale-attempt rejection and owner-aware generation/readback proof | **P111 acceptance2**, no separate follow-up artifact | Yes: REQ-035 Not Verifiable / REL-001 |
| Historical completed attempt/repair opened through Swift | **P111 acceptance5**, no separate follow-up artifact | Yes: REQ-045 Not Verifiable / READY-001 |
| Strict pre-publication restored-revision gate order | **P111 acceptance preamble/6**, no recorded waiver | Partial conformance: REQ-046 / OPS-001; current fresh gate success does not rewrite publication chronology |
| New ACP role/file/shell enforcement | **P112** | No P111 block; explicitly separate |
| Dedicated old-Run hold; effective model/effort/mode attestation | Explicitly excluded by P111 L12 | No P111 implementation obligation |
| Native Apple proof, external Git/upload publication, product pilot/experiment | Not required by the audited text; release effects explicitly simulated | No invented obligation |

## 6. Atomic requirement audit

Evidence types below are the skill's normalized evidence categories. A source/test reference is not promoted to live runtime proof. Requirements with runtime-only tails are split from proven code/positive validation.

| ID | Commitment | Proposal source | Status | Evidence types | Mapping / evidence | Gap or conclusion |
|---|---|---|---|---|---|---|
| REQ-001 | Delete provider adapters, family and dispatch registration | §1 L16 | **Implemented** | code, diff | E01; E03; E04; E05 | Rust/Swift Gemini adapters and executable dispatch family removed; no replacement alias. |
| REQ-002 | Delete old runtime/backend profiles before replacing bindings | §1 L16 | **Implemented** | diff, config | E01; E03; E06 | First checkpoint has zero Gemini profiles and deliberately unresolved bindings. |
| REQ-003 | Record intentional deletion and cleanup failure | §1 L18; §2 L40 | **Implemented** | log-or-trace, config | E03:5–16; E04 | Recorded engine E0599 and 8 missing direct bindings/11 tier references; affected catalog remains incomplete through cleanup. |
| REQ-004 | No Antigravity implementation before cleanup completion | §1 L16; §2 L32 | **Implemented** | diff | E01 | Zero added Antigravity integration lines before 6b293712. Pre-existing .antigravitycli inventory exclusions are not an integration. |
| REQ-005 | Stop outgoing dispatch/supervision; settle identified active processes and leases | §1 L20–22 | **Implemented** | runtime, log-or-trace | E03:18–23; E12 | Host had no live retired invocation or active lease to cancel. Historical session rows without PID/start identity were not fabricated into exit receipts. |
| REQ-006 | Quit outgoing app; disable managed launches and retain pre-migration settings | §1 L24 | **Implemented** | runtime, config | E12:installed-host/cutover.json; E03 | Outgoing processes absent and launch controls disabled before migration; original settings hash/copy retained. |
| REQ-007 | Remove executable/quota/retry/repair/health family-specific paths | §2 L34 | **Implemented** | code, diff | E01; E04; E05 | No active Gemini CLI adapter or selector found; remaining historical/removal/rejection strings are allowed uses. |
| REQ-008 | Remove dangling tiers, fixture expectations, setup/install instructions | §2 L35 | **Implemented** | diff, config | E04; E06; E18 | Removal checkpoint cleaned dangling old references; restored catalog contains replacement bindings. |
| REQ-009 | Remove owned package/executables/environment keys; preserve shared account state | §2 L38 | **Implemented** | runtime, log-or-trace | E12:installed-host/signature-and-removal.json; E03:22 | Local execution-host owned npm package and known launch locations removed; shared ~/.gemini remains. Remote UI host was not used for live ACP dispatch. |
| REQ-010 | Account for retained matches and delivery-relevant cleanup | §2 L40 | **Implemented** | code, config, log-or-trace | E04 | Cleanup allowlist identifies retained immutable migrations, history, rejection fixtures and design/evidence text. |
| REQ-011 | Keep all previously published SQL byte-identical | §2 L40; §3 L46 | **Implemented** | diff, migration | E10; V03 | Audit directly compared all 102 pre-existing SQL files with f430d755: identical. |
| REQ-012 | Migrate local v0/v1 raw JSON before removed-family decoding | §2 L36 | **Implemented** | code, tests-run | E07:172–259; E08; V05 | Current store performs one-way cleanup before Codable decode; v0 conversions do not construct deleted enum. |
| REQ-013 | Apply nested import cleanup before checking retired secret placeholders | §2 L36 | **Implemented** | code, tests-run | E07:150–168; E09:85–104; E08 | Retired UUID placeholder references removed before secret validation; unrelated references survive. |
| REQ-014 | Preserve other provider UUIDs/preferences and unrelated package fields | §2 L36 | **Implemented** | code, tests-run | E07; E08:224–326 | Surviving IDs are subtracted before placeholder removal; mixed-provider/import cases exercised. |
| REQ-015 | Persist v2 on ordinary save/export; repeated migration converges | §2 L37 | **Implemented** | code, tests-run, runtime | E07; E08; E12:installed-host/upgrade.json | migration_version is part of durable ProviderSettings; installed file is v2; repeat/save/export tests pass. |
| REQ-016 | Persist validated cleanup atomically even without typed normalization | §2 L37 | **Implemented** | code, tests-run | E07:86–129; E08:60–75 | Atomic write precedes return/publication of validated settings; dangling-preference-only case covered. |
| REQ-017 | Preserve input/current state and expose migration/decode/write errors | §2 L37 | **Implemented** | code, tests-run | E07:86–129; E08:328–397; E11:36–74 | No default reseeding over an existing malformed/unwritable file; startup diagnostic leaves operator shell and daemon registration available. |
| REQ-018 | Represent unfamiliar families as UNKNOWN with exact raw identities | §1 L28 | **Implemented** | code, tests-run, runtime | E13; E14; E15; V04 | Genuine Fixture and Antigravity remain distinct; mixed-case lookalikes remain unknown, with exact raw spelling. |
| REQ-019 | Preserve past artifacts/attempts; unrelated Runs progress; continue via new catalog | §1 L26 | **Implemented** | code, runtime | E12:installed-host; E16:capacity-enabled-and-disabled.json | Installed historical reads succeed; cap-zero fixture still completes an unrelated provider-free Run. No new old-Run retirement hold was introduced. |
| REQ-020 | Forward-recover overwritten settings; retarget matched installation before first write | §1 L24; acceptance 5 L77 | **Implemented** | tests-run, runtime | E08:78–152; E12:installed-host/cutover.json | Saved-copy regression replays legacy bytes through actual startup boundary. Installed matched bundle/launch target precedes observed v2 settings write. |
| REQ-021 | Register full Antigravity family/catalog/runtime capability profile | §3 L44 | **Implemented** | code, config, tests-run | E05; E06:560–574; V02 | antigravity / antigravity_acp / antigravity_cli_acp; control_capable, acp_stdio, acp_native, streaming and tools. |
| REQ-022 | Apply default cap 4 and environment overrides across real consumers | §3 L44 | **Implemented** | code, tests-run, runtime | E17; E16:final-capacity-result.json; V04 | One startup-loaded config feeds queue, commands and host interruption; global20/per-Run4 remain; actual cap0/cap1 fixtures pass. |
| REQ-023 | Use daemon-selected executable in health and dispatch | §3 L48 | **Implemented** | code, tests-run, runtime | E05:34–84; E11; E12:installed-host/historical-api-readback.json | Absolute path pinned before chdir; bare-name lookup skips non-executable shadows; Swift reads authenticated daemon choice. |
| REQ-024 | Launch agy acp in execution root with metadata/HTTP flags | §3 L48 | **Implemented** | code, tests-run | E05:76–110; V03 | --add-dir used for metadata outside root; --process-per-session for HTTP MCP; shared launch contract tested without billable prompts. |
| REQ-025 | Use same probe/dispatch specification and HTTP capability before Xcode lease | §3 L48 | **Implemented** | code, tests-run | E05; E19; V04 | Shared launch/fingerprint/probe path and broker-admission regression exercised. |
| REQ-026 | Use signed-in account; reject direct API mode and automatic overage inputs | §3 L50 | **Implemented** | code, tests-run, prior-review | E05:18,122–159; E20; V03 | GEMINI_API_KEY/GOOGLE_API_KEY/AGY_ADC_AUTH stripped; modelProvider=gemini and enabled/invalid useG1Credits rejected. This proves configured guards, not independent effective billing attestation. |
| REQ-027 | Select configured model then thought_level via existing ACP path; reject errors | §3 L50–52 | **Implemented** | code, tests-run, log-or-trace | E05:122–139; E19:5149–5183; E20; V03 | Exact ordered required options; unsupported model/effort fails before prompt. |
| REQ-028 | Record five explicit account-offered model/effort pairs | §3 L52 | **Implemented** | config, log-or-trace, tests-run | E06:718–775; E20; V02 | Hydrogen: review high/docs medium/prepush high/builder high/ops low; no-prompt 1.5.25 options/ACK record inspected. |
| REQ-029 | Retain current permissions, frozen MCP and restricted repair/resurrection gates | §3 L54 | **Implemented** | code, tests-run | E05; E19; E21; V03–V04 | Antigravity registration grants no new repair/resurrection authority. New role sandbox enforcement is explicitly excluded. |
| REQ-030 | Restore all direct bindings/tier selectors; remove unused reasoning profile | §3 L58–67 | **Implemented** | config, tests-run | E06; V02 | Eight direct assignments and affected policy chains restore together; catalog conformance tests pass. |
| REQ-031 | Pause immediately after allowed Antigravity tier; no alternate billable spillover | §3 L58 | **Implemented** | config, code, tests-run | E06; E21; V02 | Terminal pause order checked; health fallback excludes Antigravity as a source; other providers retain independent policies. |
| REQ-032 | Preserve original frozen Xcode-only builder request on tier switch | §3 L65; acceptance 3 L75 | **Implemented** | code, tests-run, runtime | E06; E16:builder-*; V04 | Actual engine escalation retained requested/resolved [xcode]. |
| REQ-033 | Default-catalog direct dispatch, escalation/retry and stale retired override canary | acceptance 1 L73 | **Implemented** | runtime, config, tests-run | E16:role-receipts.json; E04; E20; V02–V04 | Account-backed role Runs, own UX retry, actual P058 switch and no stale-Gemini marker launch recorded. Earlier execution revisions remain explicitly labeled. |
| REQ-034 | Accept three review outputs and identify the seeded UX defect | acceptance 2 L74 | **Implemented** | runtime, schema | E16:normalized-review-receipts.json; E16:output-ux.json | Positive typed contract normalization/path/hash and CWUX-604 proven. This does not close the separate isolation requirement below. |
| REQ-035 | A sibling review cannot settle the UX attempt | acceptance 2 L74 | **Not Verifiable** | code, runtime, log-or-trace | E16:role-receipts.json:13–26; E22; A-REL-001 | Single-reviewer positive fixture has no sibling; retained proof has no matching artifact-contract generation truth. Existing unselected-reviewer test is not the selected-sibling/stale-attempt case. |
| REQ-036 | Accept Docs Guardian and pre-push contracts | acceptance 2 L74 | **Implemented** | runtime, schema | E16:role-receipts.json; E16:output-docs-release.json; E16:output-prepush.json | docs_report_v1 plus delta and prepush_review_v1 accepted; own attempts and positive strict generation readback recorded. |
| REQ-037 | Exercise engine escalation to real agy and authorized brokered XcodeRead | acceptance 3 L75 | **Implemented** | runtime, tests-run | E16:builder-*; E16:role-receipts.json | Actual P058 transition and agy called real Forge broker route; primary failure, Apple peer and journal authority were fixtures. No unstated native-Apple success requirement is invented. |
| REQ-038 | Exercise Context7 only under its separate explicit grant | acceptance 3 L75 | **Implemented** | runtime, config | E16:context7-wire.jsonl; E16:role-receipts.json | Actual agy called synthetic authorized HTTP peer; unique response retained; builder Xcode grant not broadened. |
| REQ-039 | Keep router deterministic and release tasks human-approved with simulated side effects | §3 L66; acceptance 3 L75 | **Implemented** | code, runtime | E16:deterministic-routing.json; E16:release-receipt.json | Approval precedes successful native tasks; local bare Git and sandbox upload only. Earlier failed commit fixture remains separate, unretried. |
| REQ-040 | Verify auth/quota/model rejection against affected attempt | acceptance 4 L76 | **Implemented** | code, tests-run | E05; E20; V03 | Injected ACP auth/quota/unsupported-option scenarios cover failure identity. No live account expiry or exhausted billing experiment was performed. |
| REQ-041 | Verify cancellation, existing tool denial and invalid outputs without family substitution | acceptance 4 L76 | **Implemented** | code, tests-run, runtime | E16:capacity-*; E21; V03–V04 | Final marker cancellation proof passes; invalid output keeps Antigravity identity and skips ineligible restricted repair. |
| REQ-042 | Verify late/interrupted cancellation process and lease fate; unrelated progress | acceptance 4 L76 | **Implemented** | code, tests-run, runtime | E16:shutdown-*.json; E16:builder-broker-shutdown.json; E17; V04 | Process absence and zero remaining broker leases established; cancellation/interruption/quarantine paths covered by P061/P058 and retained P082 evidence. |
| REQ-043 | Fresh/upgrade schema admits atomic own-family events and preserves linked history | §3 L46; acceptance 5 L77 | **Implemented** | migration, tests-run, runtime | E10; E12:installed-host/historical-linked-rows.json; V03 | Fresh and v102 upgrade with populated lease/fallback fixture, cached old connection, rollback-on-collision and malformed-original-schema rejection tested; 47 actual event and 47 lease rows unchanged. |
| REQ-044 | Read completed attempts/repairs through GraphQL, MCP/reports and projection rebuild | §1 L26–28; acceptance 5 L77 | **Implemented** | code, tests-run, runtime | E13; E15; E12; V03; V06 | Installed API receipts plus current connector read retain Gemini literal IDs; rebuilt fixture preserves UNKNOWN/raw pairs and distinct genuine families. |
| REQ-045 | Open pre-removal completed attempts/repair records through Swift | acceptance 5 L77 | **Not Verifiable** | code, tests-found, tests-run, prior-review | E14; E18:111–117; A-READY-001 | DTO fixture decoding passes, but neither recorded UI smoke nor installed historical readback opens a historical repair through Swift. No such interaction obtained in this audit. |
| REQ-046 | Publish matched app/daemon/catalog after applicable restored-revision checks pass | acceptance preamble L71; L78 | **Partially Implemented** | runtime, log-or-trace | E12:installed-host/cutover.json; E23; A-OPS-001 | Matching installation exists. Its final-revision P051 finished after cutover; older P051 success predates changed cancellation code. No explicit acceptance/equivalence waiver found. |
| REQ-047 | Run required managed Rust and canonical fast/P051/P058/P061 plus remote UI | acceptance 6 L78 | **Implemented** | tests-run, runtime, log-or-trace | V01–V07; E12:remote-ui | All named gates freshly pass fc296db96 in this audit; remote UI 6/6 is retained 46cc proof on identical runtime/test/catalog/gate trees. Full DB suite is not claimed green. |
| REQ-048 | Dedicated retirement holds for old Runs | L12 | **Out of Scope** | proposal | E00:12 | Explicitly removed from P111; absence is not a defect or deferred implementation promise. |
| REQ-049 | Attest effective model/effort/mode after configuration | L12 | **Out of Scope** | proposal | E00:12 | Explicitly excluded; requested option acceptance is not represented as effective-state attestation. |
| REQ-050 | Introduce new role permission/file-shell denial enforcement | L12; L54 | **Out of Scope** | proposal | E00; E24 | Owned by real P112; independent and not a P111 completion gate. |

### Requirement summary

| Status | Count |
|---|---:|
| Implemented | 44 |
| Partially Implemented | 1 |
| Missing | 0 |
| Not Verifiable | 2 |
| Out of Scope | 3 |

## 7. Prior review finding follow-through

| Prior finding | Disposition in this audit |
|---|---|
| F1 settings pre-decode/durable marker/failure preservation | Addressed in code and current tests, REQ-012–017 |
| F2 old-Run durable hold | Withdrawn by the user; REQ-048 Out of Scope, not reinstated |
| F3 cutoff process fate | Addressed by no-active-process intake, ownership preservation and process/lease receipts; REQ-005–006/042 |
| F4 Fixture fallback/raw identity | Addressed in schema/client/rebuild/current API proof; REQ-018/044. Live Swift opening remains a separate unclosed acceptance tail. |
| F5 new role permissions | Explicit P112 ownership; REQ-050 Out of Scope |
| F6 cleanup match ownership/immutable SQL/shared state | Addressed by allowlist/ownership records and direct102-file equality check; REQ-007–011 |

## 8. Routed specialist findings

### REL-001 — Major evidence gap: selected sibling cannot settle UX is not demonstrated

- **Reviewer:** `chainworks_execution_truth_reviewer`; **severity:** Major; **confidence:** High for evidence insufficiency, not a claim that the default production path is defective.
- **Related contract:** acceptance2 L74 / **REQ-035**.
- **Evidence types:** code, runtime, log-or-trace. E16 `role-receipts.json`:13–26,41–54,69–82 and normalized receipts:3–9; E22; E15:899–905.
- **Facts:** canonical UX JSON/hash and CWUX-604 are proven. Stopped fixture DB records UX/macOS runtime `valid_required_outputs=1` and correctly linked closed source claims, but **zero artifact_contract_generations rows** for their Runs. The report readback's false value is produced by `reconciliation_pending` when accepted discovery/valid settlement has no matching active artifact generation (E22:213–230); it is not simply a second independent ownership Boolean. The parent repeated the selected-column read-only query and obtained the same result. No credential/provider-native session columns were read.
- **Existing tests do not close this tail:** `proposal_review_router.rs`:1720–1793 rejects an **unselected** reviewer artifact. It does not show one selected sibling/stale attempt unable to settle a selected UX attempt. Generic foreign-claim fences are useful but no executed P111 review-path negative proof was found.
- **Why it matters:** positive output acceptance does not prove the explicit isolation condition; closeout must not turn it into an acceptable future-risk note.
- **Recommended action:** use a bounded production-routing/declared-generation fixture with owner-aware generation/readback, then submit a sibling and stale UX artifact against the pending UX attempt.
- **Acceptance:** correct UX output settles only its own attempt; selected UI/macOS and stale UX outputs do not; raw attempt/generation/contract facts and final readback agree. No P112 filesystem restriction is required to ask for this evidence.

### READY-001 — Major evidence gap: historical repair read through Swift is unverified

- **Reviewer/lens:** parent readiness roll-up from `apple_arch_reviewer` macOS UI/UX pass; **severity:** Major as an acceptance-proof blocker; **confidence:** High.
- **Related contract:** acceptance5 L77 / **REQ-045**.
- **Evidence types:** code, tests-run, runtime. E14 unit fixtures:148–192; E18 UI selection:111–117; E12 installed historical readback's declared surfaces.
- **Facts:** DTO tests synthesize family strings in a fixture and successfully decode/encode them. Installed historical evidence exercises MCP, reports and GraphQL. Remote smoke tests inbox/approval/export/start/unavailable/progress; it has no historical repair-through-Swift case. This audit obtained current server readback, not a Swift UI interaction. Code readiness is strong; the required end-to-end read was not observed.
- **Why it matters:** the proposal explicitly names Swift alongside server/report surfaces. Coverage by another surface or a generic smoke pass cannot substitute for that named acceptance step.
- **Recommended action:** on the approved remote macOS host, open a pre-removal completed attempt/repair through the supported Swift read path and capture its displayed raw Gemini identity, successful decoding and access to unrelated history.
- **Acceptance:** retained historical provider/adapter raw strings are visible through Swift without Fixture/Antigravity substitution, and the same record remains readable through server/report surfaces. A representative imported/captured historical fixture may be used without copying credentials or mutating production history.

### OPS-001 — Minor process divergence: final-revision P051 proof followed cutover

- **Reviewer:** parent `observability_rollout_reviewer`, independently factchecked; **severity:** Minor for the historical process divergence; **confidence:** High for chronology, Medium for strict wording interpretation.
- **Related contract:** L71/L78 / **REQ-046**.
- **Evidence types:** runtime, log-or-trace. Cutover started **2026-12-07 20:04:18.891926 UTC**, new46 Ready **20:04:31.464013**. Final46 P051 Swift run started **20:09:06.682**, ended **20:09:46.124** (21 pass), terminal gate success followed. An older P051 pass on775 existed before cutover, but775→46 includes changed DB/engine cancellation code and two Swift files, not pure documentation-only equivalence.
- **Why it matters:** strict “publish after checks pass” for the restored revision is not fully established by the old gate. The text does not literally require every gate on an identical SHA; a documented risk-based applicability/equivalence decision could justify reuse, but none was found for the changed cancellation path. This is not a claim that P051 had never passed before installation or that the current gate is failing.
- **Recommended action / acceptance:** record this chronology accurately; close the applicability/acceptance decision explicitly and ensure a future matched publication follows all applicable candidate checks. All current audit gates now pass; a Gemini rollback or a redundant reinstall is not requested by this audit.

### UI-001 — Note: new health/error UI runtime coverage is narrower than generic smoke

- **Reviewer:** Apple platform UI/UX lens; **severity:** Note; **confidence:** High; related REQ-017/023 and READY-001.
- **Evidence:** E18:111–117 and E12 remote summary; E11 source/state boundaries. No new Settings Antigravity row, migration-failure inset or accessibility interaction is represented in the six named cases. No visual/keyboard/VoiceOver defect was demonstrated.
- **Recommended action / acceptance:** when closing READY-001, also inspect daemon-selected installation detail and preserved navigation on a protected-settings startup fixture. Treat this as useful platform evidence, not an invented new P112 or UI-feature requirement.

**No confirmed Critical findings; no confirmed security/API/architecture implementation defects.** The Major findings above are required evidence gaps. They must not be relabeled as implemented from inference or as unowned future work.

## 9. Reviewer/lens scorecard

| Lens | Result | Confidence | Evidence completeness / top risk |
|---|---|---|---|
| Proposal conformance | Partial | Medium |44 implemented;1 partial;2 unverified;3 explicit exclusions |
| Security | Pass | High scoped code review | Independent manual pass complete; no SEC findings; no credential inspection/attack-runtime claim |
| API/schema | Pass | High | Code/schema/consumer/migration alignment and fresh raw-history projection test; no API finding |
| Architecture | Pass | High | Swift local-state/daemon execution ownership and cross-stack seams retained |
| Reliability / execution truth | Pass with blocking evidence issue | High for gap | REL-001; no new runtime bug established |
| Performance | Pass, static review | Medium | Bounded candidate window/indexed cancellation/startup-only config; no new benchmark claim or benchmark run |
| macOS UI/UX | Pass with evidence limitation | Medium | Unit/runtime API and generic remote smoke; READY-001 and UI-001 |
| Operations / rollout | Pass with process/evidence issues | Medium | Positive upgrade/install/source checks; qualified OPS-001 and acceptance evidence tails |
| Overall readiness | **Not Ready** | Medium | Successful canonical regression cannot override unverified named acceptance tails |

## 10. Readiness checklist

| Check | Status / evidence |
|---|---|
| Required specialist lenses completed | Yes;7 lenses covered by5 profiles, security independent |
| Security-sensitive diff gate | Satisfied manual review; no open SEC Critical/Major |
| Canonical gate on exact audited HEAD | Passed; V01–V05 |
| Critical settings/import/history/failure tests | Passed current gates and targeted checks; V03–V05 |
| All proposal requirements proven | **No**: REQ-035/045 unverified; REQ-046 partial |
| Core agy role contracts / builder / Context7 / release | Positive proof with prior execution revisions and simulated-peer bounds explicitly retained |
| Cancellation / interruption / process and lease fate | Code, actual marker receipts and current P061/P058 support; no new failure established |
| Empty/error/offline/permission behavior | Startup logic and unavailable-runtime smoke supported; new error/health runtime appearance narrower, UI-001 |
| Accessibility/localization/privacy/entitlements | No new demonstrated defect; raw path operator-gated, signature/team receipt verified historically; UI evidence remains scoped |
| Fresh/upgrade SQL/history / failure preservation | Fresh targeted tests,102 immutable migration checks, installed47 event/47 lease equality and backup integrity records |
| Historical Swift surface | **Unverified**, READY-001 |
| Full Rust workspace / full DB regression | Not executed in this audit; retained full DB attempt had3 baseline failures. No green full-suite claim. Required canonical proposal alternatives were freshly run and passed. |
| UI automation | Approved remote proof retained46/6of6; no local UI automation and no new UI run in this audit.46→fc runtime/test/catalog/gate trees directly verified identical. |
| Publication sequencing | Qualified partial evidence, OPS-001 |
| Release/handoff closeout | **Blocked by named P111 acceptance tails**, not by excluded P112 work |

## 11. Verification log

All source checks ran against clean `fc296db96`; the report is written in the separate supplied proposal directory. Tests use the repository's managed Cargo/cache policy and canonical Swift gates. Automatic cache cleanup was disabled. No source/tests/configs/previous reviews or auth/installation files were changed. No production run/control or DB mutation request was issued; connected reads used the exposed readback tools. Ordinary build/test outputs are verification artifacts, not additional audit sidecar reports.

| ID | Verification actually executed | Result |
|---|---|---|
| V01 | Managed locked/offline Release daemon build onfc with per-invocation host build override `profile.release.build-override.strip="none"`; managed target `…/gates/p111-final` | Exit0,24.60s; SHA-256 `6834e6123b04d36de48bb5eec210dafdacf79a410bef622c95cb80509d8e0960`; not installed |
| V02 | `./scripts/test-gate.sh p111-catalog` onfc | Exit0;25 Rust tests |
| V03 | Managed `db --test proposal_079_output_contract_repair p111_`; `acp --test p111_antigravity`; GraphQL rebuild/raw-family test |5 DB pass;2 ACP pass,1 intentional fixture-child ignored;1 GraphQL test pass. Initial GraphQL `--exact` selector matched0 and was corrected;0 is not counted as coverage. |
| V04 | `./scripts/test-gate.sh proposal-058` and `proposal-061` onfc | Both exit0;206 Rust +5 Swift (P058),43 Rust (P061).206/43 are actual passed totals, not filtered-zero test binaries. |
| V05 | `./scripts/test-gate.sh fast` and `proposal-051` onfc with the matched fc Release daemon as prebuilt | Both exit0;128 Swift/14 suites (fast);93 Rust +21 Swift (P051). Structured xcresult summaries confirm counts/no failures/no skips. |
| V06 | Current connected MCP `storage_health`, `runs_get`, `reports_get` for completed historical Run `2c74aef7-739c-4ac6-baa0-f67ca36cc7ef` | Calls succeeded; Run completed, reports59; execution-truth report retains6 completed Gemini attempts literally. No broad payload/credential content copied into this report. |
| V07 | Git lineage/pre-cleanup added-code scan;102 migration-byte comparisons;43 evidence manifest entries; stopped fixture selected-column SQLite reads | Passed comparisons/manifests; read-only DB confirms runtime-valid facts+closed source claims and no artifact-contract generations for selected UX/macOS Runs. |

Structured Swift bundles generated by the current audit under `/private/tmp/p111-audit-2026-12-08/chainworks-test-gates/`:

- P058: `proposal-058-swift-20261208-113008.xcresult`,5/5, UTC09:30:10.879–09:30:37.433.
- fast: `fast-20261208-113527.xcresult`,128/128, UTC09:35:28.283–09:35:58.229.
- P051: `proposal-051-swift-20261208-113642.xcresult`,21/21, UTC09:36:43.539–09:37:06.871.

Canonical gate environment: `CHAINWORKS_AUTO_CACHE_CLEANUP=0`, `GIT_SHA=fc296db96`, managed `CARGO_TARGET_DIR=…/gates/proposal-051-gate`, `CARGO_BUILD_JOBS=2`, `CHAINWORKS_PREBUILT_CONTROL_PLANE_DAEMON=…/gates/p111-final/release/control-plane`. The source and test trees were not edited to obtain a pass.

**Not run:** a new account-backed prompt, a real account-expiry/exhausted-credit experiment, native Apple upstream run, remote Swift historical/error/health interaction, full workspace/DB suite, external release push/upload. Prior account-backed execution records and remote smoke are retained with their actual revisions. Not-run acceptance tails are not marked Implemented merely because the implementation-authored checkpoint did so.

## 12. Recommended next actions

1. **MUST-01 / P111:** close REL-001 using owner-aware positive and selected-sibling/stale negative reviewer-path evidence; retain correct generation/readback facts.
2. **MUST-02 / P111:** close READY-001 with an approved-host Swift historical repair read; retain raw provider/adapter identity evidence.
3. **MUST-03 / P111 process:** record OPS-001 chronology/applicability decision accurately; future matched publication follows all applicable candidate checks. Existing successful audit gates already remove any claim that the current code lacks a P051 pass.
4. **SHOULD-01:** include new Settings/error-state platform observation while collecting the Swift evidence; do not broaden into P112 enforcement.
5. Re-run this audit after the missing proof lands. Amend the earlier closeout/readiness record only in separately authorized work; this audit intentionally leaves it and implementation files unchanged.

**Final verdict: Partial conformance / Not Ready for complete P111 closure.** The provider replacement, migration, current regression and independent security pass are substantiated. The outstanding work is bounded P111 acceptance evidence and a qualified publication-order record, not a request for a pilot, Gemini compatibility, role sandboxing or effective model-state attestation.
