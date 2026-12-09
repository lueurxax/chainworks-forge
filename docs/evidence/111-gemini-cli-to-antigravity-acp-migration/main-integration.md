# P111 integration with current main

The accepted Antigravity migration is integrated with current main without restoring the runtime components and providers retired there. This record supplies the local merge verification; [main ref readback](main-integration/main-ref-readback.json) records the observed fast-forward.

| Revision | Commit |
|---|---|
| Starting local main | `8196204054ed8f6208153d36acddabfc5715dbb7` |
| Fetched origin/main | `f7ad2ba28a04e931716d2f0250d253c4fcc0da8f` |
| Accepted P111 | `c41715b51d999f20dc41485621a076d9d2c5678d` |
| Production and remote-UI candidate | `fb1150c0812ce7bc8f151c8214bb5648f281b7f0` |
| Swift qualification follow-up | `88ecbf71dab38401c758b80b3133736c221b968e` |
| Xcode fixture qualification follow-up | `3c70bbfd0d61ea5f084f374eafe6a49063e78fce` |

## Retained behavior

New Runs admit Claude, Codex and Antigravity. Main's Auggie/Junie launch retirement remains in place. Opaque historical Gemini provider and adapter strings remain readable as Unknown/raw values. The Sol 6.1/Sonnet 5.5 assignments and exact Codex matrix from main coexist with the five Antigravity Hydrogen model/effort profiles. Antigravity retains its account checks, cap 4, terminal pause and exclusion from billable provider fallback.

Main's extracted Rust modules, shared fixture helpers, migration materialization and removed Swift execution stack remain intact. Swift retains the required raw-settings v2 migration, persistence/import boundary, startup diagnostic and daemon installation readback. The ACP launch preparation retains the pre-spawn account recheck and optional prepared cwd consistently across command, probe identity and spawn. No new permission layer, old-Run block or effective-model attestation was added.

Integration repairs were limited to required launch hooks/cwd, current SQLite test helpers, retired-provider fixtures, an unmatched Swift conditional and the current-main bundled-provider unit expectation. The Xcode denial test uses an admitted isolated fixture advertising HTTP=false through real ACP initialize and the existing scheduler-aware helper; all denial/event/persisted-observation assertions remain. A newly added test expectation for a null settlement timestamp was removed because it was absent in accepted P111 and contradicted unchanged SQL095; skipped repair, zero-budget and no-prompt assertions remain. [Resolved failures and retry provenance](main-integration/integration-failures.json) distinguish unsuccessful attempts from the passing proofs below.

## Verification

| Check | Result | Receipt |
|---|---|---|
| Managed Release daemon build | PASS | [Build](main-integration/release-build.json) |
| Catalog, seven ownership scenarios, capacity/cancellation, ACP, historical migration, no paid fallback and selected main regressions | PASS, all 12 selected commands executed tests | [Rust](main-integration/rust-verification.json), [counts](main-integration/test-counts.json) |
| Guardrails, fast, P058, P051 and Release app build | PASS; fast 188/188, zero skips | [Canonical gates](main-integration/swift-verification.json), [fast summary](main-integration/fast-summary.json) |
| Approved remote Mac: P111 UI | PASS 2/2, zero failures or skips | [UI summary](main-integration/remote-ui/summary.json) |
| Approved remote Mac: ordinary UI smoke | PASS 6/6, zero failures or skips | [Smoke summary](main-integration/remote-ui/smoke-summary.json) |
| Source, old evidence, SQL, model pins and local documentation links | PASS | [Pinned structural proof](https://github.com/lueurxax/chainworks-forge/blob/dcd0b05d277434c898e26be45b9ad8d0d4d69100/docs/evidence/111-gemini-cli-to-antigravity-acp-migration/main-integration/structural-verification.json) |

Rust, daemon and remote-UI receipts identify production candidate `fb1150c0`. Follow-up `88ecbf71` changes one Swift unit-test expectation from Gemini to Antigravity. Follow-up `3c70bbfd0d61ea5f084f374eafe6a49063e78fce` changes only the inherited Xcode denial test fixture. Production source, build/gate scripts and UI-test source remain byte-identical. Guardrails/fast/P058 were repeated on the Swift follow-up; P051 and the Release app build run on the final test-only qualification, using the same verified prebuilt daemon. [Exact production freeze and follow-up diff](main-integration/production-freeze.json) and [independent qualification review](main-integration/test-qualification-review.json) explain this provenance. Later commits contain only this evidence.

All 109 accepted proof files remain byte-identical. SQL 001–102 match the historical baseline and SQL 103 matches accepted P111. The Codex matrix and both language pins match fetched main. The [complete lock dependency graph](main-integration/dependency-verification.json) also matches fetched main; normalization changed dependency ordering only. The structural check covers 611 local documentation targets with no broken links. The full workspace suite and paid model Runs were not repeated for this local merge; earlier accepted role/account evidence remains retained.

The remote proof uses a migrated isolated database and sanitized historical fixture through real Swift/GraphQL readback. The installation-health executable is a marker, with no paid prompt. [Runner and teardown](main-integration/remote-ui/runner-receipt.json), [full historical labels](main-integration/remote-ui/historical-accessibility.txt), [startup readback](main-integration/remote-ui/settings-accessibility.txt) and [visual inspection](main-integration/remote-ui/visual-inspection.json) retain the observations. The historical screenshot clips the inspector at the screen edge; complete raw labels are established by accessibility text and passing XCTest assertions.

## Preservation and local branch update

The original checkout stays on its existing branch. Its initial snapshot covers 374 dirty paths; HEAD, branch and index bytes are checked separately from concurrent source edits. This task never switches, stashes, resets, stages or edits that checkout. Independent ongoing edits remain in place, rather than being overwritten from the initial snapshot. [Original workspace receipt](main-integration/original-workspace-preservation.json)

The remote original checkout, settings, database files and launch-agent state match their pre-run hashes. Disposable credentials and protected settings fixtures were removed, the isolated daemon stopped, and only the owned smoke-export file/empty directory were removed after archival. [Remote preservation](main-integration/remote-ui/preservation.json), [export cleanup](main-integration/remote-ui/export-cleanup.json)

Local main advances only after the recorded checks. The installed application/daemon and remote Git branch are outside this local merge operation. [Ancestry and qualification](main-integration/verification.json)
