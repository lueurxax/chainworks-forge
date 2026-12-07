# P111 self-review and corrections

| Item | Result |
|---|---|
| Mode | proposal-readiness |
| Date | 2026-12-07 |
| Input | `c1c81a06`, proposal MD5 `ec3a9d8c183e51e73854ddc9079ec235` |
| Original reviewed proposal md5 | `8276de02b9cd6a2be63d71271f384ca4` |
| Original verdict | Ready for implementation planning after the six original corrections below |
| Scope update | 2026-12-07 operator decisions withdraw F2 and strict configuration confirmation, and move F5 to P112. The original verdict/hash describes the earlier revision. |
| Confidence | High for the cited source gaps and their specification fixes |
| Evidence | [Evidence pack](evidence-pack.md) |
| Baseline | Affected slices refreshed. The intake baseline's Goose and provider inventory is stale. |
| Decision checkpoints | Deletion commit, cleanup commit, complete Antigravity restoration |

Reviewers covered Rust architecture, Apple architecture, API contracts, execution truth and rollout. Three independent passes checked settings, ACP contracts and execution retirement. Rust architecture and rollout were checked by the parent. Reviewer selection, exclusions and evidence-backed fingerprint are in the evidence pack. Selected stacks are Rust, macOS/Swift and shared ACP/YAML contracts. Principal risks are settings loss, repeated dispatch, false historical identity and incomplete permission enforcement.

The original review closed six findings. The operator subsequently removed two requirements and deferred permission enforcement. Current dispositions are recorded below; the historical review does not override those scope decisions. Original finding line references refer to the input revision.

## Scope decisions after the review

- Withdraw dedicated retirement blocking for old Runs, including the new durable hold and its queue/retry/recovery/projection checks. No replacement guard is required by P111.
- Withdraw verification of effective model/effort/mode and confirmed-versus-requested attempt readback. P111 configures model and effort through the existing ACP path.
- Move new role-policy enforcement and file/shell denial acceptance to [P112](../112-acp-role-permission-enforcement.md). P111 retains existing permission behavior. P112 is independent and cannot block P111 acceptance.

This update reconciles the documents with the operator's scope decisions. It does not claim another full proposal-readiness review or new runtime evidence.

## Corrected findings

