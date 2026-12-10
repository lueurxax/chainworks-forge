# P114 Retained Drafts Implementation Plan

> **For agentic workers:** Use the existing reviewed P114 specification and execute the scoped tasks below, with independent review after integration.

**Goal:** Implement retained refinement drafts, authorized targeted corrections and their acceptance checks.

**Architecture:** Extend the immutable P117 submission store with private child revisions and server-issued grants. The executor owns task binding, coverage validation, attempt admission and atomic acceptance. MCP uses the same repository operations. Preserve old frozen snapshots and fail closed for unsupported provider restrictions.

**Tech Stack:** Rust, SQLite/DbWriter, ACP, MCP, YAML, Python acceptance tooling.

**Historical spec:** [archived P114](../../reviews/114-retained-proposal-drafts-and-targeted-repair.md). [Current contract](../../reference/retained-proposal-drafts-and-repair.md).

## Global constraints

- Use `scripts/cargo-managed` and canonical test gates.
- Preserve the existing dirty P117 implementation in this checkout. An independent snapshot of affected sources is available at `/var/folders/43/6b8z356950q2rsbvnjmp8jd40000gn/T/chainworks-p114-baseline-owqs2tpj`.
- Continue in this non-main checkout because the required P117 sources and migrations are uncommitted dependencies.
- Runtime provider permissions remain fail closed. No existing snapshot is silently reconfigured.
- Positive fixture execution and live-model quality/timing are recorded separately.

## Review focus

- A duplicate correction after restart returns the first receipt and preserves the original bytes.
- A new review pass never receives an old private draft.
- Array index shifts cannot expand the granted logical item or field.
- Missing required coverage inputs hold refinement while initial drafting still works.
- A reader spanning publication consumes one accepted manifest.

## Tasks

### 1. Durable revisions and amendments

- [x] Write failing repository tests for immutable children, replay, stale parents, atomic operations, grant scope and attempt budgets.
- [x] Add migration `112_p114_proposal_drafts.sql` and `workflow_outputs::drafts`.
- [x] Expose `DraftBasis`, `DraftRevision`, `import_submission`, `selected_revision`, `issue_grant`, `amend`, `record_checks` and `read_revision`.
- [x] Reuse object durability, active claims and input-generation checks.
- [x] Run focused db tests and record results.

### 2. Task binding and refinement validation

- [x] Write failing compiler tests for `workflow.execution.proposal_repair: targeted_v1`, legacy snapshots and the real writer task.
- [x] Freeze `variables.p114_targeted_repair=true` only from opt-in metadata and disable worktree writes only for `proposal_writer/refine_proposal`.
- [x] Write coverage and diagnostic tests in `engine/src/proposal_refinement.rs`.
- [x] Implement exact-once `coverage_issues(backlog, coverage)`, external-wait/source preservation and bounded diagnostics.
- [x] Run compiler/module tests.

### 3. Executor, MCP and atomic file export

- [x] Add failing integration checks through normal task and MCP entry points.
- [x] Wire private basis checks before retry prompt delivery, root staging, selected-child consumption, check persistence and provider admission.
- [x] Wire the amendment command through operator/run capability authorization.
- [x] Apply task-scoped coverage validation to fresh and restored candidates.
- [x] Implement immutable export and committed-manifest authority for the atomic file control. Exercise readers spanning acceptance and recovery around commit.
- [x] Verify budget, cancellation, stale input and old write-enabled recovery outcomes.

### 4. Proof gate and closeout evidence

- [x] Register `proposal-114|p114` with repository and runtime acceptance checks.
- [x] Run schema-positive and schema-negative declaration checks, focused package tests and Rust regressions.
- [x] Run normal-writer crash/restart, amendment replay, coverage and reader-interleaving scenarios.
- [x] Locate original replay inputs and live-model endpoint. Execute paired and held-out comparisons when available, retaining actual calls, timings and blind criteria.
- [x] Obtain independent source review, fix concrete findings and rerun affected checks.
- [x] Update canonical behavior docs and implementation evidence with achieved and unachieved acceptance criteria.

## Progress

- Source inventory complete. Initial managed test attempt failed in sccache with `path must be shorter than SUN_LEN`. Retrying under the managed target policy with sccache disabled.
- Tasks 1 and 2 have independent implementers with disjoint files. The parent owns Task 3 and integration.

### Integration checkpoint

