# P111 restoration checkpoint

**Historical implementation self-checkpoint, 2026-12-07.** R1 on 2026-12-08 superseded its Ready conclusion because selected-sibling isolation and Swift historical UI acceptance were unproven, and final P051 followed installation. Current closure evidence is recorded in [R1 closure](r1-closure.md).

Final bundle source: `46cc685bd9d65dc5fc2108fa214b8aabbc1a64f5`, based on installed revision `f430d755592f8d21403361f85ac549b39b8d56bd`. The [deletion](deletion-checkpoint.md) and [cleanup](cleanup-checkpoint.md) checkpoints precede every Antigravity implementation change. This record distinguishes source review, fixtures, account-backed execution and installation; a pass in one lane does not substitute for another.

## Ordered implementation and reviewed corrections

| Checkpoint | Revision / result |
| --- | --- |
| Gemini deletion | `b69efda931b5c68bbbb1c94ebbc7e496bb2a7e4a`; expected compiler and catalog failures, zero replacement integration. |
| Cleanup complete | `6b2937126d1cd271d5408a68649113a8e6dd56bd`; settings v2 and raw unknown-provider readback, affected catalog still incomplete. |
| Full restoration | `d20923776d5fdf23dfd7f8fa1734dd1d4732c654`; all direct assignments and escalation tiers restored together. |
| Resolver / health correction | `5dddb3dd3`; the daemon pins an executable before worktree chdir and publishes its own selected installation to Swift. |
| Observed wire compatibility | `67dd9a36` and `8a75efd56`; bounded vendor metadata and empty form/url capability advertisements accepted; tool admission and callback denial retained. |
| Actual startup / capacity wiring | `8a75efd56`; startup runs settings cleanup; one startup-loaded capacity configuration reaches queue, command and interruption consumers. |
| Nonblocking startup failure | `c87cc2a1c`; failed settings writes retain bytes and expose a diagnostic alongside Runs/history. Focused source re-review approved. |
| Required-gate fixture | `775040206`; only the P061 Junie fixture due timestamp changed to respect the existing one-second claim cutoff. |
| Queued cancellation correction | `3a7c7d4fd`; the existing cancellation transaction cancels pending provider invocations before freeing capacity. Other Runs, completed rows and pending control work survive. Focused review approved with no findings. |
| Release compilation guards | `46cc685bd`; six conditional-compilation/spacing lines expose shared P083 commands in Release and restrict preview-only helpers to Debug. Declaration bodies and Rust/catalog blobs are unchanged. Focused review approved; canonical Release build passed. |

The initial whole-branch review found startup cleanup and capacity loading were not invoked by the real entry points, plus PATH-shadowing and Phase C registry gaps. All were corrected. A scoped re-review then found the startup error view hid the operator shell; the follow-up correction was approved. No new role-permission enforcement, retired-Run blocking, effective-config attestation or provider fallback was added.

## Build and configuration identity

The final `46cc685bd` Release daemon was built through managed Cargo with locked offline dependencies and `GIT_SHA=46cc685bd`. Its unsigned SHA-256 is `6ad1394a12f64fc730260d19ca06292074c9a7ab0ece4b00646d0110019a5e28`. Signing the staged bundle with matching Developer ID team `R859U8DTY9` produced embedded daemon SHA-256 `3315c7480571dc01ae458951d100f7adfdc1e626be928141f7afe09bc3ded7de`. App and daemon signatures verified; the bundled resource and launch plist stamp match `46cc685bd`. The same signed hashes were verified at the installed path after cutover; notarization and external publication were not requested. [Signed bundle receipt](signed-bundle.json) A per-invocation `profile.release.build-override.strip="none"` avoids the observed macOS proc-macro dylib stripping failure; it changes host build-dependency stripping only. Repository dependencies and profiles were not changed.

The production catalog SHA-256 is `70cdc6f5fdcdea022e66cc88f428e0f91b32066cc9d3ae4f911f38e940e7fa2e`. All five profiles use account-offered `gemini-4-hydrogen`: review high, docs medium, pre-push high, builder high and ops low. The no-prompt `agy` 1.5.25 ACP probe acknowledged model then `thought_level`. This establishes accepted option requests, not effective-state or billing attestation. Direct API mode and enabled credit overage are rejected; shared account state is preserved.

