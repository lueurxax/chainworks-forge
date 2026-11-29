# P110 R7 Agent Evidence Addendum

| Field | Value |
| --- | --- |
| Date | 2026-10-04 |
| Status | **Draft amendment pending owner decision and independent review; NOT Ready** |
| Delivery | Local proposal only; no repository application, R8, implementation or run authority |
| Exact parent | Draft R7, SHA256 `efbcea1ec2620467d3744c021a5741b684d3237e898d672a8a408a3be92b823f`, 1350 lines / 107497 bytes |
| Parent source baseline | `f430d755592f8d21403361f85ac549b39b8d56bd`; not the P070 B tested-subject baseline |
| Motivation run | P070 B `2478fbf5-3eb8-4e9d-b805-8b463edf5345`; no frozen-run retrofit authority |
| Purpose | Specify agent collection receipts, supported immutable upload/binding, independent scoped review refresh and honest human-gate continuation |
| Execution owner | Parent task; isolated server harness and separate failure classification are pending, not results of this document |
| Authority limit | No tests/builds, implementation, commit, live changes, source edits, patch import or descendants |

## 1. Exact Inputs and Lineage

The current parent was read and its SHA256/size verified locally. It remains
unchanged. References to R7 below mean these exact bytes, not its title, an
earlier checkpoint or a newly inferred revision. This addendum does not select
R7 over the preserved split alternative as normative policy.

| Input | Absolute source | Verified SHA256 |
| --- | --- | --- |
| R7 | `/Users/user/.codex/worktrees/governed-evidence-handoff/Chainworks Forge/docs/proposals/110-governed-evidence-handoffs-and-human-gate-continuation.md` | `efbcea1ec2620467d3744c021a5741b684d3237e898d672a8a408a3be92b823f` |
| Reconciliation | `/private/tmp/p110-revision-reconciliation-20261004/REPORT.md` | `a5c130abb3e43f8ccce46b381f657563f3525344ea2d03752c5937b9e08238f3` |
| Independent API report | `/private/tmp/p110-revision-reconciliation-20261004/api-compatibility-review.md` | `65507ea7272a34d36d6ef9948e02652592c4932f9a7dc58ddcea22735e7fd6d9` |
| Independent reliability report | `/private/tmp/p110-revision-reconciliation-20261004/reliability-compatibility-review.md` | `85d085f2fe913977aca0b4eba70ac50ccbed208fc35fc232c173b280ca891d2b` |
| Lineage record | `/private/tmp/p110-revision-reconciliation-20261004/LINEAGE.md` | `727b92f4a479429b7419cebc52dc721d5bb77a7a30d5f2cb71b9e9afbe2a4489` |
| Planning extract | `/private/tmp/p070-b-current-feasibility-20261004/server-referenced-plan.json` | `707fada2fff73adf66f6a1ee38b5bc7242fd4d38165193fdb3b67fcc9ad74f40` |
| Server harness handoff | `/private/tmp/p070-b-equivalence-completion-20261004/server-harness/HANDOFF.md` | `20457a72024fd668e90f46fb50b466b122aa75dbfbf12c2b3ff9a850aef4693d` |

The planning extract names `p070-prerequisite-b-inventory-2478fbf5-r1` and frozen
source-object digest `b3726d89f435a15c7a23ee5cba2cfd3d65915a785f1b1d0abf84d4eac91b3f00`.
The extract's own digest is different. Its draft/planned status is not an
approval. Only its exact eight-category design is used here, not a claim that
any command, release or admission gate has executed.

The lineage record reports R2 -> whole R3 -> R4 -> R5 -> R6 -> R7, followed by
the 18-line R7 GraphQL source-fact amendment. Whole R3 was 859 lines / SHA256
`8433547b850f8ba007f7d3ac4ffe4c79a32f856b53e89834a6875a88c01547a6`;
the earlier R7 checkpoint was 1332 lines / SHA256
`1162aa33e9a2065b8022f2003b0502787a753d934277b7d0e4b78fdab9bf5e1b`.
Neither is the current parent. These history facts are attributed to the
lineage record, not a fresh inspection of every archived revision.

Both scoped reports independently return **semantic-conflict**, not a
mechanical rebase or whole-R7 readiness verdict. Preserve the R2-based split
candidate under `/private/tmp/p110-revision-reconciliation-20261004/preserved/`:

