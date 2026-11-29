# P110 linked child: Agent evidence automation through terminal continuation

| Field | Value |
| --- | --- |
| Date | 2026-10-04 |
| Status | **DRAFT / NOT IMPLEMENTED / NOT Ready** |
| Kind | Bounded P110-owned automation, receipt and acceptance mapping |
| Exact parent | P110 R7, SHA256 `efbcea1ec2620467d3744c021a5741b684d3237e898d672a8a408a3be92b823f` |
| Exact existing addendum | SHA256 `8b9e42ee91738ae60afa5782aba552fd324547ac54fc035d8763c1d27771b36f` |
| Exact contract reconciliation | SHA256 `fd86146179681bcff6315542674f7c49993c90e17480a96cab657790570d35fa` |
| Accountable owner | P110 domain/workflow/engine, with auth/storage/API/operator-app owners |
| Admission | Eligible NEW frozen runs only; D1–D6 and total DTO/action map OPEN |
| Authority | Document authoring only; no implementation, live write, upload, retry, gate decision, source edit, merge, deploy or P070 B retrofit |

## 1. Purpose, lineage and ownership

An agent finishing its assigned work should advance a complete evidence package
through validation, immutable publication and exact input binding; obtain the
required independent reviews and proof-gate results; cause a valid human request
to be issued; wait for an actual human decision; and observe the engine resume
the declared same-run transition through a verifiable terminal outcome.

P110 already owns every operation in this path. This linked child makes its
automation profile, lossless derived evidence, orthogonal readback and executable
acceptance mapping concrete. It is preferable to another R7 addendum because
these obligations can be reviewed as one bounded integration slice without
appending another lifecycle protocol to the 1350-line parent. It neither changes
the parent nor invents R8, rebases the preserved split alternative, selects its
conflicting policies, or supplies a standalone bind/approve/resume API.

The normative owner remains P110. Every operation below traces to the exact
preserved R7. Candidate nested DTO names in this child require the still-OPEN
total versioned DTO/action map; document detail does not resolve that choice.
Unknown versions or unresolved profiles disable admission rather than select a
default. A future selected amendment needs fresh exact-parent verification and
independent whole-proposal compatibility review.

Verified snapshots are adjacent under `inputs/`. Source citations use those
exact bytes and one-based physical lines:

- [R7](frozen-inputs/P110-R7.md):83–111 invariants; 118–470 tools, authority, durable
  intent recovery and import policy; 472–734 capture/publication/input binding;
  735–869 automation/retry; 870–1033 human channel; 1034–1135 readback;
  1136–1217 new-run/legacy restrictions; 1218–1324 acceptance.
- [Existing addendum](frozen-inputs/P110-R7-agent-evidence-addendum.md):63–91 owner
  conflicts; 93–134 byte identity; 204–315 incompleteness/recovery/publication;
  317–385 independent review/human/successor; 387–422 public-API limits.
- [Reconciliation](frozen-inputs/P110-CONTRACT-RECONCILIATION.md):13–35 protocol
  ownership; 75–117 current missing boundary; 153–179 OPEN choices;
  181–230 proof layers and no hidden importer.

## 2. Explicit dependency and owner-choice table

All rows are **OPEN**, with incompatible alternatives preserved. The child
depends on an approved, versioned profile reference, not whichever wording an
implementer finds easiest. No local evidence result or agent request selects it.

| Choice / owner | Preserved split alternative | R7 candidate alternative | Child dependency |
| --- | --- | --- | --- |
| D1 origins / workflow, engine, auth | First release daemon-owned capture only; ordinary external imports deferred | Authorized ordinary external imports also supported; self-service uses owned capture | Freeze admitted origins and trusted receipt policy; this child never turns arbitrary scratch evidence into trusted capture |
| D2 upload sufficiency / engine, MCP, runner-policy | Collector publication OR collector-client API upload completes the lane | Self-service requires frozen delegation and `publication_mode: agent_upload`; internal automatic publication alone insufficient | Freeze which actor drives transfer/publication; agent-upload acceptance requires actual begin/chunk/commit receipts, irrespective of internal support |
| D3 renewal/lifetime / S3, frozen-policy owner | Explicit renew; 15-minute lease, 24-hour cap; chunks do not renew | New validated chunks renew; 10-minute idle, two-hour absolute cap; inherited capture anchors | Freeze deadline/renewal/clock policy and equality behavior; no timer values chosen by this child |
| D4 abandon actor / auth, engine | Exact enrolled owner/run only | Owning runner or recorded initiating authorized operator, exact capability/run/fence | Freeze allowed actor set; caller class or possession of an upload ID is never enough |
| D5 validation cancellation / S3, domain | Validating denies abandon; separate validator lease, termination/fence before release | Pre-acceptance abandon retires unfinished validation through CAS; unknown ownership held | Freeze validation ownership/termination/retirement contract before enabling cancellation or replacement |
| D6 anomaly timing / S8, Ops/readback | 30-second polls, two qualifying observations, 60-second inbox threshold | 10-second inbox threshold and 60-second publication/continuation predicates | Freeze durable qualification/alert timing and restart semantics; waiting is never consent |

