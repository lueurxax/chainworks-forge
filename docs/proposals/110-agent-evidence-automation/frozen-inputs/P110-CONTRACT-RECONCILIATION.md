# P110 R7: Current P070 Contract Reconciliation

| Field | Value |
|---|---|
| Date | 2026-10-04 |
| Status | Design-only reconciliation note; Draft / NOT Ready |
| Exact parent | P110 R7, 1350 lines / 107497 bytes; SHA256 `efbcea1ec2620467d3744c021a5741b684d3237e898d672a8a408a3be92b823f` |
| Exact existing addendum | 422 lines / 32691 bytes; SHA256 `8b9e42ee91738ae60afa5782aba552fd324547ac54fc035d8763c1d27771b36f` |
| Motivating run | P070 B `2478fbf5-3eb8-4e9d-b805-8b463edf5345` |
| Completed work | Read-only contract/source/document inspection, byte verification, bounded reconciliation note |
| Authority | No parent/addendum edits, selected revision, implementation plan/code, tests/builds, commit, live write, upload/bind, review refresh, approval, continuation or descendant |

## 1. Scope correction and proposal ownership

P110 already owns the requested autonomous collection, immutable upload and
binding, ordered reviewer refresh, honest human decision, and same-run
continuation. Its existing agent-evidence addendum already accounts for the
eight P070 categories, thirteen historical MCP failures, incomplete captures,
full child receipts, durable request recovery, immutable consumption tuples,
and source/live capability distinctions. This note adds current contract
findings and review accounting; it does not invent another protocol.

The author's tentative P059 companion direction is retracted. Exact exploratory
bytes are preserved under `withdrawn-p059-exploration/` solely for provenance.
Its proposed standalone publish/bind commands, caps, hashing/retry rules and
incomplete-binding semantics are withdrawn and must not be adopted. That folder
is distinct from the preserved R2-based split P110 alternative. Neither it nor
this note is a semantic rebase, R8 revision, selected policy or implementation
plan. P059 remains related release-evidence context, not the owner of this work.

The exact parent and existing addendum were verified against the hashes above
and read. They remain unchanged. Whole R7 is below the repository's 2000-line
decomposition threshold; this note does not append scope to it. Existing
reconciliation/split lineage stays under parent-task custody. No previous
document review carries to a future selected amendment or implementation.

## 2. Exact input and proof layers

| Input | Absolute path | Verified SHA256 |
|---|---|---|
| P110 R7 | `/Users/user/.codex/worktrees/governed-evidence-handoff/Chainworks Forge/docs/proposals/110-governed-evidence-handoffs-and-human-gate-continuation.md` | `efbcea1ec2620467d3744c021a5741b684d3237e898d672a8a408a3be92b823f` |
| Existing R7 addendum | `/private/tmp/p070-b-equivalence-completion-20261004/attempt-20261004-continuation/P110-R7-agent-evidence-addendum.md` | `8b9e42ee91738ae60afa5782aba552fd324547ac54fc035d8763c1d27771b36f` |
| Planning extract | `/private/tmp/p070-b-current-feasibility-20261004/server-referenced-plan.json` | `707fada2fff73adf66f6a1ee38b5bc7242fd4d38165193fdb3b67fcc9ad74f40` |
| Current binding audit | `/private/tmp/p070-external-evidence-worker2-20261004/contract/CONTRACT.md` | `31d8c24ba34adc48fd6fa55d2ec49bfc41f776eb6e2fbd584d76f3db150a75cf` |
| Binding audit manifest | `/private/tmp/p070-external-evidence-worker2-20261004/contract/manifest.json` | `315d00de5ede679cf5f0c6ee7feb832b9a2569d6957980396e04f01d86bf6f91` |

The planning extract originates from frozen object
`b3726d89f435a15c7a23ee5cba2cfd3d65915a785f1b1d0abf84d4eac91b3f00.data`.
Its `draft_initial_proposal` and planned verification status are preserved.
The extract digest and source-object digest are different identities. This
author read the extract, not the full source object; the binding audit supplies
the fresh server reference. A server reference does not change draft approval
status or prove acceptance ran.