| Preserved alternative | SHA256 reported by the independent reviews |
| --- | --- |
| `old-r2.md`, common ancestor | `07510893fbc1438b90df9060ecba852168e29e69c31fb7de0aa0b6997d3c7e0b` |
| `old-r3-parent.md`, 636-line split parent | `65ee0cdaa9958cbfc10278392eaaa3c2216058a189d9fc9de6735264500b7e06` |
| `old-r3-condition-child.md` | `15c267008ffb95b17e357d4f4020e7de7935feb9334ee5b12002f06d4a86ac12` |
| `old-r3-agent-child.md` | `1d1050dc1defd2acdefa3cab0079d8f0091a0ac10fcf8f13102c7137a941f45d` |
| `old-r3.patch`, never applied | `71ef5ef70bf7c7f8af57188fcceda9e94ee625c4f89d888f1b73c4a47295dcab` |

The split parent is not whole R3. Its patch expects exact R2, not R7. No
automatic patch import, context-only rebase, policy mixing or review carry is
proposed. A later authorized revision must reverify its then-current base and
include only owner-selected amendments; this file is not that revision patch.

## 2. Unresolved Owner Choices

All six choices remain **OPEN**. The table preserves incompatible meanings;
following sections specify candidate acceptance detail conditional on the
selected profile, not an implicit vote for either column.

| Choice / accountable owner | Preserved split alternative | Current R7 proposal / exact anchor |
| --- | --- | --- |
| D1 origins / workflow, engine, auth | First release daemon-owned captures only; independent external execution/import deferred | Ordinary authorized external imports have first-release admission; self-service uses owned capture (355, 403) |
| D2 upload sufficiency / engine, MCP, runner-policy | Internal collector publication OR collector-client API upload completes the lane | Self-service requires frozen delegation and `publication_mode: agent_upload`; automatic collector publication alone is insufficient (355, 775) |
| D3 renewal and lifetime / S3, frozen-policy owner | Explicit `evidence.imports.renew`; 15-minute lease, 24-hour absolute cap; chunks do not renew | Only newly validated chunks renew; 10-minute idle / 2-hour absolute cap; transferred captures inherit earlier anchors (368, 403) |
| D4 abandon actor / auth, engine | Exact enrolled owner and run only | Owning runner OR recorded initiating authorized operator, with exact capability/run/fence checks (399) |
| D5 validation action / S3, domain | `validating` denies abandon; separate validator phase lease; verified termination and fence revocation before slot release | Pre-acceptance abandon retires unfinished validation through CAS; unknown attempt/collector ownership remains held (415, 428) |
| D6 anomaly timing / S8, Ops, readback owners | 30-second polls, two qualifying observations; missing inbox threshold 60 seconds | Missing inbox 10 seconds; explicit publication/continuation 60-second predicates (1103, 1269) |

Also decide a total versioned DTO/action map. `staging`/`receiving`,
`committed`/`accepted`, and `reconciling`/`reconciliation_required` can map only
with explicit semantics. Publication state never substitutes for intent
disposition; retain capture-ready, superseded, complete-failing and
diagnostic-only incomplete states. Unknown versions/actions disable mutation.

Unmerged obligations remain separately selectable, not silently adopted or
waived: durable pre-fire qualification/restart-between-observations; validator
lease/termination proof; alert envelope/history pagination and inbox-independent
navigation; crash after outbox acknowledgement before successor; closed
completeness/outcome DTO and inconsistent-state diagnostic; fixture-backed
cross-process salted-hash correspondence and supplemental gate/case mapping.
The P070 recipe can require its named comparator proof without settling D1-D6
or automatically importing the old child as the generic protocol contract.

## 3. Agent Collection and Byte Identity

Retain R7 sections 3-5 and 7: an eligible NEW run freezes its graph, recipes,
runner enrollment/delegation, containment, budgets, reviewers and input slots.
The agent selects only a declared recipe; the daemon's trusted collector runs
it on disposable copies. No agent-supplied shell, operational path, signing
key, provider delegation, arbitrary remote runner or operator execution handoff.
Administrative enrollment is a prerequisite, not authorized by this addendum.