Additional OPEN dependencies: total DTO/state/action/error mapping; durable
pre-fire qualification; validation-worker lease/termination proof; incident
history/navigation; crash after outbox acknowledgement before successor;
closed completeness/outcome contract; fixture-backed salted correspondence;
gate/category/case mapping; accountable implementer/reviewer assignments.

The requested automation has distinct acceptance obligations. An origin/upload
profile that omits agent upload cannot claim the agent-upload obligation passed.
No profile may waive raw preservation, exact binding, human provenance or
declared transition guards. Choosing a profile is a later owner decision, not
authorization supplied by this draft.

## 3. Frozen automation profile and authoritative entry point

Candidate extension `evidence_plan_v1.automation_completion_profile_v1` is owned
by domain/workflow and consumed by engine. Its total wire representation is OPEN.
It must freeze the following before run admission:

| Profile component | Required typed content |
| --- | --- |
| Entry | Declared producer task/output-contract ID, accepted work-completion receipt slot, handoff ID and allowed initiating agent/invocation role |
| Subject | Baseline commit/archive/tree/source manifest; candidate commit OR real base-plus-patch identity/path manifest; relevant lockfiles, untracked-input policy, frozen workflow/catalog/plan digests |
| Capture | Recipe ID/version/digest, permitted enrolled runners/delegation, containment/observer/driver/harness/test/toolchain digests, typed command registry IDs/arguments, exact category/case table and nonzero minima |
| Derivation | Pre-admitted normalizer/comparator ID/version/digest, field/enum mapping, declared variance predicates, fixture correspondence contract, redaction/view policy and raw-retention policy |
| Review/checks | Frozen audit/security then prepush roles, independence policy, exact input/output slots, required managed proof-gate IDs/versions and stage dependencies |
| Human/continuation | Frozen gate ID/purpose/allowed decisions, sealed-subject requirement, grant/reject/expiry/cancel/remediation edges, successor task/input slots and terminal/completion/effect predicates |
| Limits | Selected D1–D6 profile refs, parent quotas/caps, attempt/total-elapsed/backoff budgets, wait/reminder policy, run retention and supported contract versions |

The entry is the engine's existing declared-output settlement accepting work
completion for the frozen producer invocation, not an agent's free-form
"finished" message. Candidate `completion_source_receipt_v1` repeats producer
task/contract, source subject, actual invocation/work-item/session, terminal
execution status, output object hashes and settlement revision. It grants no
evidence acceptance, human permission or run-terminal status.

Engine evaluates the frozen entry predicate and creates/reads the parent's
`evidence_required` handoff. It schedules a declared agent continuation through
the durable queue/outbox. The agent reads `evidence.handoffs.get` and follows the
parent operations below; it cannot name an arbitrary stage, command, path,
reviewer policy or transition. A failed producer follows its declared failure
edge; an unknown execution/settlement is held. Work completion and evidence
completeness remain separate facts.

Compiler rejects missing cases/slots/recipes/versions, undecided profiles,
unreachable human/terminal paths and an enabled handoff with only an always-false
exit. Provider sessions may end at every durable wait. Re-entry reconstructs the
same handoff and original intent cursor; it does not create a successor run.

## 4. Parent-operation trace and typed API contract

Every name below is **proposed by R7 and unavailable as a supported P110 route
in the observed P070 operator catalog**. This child authorizes no calls. Before
future admission, authenticated fully paginated discovery must advertise exact
versioned schemas/capabilities and the compatible frozen policy; source symbols
or route labels are insufficient. GraphQL is not a hidden fallback importer.

The shared command envelope uses parent `caller_request_id` UUIDv4, current
capability/run scope, required expected run/subject/stage revisions, handoff and
epoch. Domain owns DTOs; MCP/GraphQL adapt them, never invent transport authority.
Before send, the runtime persists the complete parent
`original_request_context_v1` and exact canonical body/digest, not only a hash.

