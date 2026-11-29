# P095 Historical Freeze Task Recovery

## Observed failure

- Run: `bd83a310-360f-4d45-b4c6-a94873de3733`.
- Stage: `2d82b3f6-7711-4841-8a94-2e730138e6ee`.
- Agent: `73713dc6-26f3-423b-801b-20bd21000a6b`.
- Gemini completed its ACP response. Discovery rejected `approved_proposal`
  with `manifest_did_not_resolve_to_fresh_canonical_file`.
- The file exists: 861957 bytes, SHA256
  `04ecdd50e44cbcae1d0f1ce1dab6cc31280cce615551cda0dd61c25ba4523d44`.
  The captured pre-prompt baseline and returned direct-file manifest agree.
- A canonical `approved_proposal` metadata record already existed before the
  failed invocation: `5d4d3b17-cc1b-44f4-8f06-31a120806788`.
- Frozen task name: `freeze_approved_proposal_and_prepare_worktree`.
  Duplicate-proposal suppression recognized only
  `freeze_proposal_and_provision_worktree`.

## Scoped correction

Recognize the historical task name in the existing state-7 duplicate-proposal
suppression predicate. Keep the existing-artifact and stage checks. Do not
relax direct-file freshness, edit the frozen workflow, or alter proposal bytes.
The existing helper removes the duplicate output requirement and instructs the
agent to preserve the canonical proposal while producing the remaining outputs.

## Verification

- RED: `legacy_state_7_freeze_reuses_only_an_existing_approved_proposal` failed
  on the historical name before the correction.
- GREEN: managed Cargo `test -p engine --lib approved_proposal`: 15 passed.
- Negative assertions cover absent canonical proposal, wrong stage, and
  unrelated task names.
- `rustfmt --check --edition 2021` on `executor.rs`: passed.
- `git diff --check`: passed.

These checks establish local regression coverage, not deployed acceptance.
Deployment and live retry require separate readback; do not infer them here.

Managed Cargo daemon build passed (two unrelated dead-code warnings in
`mcp-server`). The local build is marked `8c40f71a-p095-legacy-freeze-local`;
it has not replaced the installed application daemon.

## Additional admission blocker

The same frozen P095 catalog declares `code_writer.requires_xcode_host_execution`
as true, but its `CODE_WRITE` permission profile has no `xcode_headless` grant.
The current headless runtime rejects such a policy before Xcode access. Thus
fixing the freeze-task alias alone cannot establish implementation readiness.
Do not mutate the historical snapshot or discard this non-test run's worktree.
Continuation requires an explicitly authorized supported migration or a
successor run with approved carry-forward of proposal/worktree evidence.