Before spawn, establish enforceable deny-by-default containment: read-only
source/suite inputs; private writable build/cache/output/tmp paths; no ambient
shared mutable caches, live DB/workspace, network/provider, signer/auth home,
receipt/staging access, inherited authority FD/environment/IPC or other attempt.
Aliases and modify-and-restore attacks must not defeat the trusted observer.
Unproven containment holds before spawn; source hashes alone are insufficient.

The proposed recipe/receipt inventory makes these identities explicit:

| Inventory | Required immutable identities, SHA256 and sizes where applicable |
| --- | --- |
| Plan and authority | Schema/canonicalization version; recipe ID/version/digest; run-plan snapshot, workflow/catalog hashes; run/handoff/epoch/revisions; command registry, budget, trust/containment/reviewer/comparator/redaction policy digests |
| Tested subjects | Actual baseline commit/archive/tree/source manifest; candidate commit OR exact base-plus-patch and path manifest; before/after source digests; all relevant lockfile paths/bytes/digests; untracked inputs explicitly included or excluded; real commits or unknown, never fabricated |
| Instrumentation | Harness/driver/collector versions and digests; suite/test implementation revision and body digests; separate baseline/candidate full overlay hashes and common-block equality inventory; original source, candidate patch and overlay identities kept distinct |
| Execution environment | Actual argv/typed command ID, cwd and allowlisted environment; OS/build/architecture; compiler/toolchain, dependency/lock resolution, features/profile, managed Cargo wrapper and cache policy; binary/executable digests; attempt/child lineage, start/end/call bounds, exit/signal/timeout/cancel |
| Selection and counts | Exact ordered category/case table and digest; discovered/expected/selected/executed test lists and individual counts/digests; ignored/not-run/unsupported/pass/fail counts; no zero-selection success or count inferred from a filter |
| Fixtures and results | Controlled fixture manifest/tree/content digests and before/after state; real request/response objects, principal/forwarded-argument snapshots and counters; per-case baseline/candidate refs/digests; comparator/normalization digest and every stable-field difference |
| Complete logs | Full stdout/stderr/result objects with digest AND byte size per child/command; truncation/missing-receipt inventory; redaction version and transformation/omission receipts; retained raw/sanitized object identities, never a tail-only substitute |
| Trusted provenance | Initiating agent/invocation; runner principal/enrollment/key/profile/host/delegation; collector/observer identity; attempt/nonce/domain; trusted attestation over raw manifest digest and exact run/handoff/epoch/recipe/source context |

No credential dump, bearer value, token fingerprint, HMAC key or live secret is
collected to obtain a digest. A restricted raw manifest/log tier and separately
hashed immutable sanitized view follow R7 section 5. Ordinary agent/reviewer
reads never gain restricted-log access from an upload handle. Redaction that
removes a required assertion/comparison leaves evidence insufficient.

Retain R7 `p110-jcs-v1` canonicalization and validation, not ad hoc JSON hashing:
duplicate keys/invalid Unicode reject; interoperable integer bounds apply;
larger values use schema decimal strings; timestamps have six fractional digits
and `Z`; sorted object-index pairs are unique. Manifest digest/signature are
excluded from their own payload. Each log/result stays a separately hashed
byte object; a display view cannot silently rewrite authenticated raw bytes.

## 4. P070 Category and Harness Accounting

The exact eight categories from the planning extract are the required coverage
ledger. Every row remains **pending parent evidence**. The 11-probe harness is
not an assertion that all eight categories or the complete matrix are covered.

| Exact category | Proposed receipt obligation / remaining boundary |
| --- | --- |
| Mode and disabled fast path | Unset/disabled/unknown plus supported hidden/operator modes; no disabled scan/override probe; malformed scalar validation order retained |
| Empty and populated results | Controlled empty/populated run/workspace scopes; exact rows/order/counts/bytes/errors/limits/dry-run/guard/redaction; fixture preservation |
| Arguments and principal | All six typed inputs, null/default/invalid bounds, actual forwarded JSON and principal; operator/automation/other caller classes and real HTTP/MCP denial, not direct-preview authority |
| Canonical errors | Limits/timeouts/scope/root override and deterministic supported scan errors; exact canonical payload/validation order, no flaky sleep surrogate |
| GraphQL readback failures | Fresh-process absent backend, Err secret canary, malformed DTO and valid lossless projection; distinct backend-not-wired/integrity/redaction status |
| One effective backend and startup | Fresh None -> production install after key initialization; effective Arc identity survives sentinel/reinstall; one production invocation before serving; separate isolated served-query receipt |
| Lane behavior and redaction | Actual per-lane verdict/counter deltas, safe/unsafe payloads and redaction; unchanged MCP tool/resource/report behavior; core scans are not duplicate lane verdicts |
| Dependency ownership | MCP has no old adapter/graphql-server source ownership; one production daemon adapter, separate test stubs; approved extraction diff and managed compile/trait compatibility proof; existing Cargo edge retained |

