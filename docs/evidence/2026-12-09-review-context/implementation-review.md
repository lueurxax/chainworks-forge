# Review context independent implementation review

Reviewed 9 December 2026. Scope: the updated P113 contract, its implementation
plan, new domain/storage/engine/auth/MCP/GraphQL modules, typed ACP file-output
binding, frozen workflow changes, semantic gate, and native admission
attestation. The checkout contains extensive unrelated changes; this review
examines P113 behavior rather than treating the entire dirty diff as one change.

Initial verdict: **changes required**. Three material findings were sent to the
implementer during the review. Their resolution requires focused regression
proof and re-review; a concurrent edit alone does not close a finding.

Focused re-review: **all three initial findings resolved** after source
inspection and independent execution of their regression tests. The final
narrow pass also resolved RC-IR-4/5 and completed the retained-source provenance
audit described below. No open finding remains in this independent review;
final feature-gate and broader regression results are recorded separately.

## Findings

### RC-IR-1 — P1: GraphQL raw projections bypass source policy — resolved

At review intake, `schema.rs::stage` called
`stage_from_projection_or_canonical` without source authorization
(`graphql-server/src/schema.rs:2366–2372`). That helper returned canonical stage
JSON through `GqlStageExecution` (`:1546–1562`,
`graphql-server/src/types/stage.rs:1864–1865`). P113 stores the full writer input
manifest and source hashes in `validation_failure_json`, and exact transition
references in `evidence_packet_json` (`engine/src/orchestrator.rs:3072`).

A same-run Operator explicitly denied a source can request
`stage(id) { validationFailureJson evidencePacketJson }` and recover source
names, generations, hashes or existence, even when exact reads and
`review_context.get.v1` deny that same provenance. The `stageStatusChanged`
subscription uses the same unguarded helper (`schema.rs:6640–6664`).

The equivalent run path is also unguarded: `run_from_projection_or_canonical`
always calls `enrich_run_with_artifact_contracts` (`schema.rs:1387–1421`), exposing
`activeArtifactIndexJson`, `runStateProjectionJson` and override projections.
`runStatusChanged` reuses that path. The MCP run projection was protected, but
that does not protect GraphQL.

Required correction: source-aware projection or redaction for these query and
subscription paths, with recipient policy checked on each emitted payload.
Regression: the same denied principal must not recover protected metadata from
raw run/stage fields or subscription events; an authorized reader retains the
intended diagnostics.

Resolution verified: `graphql-server/src/review_context/diagnostics.rs` now
protects raw run and stage diagnostics. The helpers check run access, source
policy, transitive provenance and policy-version release before preserving raw
payloads; denied readers receive fixed safe fields. Run/stage detail queries,
lists, nested executions, MCP projections and both status subscriptions use the
shared guards. Each subscription event uses the authenticated principal and a
fresh policy check. The authorized-reader branch retains the original diagnostic
payload.

Independently executed regression:
`p113_run_and_stage_query_subscription_and_mcp_diagnostics_redact_denied_sources`
— **1 passed**. It checks allowed/denied GraphQL queries and both subscription
payloads, nested execution data, MCP `runs.get` and the stages resource. The
protected name and hash are absent for the denied reader and present for the
authorized reader. Log: [review-context-privacy-independent-rereview.log](independent-checks/review-context-privacy-independent-rereview.log).

### RC-IR-2 — P2: Proposal examples are interpreted as source authority — resolved

At review intake, `admit_provider_context` parsed every input record's JSON and
recursively applied `collect_provenance`
(`engine/src/review_context_settlement.rs:549–580`). Any object containing
`name`, a generation field and a hash field became a required Forge source.

A valid editable proposal containing, for example,
`{"example":{"name":"cache-entry","generation":1,"sha256":"<64 lowercase hex characters>"}}`
therefore requires a nonexistent `cache-entry/G1` and holds before reviewer or
writer dispatch. A documented foreign `run_id` instead triggers the foreign
source error. These are proposal data, not engine authority.

Required correction: derive provenance from accepted immutable input metadata
and typed engine handoff/manifest fields. Do not recursively interpret arbitrary
proposal JSON. Regression: benign source-shaped examples pass, while copying a
restricted original still fails through the trusted transitive dependency graph.