Keep four proof layers distinct:

1. P110 R7 source baseline `f430d755592f8d21403361f85ac549b39b8d56bd`
   and the current cf23 source observation are document/code context.
2. Exact P070 baseline `8c40f71a03cfebff413fbad584131e0bcbe9859b`
   and candidate base plus patch
   `83b3014b6ea8c7cec8ff84a6fdaf5dd7ae96149bb3068a672116af3517db5e06`
   are subject identities attributed to the existing addendum/handoff. The
   parent evidence worker owns fresh execution and complete source inventory.
3. The current binding audit inspected the exact P070 pristine candidate source
   and separately observed live default-operator exposure. Source capabilities
   are not deployed/principal capability proof.
4. External local receipts are comparative evidence. They are not P110 trusted
   collector/attestation, accepted generation, reviewer settlement, human-channel
   or same-run continuation acceptance.

The local `source-observation.json` hashes twelve read-only cf23 files and marks
the independently dirty executor distinct from HEAD. It is not a tested
candidate identity and is not substituted for the exact P070 audit inputs.

## 3. New current-contract findings and bounded implications

The binding audit independently observed the live MCP default-operator catalog
at `2026-10-04T08:22:52.987463+00:00`: 22 advertised underscore aliases, no
evidence upload/register/bind/refresh family. `runs_get` and `reports_get`
readback succeeded. The catalog bytes are in adjacent `live-tools-list.json`,
digest `3392569105e5cb5a476c916d016d880e2d86cd56eee698428d3a5b1aeb2e3bfb`.
These are principal/cutoff facts, not universal absence or live GraphQL
introspection. No other principal, hidden command or policy change was tried.

The audit also saved exact frozen workflow/catalog identities:
`b0b02bf992d2f151b38e5666af9e65131150163bd3fa6053f1163e23235a7681` /
`1d1f8a0d7f0c289c253e14f4dd0879fa448eafd29ad134145f0ab09afa4cd54c`.
B remains blocked in `state_9_external_evidence_blocked`, with three named
unresolved release-blocking requirements and an always-false self transition.
Its catalog declares no evidence bundle input/contract, evidence-owner agent or
upload task. Route labels are metadata, not runnable tasks/transitions.

| Existing path | Verified meaning | P110 reconciliation |
|---|---|---|
| `artifacts.override_contract` | Operator status override, journaled active override plus projection rebuild/export; no byte verifier or immutable candidate bind | Cannot replace evidence publication; do not prepare it as an upload request |
| `runs.settle_proposal_gate` with `import_receipt` | Explicit proposal-gate settlement; imports typed receipt, activates gate and closeout readiness generations after recomputed live fingerprint | It changes gate/readiness authority; it is not passive evidence storage or P110 input binding |
| `storage.reconcile_evidence_orphans` | Spool maintenance; non-dry-run fails closed in exact source; not exposed here | No orphan-based importer/backfill |
| Existing declared output settlement | Engine imports only declared task/catalog outputs with execution provenance | Current frozen B does not have the required declared evidence task/contract |
| `workflow_conflicts.resolve`, retry and approval commands | Lifecycle/transition/decision mutation | They cannot add a missing frozen evidence route or establish a new immutable bundle |

Exact source anchors are in `contract/SOURCE-EXCERPTS.md` and `CONTRACT.md`.
Notably, the proposal-gate schema's generic idempotency precheck mismatch and
receipt digest-syntax validation are source observations, not authority to call
a hidden tool or proof of external content upload. This note proposes no fix
to those adjacent contracts.

These findings reinforce R7 sections 1, 4 and 10 and addendum section 9. They do
not add a new API family or change P110's combined publication/CAS binding/outbox
transaction. R7 row 4 binds accepted generation in section 6; no arbitrary
`evidence.binding.create` endpoint is selected.