Comparison pins the admitted comparator before execution. Stable fields compare
losslessly through snake_case/camelCase projection; preserve errors, row order,
decimal byte strings, limits, guards and redaction structure. Only declared valid
timestamps/deadlines/durations may differ within recorded bounds. Salted hashes
must match within one process; across subjects prove format/prefix/equality
relations and a fixture-backed bijection without exposing the salt/HMAC key.
No new nondeterministic exclusion is invented after seeing a difference.

HANDOFF reports frozen baseline `8c40f71a03cfebff413fbad584131e0bcbe9859b` and
candidate that base plus the 12-path patch SHA256
`83b3014b6ea8c7cec8ff84a6fdaf5dd7ae96149bb3068a672116af3517db5e06`.
These are package identities to be independently checked by the parent, not
freshly executed subjects. Original frozen files, complete overlays and common
capture files retain separate identities. Test stubs do not replace either
production adapter; prescribed GraphQL recording/Err/malformed stubs prove
boundary diagnostics only, not real adapter scans or lane/startup acceptance.

Parent-only future execution, after independent exact-byte harness review:

1. Independently enumerate the compiled binaries. Select exactly one listed
   leaf per fresh process using `--exact --test-threads=1 --nocapture`, never
   a generic `p070_` filter or outer wrapper. Expected per subject: **11 leaf
   probes / 49 actual ordered request cases**, eight GraphQL and three MCP
   leaves. These are expected counts, not observed passes.
2. Enforce depth `1`, exact full-test marker, baseline/candidate subject marker
   and a private existing capture directory. Pin private HOME/TMPDIR/build/cache
   environment, scrub ambient inventory roots/mode/allowlists and operational DB
   configuration. Managed Cargo invocation and containment must both hold.
3. Observe actual child PID/name/lineage, body entered exactly once, one newly
   created valid capture, exact case IDs/order/count, terminal exit and
   `body_completed`. Pre-existing files, invalid JSON, zero-body guards and
   green wrappers do not count. Capture disposable fixtures inside child
   lifetime before TempDir destruction; directory names alone are not fixtures.
4. Preserve exact queries/JSON-RPC requests, credential-free resolved principal,
   forwarded fields, HTTP status, full data/error envelopes and real counter
   deltas. A production secret-canary leak fails even when the capture redacts
   that marker. Keep production responses and capture transformations distinct.
5. Keep the historically observed **13 matching MCP failure names** in a separate ledger.
   R7 reports baseline 377 selected / 364 passed / 13 failed and candidate
   384 selected / 371 passed / 13 failed, each exit 101; this is
   attributed historical provenance, not new execution or causal equivalence.
   Parent classification must bind each name to actual body/source/fixture,
   full failure/log/exit digests and subject. Classify supported explanations
   separately (fixture/environment, shared defect, candidate regression,
   insufficient evidence); matching names alone choose none and waive none.

The parent owns real-adapter/daemon probes, environment provenance, fixture
capture, comparator and remaining category accounting. Harness preparation,
static equality, compilation or these planned counts do not prove served-daemon
acceptance, runtime equivalence, upload, binding, refresh or workflow progress.
This addendum neither performs nor claims the parent's execution/classification.

## 5. Complete Failure, Incompleteness and Unknown Outcomes

Retain R7's distinct dimensions: process/test result, receipt completeness,
publication/binding status and intent disposition. A complete authentic terminal
capture with failing tests/comparisons may publish **failing evidence**; it never
satisfies pass, equivalence, readiness, release or success predicates. Required
failures stay visible even when shared by baseline and candidate.