| Path step / actor | Parent operation/owner and anchor | Typed request → durable response/readback |
| --- | --- | --- |
| Discover requirement / agent | `evidence.handoffs.get`; R7:207,735–781 | Run/handoff → exact subject/epoch, profile/recipe/budgets, permitted next actor/action, monotonic canonical revision and current facts |
| Execute evidence / agent + collector | `evidence.captures.request`; R7:208,355–373,472–635 | Exact frozen recipe/digest and revision guards → stable operation/attempt/lease; collector owns actual execution; terminal capture or typed diagnostic hold |
| Transfer/store bytes / permitted D2 actor | `evidence.imports.begin`, `put_chunk`, `commit`; R7:209–213,355–458 | Signed manifest/declarations/owned descriptor → opaque attempt/upload/fence; digest-addressed chunks; exact manifest/revision commit → publication and binding receipt |
| Inspect/resume upload / authorized owner | `evidence.imports.get`; R7:212,388–443 | Run/upload → canonical state, original manifest/fence/deadlines/charged bytes/missing chunks/disposition; no new allocation |
| Retire eligible attempt / selected D4/D5 actor | `evidence.imports.abandon`; R7:213,399–443 | Upload/expected fence → terminal retirement or existing accepted/unknown result, under selected policy; never remove accepted history |
| Read accepted data / authorized reader | `evidence.generations.get`, `evidence.objects.read`; R7:214–215,444–464 | Exact generation/view/object/offset/limit → immutable identities, chunk digest/total/EOF and binding receipt, never latest-path substitution |
| Enqueue/re-run declared reviews/checks / agent + engine | `reviews.refresh.request`; R7:216,735–793 | Applicable accepted generation/view/policy/epoch → unique frozen group; enqueue if absent or return same group; each required slot needs actual dispatch/settlement receipts |
| Issue human request / agent + engine | `gates.ensure_request`; R7:217,870–892 | Frozen gate ID plus owning handoff and revision guards → unique server-built sealed purpose/subject/request; explanation is untrusted context |
| Wait/read decision / agent | `gates.get`; R7:218,893–1033 | Request → canonical issuance/state/applicability, safe decision and continuation refs/allowed actor; no challenge or human-submit operation exposed |
| Actual decision / human app | R7 mutually authenticated local operator-app channel, not MCP; R7:897–941 | Current displayed `decision_snapshot_v1`, one-use challenge and explicit human interaction → canonical granted/rejected receipt and decision outbox |
| Consume/resume / engine only | R7:703–732,785–804,934–941 | Exact decision/epoch/tuple/cursor outbox → CAS-admitted same-run successor and immutable input receipt; no agent consume/resume command |
| Verify terminal / authorized reader | Existing `runs.get`/`reports.get` plus parent `handoff_readback_v1`; R7:788–792,1034–1046 | Canonical run/receipt revision → completed/failed/cancelled terminal with required completion/effect receipts; projections label freshness |

Lost original responses use parent `evidence.operations.lookup` by the retained
run/principal/kind/request selector, even without server IDs. Only the separately
authorized parent `evidence.operations.fence_unregistered`, with full original
context and its own durable cursor, can fence a never-admitted intent. Its four
eligible original kinds are capture-request, import-begin, review-refresh and
gate-ensure. It cannot fence chunk/commit/binding, human decisions, outbox/effects
or admitted unknown work. `not_found` and an empty inbox are not no-commit proof.

Proposed error mapping must be total: malformed/unsupported DTO, forbidden scope,
recipe/version not frozen, runner/delegation untrusted, containment unavailable,
zero selection/body, incomplete evidence, hash/provenance mismatch, quota/deadline,
subject drift, unbound generation, incomplete/rejected review, human-required/
channel unavailable, stale decision, integrity/clock/commit hold and
`legacy_workflow_unsupported`. Return typed reason, current canonical revision,
operation disposition and required actor without exposing another run's bytes.
Unknown enum/version disables action; prose cannot authorize a fallback.

## 5. Concrete evidence and authority DTO obligations

These are candidate nested domain DTOs/artifact extensions, not independently
mutable stores or a parallel command family. Parent canonicalization,
append-only publication and sanitized-view rules remain owners.

