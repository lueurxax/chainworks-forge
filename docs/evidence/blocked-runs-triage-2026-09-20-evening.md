# Blocked-run triage: 2026-09-20 evening

Read-only runtime investigation, approximately 18:15-18:22 UTC. No retries,
approvals, snapshot edits, DB writes, cancellations or daemon restart performed.

## Live authority

MCP runs.list, runs.get, reports.get, approvals.list and storage.health were
cross-checked against read-only SQLite and daemon logs. PID 27622 listens on
127.0.0.1:4000 and has the app-support control-plane.db open, not a repository
fallback. Queue inspection found no pending/running work items. Approval inbox
was empty. DB writer was alive with no queued writes; run_summaries projection
reported isPoisoned=true / projection_error. This is a separate readback concern,
not established as the cause of the invocation failures below.

## Four P070 children: implementation launch failure

All are at state_7_implementation_started. Lead handoffs completed; code_writer
executions failed within approximately 100 ms with authority_missing.

| Lane | Run | Stage execution | Failed agent execution | Provider | Run status |
|---|---|---|---|---|---|
| A rollback | b0e74a3e-877e-4b6a-8b46-d0c0b587d094 | 0fdb16a5-ecf9-4fbc-a7c7-0410c17f07e5 | 54e2e18c-4688-4b77-8328-9b2d14266cdd | gemini | running, no live work |
| B inventory | 2478fbf5-3eb8-4e9d-b805-8b463edf5345 | ae0d1e23-6d37-4a97-a175-36d1f7c747c1 | 5a8d85b6-e0c1-439a-a8e4-c99e0201bcc8 | gemini | running, no live work |
| C release mapping | 0d3908d4-b551-47f3-bbb4-eb881ffebac4 | df831417-8bff-4c34-b06a-ef7b775f9f36 | 16465666-9dae-40b5-9b39-cacf9da801b9 | claude | blocked |
| D reconciliation | 4520fcf0-373b-4a4a-9654-9aefffea8630 | 4baaca3b-aed3-422c-96cb-325bb7a91625 | 646c030a-29f8-46ee-a0fe-1b7d9c518f6e | gemini | running, no live work |

Proof: invoke work items p058-invoke:<stage>:1, agent_executions rows, and
~/Library/Logs/Chainworks Forge/daemon.log.2026-09-20 at 13:12:24, 13:15:25
and 15:17:11 UTC. The matching code error is CoordinatorError::AuthorityMissing
in control-plane/crates/acp/src/xcode_coordinator.rs; authority_io maps ENOENT
to this code. The exact missing path/call site is not established. The current
xcode-runtime/authority.json exists and the daemon holds it open; do not claim
that deleting/recreating it is a justified fix. MCP C completion readback has no
completion captures or receipt path. No evidence of a model timeout explains
these short failures. Classify as newly observed Xcode runtime admission failure,
with deeper filesystem/call-site diagnosis still required.

For A/B/D, failure processing also failed: advance-after-invoke work items have
frozen_snapshot_contract_incompatible: V1 retry payload field 'backend_profile_id'
differs from frozen authority. The failed invoke payloads use gemini_builder_flash
and provider_quota_exhausted escalation triggers. This leaves stages and runs
running despite terminated agents and empty queue. This is the known frozen
contract failure family, with an escalation-profile interaction needing a focused
regression test. It is not proof of provider activity or an ordinary P091 sibling
retry incident. C's advance completed and its stage correctly became failed.

Next engineering scope: identify the exact failing authority operation without
weakening admission checks; test lawful escalation-profile replay against frozen
mission authority; ensure post-invoke errors produce durable blocked truth.
Then recover only affected attempts through supported operations and read back
new work. Do not rewrite frozen profiles or fabricate authority records.

## Green main

Run 0edb8156-f269-4920-bb26-543ceadde858 is blocked at state_4_proposal_reviewed.
Latest stage ac2a7955-1d50-40f2-a9c9-cd237fa1c227 completed, attempt 4.
Aggregate agent 3ee67351-774c-4c16-ba2e-7f9f0b87ae29 completed; it is not a failed
provider invocation. MCP conflict 636647e7-b314-41b2-8e47-196553176082 reports
proposal_revision_count exhausted at 15/15, with no declarative transition matched.
The current reviews/proposal/summary.json retains AGG-001 external_provenance_hold:
selected specialist output generations are not authoritatively bound to their
review stage/snapshot. Scores are 10,10,9,10,10; all five decisions hold; no content
changes requested. Known loop-budget mechanism, distinct provenance blocker.
Reconcile review generation bindings first; a blind review retry or budget increase
does not resolve the evidence hold. No retry or budget change performed.

## Existing blocked runs

- P070 prerequisite parent 3ebb7bfd-200f-4b5a-bb09-bda6bf96c770:
  state_5a_proposal_decomposition_reviewed; completed stage
  135457f6-aba7-4c08-be52-268c684662d3 and completed agent
  ce2e7bbf-1f55-4e56-a3b9-951f51ff9762. MCP decomposition readback still has
  split_required and four unresolved prerequisites; transition conflict also
  reports 15/15 loop exhaustion. Known dependency/budget hold, no failed agent.
- P070 Phase0 5130f641-768f-45e9-8562-015367637657:
  state_9_external_evidence_blocked; completed stage
  306efe34-e220-49c3-9ba2-72a645bee622. MCP conflict has no matching transition;
  boundary readback retains forbidden MCP-to-GraphQL edge and separately owned
  prerequisite/review requirement. Historical requested approval artifact does
  not equal a current pending inbox item. Known external boundary hold.
- P095 bd83a310-360f-4d45-b4c6-a94873de3733:
  state_7_implementation_started; failed stage
  2d82b3f6-7711-4841-8a94-2e730138e6ee, agent
  73713dc6-26f3-423b-801b-20bd21000a6b. Stored validation packet still rejects
  approved_proposal as not produced; other three outputs were present. Known
  legacy freeze-output problem; preservation/migration work is not changed by
  this investigation. No retry performed.

All existing holds were reported only; no parent state or historical evidence was
modified. Runtime code was not edited and no tests were run in this triage pass.
