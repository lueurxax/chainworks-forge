# Blocked runs: 2026-09-28

## Live boundary

Daemon ready: dc4ea294f25ed1ce9de83e63b93430877e9a1be2, schema 102,
PID 20634. MCP lists eight blocked runs and one running run.
Sources: MCP runs_list/reports_get; exact deployed revision source; persisted
project-trust records; read-only Xcode ledger and work queue. No retries, grants,
hold clearance or production code edits in this investigation.

## New observed trust identity discontinuity

P070 B (2478fbf5-3eb8-4e9d-b805-8b463edf5345) advanced from implementation
to review. Failed stage 052f061c-e664-47e7-b955-99a65e273d14;
security_checker dcc27bd5-ee91-48e3-b81e-e91ba0760c8a failed before launch
with project_trust_required. docs_guardian completed.

P070 D (4520fcf0-373b-4a4a-9654-9aefffea8630) also advanced to review.
Failed stage 2e08400e-9942-4675-ac58-351df15ac43e;
security_checker 147228ca-919c-4f22-b7d7-3bbbb6bd323b failed before launch
with project_trust_required. docs_guardian completed.

Both code_writer executions completed. This is workflow progress, not proof
of accepted implementation quality or release readiness.

The reviewer preflight and trust grant agree on canonical repository, worktree,
project path, device and inode. The differing field is root.strategy:
the grant has dedicated; the reviewer requests shared_implementation_worktree.

At the deployed revision, ProjectTrustStore::record_name hashes the entire root
and project_key; validate_record also compares the entire root. The engine's
effective_worktree_strategy_for_task assigns shared_implementation_worktree to
security_checker and other implementation readers without an explicit strategy.
Thus the expected reviewer transition changes the trust lookup key even though
the physical project is unchanged. The existing grant is not revoked or lost.

Classification: newly observed trust identity/grant-coverage issue, not an Apple
MCP permission denial. Source search found the implemented trust/root rules and
shared-reader routing, but no confirmed fix for their interaction. Do not simply
remove strategy from security checks: first decide whether this is an intended
distinct trust boundary requiring explicit grants or an identity-model defect.
Add writer-to-reviewer regression coverage whichever contract is chosen.

## Other blocked runs

P070 A b0e74a3e-877e-4b6a-8b46-d0c0b587d094:
stage 5786c91c-1c52-4845-8cf8-fdfc5ad3c13d, agent
1fbd077d-dbeb-4350-9558-16de2222476c. headless_open_outcome_unknown;
effect 9b47616f-28d5-4219-8049-110d96ecd34f remains unknown/transport_lost
with project hold. No blind retry.

P070 C 0d3908d4-b551-47f3-bbb4-eb881ffebac4:
stage 1d694abb-3b92-4598-8b81-6896717baf81, agent
4bcdbdd5-58f4-4599-9a2e-d33d23b87e5f. Same known uncertainty boundary;
effect 4c040f90-73c7-4b78-85e9-f24f5ed044d3 and hold remain.
Late Apple permission approval does not establish either operation's outcome.

0edb8156-f269-4920-bb26-543ceadde858: stage
ac2a7955-1d50-40f2-a9c9-cd237fa1c227 completed, no transition matches;
refinement budget 15/15. Known workflow blocker, not a latest provider failure.

3ebb7bfd-200f-4b5a-bb09-bda6bf96c770: stage
135457f6-aba7-4c08-be52-268c684662d3 completed, decomposition/refinement
transition blocked at budget 15/15. No ordinary retry.

P070 Phase 0 5130f641-768f-45e9-8562-015367637657: stage
306efe34-e220-49c3-9ba2-72a645bee622 completed; unresolved transition at
state_9_external_evidence_blocked. No new execution since prior triage.

P095 bd83a310-360f-4d45-b4c6-a94873de3733: stage
2d82b3f6-7711-4841-8a94-2e730138e6ee, agent
73713dc6-26f3-423b-801b-20bd21000a6b. No new execution; prior captured
approved_proposal output rejection remains the last blocker.

## Active run

49e8cb61-9b8c-4682-9546-b56e75602c23 has a running invoke_agent item and
lead execution 1d97fc6a-ea60-4137-b723-6d5874614107 in stage
a4736f6e-1a31-47e4-a7e4-51ba54b6c278. Earlier lead executions were cancelled.
This snapshot is not proof of useful fresh provider activity. It was not retried
or otherwise modified as part of blocked-run triage.