| Candidate DTO / producer → consumers | Required fields and validation |
| --- | --- |
| `subject_binding_v1` / compiler+engine → every operation/worker | Run/handoff, subject revision AND epoch, expected run/stage cursor; plan/workflow/catalog/profile digests; baseline/candidate discriminated identity; source/path/lock/suite/harness/fixture/normalizer/comparator/reviewer-policy digests |
| `capture_execution_v1` / trusted collector → validator/review | Actual command ID/argv/cwd/allowlisted env/platform/toolchain/profile/cache, source before/after, executable hash; discovered/expected/selected/executed IDs/counts; each actual child PID/lineage/body entry+terminal/start/end/exit/signal/timeout/cancel; full stdout/stderr/result refs and sizes |
| `evidence_bundle_v1` extensions / collector → importer | Completion-source receipt; subject/provenance; capture/coverage/failure ledgers; immutable raw object index; normalization/comparison objects; incompleteness/truncation/omission list; manifest digest/attestation excluded from their own payload |
| `normalization_receipt_v1` / trusted admitted normalizer → validator/reviewer | Frozen normalizer/policy/comparator digests; input/output object hashes/sizes; every field/byte-object lineage, field-map digest, reconstruction verification; declared variance predicates and actual proof; all raw differences, stable mismatches and unclassified differences |
| `evidence_binding_v1` / parent activation+dispatch → reviewers/gates | Parent generation/raw manifest/view/redaction receipt, exact subject tuple, frozen slot, immutable input snapshot/binding/prompt hashes, producer and actual dispatched invocation/work-item/session; prepush also exact audit/security sealed verdict IDs/digests |
| `readiness_receipt_v1` / engine final-group settlement → gate issuer | Current sealed tuple digest, exact generation/view and required review/check settlement set, readiness predicates/policy, material failures/insufficiency, purpose eligibility and sealing revision; no author-issued pass |
| `continuation_receipt_v1` / engine successor CAS → readback | Decision/request/purpose/actor provenance refs, epoch/tuple/cursor guards, outbox identity, declared edge, actual successor stage/input/invocation refs or typed pending/held/inapplicable disposition |
| `run_terminal_receipt_v1` / canonical run finalizer → readback | Same run ID, terminal kind/reason and canonical revision/time, terminal cursor, last applicable tuple/decision/continuation lineage, completion contract/receipt, required effect receipt set or explicit none, integrity/applicability result |

Actual identities are server-issued where the server owns them: operation,
attempt/upload/fence/generation/view/review settlement/request/decision/successor.
Client receipts cannot choose those IDs or authenticate their own principal.
Candidate identity accepts only a real commit or explicitly frozen real
base-plus-patch; no fabricated commit or omitted untracked-input ambiguity.

Auth derives principal fingerprint from authenticated enrollment/delegation
context and records initiating agent/invocation, runner/host/key/profile validity,
collector/observer attestation, namespace and current authority observation.
Agent supplied role, runner ID, `human=true`, token possession or caller class is
not provenance. Server-issued delegation binds run/handoff/epoch/recipe/manifest,
permitted operations, fence/expiry and initiating agent/runner. Signing keys and
human challenge material never enter agent/reviewer reads.

Distinct parent capabilities are evidence.capture/import/read, review.refresh,
gate.request and narrowly scoped evidence.intent_reconcile. None grants workflow
mutation, human decision, terminal write, release, push or external-effect
authority. Restricted read remains separate and is not granted to ordinary
agents/reviewers by this first-release candidate. Check current authority at
every command, duplicate/read and worker/activation/dispatch/successor boundary.

Domain version fixtures must map every producer to every authorized consumer
through MCP/GraphQL/report/Swift. Closed discriminated identities, integer/decimal
types and exact JCS profile follow R7:540–553. Unsupported versions hold; old DTO
aliases are not accepted because their strings look similar.

## 6. Collection, completeness and lossless derived normalization

The collector enforces the parent's deny-by-default enrolled containment before
any build hook or test starts: exact read-only source/suite snapshots, private
mutable outputs/cache/tmp, no signer/auth/receipt/staging/other-attempt access,
ambient authority FD/env/IPC, live DB/workspace/provider/network or path-alias
escape. Managed Cargo and source hashes complement containment, not prove it.
Unavailable enforcement holds before spawn. Trusted observer signs provenance;
child-produced JSON and green wrappers cannot attest their own execution.

For each subject/case, retain actual discovered versus selected versus body
executed identities and full terminal receipts separately. Exact selected=1
plus body markers/exits can prove an intended native leaf; a wrapper pass,
zero selection, test-name-only list, compile-only success or same-name revised
test cannot. Category completeness is calculated against the frozen full table,
independent of successful selected cases. Candidate-only cases remain labelled,
and required missing baseline/common cases make the bundle incomplete.

Fixtures must retain complete bounded file bytes/link text/type/mode/size/mtime
before and after, while temporary fixtures exist. Root registration/order and
full logical correspondence bind every response row. A recipe may establish
one predeclared shared fresh epoch before paired calls with explicit age bounds;
that setup is recorded before execution, never a retrospective mtime rewrite.
Process-global salted hashes retain within-process equality and full/short/
correlation/redacted-display relations. Cross-process pairing uses proven
controlled-fixture bijection and explicit RootKind/row/order identities, without
exporting secrets or pretending unrelated salted bytes equal.

`normalized_comparison_v1` is an immutable **derived** object, not replacement
raw data. Its acceptance rules are:

1. Retain exact raw byte objects and hashes/sizes, including request, credential-
   free resolved principal, response data/errors, order, all metadata/result
   fields, decimal byte strings, counters, logs and terminal receipts. Do not
   persist live secrets merely to hash them. Missing/redacted material needed
   for proof yields insufficiency, not successful normalization.
2. Pin field/enum mapping and variance predicates before execution. For example,
   canonical/GraphQL spelling can map only through an explicit total versioned
   bridge; unsupported/conflicting spellings fail. Preserve original values and
   byte refs even when a derived semantic value has another spelling.