- Store, patch authorization, replay, current-manifest and settlement checks are implemented. The source and current execution lineage are preserved. Store focused tests passed before dispatch additions. Durable send/reopen/idempotent finish test passed separately.
- Workflow opt-in compiler tests passed 6/6. Coverage and safe diagnostics passed 13/13. Format-grant planner and prompt passed 7/7. File-control export passed 7/7.
- Parent wired executor staging, private selection, bounded format repair, persisted check evidence, fixed-basis retry delivery, fixture-only enforced permission admission and write-enabled interrupted recovery hold.
- MCP amendment routing reuses WorkflowOutputsSubmit with operator/run scope, declared boundary policy and safe error mapping. Run report includes redacted proposal_drafts summary.
- Migration 112 chosen because concurrent P113 introduced migrations 110 and 111. Concurrent P113 later introduced migration113. Parent corrected three SQLx registered transaction dereferences in review_source_access.rs after observing compilation failures.
- Parent added dispatch child at workflow_outputs/drafts/dispatch.rs, dispatch table and write-operation entries. Store owner keeps drafts.rs/patch.rs/tests ownership.
- Current full gate log is /tmp/p114-gate.log. Root exec session53540 runs proposal-114. Compilation check /tmp/p114-integration-check.log passed before final dispatch implementation.
- Store owner runs full DB suite, /tmp/chainworks-p114-db-suite.log. It has failures metrics::tests::proposal_058_required_metric_names_are_declared and two p091 work_items quarantine tests. Diagnose current failures before attributing them to baseline or P114.
- File/workflow owner adds actual executor cases in engine/tests/p114_executor.rs and an abrupt subprocess crash proof. Validation owner builds registered no-tools local-model paired/heldout runner and proof gate.
- Local Ollama endpoint works with escalation at http://127.0.0.1:11434. Exact original qwen3.8:27b-dflash2-nvfp4 exists with digest101561134c0159bc01bccaa939fdea35c8e885bb16ad6654d3255fa0dd481c41. No timed live P114 request has been sent yet.
- Original experiment data is extracted under /private/tmp/forge-acceptance-9Hivh7oD and /private/tmp/forge-refinement-M7pekyfo. Existing P117 runner is docs/evidence/2026-12-08-p117/model/paired_writer.py. Use a fresh registered directory for P114, preserve historical evidence.
- Still required after behavioral gate: run local model comparisons and heldout checks, obtain independent whole-change review, resolve concrete failures, update canonical reference and implementation audit with actual scope and promotion outcome. No publication or git commit has been requested.

### Recovery and semantic checkpoint

- Independent implementation review found and fixed three P1 crash-recovery defects: mutable source-task lookup, reset original root/budget on repeated restart, and un-reconciled saved repair sends. Red regressions reproduced the first two; DB focused suite passed20/20 after fixes.
- Fresh independent audit found a P2 retained-prompt readset leak at unchanged accepted generation. Original/current immutable task readsets and same stage iteration are now checked before decoding retained bytes. Added absent-input regression reproduced red then passed green.
- Normal executor suite passed13 runnable cases before the latest readset/semantic additions, including a real SIGKILL child process, consecutive recovery, saved-response reuse, unknown-send hold and active P058 escalation hold. Recovery fixtures explicitly disable P058 policy only in their frozen test catalog. One detached projection rebuild teardown panic was observed despite passing assertions; production lifecycle was preserved.
- Parent added atomic Bundle grant scopes for coherent three-output semantic corrections and a pure all-or-nothing/escape regression. The versioned semantic registry binds exact original P070-R14 findings, original source rows, check implementation/source hashes, pinned input hashes and all three output hashes. Native executor runs these before/after, including final settlement validation.
- Guardrails and rollout declaration lint passed. Positive/negative/readback parity script passed. Historical comparison readback verified original archive members, candidate masks, exact grade IDs and three output hashes; timings and scores are retained in historical-comparison.json with historical scope explicit.
- Canonical behavior reference is docs/reference/retained-proposal-drafts-and-repair.md. Fresh final gate, actual local model pairs/heldouts/substantive witnesses and independent semantic review remain outstanding.

### Final proving checkpoint