A missing body/exit/log/fixture, partial categories, unrun required case,
truncation, material redaction or invalid capture yields `evidence_incomplete`
or `capture_failed`: durable diagnostic-only identity and available digests,
no synthesized terminal, `capture_ready` descriptor, upload/activation, reviewer
input binding or refresh eligibility. The server harness's assertion failure
leaves an incomplete capture; a parsed partial JSON file is not a completed
bundle. Full failure logs are retained diagnostically under frozen quotas.

One durable reservation spans capture and import per handoff revision. The
host-budget/work claim and verified process ownership remain engine/DbWriter
truth. Under R7's agent-upload alternative, a complete capture transfers that
SAME reservation by CAS and opaque descriptor, retaining charges/deadline
anchors and advancing the owner fence. D2/D3/D5 must be selected before this
becomes enabled policy. Unknown collector termination keeps its permit; upload
expiry, DB projection absence or a transport timeout never proves termination.

Before ANY proposed command, retain a durable original selector, exact versioned
body and `original_request_context_v1`: run/kind/caller request key(s), handoff,
typed historical subject/epoch, expected run/subject/stage revisions, trusted
principal binding, schema/canonicalization version and canonical envelope
digest. Recipe, manifest/declared sizes/owned descriptor, review generation/group
or gate subject fields remain as originally sent. A digest-only cursor, provider
memory, current source or reconstructed prose is not recovery context.

For reservation/capture/begin/chunk/commit/binding/refresh/gate uncertainty:

- Read the SAME operation/attempt through supported canonical get or historical
  `evidence.operations.lookup`, including first-response loss and epoch/TTL
  expiry. Distinguish `in_flight`, `committed`, fenced `known_no_commit` and
  `commit_unknown`/hold. `not_found`, pending state and empty inbox are not fences.
- Never blind retry, create a competing capture/upload or reissue a decision.
  A permitted transport resend uses the retained IDENTICAL body and original
  keys under current authorization; same-key/different-body is a conflict.
- Only separately authorized `evidence.operations.fence_unregistered` may
  tombstone an unadmitted original intent atomically against its admission key.
  Retain that fence command's own exact context; admission-first returns its
  existing disposition, never fences UNKNOWN admitted work/process/effects.
- R7 limits the agent's `evidence.intent_reconcile` capability to its OWN retained
  original capture-request, import-begin, review-refresh and gate-ensure intents,
  under current run/principal capability and historical-context checks. It does
  not authorize fencing chunk/commit/binding, other principals, human decisions,
  continuation/outbox or effects. Those use their distinct canonical settlement
  contracts. A human decision's no-commit fence belongs exclusively to the human
  channel's original attempt/challenge, never this agent capability.
- A current canonical fenced no-commit and `retry_allowed`, or a known-terminal
  failed execution's separately eligible retry, permits only a NEW linked
  intent. Verify termination, current authority/graph and frozen attempt/elapsed
  budgets; no reset on restart, epoch change or operator resubmission.
- Resume upload only from canonical missing-chunk map with original manifest,
  owner/fence and settled prior chunk outcomes, not a fresh begin. Quarantine
  and physical charges remain until verified cleanup; no accepted-byte eviction.

## 6. Supported Immutable Publication and Binding

All API names here are R7 **proposals**, not advertised current capabilities.
For future admission the MCP owner must expose versioned input/output schemas,
principal/capability/run scope, limits, errors, canonical get references and
compatibility/readback contracts in authenticated, fully paginated `tools/list`.
Record observation time, daemon/build/protocol identity, principal scope,
catalog/schema digests and pagination completion. Accept aliases only when
advertised; a metadata hint or source symbol is not a supported command.

The proposed chain is `evidence.handoffs.get` -> `evidence.captures.request` ->
`evidence.imports.begin` / `put_chunk` / `commit`, with `imports.get`,
`evidence.generations.get`, `evidence.objects.read` and historical operation
lookup. Agent-upload delegation permits only its owned signed bundle; handles
bind run/attempt/manifest/object/index/digest. No caller path/URL, executable
archive extraction, symlink resolution, arbitrary destination or new bind API.

Versioned `handoff_readback_v1` must expose canonical operation/attempt/request
IDs, original payload digest, subject epoch, monotonic canonical revision,
projection revision/freshness, lease/fence/deadlines/charged bytes, disposition,
retry budget/eligibility, exact accepted/bound/check receipts and next permitted
operation/required actor. An HTTP success or journal acknowledgement without
committed canonical result is not publication, binding or progression proof.