3. Every raw JSON pointer, including container/type/order/presence, has a lineage
   entry to a derived pointer or an unchanged opaque object reference. No raw
   field may disappear into a generic ignored-fields list. A field-index digest,
   duplicate-free pointer coverage and reconstruction check bind exact original
   byte-object identity; raw whitespace/key order stay in original bytes.
4. Time/deadline/duration differences carry actual original values and proof of
   pre-frozen request/clock/window/budget relations. Private paths map through
   retained fixture identity; ordered root lists retain order. Salted values
   map through full row/RootKind/process correspondence, not hash deletion.
   These relation proofs do not assert the original values are equal.
5. Record the complete recursive raw-difference list, all stable-field mismatches
   and every unclassified difference. Semantic acceptance requires every stable
   comparison and declared relation predicate to pass with zero unclassified
   differences. Raw equality remains a separate boolean/count and may be false.
6. Validator independently checks the field map, reconstruction, fixture/object
   hashes, response/error structure and comparator result. Agent-authored
   normalization cannot sign away a mismatch. Normalizer/comparator/redaction,
   review or workflow/catalog policy changes require a newly approved frozen
   profile and a new eligible run. Allowed candidate/evidence replacement uses
   the existing profile's declared epoch/remediation path. No post-hoc exclusions,
   test weakening or overwrite are permitted.

Restricted raw manifest/log objects and immutable authorized sanitized views
remain distinct under R7:555–592. Redaction is a separately authenticated
transformation/omission ledger, not normalization. Storage-level losslessness
does not expand reviewer read authority. Reviewers reconstruct complete required
sanitized objects through bounded digest-verified reads; material omission or
tool/context budget exhaustion is incomplete review. Different allowed views
create immutable view identities and invalidate prior applicability.

Keep independent outcome dimensions closed. Candidate fields are:
`work_completion`, `receipt_completeness`, `execution_outcome`,
`comparison_outcome`, `publication_state`, `applicability`, `review_state`,
`human_request_state`, `continuation_state`, `run_terminal_state`.
Their total enum/action mapping is OPEN; an inconsistent combination becomes
typed `inconsistent_state`/hold, never a synthesized success. Complete authentic
failing evidence may publish as failing evidence under R7. Incomplete/truncated/
missing-body/exit/required-case/material-redaction evidence is diagnostic-only:
no capture_ready descriptor, upload/activation/binding/refresh eligibility.

## 7. Immutable store/upload, exact binding and automatic required reruns

This child uses R7's combined publication/CAS/outbox sequence unchanged:

1. Validate complete receipts, raw/derived manifest/object sizes and hashes,
   source/candidate/frozen context, attestation/enrollment/delegation, current
   fence/deadlines/epoch and selected profile. Complete failure remains failure.
2. Fsync private objects/manifest and containing directories; no-replace publish
   content; sync final and changed staging parents before the DB authority fence.
   Importer resolves only digest/chunk/owned handles, never caller paths/URLs or
   archive extraction. Durability unavailable means publication fails closed.
3. One DbWriter transaction inserts append-only publication, CAS-binds exact
   accepted generation/subject, records the command result and enqueues the
   frozen next review/check work through the parent's outbox. No standalone bind
   mutation, direct run artifact write or generic generation replacement exists.
4. Projection export follows. Consumers verify committed object integrity and
   current applicability before dispatch. Missing/corrupt accepted bytes hold.

Selected D2 upload uses the parent's same-reservation capture transfer and opaque
object/chunk handles. It never allocates a second capture owner, grants agent
restricted reads or transfers a signing key. Canonical missing-chunk readback
permits resume of that exact manifest/attempt after prior outcomes settle;
failed transfer is staging/quarantine, never evidence. Selected D3–D5 policy
owns lifetime, validation cancellation, quota and replacement; this child does
not add a renew tool or change parent caps.

Automatic enqueue and the agent's `reviews.refresh.request` converge on the
same parent review-group key. Duplicates return the existing group. Required
independent auditor/security tasks and any frozen proof-gate commands actually
run on dispatch-bound exact generation/view/source/policy inputs. Prepush can
dispatch only after its exact required sealed audit/security/check set exists.
Each verdict repeats those identities and real producer execution claim.

Author and reviewer roles are separated by the frozen independence policy;
author narration/adjudication and scripted fixture reviewers cannot substitute
for independent technical review. Record scope/exclusions, role/principal,
invocation/work-item/session, input/object reads and immutable verdict hash.
Late, failed, cancelled or incomplete review outputs remain historical or
unresolved; absent output cannot pass through a refresh acknowledgement.