- All additional physical file-control tests passed5/5, including four real SIGKILL cut points. A-to-B now interrupts B before staging, repeats B and restores exact B hashes without another author call. The original gate includes the new test target.
- Repair dispatch now rebinds the manifest and reruns the existing review-context admission before every new send. Independent audit confirmed revoked source access fails before reservation/dispatch. The existing copied-source revocation regression is now part of P114 gate.
- Shared checkout P115 remains in flight: original gate passed workflow6, DB21 and Bundle1, then failed on P115 Manifest.decisions compilation. Parent corrected two compile-only registered SQLx dereferences in review_storage_activation.rs; no conceptual P115 changes made.
- Frozen proving source is /private/tmp/chainworks-p114-proving-20261209 (217MB), preserving the uncommitted P113/P117/P115 dependencies. Snapshot-only compile corrections are recorded in docs/evidence/2026-12-09-p114/proving-snapshot.json. Additional verification sources were copied before any gate receipt or inference.
- Final research protocol is v5, work /private/tmp/forge-p114-live-20261209-v5. v1-v4 remain untouched with zero timed calls. v5 has16 new arms and31 blinded candidates, including15 delivered historical comparison outputs; all10 actual Rust offline preflights passed.
- New writer arms use symmetric32768 output cap; grader16384; context65536, original model/digest/seed/temp preserved. Historical common prefix6144 is explicitly separate. Unknown HTTP outcomes fatally hold after one reservation; no transport-error automatic repeat. Reservations, sent-or-unknown requests and received responses are counted separately.
- Gate preparation copies and SHA-pins the actual Rust replay executable into work/bin. Timed model validations use that binary directly, excluding Cargo builds/locks from stage time. Source/protocol/log/binary fingerprints are checked before inference.
- Snapshot gate is session73916, /tmp/p114-v5-snapshot-gate.log and v5/gate.log. It has passed89 active checks so far (including full16 executor and5 file-control); final2 MCP checks are compiling. Expected total91 active with2 ignored subprocess helpers actually invoked by parent tests.
- Once snapshot gate/pinning succeeds: caffeinate -i python3 /private/tmp/chainworks-p114-proving-20261209/docs/evidence/2026-12-09-p114/acceptance.py run --work /private/tmp/forge-p114-live-20261209-v5 --max-trials16 (write --max-trials 16 as separate CLI words), then evaluate --max-evaluations31 (separate words), then summarize. Zero timed inference has occurred at this checkpoint.
- Still finish: actual16 arms/31 blind assessments, inspect measured results and failed checks honestly, retry final original-checkout gate after concurrent P115 settles, copy durable logs/evidence into repository research storage, update audit/reference result table and final report. No commit/push requested.

### Live execution checkpoint

- Frozen snapshot gate and pinning completed:92 active tests passed,2 ignored subprocess helpers exercised through parents. Receipt source fingerprint277d0407706caa1698086aa46de6830423658d35e80d1ea9d0bc9b65021cf7ad; pinned binary SHA256966137174a4d6a6b377c9f7c7f681e18941e956e6efc2eec4ca15c44c7b6053d. Native gate263.66s and binary build/preparation77.81s are separate from model stage timings.
- Original shared-checkout gate also PASSED92/92 (exit0); canonical working-tree-behavioral-gate.json/log are copied. The transient P115 compilation failure is preserved separately. Core implementation work is complete; no further source changes are planned.
- Actual inference is running in exec session38333, stdout /tmp/p114-v5-live-run.log, v5work path above. Four targeted missing-notes format amendments accepted on their first calls (P070-R14=19.98s, P070-R4=90.18s, P106-R5=106.39s, P106-R4=104.83s). The first3 full-regeneration controls exhausted2 calls each due unrelated JSON value changes; structural validity and field-scope validity are distinct. These are provisional format results, NOT semantic closure.
- Full controls currently take ~5min/call; do not silently repeat unknown outcomes or alter the frozen protocol to improve results. v5 source is frozen and hash-checked. A transport timeout is fatal pending reconciliation. All actual calls/responses are retained.
- Durable in-progress trace is .chainworks/research/2026-12-09-p114-v5, periodically copied from temporary work (excluding bin/checks until final archive). Report README scaffold is written; final model result slots remain PENDING.
- Still required: finish all16 new arms, then run `caffeinate -i python3 /private/tmp/chainworks-p114-proving-20261209/docs/evidence/2026-12-09-p114/acceptance.py evaluate --work /private/tmp/forge-p114-live-20261209-v5 --max-evaluations 31`, then same script `summarize --work /private/tmp/forge-p114-live-20261209-v5`. No grader calls yet. Do not send final before these actual checks are complete or a concrete external blocker is exhausted.
- Finally copy all raw logs/binary/checks/provenance to durable working-folder research storage; copy compact summary/protocol/receipts into docs evidence; update README/audit/plan with actual outcomes and default HOLD reasons. Preserve the active proposal; no default provider enrollment, commit or push requested.

### Continuation 10 December2026

