# Blocked-run triage: 2026-09-22

## P070 C: new headless preparation failure

Run: 0d3908d4-b551-47f3-bbb4-eb881ffebac4.
Stage: 1d694abb-3b92-4598-8b81-6896717baf81 (attempt 5).
Failed code_writer: 4bcdbdd5-58f4-4599-9a2e-d33d23b87e5f.
Lead: b252047d-8d54-414d-8cf8-0aa313d31b86 completed at 05:28:55 UTC.

Project trust admission passed far enough to journal workspace_open. Provider
launch did not occur. Preparation failed after about 66 seconds with
headless_open_outcome_unknown. The run is blocked; advance_run completed without
the previous frozen-profile error. This does not exercise every escalation path.

Xcode effect attempt 4c040f90-73c7-4b78-85e9-f24f5ed044d3 is unknown,
uncertainty_reason=transport_lost, updated 05:30:14 UTC. Its intent records
workspace_open, the exact C worktree project, invocation and stage lineage.
xcode_project_holds contains that attempt. This is a separate Xcode effect ledger,
not evidence that the generic side_effects ledger alone is sufficient preflight.

The immediate failing boundary is headless preparation after journal dispatch.
In control-plane/crates/acp/src/xcode_headless.rs, the opened block includes
service startup, inspection, peer connection/initialization, workspace open,
response decoding and mapping validation. Its Err(_) branch discards the actual
error, journals TransportLost and returns headless_open_outcome_unknown.
A timeout is plausible from elapsed time but not established. The operation may
not have reached the actual peer.open call; journal dispatch precedes cold start.
Do not assert an Apple MCP API change or network outage from this evidence.

PID 21836 has the app-support control-plane.db open; stdout/stderr are /dev/null.
No provider session or transcript exists for the failed prelaunch invocation.
Sources: MCP runs/reports readback, read-only work/Xcode ledger inspection,
process file descriptors and source inspection. No new retry or hold clearance
was performed during this triage.

The uncertainty/hold mechanism is implemented behavior. The new observed failure
needs phase-specific sanitized error persistence and runtime investigation before
reconciliation. Preserve the unknown attempt; do not delete the hold or infer
successful/nonexecuted opening. Use authenticated evidence-backed reconciliation
only after the actual outcome is established.

## Other runs

- P070 A b0e74a3e-877e-4b6a-8b46-d0c0b587d094: latest stage
  0fdb16a5-ecf9-4fbc-a7c7-0410c17f07e5, failed code_writer
  54e2e18c-4688-4b77-8328-9b2d14266cdd; old prelaunch failure, no post-grant attempt.
- P070 B 2478fbf5-3eb8-4e9d-b805-8b463edf5345: stage
  ae0d1e23-6d37-4a97-a175-36d1f7c747c1, failed code_writer
  5a8d85b6-e0c1-439a-a8e4-c99e0201bcc8; old prelaunch failure, no post-grant attempt.
- P070 D 4520fcf0-373b-4a4a-9654-9aefffea8630: stage
  4baaca3b-aed3-422c-96cb-325bb7a91625, failed code_writer
  646c030a-29f8-46ee-a0fe-1b7d9c518f6e; old prelaunch failure, no post-grant attempt.
- 0edb8156-f269-4920-bb26-543ceadde858: current review stage
  ac2a7955-1d50-40f2-a9c9-cd237fa1c227 completed; unresolved transition conflict
  636647e7-b314-41b2-8e47-196553176082, refinement budget exhausted at 15/15.
  Older missing reviewer output is not the latest blocker.
- 3ebb7bfd-200f-4b5a-bb09-bda6bf96c770: completed decomposition stage
  135457f6-aba7-4c08-be52-268c684662d3; conflict
  d3cedcad-dea6-4d99-b705-364ae9bda442, refinement budget exhausted at 15/15.
- P070 Phase 0 5130f641-768f-45e9-8562-015367637657: completed stage
  306efe34-e220-49c3-9ba2-72a645bee622; unresolved transition conflict
  876f9ab5-e0ac-42ff-9e84-a6ea020c0c72 at state_9_external_evidence_blocked.
- P095 bd83a310-360f-4d45-b4c6-a94873de3733: failed stage
  2d82b3f6-7711-4841-8a94-2e730138e6ee, lead
  73713dc6-26f3-423b-801b-20bd21000a6b; captured validation says
  approved_proposal required output absent (zero accepted bytes), other outputs
  present. Trust is unrelated to this current output-contract blocker.

No batch retries: C exposed a new shared headless-runtime uncertainty; other
workflow/output blockers require their own recovery decisions, not trust grants.