Changing candidate/evidence/view or a required sealed review set advances the
parent subject epoch by CAS. Old review/decision/queued continuation is preserved
but inapplicable. Only the declared remediation path may create a newly eligible
subject and re-run its required review/proof gates. Never reuse stale passes,
reinterpret a general stage retry as refresh, or poll a missing gate into pass.
Automated rerun means actual new applicable dispatch and settlement receipts,
not an agent command to clear readiness. Exhausted budgets retain the hold.
While the epoch is sealed for human consent, agent evidence/review mutation is
denied; engine invalidation and the declared remediation admission must occur
before any new capture/import/review attempt becomes eligible.

## 8. Valid human request, durable wait and actual accept/reject

After required settlements, engine seals the exact readiness tuple. An agent
may call parent `gates.ensure_request` only for the frozen gate/purpose and read
`gates.get`; server computes the unique subject/request from canonical evidence,
views, sealed verdicts and run/stage/epoch. Failing evidence may reach only a
declared boundary/reject/refine purpose, never an all-pass release gate.

Keep these facts separate: graph waiting state; issuance receipt; current
canonical pending/actionable request; inbox projection visibility/freshness;
actual decision receipt/current applicability. A requested artifact or empty
inbox cannot prove decision absence; a historical grant cannot prove current
continuation. The agent links the safe request and ends its invocation. The
daemon remains durably awaiting_human without consuming provider work.

Only R7's mutually authenticated local operator-app channel can decide a new
human_required gate. It verifies peer/installed-app/daemon-instance/session,
fetches current `decision_snapshot_v1`, presents purpose/action/material failures
and scope, and binds explicit human confirmation plus fresh OS authentication
to the one-use challenge/request/decision/snapshot/epoch/revision. MCP agent,
automation and legacy Operator tokens cannot submit this decision. Do not expose
challenge/response secrets in agent readback. Fixture auth is not production
human-attestation proof.

Parent app-wide coordinator owns one live authentication interaction and one
unfinished attempt per request, immutable originating window/request/token and
durable original attempt correlation. Navigation/cancel before send invalidates
callback authority; late auth callback cannot follow a new selection. Close after
send detaches readback-only reconciliation, not promised cancellation. Reboot,
connection/instance/subject change requires fresh trusted snapshot and interaction.

Canonical decisions are granted/rejected for the purpose only. Authentication
cancel is not rejection; challenge expiry is not request expiry; waiting/deadline
is never consent. Request deadline follows frozen policy; parent challenge TTL
does not approve or cancel a request. Unknown commit disables resend/new consent
until canonical settlement or human-channel durable no-commit fencing of the old
attempt. Agent intent-reconcile never fences human decisions.

Decision commit rechecks sealed epoch/tuple, run/stage cursor, current actor/
purpose authority and challenge. It atomically records actual human provenance,
decision and the parent outbox. Duplicate same attempt/content returns the same
decision; contradictory content conflicts. Superseded/cancelled/stale requests
record denied attempt provenance and enqueue nothing. Accept and reject both
follow their frozen edges; rejection is not automatically success or cancellation.

## 9. Idempotent consumption, declared resume and terminal proof

Engine consumes the decision outbox under the parent's monotonic epoch/tuple
and run/stage cursor CAS. It verifies current source/trust/object integrity,
required review/check applicability, gate purpose/decision and existing
release/effect/UNKNOWN guards before creating the actual declared successor stage
and immutable inputs. Agents cannot choose an edge or write continuation state.

Consumption's logical identity binds decision/request/purpose/epoch/tuple/cursor
and declared edge, not only the queue delivery ID. Store consumption result and
successor identity atomically with stage creation; acknowledgement alone is not
the authority record. Duplicate deliveries/restart return the same receipt.
If invalidation wins, create no old successor. If successor wins, retain its
historical input/decision tuple and prevent subsequent effects under invalidated
authority using existing safe cancellation/reconciliation policy. Unknown effects
stay held; no rollback, force-clear or automatic retry follows from evidence.

`continuation_pending` means decision/outbox exists, not a started task.
`continued` requires exact observed same-run successor/input/execution receipts.
The newly admitted agent may perform only that task's frozen capabilities;
another human/effect gate remains another gate. A reject edge may refine, fail
or cancel according to the declared graph. Further code/evidence changes require
new applicable checks and, when required, a fresh human decision.

`run_terminal_receipt_v1` is a candidate nested canonical readback obligation,
not an agent-created artifact or new terminal API. Engine finalization verifies
the declared completion contract and required effect receipts, then records
completed/failed/cancelled with reason and lineage. Authorized run/report/handoff
reads expose that canonical revision and projection revision/freshness. A missing
receipt, stale projected completed label, queue acknowledgement or no running
child cannot establish terminal success. Inconsistent terminal facts show an
integrity hold with required actor; failure/cancellation remain honest outcomes.