- User explicitly requested continue. All16 v5 writer arms completed with17 actual requests/responses and no unknown send. Four missing-notes targeted amendments accepted firsttry; fullregeneration controls exhausted2calls due unrelated-field changes; externalwait heldout fullregeneration accepted1call, its automatic amendment refused0calls; grouped-source heldout refused automatic amendment and fullregen exhausted2calls.
- P070-R14 substantive arm made2calls; both returned a syntactically invalid copied runUUID with one digit missing. Both strict-authority rejections retained original bytes; no semantic child. This is measured failure, not new closure. Other3 sourcecases had no suitable registeredchecker and requested independentreview without modelcalls.
- v5 snapshot untouched. Registered31blindassessments launched in exec75884, /tmp/p114-v5-evaluate.log. First candidate's2responses failed literalquote/pointer validation, so grade is invalid, not silently counted. Protocol/rubric unchanged.
- Secondary blinded independent source audits use23unique neutralpacket hashes for31candidates, /private/tmp/p114-independent-grading-20261210. Agents audit-a/audit-b have no armmapping/timing/priorgrades; exact quoted evidence validated separately. Their results are supplemental and never substituted for v5's registered modelcalls/timings.
- Working-tree improvement: bounded amendment_envelope_diagnostics helper +4tests in proposal_draft_repair.rs distinguishes malformed/missing/nonstring runUUID from validforeignauthority. Strict identities/patch authority unchanged. B observed RED4/4, implementation complete; isolatedGREEN pending.
- Root added durable authorized rejected_amendment_responses reader, newDBregression for restart/currentclaim/exactparent, and transport_failure regression. Transportfailure was erroneously treatedknownfailed acrossrestart; REDconfirmed, DBfixnowpreservesunknownsendfence. Executorflag+diagnostic wiring appliedONLYworkingtree sofar.
- Current shared checkout again has unrelated in-progress P115 compile errors; C executorRED could not reachtests. Created NEW known-buildable proofcopy /private/tmp/chainworks-p114-final-20261210 fromv5source, copied onlynewP114helper/DB/testsources, leftoldexecutorprewiring forvalidRED. C compilingnewtestRED withmanaged lane /Users/user/Library/Caches/Chainworks Forge/cargo-target/gates/p114-envelope-final. Do not change newcopyexecutoruntilCredfails asintended; then copy ONLYP114block/wiring andrunGREEN/fullgate. V5 inferenceauthority remainsoriginalfrozen proven source.
- Rootworkingexecutor now prepends rejectedresponse diagnostics to repair prompts and persists P079-safe reflecteddiagnosticmetadata in checks. Need ensure finaliterationchecks retain sameevidence and unknowntransportsetsPersistenceFailure. IndependentnarrowDBaudit foundnoP0-P2.
- No extra v6modelstudy is needed merely to chase success: retain v5 measurednegativequality and defaultHOLD. Meaningful newhelper tests + actualexecutorinvalidUUIDregression prove the correction; finalgate must include allchanges. Still complete31registeredassessments (invalidgraderoutcomes countasfailedchecks), secondaryauditvalidation, finalarchive+README/auditactualresults, and concisefinalRussianreport. No commits/push/deploy/defaultenablement.

### Final closeout 10 December2026

- Final P114 source-copy gate PASSED99/99 (2ignored subprocess helpers exercised by parents), then original working-checkout gate PASSED99/99 aswell. Final feature-file hashes and complete P114 repair-dispatch block match across proofcopy/workingtree. Receipts and full logs: final-behavioral-gate.json/log and final-working-tree-gate.json/log.
- New working implementation fixes are verified:17executor,11repair/planner diagnostics,23DBtests. MalformedUUID rejectedresponse diagnostics survive under exact currentclaim/parent; strict authority never normalized. Transportfailure keepsunresolvedsendfence acrossrestart. Earlier RED observed for missingUUIDdiagnostic and transportfailure resend; GREEN in finalgate.
- v5 authorstudy COMPLETED16arms,17requests/17responses,0unknown. All4formatamendments acceptedfirsttry. Primary3chargedtotal979.05s vs fullregen2578.99s, but noextraautomaticsemanticfullfix; substantive936.66s vs historicallinks848.62s and modelUUIDerrorsprevented semanticchild.
- Registered localgrader:3candidates/6requests,0valid evidence-addressedassessments. After2invalidcompletedcandidates, stoprequestedatnextcompletedcandidateboundary; thirdalsoinvalid, process exited0 withpause honored andnoinflightrequestcancelled. Remaining28localgradecalls NOTexecuted. Formal protocoldeviation and primary blind_checks_complete=false preserved, not reclassified aspass.
- Supplementary independentblindaudit completedALL31candidate labels using23unique neutralpackets. No armmapping/timing/priorgrades/implementation weregiven toreviewers; alloriginalIDs,exactpointers/quotes/all3outputs validated. Additionalfullfixes0, priorfullpreserved. These results remainseparate fromregisteredmodelmeasurement; defaultHOLD.
- ReportREADME, finalimplementationauditR2, canonicalreference/test-gateindex updated. Rawstudy, pinnedbinary, sourcearchive9.4MB + finalsource delta andsupplementalaudits durablein .chainworks/research/2026-12-09-p114-v5; manifest durable-trace.json. Allsource/model/proofprovenance retained. No default enrollment/daemonrollout/proposalretirement/commit/push performed.
- Current request implemented and checks executed; behavioralproof PASS, quality/admissionchecks HOLD/failed asreported. No required authorized coding work remains; futureproductionpermission,metrics/readback,enrollment require separate releaseevidence and were never claimed byfixtures.