The final source differs from `3a7c7d4fd` only by six Swift conditional-compilation/spacing lines. Git comparison verifies identical `control-plane` tree and production catalog blobs. Capacity, cancellation and P061 retain their actual tested `3a7c7d4fd` stamp; they are mapped by these unchanged sources, not relabeled as final-binary runs. Final remote UI and Release compilation execute the `46cc685bd` build. [Source mapping](verification-receipts.json)

Migration 103 widens repair-family checks while preserving linked history, indexes and triggers. All 102 previously published SQL files remain byte-identical. Migration 095 SHA-256 is `bd38bf3acaa45cee5c000eb9dd7cdcff8f4d33954151fd9471db5850ed83cf6c`.

## Account-backed execution and scoped peers

[Role receipts](live/role-receipts.json) identify each Run, attempt, backend, frozen catalog snapshot, output path and SHA-256. These executions used actual agy with the approved account. Most roles used daemon `d20923776`; final UI used `c6af9087f`. The final reviewer Runs use the corrected prompts; earlier docs and pre-push retain their original recorded snapshots. The production catalog has not changed since the reviewer prompt correction. Subsequent startup/capacity changes do not relabel these earlier executions.

| Acceptance surface | Observed result |
| --- | --- |
| UX | Run `371885ea-a7a7-4d94-b4cc-859d4914c891`; its accepted `proposal_review_v1` artifact identifies seeded `CWUX-604` unsaved-draft loss. Its own generation closed; no sibling reviewer could settle it. An earlier UX Run also accepted its own retry. |
| UI / macOS | Runs `4221b2d8-73a5-4840-9258-ac5df280020b` / `7b5a00a0-1da8-422c-93a9-ec213e7a908b`; each produced its canonical accepted `proposal_review_v1` artifact. Earlier missing-output attempts remain failures. |
| Docs Guardian | Run `5d693c96-3779-4b47-896f-55fac0a67a68`; accepted `docs_report_v1` and companion delta. |
| Pre-push | Run `26682fa0-b672-41e4-9bc4-68d78ad91b7f`; accepted `prepush_review_v1`. |
| Builder / Xcode | Run `c9743357-c851-4051-9c76-b7c702805fcf`; actual P058 switch from a failed Claude fixture to actual agy with frozen `[xcode]`. Authorized `XcodeRead(main.c, offset 1, limit 10)` crossed the production broker route and settled valid output. |
| Context7 | Separate explicit-grant Run `67566e3e-9de1-42a0-b683-54625797b916`; actual agy called a synthetic HTTP tool and retained its unique response in accepted output. |
| Routing / release | Router output is daemon-owned `system.routing`. Both native release tasks ran after human approval against local bare Git and sandbox upload only; final unresolved-effect count 0. The earlier clean-worktree commit failure remains a separate `needs_reconciliation` fixture. |

The original static-review readback reported `valid_required_outputs=false`. The initial description of this as a separate strict-ownership Boolean was incorrect: R1 verified persisted runtime facts were true and source claims matched, while discovery reconciliation masked the report because individual `proposal_review_v1` outputs have no run-wide contract projection generation. Individual reviews share a contract ID and retain per-execution artifacts/source claims. These positive runs alone did not prove selected-sibling rejection. Their original receipts remain unchanged; [R1 closure](r1-closure.md) records the focused correction and stronger negative cases. See [original normalized receipts](live/normalized-review-receipts.json).

**Builder boundary:** Apple upstream and the journal authority were simulated. The harness used `c6af9087f` plus a scratch bounded elicitation correction matching the final implementation's behavior. It proves actual agy, escalation, frozen policy and broker authorization; it does not prove a native Apple service invocation. Stock disposable-DB attempts failed authority checks with zero leases. Final harness cleanup closed one session, left zero leases and confirmed process/file-handle absence; the provider returned nonzero during close. [Wire requests](live/builder-requests.jsonl) · [Broker shutdown](live/builder-broker-shutdown.json) · [Process readback](live/shutdown-builder.json)