## 10. Timeout, cancellation, crashes and readback

Reuse parent operation dispositions (`in_flight`, `committed`, fenced
`known_no_commit`, `commit_unknown`/reconciliation hold), original cursors,
admission registry and actor-scoped recovery. Selected profiles freeze finite
attempt/elapsed/backoff/capture/upload limits; waiting for a human spends no
provider session and grants no timeout consent. Trusted clock uncertainty holds.

| Boundary / fault | Required canonical recovery and truthful next action |
| --- | --- |
| Work completion accepted, agent lost before capture | Reconstruct same producer/handoff/cursor; enqueue only declared evidence task; no duplicate run or completion claim |
| First capture/begin/refresh/gate response lost before/after admission | Historical lookup exact retained context; not_found stays unknown; four-kind authorized fence races original admission; no new intent until canonical eligibility |
| Collector crash/expired lease/unknown child | Reconcile same owned process/attempt and verify termination before slot release/new capture; never infer absence from expiry or missing projection |
| Missing child/log/fixture/result, zero selection or material redaction | Durable diagnostic-only incomplete record and available byte identities; no transfer/generation/review eligibility; linked retry only after termination/current graph/budget guards |
| Failed chunk/upload, caller/daemon restart | Read same upload/fence/manifest/missing map and deadlines; prior unknown chunk settles first; no fresh begin to reset quota/time |
| File sync/rename/directory sync/DB activation crash | Pre-DB bytes unaccepted/quarantined; same lease validates recovery; post-DB exact result/outbox replay; arbitrary orphan never activates |
| Subject/revocation/deadline/abandon versus activation | Both race orders use selected profile and same authority CAS; committed history immutable; loser cannot activate replacement or release unknown ownership |
| Review worker/provider fails or late stale output arrives | Same group/claim canonical reconciliation; incomplete or historical settlement; budgeted declared new dispatch only when eligible |
| Pending human wait/inbox stale/auth unavailable | Canonical current request read; safe waiting/visibility/channel hold; no approve/reissue inference from projection or timeout |
| Human decision response lost | Same human attempt/request canonical readback; no second decision; only human-channel definitive fenced no-commit permits fresh explicit interaction |
| Decision commit/outbox delivery/acknowledgement/successor crash | Recover exact consumption identity and atomic successor receipt; acknowledgement without stage remains pending/held, duplicate delivery never adds a stage |
| Source/view/review/cancel invalidation versus consume | Epoch/cursor CAS in both orders; old decision historical; no stale successor or next effect admission |
| Successor completed, terminal write/export interrupted | Reconcile declared completion/effect receipts and canonical terminal commit; stale report is labelled, never promoted into success |

One parent `handoff_readback_v1` carries all dimension summaries, exact IDs/digests,
canonical/projection revisions, freshness, operation disposition, lease/fence/
deadlines/remaining budgets, actual input consumption, issued request/decision/
continuation/terminal refs, safe hold and required actor/allowed action. Adapter
parity cannot expand permissions. Opaque IDs are locators, not authorization.

Events/outbox wake declared work; gets are observation. D6 timing/reminders and
durable incident qualification remain OPEN. Human waiting alone must not be a
progress-failure alarm; no reminder sink/delivery is introduced or authorized.
Version rollback disables new admission but preserves compatible processing or
visible holds for active rows, bytes, decisions and queues.

## 11. Cheapest proof and concrete acceptance map

All cases below are **proposed / NOT EXECUTED**. Required receipts name exact
source/suite/harness/driver/toolchain/policy versions, discovered/selected/body-
executed counts, individual outcomes, full log/result bytes and ordered canonical
readbacks. Zero exercised cases or an author test-name list never passes.

The cheapest useful proof is one provider-free frozen fixture run, two disposable
source subjects, one real nonzero native fixture test per subject, immutable raw
and derived byte objects, required ordered fixture review/check settlements, one
human_required request and same-run terminal. A public-contract driver follows
parent capture/upload/get/refresh/gate operations. One grant branch reaches a
completed fixture terminal with explicit no external effects; a separate reject
branch reaches its declared failed terminal with reason human_gate_rejected.
These are fixture graph choices, not generic reject policy. Inject crash/lost
response at each authority boundary and race replacement against consent/consume.

Scripted fixture reviewers/human-channel simulators prove orchestration contracts,
not independent technical review or real OS human presence. Actual trusted-channel
operator interaction/accessibility requires parent remote-only canonical UI proof
on an approved host, separately authorized later. No live P070/service/provider
operation is needed for the cheapest fixture proof.

