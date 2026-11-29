# Blocked runs: root-cause investigation, 2026-09-21

This supersedes the unresolved hypotheses in the 2026-09-20 evening triage.
Runtime investigation was read-only. No grants, approvals, retries, cancellations,
DB updates, daemon deployment, snapshot rewrites or production-code fixes were
performed. The only code addition is an opt-in ignored diagnostic test.

## Method and reproduction

Baseline HEAD: 8c40f71a. The shared checkout has unrelated staged/unstaged work,
including the earlier executor legacy-freeze change; it was preserved. Tests use
the current checkout, not a claim of binary-identical production execution.

The diagnostic test opens SQLite with read_only(true), create_if_missing(false),
loads existing frozen snapshots and invoke payloads, and calls the actual mission
validator, project resolver, trust lookup and review-output selector. Provider
controls are changed in memory only. No provider or Xcode service is launched.

```sh
CHAINWORKS_DIAGNOSTIC_DB="$HOME/Library/Application Support/Chainworks Forge/control-plane.db" \
  ./scripts/cargo-managed test --manifest-path control-plane/Cargo.toml \
  -p engine --test blocked_run_diagnostic -- --ignored --nocapture
```

Final result: 1 passed, 0 failed, 0.15 s test execution. The opt-in test is
`control-plane/crates/engine/tests/blocked_run_diagnostic.rs`. It intentionally
characterizes this incident, including present failures; it is not a fix-verification
gate. A preliminary Green-main probe assumed a run-local selection path and failed
with ENOENT; reading the production resolver revealed the shared path below, and
the corrected final probe passed. No failed experiment is counted as a pass.

## 1. P070 launch admission: missing project trust, not missing daemon authority

All four child runs from the earlier report resolve their dedicated worktree and
Xcode project successfully. The path
`~/Library/Application Support/Chainworks Forge/xcode-project-trust` does not exist.
The separate `xcode-runtime/authority.json` and coordinator lock do exist.

Exact chain:

1. `executor.rs:11902` prepares headless Xcode before provider invocation.
2. `xcode_headless_runtime.rs:248` calls the project trust store.
3. `xcode_project_trust.rs:132` enters `open_existing(false)`.
4. `open_inner` calls `no_symlink_directories` on the absent store directory.
5. `xcode_coordinator.rs:680` calls symlink_metadata; ENOENT is mapped to
   CoordinatorError::AuthorityMissing by authority_io.

The diagnostic reproduces the exact `authority_missing` string for A, B, C and D.
All four failed executions have zero session events and no runtime-facts row;
the error returns before normal provider launch/receipt handling. This explains
the approximately 100 ms failures and lack of provider completion captures.

This is an unmet explicit project-trust prerequisite plus misleading error and
missing operator readback, not evidence of internet, quota or Xcode version failure.
The frozen code_writer requires Xcode host execution even in docs-only C/D lanes.
Adding xcode_headless permissions did not grant trust: these are separate controls.
The supported trust-grant CLI is documented in docs/reference/xcode-headless-runtime.md
and implemented by daemon/src/xcode_admin.rs. Grants bind exact root/project identity;
trusting the repository is not automatically trusting each dedicated worktree.

Corrective scope: surface project_trust_required with actionable bounded context,
persist prelaunch failure facts and an operator disposition. Keep fail-closed trust
checks. Obtain explicit operator authorization for exact worktree grants; do not
create trust directories/records behind the operator's back or disable host checks.
Review C/D workflow-role compatibility separately: a generic code_writer is instructed
not to edit repository docs despite those children's docs/evidence-only missions.

## 2. A/B/D recovery: scheduler and frozen validator disagree about escalation

Frozen code_writer profile: claude_builder_high. Persisted failed payload:
gemini_builder_flash, escalation_trigger_raw=provider_quota_exhausted,
provider_health_fallback=null. This is produced by the engine itself:

- executor.rs:1286 prepare_pending_invoke_for_provider_quota_escalation reads the
  active provider-family quota wait and resolves the frozen escalation policy.
- executor.rs:1368 applies the authorized backend override, adds the trigger and
  persists the modified pending work-item payload.
- apply_escalation_backend_override (executor.rs:1130) replaces profile/provider,
  model, effort, max_turns and temperature. It does not supply an authority form
  understood by the mission validator.
- After invocation failure, orchestrator.rs:3776 validates the copied payload
  before scheduling another escalation attempt.
- agent_mission_context.rs:947-968 accepts original frozen provider fields or the
  separate provider_health_fallback attestation. It does not resolve this P058
  quota-selected profile from the durable escalation ledger.

The diagnostic reproduces rejection at backend_profile_id for all three Gemini
payloads. Replacing only provider-profile fields with the original frozen values
IN MEMORY makes each identical mission pass. C's non-escalated Claude payload
passes unchanged. Thus this is not a corrupted mission, changed proposal or absent
worktree; it is an inconsistent authority contract between scheduler and validator.

Corrective scope: validate overrides against the frozen escalation policy and the
specific execution's durable ledger/tier identity. Do not accept arbitrary profile
strings or a self-asserted trigger; keep negative tests for unauthorized profile,
policy hash, tier, permissions and owner changes. Cover both quota preclaim and
subsequent retry paths, not just the first successful dispatch.

## 3. A/B/D false running status: failure escapes before terminal settlement

