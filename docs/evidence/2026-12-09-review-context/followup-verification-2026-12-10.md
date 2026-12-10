# Orchestrator and fixture follow-up verification

The assigned fixture targets pass on the corrected source. Final boundary replay,
full engine and feature-gate verification remain with the parent agent; this
report does not claim a green workspace.

## Changes and preserved contracts

- Dynamic finalizer fixtures now publish an accepted system selection for each
  versioned stage attempt. Their zero-work, zero-materialization and whole-fanout
  rollback assertions remain intact.
- The health-fallback fixture derives its provider settings from the frozen
  target profile and explicitly rejects an unattested model.
- Boundary evaluation and approval-link preparation retain typed idempotency
  conflicts until the serialized stage guard can recognize the original system
  publication. Active conflicting publications still fail. The approval replay
  returns the exact original linked request and approval identity. The parent
  owns the final boundary test run.
- P041 generated catalogs include the real pinned Codex matrix and its unused
  reserved profiles, preserving the canonical StartRun admission checks.
- P041 drives the actual executor with bounded polling for pending work that is
  not yet due under the whole-second scheduler cutoff. It retains the step
  bound, terminal/cancel handling and all golden comparisons.
- An explicitly empty compiled task now persists a zero-count discovery receipt
  after a completed provider result. The runtime payload must explicitly declare
  an empty output set, the exact frozen stage/task/agent must also declare no
  outputs, and resolved expected outputs must be empty. Classified or runtime
  receipt failures do not qualify. Missing/malformed declarations and unknown
  frozen tasks do not qualify. `valid_required_outputs` and the database's
  same-owner claim/completion guard are unchanged.
- The workflow Git-access test checks the compiled prompt and injected review
  procedure. Tool, permission and canonical evidence assertions are preserved.

## Verification

All Cargo checks used `scripts/cargo-managed` with
`RUSTC_WRAPPER=/usr/bin/env` and `RUST_MIN_STACK=16777216`. Shared-cache runs used
`CHAINWORKS_CARGO_SCCACHE=auto` and the bounded external Cargo target.

| Target/filter | Result | Test duration | Evidence |
| --- | --- | --- | --- |
| engine lib `finalizer_failure` | 3 passed | 6.90 s | [Log](finalizer-failure-after.log) |
| engine lib `persisted_dynamic_health_fallback_payload_uses_frozen_target_profile_authority` | 1 passed | 0.09 s | [Log](dynamic-health-fallback-after.log) |
| engine `proposal_041_parity` | 22 passed | 119.38 s | [Log](proposal-041-final.log) |
| workflow `integration` | 53 passed | 0.30 s | [Log](workflow-integration-after.log) |

The P041 target includes an actual StartRun/BackgroundExecutor regression proving
that an explicit empty task completes with its original source claim and a
zero-missing/rejected/stale discovery receipt, while a task with an absent
required output fails and is not marked completed. No artifact or valid-required
output is fabricated.

The queued boundary-only command was cancelled before tests because the parent
full engine run owns that verification. Its [log](versioned-boundary-after.log)
is explicitly marked superseded and is not a pass receipt. Original failures and
the intermediate compile failure remain in the evidence directory.