Resolution verified: `admit_provider_context` now takes the directly delivered
immutable input identities plus typed engine-owned `WriterHandoff` and review
assignment identities. It no longer parses arbitrary `record.content` JSON as
authority. The typed handoff checks run/stage/schema and conflicting identities.
The immutable database generation graph still supplies transitive dependencies.

Independently executed regressions — **2 passed**:

- `review_context_release_checks_copied_source_after_revocation`: an actual
  accepted proposal containing a source-shaped example and foreign example run
  is delivered successfully; revocation of the real copied original then denies
  both retry deliveries and preserves one successful release receipt.
- `review_context_foreign_engine_handoff_is_rejected`: a genuine engine handoff
  with a foreign run remains rejected.

Log: [review-context-provenance-independent-rereview.log](independent-checks/review-context-provenance-independent-rereview.log).

### RC-IR-3 — P2: Normal review fan-in loses older item origins — resolved

At review intake, `reviewer_assignment` read only the latest `score_lift_backlog`
(`engine/src/review_context_handoff.rs:677–727`).
`accept_review_scope_and_decisions_tx` similarly creates one plan for that
backlog's `review_pass_id`
(`engine/src/review_context_settlement.rs:322–378`).

Reproduction: R1 creates item A. R2 verifies A on proposal 2, and its aggregator
replaces the current backlog with B or an empty list. Proposal 3 changes, then
R3 finds A regressed. R3's selected execution has no assignment under A's R1
origin. A decision addressing original A is rejected as an unauthorized issuer;
creating an item in the new pass creates another identity and cannot reopen
original A. The durable DB APIs can model repeated scopes under one origin, but
the ordinary workflow does not create those scopes after the origin drops out
of the latest backlog.

Required correction: retain and reassign origin-qualified historical criteria
that need applicability review on a new proposal revision, include them in the
pre-dispatch scope plan, and create current review scopes for each retained
origin before accepting decisions. Regression: three real review passes where A
is verified, absent from the latest backlog, then explicitly reopened on the
current proposal; a duplicate delivery adds no second reopen.

Resolution verified: `ReviewScopeAssignment` now freezes all durable accepted
origins, each item's revision and required criteria, exact evidence identities,
and the selected logical owners. Admission rebuilds the assignment against the
accepted selection and retained heads and checks the prompt binding. Fan-in
compares the completed reviewers' frozen assignments and creates a current
scope for every retained origin before accepting their decisions. The newest
backlog cannot remove an older accepted item from the review scope. Explicit
per-item origins also support a new item revision with its predecessor, while
preserving omitted siblings and origin-scoped author counts.

Independently executed actual BackgroundExecutor flows — **2 passed** in
**83.57 seconds**, one for files and one for versioned API. Both execute the
canonical normalizer/draft, three review passes and both refinement routes.
They observe A verified during R2, an empty newest backlog, proposal 3, then R3
assignment and negative decisions for original A. The durable result is open,
zero currently verified, and exactly one reopen. Duplicate R3 deliveries add
neither a decision nor a state event. In the API lane an old R1 source projection
is deleted after the R3 assignment and restored with its original generation,
hash and bytes before authorized delivery.

The accepted-backlog revision/predecessor/sibling/coverage helper was also
independently executed — **1 passed**. It advances the item to revision 2 under
its original pass through the normal accepted-backlog registration hook,
preserves the omitted sibling and prior answer, and does not manually create a
replacement reviewer scope to manufacture the new revision.

Logs:
[review-context-rcir3-independent-rereview.log](independent-checks/review-context-rcir3-independent-rereview.log) and
[review-context-origin-revision-independent-rereview.log](independent-checks/review-context-origin-revision-independent-rereview.log).
The parent's fresh runtime lane receipts are at
`/private/tmp/cw-p113-rcir3-fullflow-20261209a/{files,versioned_api}.json`.

## Final native receipt and provenance seam review

The final narrow pass also inspected native `DeliveryReceipt.review_context`,
the system-only supplemental provenance manifest, and producer-execution release
admissions used to retain prompt-only source edges. This pass identified two
additional projection reliability issues; both were sent to the implementer.
Both are now resolved after source inspection and independent execution of
their focused regression tests.

### RC-IR-4 — P2: New receipt mirror resolves a live path for a frozen run — resolved

At review intake, `prepare_review_context_delivery_artifact` called
`resolve_release_artifact_path` (`executor/review_context_receipt.rs:78`). That
helper recompiles current workflow and catalog YAML to obtain `artifact_paths`
(`executor.rs:20384–20400`). A frozen v1 run whose live catalog changes the
`delivery_receipt` target therefore writes its new mirror at the new live path,
including after an operator resumes with the frozen contract. The immutable
receipt contents remain frozen, but their projection path drifts.