Even a newly advertised P110 API would not make B eligible: its original frozen
graph lacks the inputs and route. P110 keeps B `legacy_workflow_unsupported`.
The audit's future recovery-interface discussion must therefore be understood
as a separately authorized compatibility/successor design, not a P110 retrofit
or present live operation. A/C UNKNOWN holds are untouched. The binding worker
did not query A/C and neither this note nor that audit claims fresh A/C truth.

## 4. Eight-category accounting remains independent of selections

The authoritative names below were verified in the frozen planning extract.
Their requirement content is retained unchanged; they are not newly approved
commands or observed pass results. Actual results belong in the parent evidence
matrix and must identify exact harness/source/fixture/command/count/log bytes.

| Exact required category | Acceptance accounting that must remain visible |
|---|---|
| Mode and disabled fast path | Supported modes, unset/disabled/unknown, no disabled scan/authorization/override probe, scalar validation order |
| Empty and populated results | Controlled run/workspace scopes, lossless canonical rows/order/counts/byte strings/errors/limits/dry-run/guard/redaction and fixture preservation |
| Arguments and principal | All six typed inputs and null/default/invalid bounds; actual forwarded JSON/principal; real HTTP/MCP authorization behavior |
| Canonical errors | Deterministic limits/timeouts/scope/root/scan error payloads; no flaky sleep substitute |
| GraphQL readback failures | Fresh absent/Err/malformed/valid DTO cases, secret canary, backend-not-wired/integrity distinction and lossless projection |
| One effective backend and startup | Real production install/order/effective Arc invariants plus an independently served isolated daemon query |
| Lane behavior and redaction | Actual per-lane verdict/counter deltas, safe/unsafe fixtures, unchanged MCP tool/resource/report behavior; no core-scan/lane-count conflation |
| Dependency ownership | Exact extraction ownership, one production daemon adapter, separate test stubs, approved source diff and managed trait/build proof; retained Cargo edge |

The existing 11-leaf/49-request harness provides expected selections for a
partial comparator, not a completeness certificate. Its known missing lifecycle
and cross-process salted correspondence stay explicit. Fresh exact selection
and nonzero body receipts can prove the selected harness; they cannot fill an
unexecuted category, prove served startup, compare a missing stable field, or
replace fixture-backed salted-hash bijection. No post-hoc comparator omission
or changed test body may turn a difference into equivalence.

All thirteen MCP failures require separate paired classifications with full
test/body/source/fixture identities, logs, exits/signals and actual child
counts. Matching names alone select no cause and waive nothing. Historical
377/364/13 and 384/371/13 aggregate counts in R7/addendum are attributed
provenance; this note has not rerun or reclassified them. A child abort without
terminal summary must not receive invented completion counts. A wrapper pass,
zero-selection result or tail-only log is not executed proof.

## 5. D1-D6 and DTO choices remain OPEN

The existing addendum's semantic-conflict table at lines 65-91 remains the
owner decision record. This note makes no recommendation between its columns.

| Choice | Status | No choice inferred from current evidence work |
|---|---|---|
| D1 origins | OPEN | External P070 scratch evidence does not select first-release ordinary import versus daemon-only capture |
| D2 upload sufficiency | OPEN | A local hash/handoff cannot count as agent-upload or internal collector publication |
| D3 renewal/lifetime | OPEN | No new timeout, lease, chunk-renewal or absolute cap selected |
| D4 abandon actor | OPEN | Operator exposure does not choose who may abandon a proposed import |
| D5 validation action | OPEN | No cancellation/fencing rule or validation-worker lease policy selected |
| D6 anomaly timing | OPEN | Fresh catalog readback does not choose alert polling/windows |

The total versioned DTO/action map and unmerged residual obligations remain
separately open, including durable pre-fire/restart qualification, validation
termination/lease proof, alerts/history/navigation, outbox-to-successor crash,
closed completeness/outcome DTO, salted correspondence, and gate/case mapping.
No conditional detail in the existing addendum is promoted to selected policy.