| Child case / parent mapping | Required meaningful observed assertion |
| --- | --- |
| E2T-01 / A1,A11,A12 | Declared producer completion triggers same handoff/profile; free-form completion, undeclared recipe/slot/edge, unresolved D/DTO profile and legacy B rejected before capture |
| E2T-02 / A2,A3,R4-02,R5-01 | Actual exact baseline/candidate bodies with trusted lineage/full exits/logs; reject zero selection, green wrapper, revised same-name body, missing baseline, modified-and-restored source, alias/cache/signer/receipt/network escape and unproven containment |
| E2T-03 / A3,A4,R4-02 | Missing terminal/log/case, truncation/material omission diagnostic-only; complete failing capture publishable as failure; neither partial nor shared failure becomes completeness/pass |
| E2T-04 / A3,A4,A6 | Reconstruct raw byte/field inventory from lineage; inject added/null/absent/reordered field, conflicting RootKind spelling, decimal-to-number coercion, omitted lifecycle/error/guard, changed stable value; fail any lost/unclassified difference |
| E2T-05 / A3,A4,A6 | Valid predeclared time/deadline/private-path/salted relation differences remain in raw audit; every fixture/row/order/prefix/correlation proof verifies without key export; post-hoc omission or comparator substitution rejected |
| E2T-06 / A4,A5,F1,R5-02 | Hash/size/signature/enrollment/delegation/run/epoch/profile/nonce mismatch, replay and revoked authority fail; chunk/reservation/quota/deadline/cancel races keep exact charges/owners under explicitly selected D3–D5 policy |
| E2T-07 / A5,R4-03 | Fault each filesystem/DB publication fence; accepted generation CAS and outbox once; corrupt/missing committed bytes hold; no direct artifact/orphan/standalone bind path |
| E2T-08 / A6,A7,A10 | Auto-enqueue plus duplicate agent refresh produces one required group; exact dispatched input snapshots/objects; audit/security before prepush; author self-review/provider failure/stale/missing output cannot seal readiness |
| E2T-09 / A6,A7,A9 | Candidate/view/review replacement re-runs required declared gates on new applicable tuple; old passes/decision remain historical; skipped/unrun gate cannot pass; generic retry cannot refresh scope |
| E2T-10 / A8,A9,F3,F4 | Gate issuance/pending/inbox/decision distinct; MCP agent/Operator/automation/forged UI peer cannot decide; actual app snapshot/challenge/human provenance required; cancel/expiry/timeout never grants |
| E2T-11 / A9,A11,F4-02,R4-05 | Human grant AND reject cases, lost submit response, delayed old attempt and app/daemon restart; idempotent decision, read-only unknown reconciliation, no reapproval/agent fencing/timeout consent |
| E2T-12 / A9,A10,F4-03 | Crash after decision/outbox/ack before stage; duplicate delivery and invalidation race both orders; exactly one same-run successor/input receipt for current decision, none for stale tuple |
| E2T-13 / A10,A11,F2-03 | Canonical completed/failed/cancelled terminal plus required completion/effect receipts; decision/outbox/continued/stale completed projection cannot substitute; adapters agree at same authorized revision |
| E2T-14 / R6-01 with R7 context | Four eligible original intent kinds, full original body/context, same numeric epoch in different handoffs, before-admission response loss and fence/admission race; never-admitted manifest needs no fabricated publication; same body replay/different body conflict |
| E2T-15 / F1–F4,R4-04/05,A12 | Clock/budget/auth/read loss, cancellation/revocation, delayed events, rollback/version fence and no-live/cross-run/legacy admission; no hidden escalation, effects/UNKNOWN holds unchanged |

Acceptance extends parent gates (`evidence-handoff-contract`,
`human-gate-continuation`, remote operator acceptance), not a parallel test-gate
family. Repo managed Cargo/canonical test gates and remote UI policy remain
required at implementation time. Plans/tests/source/native/live actions are not
performed or authorized by this draft. Exact owner-selected profile and total
DTO mapping, independent API/security/reliability/whole-proposal review and later
executed receipt review precede any enablement/readiness claim.

## 12. Current limits and draft completion

P070 B stays `legacy_workflow_unsupported`: frozen missing route/input contracts
and false exit cannot be repaired by evidence tools, a new daemon, historical
approval, retry or this document. No retrofit/backfill/successor operation is
proposed here. Previously observed operator missing upload/bind surface is
attributed cutoff/principal evidence, not universal current absence. This author
performs no new live discovery or operation.

Sealed local P070 core receipts are lessons for strict proof: nonzero 9/42 per
subject, complete raw differences and controlled fixture correspondence can
strengthen local evidence while full categories, served smoke, trusted P110
containment/attestation, publication, review, human interaction and terminal
acceptance remain separate layers. They are not grandfathered P110 receipts.

The completed work in this packet is reading/verifying exact preserved inputs,
authoring this linked-child draft and freezing its bytes. Parent/addendum and
sealed P070 packets remain untouched. No owner choice, implementation approval,
test execution, human decision or operational authority is claimed.