## Final capacity, cancellation and failure evidence

On the exact `3a7c7d4fd` Release daemon, cap 0 left Antigravity pending with no executable-marker launch while an unrelated provider-free Run completed. Cap 1 across two Runs admitted one nonbillable held ACP marker and kept the other pending. Queued cancellation settled before cancelling the occupied Run. There was exactly one launch and one exit, no second launch, and all three cancellation timestamps settled. Both disposable daemons then received SIGTERM and left no owned process identity. [Admission](live/capacity-enabled-and-disabled.json) · [Cancellation](live/capacity-cancel-settlement.json) · [Process fate](live/capacity-process-fate.json) · [Zero shutdown](live/shutdown-cap-zero.json) · [One-slot shutdown](live/shutdown-cap-one.json)

Two failed cancellation sequences on `775040206` showed the pending row surviving the running-only cancellation cascade and launching after the occupied slot was freed, even after queued settlement. They were stopped with process absence verified. The DB regression failed with one updated row instead of two, then passed after the narrow SQL fix. The final replay's launch, proof and shutdown all exited 0. The earlier c6 cap 0 failure separately exposed the unused environment loader. [Final result](live/final-capacity-result.json) · [Earlier cap failure](live/capacity-before-fix.json)

Injected ACP tests cover missing credentials, quota rejection, exact ordered option rejection, denied safe-search requests and cancellation with late success. Engine invalid-output proof preserves true Antigravity family and a `skipped_ineligible` repair lease without a repair prompt. Existing provider-result-gate cancellation and cancelled late-import quarantine tests each pass on `3a7c7d4fd`. These are deterministic failure fixtures, not live account-expiry operations.

## Settings, persistence and history

Focused tests cover v0/v1 local and nested imported settings, mixed/only-retired stores, preserved UUIDs, retired missing-secret removal, save/reload and export/import. Startup saved-copy recovery reads durable v2 bytes from the real registration boundary before and after a legacy overwrite. An unwritable-directory fixture preserves original v1 bytes and still registers the daemon while returning its diagnostic.

Fresh and file-backed v102→103 tests preserve Gemini event/lease/fallback IDs and links, foreign keys, indexes and P039 fences, including writes through an already-used old connection. True Antigravity event-and-lease insertion is atomic and failed lease collisions roll back. Projection rebuild and GraphQL retain `UNKNOWN` plus literal historical raw strings; Swift exact decoding keeps unfamiliar spellings. Installed MCP `runs.get`, MCP `reports.get` and GraphQL opened a completed pre-removal Run and historical repair samples. Provider strings remain `gemini`; typed repair fields return `UNKNOWN` with raw `gemini`. All 10 stored historical Gemini repair/event/lease identity tuples and migration 095 checksum equal their pre-upgrade values. Production startup persisted settings v2, upgraded schema 102→103 and retained an intact 558,977,024-byte schema 102 backup. Both live DB and backup passed integrity checks. Comparing the actual preflight backup with the live upgraded database also found all 47 repair-event and 47 lease rows identical byte-for-value; production contained 0 fallback-parent links, while the populated-link case is covered by the upgrade fixture. [Linked row comparison](installed-host/historical-linked-rows.json) [Installed receipts](installed-host/README.md)

## Verification and limitations

[Verification receipts](verification-receipts.json) retain log hashes, source scopes and counts without credentials or raw logs. Rust uses managed Cargo; Swift uses canonical `test-gate.sh`; UI automation uses the approved remote host only.