orchestrator.rs:1078 calls schedule_p058_escalation_retry_for_stage(...).await?
BEFORE stages::settle at line 1110 and before recording failed-stage evidence.
The validation failure in section 2 escapes through that question mark. In the
non-invocation executor branch (executor.rs:11590), error handling only fails the
advance_run work item. It does not settle/block the stage/run.

Consequently all invoke work has terminated and the follow-up advance has failed,
but stages/runs remain running. Read-only SQL confirms an empty pending/running
queue and failed code_writer rows. C is the control: its payload validates, so
failure handling proceeds and its stage/run correctly become failed/blocked.
This is authoritative DB state, not merely a stale UI projection.

Corrective scope: persist a bounded orchestration failure and blocked state when
recovery admission fails; retain all evidence and enforce idempotency. A regression
must check run, stage, work item, agent and supported recovery readback together.
Changing only the displayed status or adding an unconditional retry is insufficient.

## 4. Green main: review provenance handoff and run isolation defects

The latest aggregate records AGG-001, no requested proposal-content edits, scores
10/10/9/10/10, and five hold decisions. The deterministic transition engine then
requires refinement but refuses it because proposal_revision_count is 15/15.
The exhausted budget is the stopping mechanism, not the underlying review problem.

The selector defects are directly reproduced:

- orchestrator.rs:5792 lists artifacts by logical stage_id, not stage_execution_id.
- proposal_review_router.rs:resolve_selected_outputs filters only agent_id and
  contract_id. AvailableArtifact carries no execution, generation or snapshot.
- The real Green-main data yields 85 selected artifact identities (17 per reviewer)
  but just 5 mutable file paths. The final diagnostic calls this production selector.
- orchestrator.rs:1023 appends only those paths to the lead prompt; bundle metadata
  is discarded there. The saved lead prompt contains repeated paths; its input
  snapshot manifest includes proposal_current, not immutable selected review bytes.
- DB records do identify completed agents: four latest reviews originate in stage
  8905becc-66c8-4731-987b-037bf25e0da1 and macOS in targeted retry stage
  ac2a7955-1d50-40f2-a9c9-cd237fa1c227. The handoff loses this distinction.
- artifact_contract_generations for this run contains 17 aggregate-summary rows,
  not specialist proposal_review_v1 generations. Asking each specialist to certify
  its own completed output settlement cannot be fulfilled before it returns.
- Current reviewer scope/backlog carry AGG-001 forward as an external control-plane
  hold; the next reviewers repeat it. Content refinement cannot repair that metadata.

There is also a separate cross-run path defect. persist_routing_success_artifact
(orchestrator.rs:5387), materialize_dynamic_parallel (5440) and selected-output
resolution (5775) use run.artifact_root/routing, not the run-specific meta root.
Eight different run IDs have artifact metadata pointing to exactly the same
`.chainworks/routing/agent-selection-plan.v1.json`. std::fs::write replaces that
shared file. The current shared plan matches Green main's current recorded hash;
this DOES NOT prove another run's bytes were used in a particular historical
dispatch. Cross-run overwrite exposure is proven, a specific historical wrong
selection is not.

Corrective scope: isolate routing artifacts per run/attempt; select explicit completed
review generations tied to the same proposal snapshot and routing decision; handle
targeted retries through explicit carried-forward lineage; snapshot selected bytes
with their hashes and source identities in the lead handoff. Fail clearly on missing
provenance rather than sending it through another content-refinement loop. Preserve
actual review decisions and manual approval gates; do not auto-clear AGG-001 merely
because scores are high. Add two-run isolation and targeted-retry corpus tests.

## 5. Projection poison: independently explained, not the false-running cause

Daemon logs contain repeated DbWriter projection write_timeout failures. In
db/repos/projections.rs:1353 any full rebuild error invokes
freeze_cursor_after_retry_exhaustion(..., 1). The global run_summaries/runs cursor
is poisoned even on that first failure. The schema's poisoned flag is sticky until
an explicit supported operator clear. Healthy writes later do not clear it.

The live cursor last_error is projection_invalidation_consumer_retry_exhausted;
logs at 15:37:08 show retry_count=1. This accounts for degraded projection freshness
after storage pressure has subsided. Historical queue/lock timing is insufficient
to attribute every underlying write timeout to a specific lock holder or SQL query;
do not mislabel that as proven. Supported storage.projections.clear_poison exists,
but no maintenance mutation was performed. Recovery needs verified replay/freshness,
not just clearing the flag. A/B/D are running in the runs table itself, so projection
clearing alone cannot repair their orchestration state.

## Remaining runs and remediation order

P095's legacy freeze-output rejection and the two parent P070 dependency holds
remain as documented in the earlier incident report. No new attempt has displaced
their identified last failures. Those are separate from the new child failures.

1. Correct trust admission diagnostics and resolve exact operator trust prerequisites.
2. Reconcile authorized escalation with frozen validation and durable failure settlement.
3. Recover one child through supported retry and verify actual provider start before
   widening; do not mutate historical snapshots or destroy worktrees.
4. Fix review corpus isolation/lineage, then reconcile and reaggregate Green main using
   attributable reviews. Budget changes come only after a valid route is established.
5. Recover projection freshness through supported journaled maintenance and readback.

No claim of runtime repair or unblocking is made by this investigation.