Required correction: resolve this v1 projection from the verified frozen
snapshot and its artifact path map, preserving any intended legacy fallback.
Regression: freeze an old path, mutate the live catalog to a different path,
then prepare/replay the receipt; only the frozen path may be used.

Resolution verified: `frozen_projection_path` now requires the verified frozen
workflow pair and v1 contract, and resolves `delivery_receipt` from that frozen
artifact map. It does not compile live YAML. The regression mutates the live
catalog before preparation and replay, confirms only the frozen path exists,
and confirms an invalid snapshot hash creates neither a new generation nor a
new projection.

### RC-IR-5 — P2: New receipt mirror can leave a partial final file — resolved

At review intake, `write_projection` created the final path before `write_all`
and `sync_all`
(`executor/review_context_receipt.rs:171–177`). The immutable receipt generation
has already committed. A crash or write failure during this interval leaves a
truncated final file. Replay sees the existing file and returns an integrity
mismatch (`:161–165`), so the accepted bytes cannot recover the interrupted
projection. The existing replay test interrupts the artifact-index write after
the file is already complete and does not cover this interval.

Required correction: write a same-directory private temporary file, synchronize
it, then publish the complete file atomically without replacing a pre-existing
foreign or corrupt target. Regression: failure before publication leaves no
partial final path and replay reconstructs the exact accepted receipt.

Resolution verified: the writer uses a private mode-0600 temporary file in the
target directory, synchronizes its complete bytes, atomically publishes through
a no-clobber hard link, synchronizes the parent directory and cleans the temporary
name. An existing mismatched target is still held rather than overwritten.
The injected half-write failure leaves no final path; replay recovers the exact
accepted generation/hash/bytes, and a later foreign file remains unchanged.

Independently executed RC-IR-4/5 regressions — **2 passed** in **2.93 seconds**
with the canonical 8 MiB Rust test stack. Log:
[review-context-native-projection-independent-rereview.log](independent-checks/review-context-native-projection-independent-rereview.log).

The source-provenance slice established no additional material defect in this
pass. The native receipt's supplemental manifest is accepted only for a sole
system-produced `delivery_receipt`; it binds the parent hash, exact source set,
count and set digest. The immutable rows retain distinct old/new producing
versions with the same name. Provider-authored body JSON cannot create these
edges. Producer release-audit union checks the exact run/stage/execution/role,
keeps only older workflow generations, bounds rows/bytes/source count, and
re-authorizes the resulting graph for the current reader rather than reusing the
producer's permission.

Independently executed existing managed-Cargo binaries:

- Source-access integration: **7 passed**, including prompt-only retained
  evidence after a clean proposal replacement, reader revocation/cache denial,
  native receipt exact generations, malformed supplemental bindings and budgets.
- Native versioned release/receipt integration: **1 passed**, with system snapshot
  publication and native side-effect settlement exercised by the real handler.

Logs: [review-context-source-seams-independent.log](independent-checks/review-context-source-seams-independent.log) and
[review-context-native-seams-independent.log](independent-checks/review-context-native-seams-independent.log).
The separately executed projection regressions above close the additional
RC-IR-4/5 windows; the source graph tests cover the central metadata seam.

### Documentation and evidence consistency

The final canonical reference now labels the historical adapter as an archival
test/replay helper rather than a production migration path. It distinguishes
versioned receipt/effect atomicity from the file lane's accepted-receipt,
projection and artifact-index sequence, and describes the frozen path and atomic
projection writer. The study summary distinguishes the primary editor probes
from the separately correlated independent proposal-text judgment. The numerical
model, retrieval and judgment tables checked in this pass match their saved
summaries and do not claim a causal performance improvement, four successful v1
archive enrollments, or live independent verification.

### Incidental workspace-check corrections

The two-line auth correction reuses the existing six-name
`operator_full_mutations()` registry for principal-table name validation. It
reconciles that validation with the already-supported explicit full lifecycle
policy. Bootstrap still emits only the two approval mutations, `ui_operator`
still requires that exact approval set, and unknown mutation names still fail
loading. No bootstrap or runtime authorization check was broadened by this
correction. The saved workspace log records **118 auth tests passed**, including
approval-only bootstrap/full-set compatibility and unknown-name rejection.