| Proof | Result / provenance |
| --- | --- |
| Focused ACP | Implementation report records 505 passed, 2 intentional ignored before restoration assembly; includes 11 isolated Antigravity scenarios under one top-level test. |
| Focused DB | 99 passed across P039 fences/backup, P079/P111 repair and P083; log hash retained. |
| Swift contracts | 42 passed in 3 suites on restoration sources using a prior cleanup prebuilt; standalone Swift proof only. |
| Production catalog | 25 passed on corrected reviewer prompts. |
| Broker wire | 20 passed on the bounded final wire behavior. |
| Startup / cancellation correction | 10 settings/startup tests, new DB cancellation regression 1/1, existing late-output and quarantine cases 1/1 each. |
| Earlier matched gates | `775040206`: fast 128 tests/14 suites, P051 and P061 passed; remote UI 6/6 with exact daemon/resource/plist stamps. |
| Mandatory gates | `46cc685bd`: canonical `build Release`, P051 and P058 passed. P051 completed 93 Rust tests plus 21 Swift tests; P058 completed 206 Rust tests plus 5 Swift tests. `3a7c7d4fd`: fast 128/14 and P061 passed, with unchanged Rust/catalog mapping to the final bundle and unchanged Debug declaration bodies. |
| Final remote UI | `46cc685bd`: 6/6 passed once, exact transferred Release daemon hash/resource/plist stamps, clean isolated source, no Forge/test process remained. Original checkout/settings/DB/sidecars/unrelated launcher preservation and owned export cleanup verified. [Compact receipts](remote-ui/README.md) |
| Signed installation | Passed: installed signed bundle `46cc685bd`, Ready/schema 103, settings v2, matching daemon/catalog, intact preflight backup and read-only historical identity checks. Current agent enabled/running; legacy restart disabled. Known Gemini executable/package locations absent. [Cutover](installed-host/cutover.json) · [Signature/removal](installed-host/signature-and-removal.json) |

Measured Git physical-line delta from installed `f430d755` to final code `46cc685bd`, excluding Markdown and evidence: Swift/Rust runtime sources +1,130/−901 (net +229), runtime configuration/gates +146/−106 (net +40), tests/TestPlans +1,954/−581 (net +1,373). Combined net growth is 1,642 lines; most growth is validation coverage.

The full DB attempt was not green: 443 unit tests passed and 3 failed. A process-global P058 metrics reset race and two P091 immediate-due fixtures reproduced on clean cleanup base `6b293712`; 10 metrics tests passed serially. The baseline queue-source blob was identical to installed `f430d755` before the scoped cancellation correction. No claim is made that the full suite passed or those three tests were rerun on exact installed `f430d755`.

The initial Release app build failed on shared commands accidentally enclosed by a Debug conditional and previews referencing a Debug-only helper. The conditional-compilation correction was reviewed and canonical Release compilation passed before and after its commit. Earlier interrupted P058 lanes are not counted as passes; final P058 exited 0 with the correct prebuilt daemon.

The old `proposal-006` UI gate targets surfaces and a unit suite removed before the installed baseline and is inapplicable; they were not recreated. Actual `ui-smoke` proves the retained supported surfaces. Native Xcode upstream, release publication, new ACP permission enforcement and effective model-state verification remain outside the evidence claimed here.

## Installation closeout

The outgoing `f430d755` bundle was atomically exchanged and removed. Before replacement, outgoing app/daemon processes were absent and managed launch entries disabled. The installed app, daemon and catalog match `46cc685bd`; the current SMAppService agent is enabled/running and the legacy restart entry remains disabled. Ready reports schema 103 and the exact code stamp. The startup settings hash is now `20ea7f9d0f2218798648e5759af61ff64c4ab2e9e4837ba1626662b53c4d5fe7`, with the original saved copy retained. Known Gemini package/executable locations are absent and shared account state remains. [Upgrade](installed-host/upgrade.json) · [Backup](installed-host/migration-backup.json)

**Historical self-assessment (superseded by R1): Implemented / Ready.** The final P051 gate completed successfully on `46cc685bd`. Ordered deletion and cleanup, restored source, reviewed corrections, account-backed role outputs, scoped builder/Context7/release proof, final capacity/cancellation, applicable repository gates, signed installation, durable migration and historical readback are verified within the stated revision and simulated-peer boundaries. The proposal can be retired; stable behavior belongs to the linked reference documentation. This verdict does not claim a green full DB suite, native Apple upstream execution, external release publication or the deferred P112 permission work.