In particular, the current R7/addendum candidate policy makes incomplete capture
diagnostic-only, without upload/activation/binding/refresh eligibility; a complete
authentic failing capture can publish failing evidence. The withdrawn exploration
allowed incomplete binding and is incompatible with that candidate policy. It
must not be imported as a silent
amendment. Current offline evidence may be retained and handed to humans
without becoming a P110 generation or claiming that either policy has shipped.

## 6. Review/test accounting without new protocol scope

No new generic tests, API names, quotas, canonicalization or retry timing are
introduced here. Map later owner-selected work to the existing P110 acceptance
inventory and addendum obligations:

| Finding / proof gap | Existing acceptance owner/anchor |
|---|---|
| Current tool exposure and complete schemas/capabilities | Addendum section 6; R7 section 4 and A1,A12 |
| Exact eight-category matrix and thirteen named failures | Addendum section 4; R7 A3 and R4-02 |
| Fixture-backed cross-process salted correspondence | Addendum sections 2,4; still an unmerged residual proof obligation |
| Complete child/body/log receipts and zero selection | R7 A3,A4; R4-02; existing addendum sections 3-5 |
| Trusted collector containment/enrollment | R7 A2,A4,R5-01,R5-02; ordinary scratch tests do not supply this acceptance |
| Hash mismatch, crash, no-replace and canonical binding | R7 A4,A5,R4-03; addendum section 6 |
| Exact audit/security then prepush input consumption | R7 A6,A7; addendum section 7 |
| Lost first response/context/fence and bounded recovery | R7 R6-01 with R7 context; no automatic resend from not-found |
| Human issuance/inbox/decision/successor truth | R7 A8-A11,F2-F4; addendum section 8 |
| Legacy B and A/C hold preservation | R7 A12,R4-04 and section 10; no current retrofit |

A managed shared-cache P070 comparison, if used by the evidence worker, is
exactly that local comparison. R7's proposed trusted collector requires its
own enforceable private cache/containment profile; before/after hashes alone do
not prove it. Successful P070 measurements must not be relabeled P110
end-to-end/attestation or production human-channel acceptance.

## 7. Concrete next owner actions and approval boundary

Within current scope the parent evidence owner completes and freezes the exact
P070 matrix/failure package, obtains independent byte-bound review, and gives
Ops immutable references with unresolved categories/limitations visible. This
is external reviewer handoff preparation, not run-owned binding or a refreshed
workflow reviewer invocation.

There is no valid existing live tools/call payload for evidence-only upload or
binding to prepare from the current exposure. Do not substitute hidden status
override, proposal-gate import, raw DB/run files, orphan maintenance, retry,
approval or conflict resolution.

For proposal progression, accountable owners decide D1-D6, the DTO map and
residual scope. A separately authorized amendment then names its exact then-
current parent hash, preserves both lineage alternatives, and receives fresh
independent scoped compatibility and whole-proposal review before planning.
This note is not that amendment or approval request payload.

For live B recovery, a separate compatibility/successor design and explicit
authority are required; P110's new-run protocol cannot silently admit B. An
already supported interface exposed later would need fresh authenticated
catalog/schema/principal and exact frozen-run preflight before any call. Its
availability would not by itself authorize gate state changes, reviewer
refresh, retry, hold clearance or source integration.

## 8. Self-review and preservation result

This note contains no fabricated observed test results, no chosen semantic
owner alternative and no executable live write request. All current live facts
are attributed to the independently saved binding audit. Parent/addendum input
hashes are rechecked in `input-provenance.json`; preservation is byte-based,
not inferred from file timestamps. The local packet checksum readback is
validation of this document's bytes only, not independent technical review or
proof of P110 readiness. Source/document inspection did not change primary
dirty work, frozen run inputs, holds or authority.