Retain append-only content-addressed objects/publications, raw manifest and
immutable sanitized view. Validate hashes/sizes/schema/provenance/completeness,
current enrollment/delegation/revocation, fence/deadlines and subject epoch.
Fsync objects/manifest/directories, no-replace publish and final-parent sync
precede the DB activation transaction. That transaction inserts the unique
publication, CAS-binds the accepted subject generation, records command result
and enqueues frozen work through the outbox. Projection/index export follows,
never creates authority. Unknown commit reads/reconciles the same intent.

Corrected content creates a new generation/supersedes link; accepted bytes and
sealed verdicts are never replaced in place. Missing/corrupt committed objects
hold consumers. Readback must reconstruct the following tuple WITHOUT reading
mutable current source, `latest` artifacts or a replaced index:

| Bound receipt component | Required exact fields |
| --- | --- |
| Subject/plan | Run/handoff IDs, subject revision AND epoch, expected run/stage revisions, recipe/plan/workflow/catalog digests, baseline/candidate/base-plus-patch/source/lock/suite/harness/fixture/comparator identities |
| Publication/view | Server generation/publication ID, raw manifest digest, view ID/digest, redaction-policy version/digest and authenticated view receipt, validation/completeness/test result, supersession lineage |
| Object/provenance | Object role/digest/size/media type and transformation refs; initiating agent/invocation, attempt/runner/enrollment/delegation/collector/attestation identities and applicable trust observation |
| Actual consumption | Frozen reviewer input-slot identity, immutable input snapshot and V1 manifest/binding digests, `evidence_generation_id`, `handoff_subject_revision`, producer provenance, per-object refs, prompt/receipt hashes and actual dispatched invocation/work-item/session ID |
| Review/decision | Group and reviewer-policy digest; sealed verdict IDs/bytes/digests and producer lineage; prepush's exact audit/security inputs; sealed subject tuple digest; request/purpose/decision/continuation receipt references |

An undispatched slot is pending, not consumed. Retain R7's bounded binding input
and digest-verified sanitized object reads; budgets exhausted before complete
review yield incomplete review. Historical bytes remain readable independently
of current source. Current source/authority must ALSO match before new consumer
or successor/effect admission; drift advances applicability/epoch and makes
old reviews/decisions historical without rewriting their receipts.

## 7. Independently Scoped Review Refresh

`reviews.refresh.request` is a proposed idempotent graph wake-up, not generic
stage retry. Bind run/handoff/revision/epoch, accepted generation/raw manifest,
view/redaction policy and reviewer-policy digest. Replays return the same group;
changed bytes/tuple require a new applicable group, never a carried approval.

Freeze reviewer role, independence constraints, input scope and policy digest.
API review owns command/DTO/action/version/authority compatibility; reliability
owns leases, ownership, clocks, settlement/restart/race semantics. Each reads
exact common evidence and seals its own scoped findings before consulting the
other's verdict or author adjudication. Author summaries and scripted fixture
reviewers are not independent technical review. Record reviewer identity,
declared scope/exclusions, source/proposal/addendum/evidence hashes, invocation
lineage, terminal status and immutable verdict bytes/digest.

For runtime checks, audit/security settlements must bind the exact evidence
tuple before prepush consumes their sealed IDs/digests. Missing/failed/cancelled
checks, provider loss, incomplete object reads and late old outputs remain
honest unresolved/rejected states. Publication is not review completion.
Document compatibility reports do not substitute for code, receipt or security
review; no R2-R6, P070/P094, R7 checkpoint or prior gate approval carries.

After explicit D1-D6/DTO/residual decisions, separately review the exact selected
amendment and whole-proposal implications. This addendum refreshes no review
now and claims no independence/readiness verdict for itself.

## 8. Human Gate, Issuance, Inbox and Successor

Keep four separate facts: frozen workflow gate/state; server issuance of a
specific request; its inbox/projection visibility; canonical decision receipt
and current applicability. A state name is not issuance, `requested` artifact
is not current pending truth, empty inbox is not absence of a historical grant,
and a recorded grant is not current continuation or release authority.