The two DB fixture corrections move their shared test timestamp three seconds
into the past so both queued items precede the whole-second due cutoff. They
change no production claim or quarantine predicate. Both tests retain their
malformed-payload failure-code assertions and successful claim of the next valid
item. The saved DB rerun records **446 tests passed**, including these two cases.
Source inspection and saved-log inspection only were performed in this narrow
pass; no additional Cargo invocation was started. Logs:
[rust-workspace.log](rust-workspace.log) and
[db-lib-rerun.log](db-lib-rerun.log). The subsequent engine follow-up is recorded
below; these earlier logs do not establish a workspace-wide success claim.

### Engine integration follow-up — 10 December

The final fresh managed build and complete integration rerun finished
**219 passed, 0 failed, 0 ignored** in **247.41 seconds**, using the canonical
8 MiB Rust stack and one test thread. This includes the new five-case regression
for terminal preclaims, the original auto-contract/P092 recovery cases, both P117
current-attempt cases, source/authority rejection cases, explicit empty-output
bindings, MCP denial settlement and the complete P044 phase sequence.

The two narrowly corrected baseline DB predicates retain the original
run/stage/hold guards. Terminal-status parameters now reference Completed/Failed.
Entry-dispatch cleanup retains typed post-invoke completion/failure Advances so
their stage-settlement step is not lost. The extended DB regression passed
separately: an entry duplicate completes, both post-invoke cases remain queued,
and wrong-target/wrong-owner cases retain their quarantine codes.

Positive fixtures now provide exact due timestamps, authenticated snapshot
quartets and exact accepted-output claims. The six old ACP fixtures freeze
genuine output-empty legacy tasks before dispatch; their helper can update only
an entirely unfrozen run. Required/unknown task guards and
`valid_required_outputs` remain unchanged. P044 freezes file transport while
retaining the compiler-authenticated embedded catalog and `agent_mission_context_v1` marker.
Its isolated final regression also passed. No raw catalog downgrade or fabricated
API source was used.

This reviewer was explicitly assigned the integration fixture corrections and
the two DB predicates during the follow-up; those edits are not presented as an
independent review of the author's own work. The parent reviewed their scope and
the shared-tree preservation evidence. The original independent P113 findings
remain the five resolved findings above. Details and preserved failure/rerun logs
are in [integration-regression-triage.md](integration-regression-triage.md).
Final logs: [integration](independent-checks/engine-integration-full-final.log),
[DB queue distinction](independent-checks/post-invoke-advance-retention-green.log),
and [P044](independent-checks/engine-integration-p044-final-2.log).

## Evidence limits

This independent pass inspected actual source paths and acceptance contracts.
The parent supplied the broader targeted test results. During focused re-review,
this reviewer independently executed the three RC-IR-1/2 regressions, both
RC-IR-3 executor flows and the accepted-backlog revision regression using the
existing managed-Cargo test binaries. The final seam pass also independently
executed the seven source-access cases, the native versioned release case and
the two projection regressions. This is not a fresh full-workspace build
and does not invoke native attestation against a live database.
The new attestation path has a fixed gate command, fresh private runtime output,
bounded subprocess execution, source/log digests, immutable receipts and an
atomic admission revision check. No additional material finding was established
in that slice during this pass. Empirical model patch quality and live rollout
remain separate from the source review.

## Follow-up review of build-cache and dispatch fixes

On 10 December an independent read-only follow-up inspected the two MCP dispatch
`Box::pin` awaits and the build-cache protection fix. The awaits preserve the
callee, arguments, principal, result and outer policy/audit/error handling; no
finding was established. Parent-run measurements and the original P081 test
showed default-stack RED to GREEN, followed by all 388 MCP library tests passing.

The full-process-list `awk` correction and its large-list dry-run regression were
sound. The reviewer found one P2 in the existing test harness: the fake no-Cargo
case could still let the real cleaner derive local/worktree cache paths from the
actual checkout. All four real-cleaner probes now execute a script copy under a
private scratch repository, with private HOME/TMPDIR/shared targets. Independent
recheck closed this finding and found no remaining real destructive path in the
reviewed harness slice. The reviewer launched no tests; parent-run evidence is
[RED](cache-long-process-red.log), [GREEN](cache-long-process-green.log), and
[fully isolated final harness](cache-isolated-final.log).