| ID / severity | Finding at input revision | Evidence and concrete owner | Correction and acceptance |
|---|---|---|---|
| F1 / P1 | Line 28 promised settings cleanup without specifying the pre-decode upgrade. Removing the enum could make the whole settings file fail and be replaced by defaults. The old marker was also discarded by ordinary typed serialization. | MAP-03, DATA-04. `ProviderSettingsStore.swift:25`, `:93`, `:143`, `:154`; `ProviderSettings.swift:3`; `SettingsTransferService.swift:102`. | [Cleanup](../111-gemini-cli-to-antigravity-acp-migration.md#2-clean-out-the-remaining-dependencies) defines v2 raw migration, both import/local formats, durable marker, removal before secret validation and preservation on failure. Acceptance covers v0/v1, mixed providers, repeated save and export/import. |
| F2 / P1 — withdrawn | Lines 18–20 prohibited replay without a durable admission state. Retry and startup recovery could recreate work for an unlaunchable binding. | MAP-04, MAP-05, DATA-02. `command_handler.rs:94`, `:9642`; `recovery.rs:3122`; `executor.rs:9158`. | The operator removed dedicated old-Run blocking from P111. The proposed durable hold and associated acceptance cases are withdrawn, with no replacement implementation obligation. |
| F3 / P1 | Line 18 left operational cutoff evidence implicit. A successful cancel response or settled Run alone does not establish provider process exit. | OPS-02, DATA-02. `command_handler.rs:5448`; `cancellation.rs:663`, `:708`; lifecycle reference. | Retirement now stops supervision and outgoing dispatch, requires verified process absence before executable removal, preserves ambiguous ownership, and records process-fate and lease receipts. Late output and cancellation interruption have explicit checks. |
| F4 / P2 | Lines 20 and 26 combined enum removal with lossless history but omitted the GraphQL fallback to Fixture. | DATA-03. `graphql-server/src/types/stage.rs:712`, `:723`; Swift repair DTO unknown-value handling. | Typed readback now needs a generic unknown result plus the raw provider/adapter identifier. Acceptance compares GraphQL, MCP, reports and Swift before/after projection rebuild. |
| F5 / P2 — deferred to P112 | Line 56 claimed source-write denial while ordinary ACP auto-grants permissions and the execution request lacks a resolved role policy. | MAP-02, DATA-01, AUTH-01. `acp/src/transport.rs:3447`, `:6481`; `acp/src/lib.rs:88`; `agents.yaml:896`. | [P112](../112-acp-role-permission-enforcement.md) owns new enforcement and file/shell denial checks. P111 removes the source-write-denial claim and uses existing ACP permission handling. This finding is no longer a P111 completion gate. |
| F6 / P2 | Lines 26–30 left cleanup ambiguous about one-way migration/rejection fixtures, shipped SQL history, valid agy model IDs and untracked delivery files. This could delete required data handling or leave executable remnants outside the scan. | DOC-01, MAP-03, DATA-01, DATA-05. `db/src/migrate.rs:39`, raw settings migration and live catalog IDs. | Cleanup records every retained match by file and purpose, scans delivery files and installed paths, retains immutable migration history and agy-owned data, and requires zero executable Gemini routes. |

For the original reviewed hash, the Apple, API and execution-truth reviewers re-read their corrected sections and reported their findings closed. The parent verified the cutoff and cleanup corrections against the owning sources. Those reviewer results predate the scope update above.

## Additional contract precision

The restored runtime profile has complete capability/transport fields. The proposed family concurrency cap is four, inherited from the retired family's capacity. All five profile assignments, executable resolution and matched app/daemon/catalog packaging remain explicit. Model IDs and effort values are selected from the account during implementation and recorded before final acceptance. The additional confirmation/readback requirement has been withdrawn.

## State and failure coverage

| State | Reviewed obligation | Evidence |
|---|---|---|
| Removal while work is active | Stop supervision, settle owned processes and preserve uncertain effects | OPS-02, DATA-02 |
| Deliberately broken intermediate revision | Capture deletion and cleanup against separate revisions before agy code | DOC-01, DOC-02 |
| Setup and happy path | Matched binary, explicit profiles, full role coverage and artifact contracts | MAP-01, MAP-02, DATA-01 |
| Cancellation and late output | Process-fate proof and existing settlement authority | OPS-02 |
| Settings migration/import failure | Preserve original settings and other provider identifiers | MAP-03, DATA-04 |
| Auth, quota and invalid options | Existing ACP error handling and failed-assignment settlement without alternate dispatch | MAP-02, DOC-01 |
| Malformed output and existing tool rejection | Existing contract and permission handling; new enforcement is deferred to P112 | AUTH-01 |
| Historical evidence | Raw identity survives generic unknown readback and projection rebuild | DATA-03 |
| Forward recovery | Fix restored agy implementation and reopen new Runs through normal lifecycle | DOC-02, DATA-02 |

## Completeness and remaining implementation proof

| Dimension | Judgment |
|---|---|
| Intent, scope and ordered removal | Specified by the operator |
| Current-system owners | Mapped to current source |
| State, migration and compatibility | F1, F3 and F4 remain in scope; F2 is withdrawn |
| Runtime, permissions and failure | Existing permissions retained; F5 deferred to P112 |
| Cleanup and final deployment | Specified after F6 |
| Observability and acceptance | Existing failure handling, process receipts, configured profiles and acceptance cases named |
| Product experiment or pilot | Outside this replacement decision |

P111 implementation must prove account configuration, every role's accepted outputs and process cleanup. New permission enforcement belongs to P112. The original self-review performed source inspection, link and catalog consistency checks, whitespace checks and document hash verification. The scope update removes the withdrawn and deferred obligations from P111 acceptance.