R7 section 10 attributes a 2026-10-04T04:00:52.621Z supplied report: approval
`f3f7607e-9149-4522-a331-ee5dd9973ae5` for
`state_9_blocker_boundary_approval` was SQL-classified `granted`, while its raw
projection remained requested and the reported inbox was empty. Preserve that
historical distinction; do not restore an old pending gate or relabel the
legacy grant as new human-channel attestation. It is not this author's live
readback, a new decision, an evidence waiver or a manual-release receipt.

| Canonical/projection observation | Honest meaning / permitted consequence |
| --- | --- |
| Workflow awaiting-human state without issuance receipt | Request issuance unresolved; not a proven actionable inbox gate |
| Issued current `pending` request and current snapshot | Human may decide through the trusted channel; ordinary waiting is valid |
| Issued request absent/stale in inbox | Visibility/freshness diagnostic; neither no-decision proof nor permission to recreate/approve |
| `expired`, `superseded`, `cancelled` request or historical grant | No current decision authority; retain historical bytes/actor provenance |
| Current `granted`/`rejected` receipt, no successor | Decision recorded for its purpose only; engine continuation pending/held, not completed |

For an eligible future run, `gates.ensure_request` recomputes the sealed exact
purpose/subject/review tuple; `gates.get` reports canonical request, state,
revision, allowed action/actor and decision/continuation status. Agent may
prepare/link/read/wait, never grant/reject or use an Operator token as consent.
Human confirmation uses R7's reciprocally authenticated operator-app channel,
current displayed snapshot/challenge and fresh explicit OS authentication.
Cancellation, challenge expiry, request expiry and rejection remain distinct.
Unknown decision commit disables resend/new consent until canonical settlement
or durable no-commit fencing of the old attempt; no timeout-as-consent.

Only engine outbox consumption may create the actual successor STAGE in the
SAME eligible run. Recheck current sealed epoch/tuple, run/stage cursor,
source/trust validity, frozen grant/reject edge and all integrity/effect guards
in successor admission. New evidence/view/review or cancellation invalidates
old applicability. Historical grant or enqueue/acknowledgement cannot satisfy
these guards. `continued` requires the observed successor/input receipt;
completed/failed/cancelled requires canonical terminal and necessary effect
receipts. Waiting spends no provider session; an unknown effect stays held.

## 9. Public-API Blocker and Deferred Acceptance

R7 reports 22 tools, complete pagination and no upload/bind/refresh evidence
family for the observed Operator, plus a source-declared GraphQL mutation gap.
Those are attributed cutoff/principal facts, not universal current capability
absence. The parent's fresh supported MCP readback at `2026-10-04T05:53:55.865Z`
is retained in this attempt's `live-current/SUMMARY.json` and complete paginated
`2-tools-list.json`: 22 advertised underscore-alias tools, no evidence/upload/
bind/refresh family for the existing Operator, P070 still blocked in
`state_9_external_evidence_blocked`, inbox empty, retry authority null. Its run-
owned HEAD and exact tracked patch still match the named tested subjects. These
are separately observed parent receipts, not this author's live inspection,
universal admin exposure proof, atomic gate snapshot or publication authority.

Missing public API is an owner/tool-contract blocker: workflow/engine/domain/
auth/MCP must supply supported admission, binding and canonical recovery/read
contracts. DB/spool/index access, direct artifact writes, orphan reconciliation,
hidden HTTP/GraphQL routes, forged approval or retry are NOT alternate imports.
Even newly advertised tools would not retrofit current B: its frozen graph
lacks evidence inputs/route and has an always-false exit. P110 leaves B
`legacy_workflow_unsupported`; successor-run/compatibility design needs separate
authority, not this same-run continuation proposal or the old boundary grant.

Future acceptance must independently review exact recipe/harness bytes, actual
11/49 child receipts per subject and remaining eight-category evidence, separate
13-failure disposition, immutable upload/binding/readback receipts, scoped review
settlements and real human/same-run successor/terminal receipts. Exercise R7
zero-body/zero-selection, failure/incomplete, crash/durability, lost-original-body,
admission-vs-fence, reservation/quota, supersession/revocation and delayed-decision/
outbox races through supported public fixture contracts. Scripted human fixtures
are not actual operator-channel proof; remote UI acceptance remains separate.

All acceptance, parent execution, current surface refresh and owner decisions
remain pending. Local drafting and byte verification are the only completed
work represented here; no implementation, build/test, upload/bind/refresh,
human decision, live change, source edit, commit or descendant is authorized.
