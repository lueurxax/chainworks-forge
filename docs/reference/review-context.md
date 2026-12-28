# Versioned review findings and agent context

The Rust control plane supports the opt-in `review_context_contract_version: v1`
workflow contract. A frozen snapshot with no version keeps legacy behavior.
The default workflow leaves the version unset. New v1 enrollment also requires
the durable admission control to be open; restarting an existing v1 run does
not change its frozen contract. The compiler accepts an absent contract version or
`v1`, and obligation schema version `1`; unsupported values are rejected.

## Accepted review data

The engine owns `review_corpus_bundle_v2`. Its manifest binds the run, review
pass, stage attempt, selection plan, reviewed proposal, and exact selected
reviewer executions. Each source reference carries its producing generation
and SHA-256. Retained source bytes permit repair of a missing projection row
only when the original immutable object and producer metadata still match.
Present corruption is held rather than overwritten.

An aggregator cannot publish the system corpus. Its summary and backlog must
refer to the exact system manifest, preserve qualified source issue identities,
and retain every selected issue. A merged backlog item may have several source
issues. One author response covers that item; it does not independently verify
the sources or criteria.

Newly compiled v1 snapshots freeze `review_obligation_schema_version: 1`.
Their obligations declare `required`, `owner_class`, `status` and
`status_basis`. External waits, including externally owned items, also declare
`resume_when`. These values
are retained on the immutable item revision and in readback; they describe the
aggregate's disposition separately from independent reviewer verification.
Distinct sources may use the same local issue ID. Their qualified criteria and
exact fragments remain distinct, while one merged item still receives one
author response. Conflicting detailed definitions within one source are
rejected. Explicit criterion evidence must remain inside its cited issue's
manifest-pinned fragment. If several issue IDs share one original JSON token,
that token is indivisible: a criterion cites its whole pointer or exact full
byte span, rather than a substring that could name a different issue.

Before another review, the engine freezes `reviewer_scope_plan`. Each required
criterion is assigned to the selected reviewers. A reviewer publishes optional
`review_item_decisions` inside its accepted output. The engine verifies the
issuer, proposal generation, criterion evidence, and expected previous decision
in the settlement transaction. An author or aggregator cannot issue a reviewer
decision.

The `review_item_decision_v1` object has these public fields:

| Field | Accepted meaning |
|---|---|
| `schema_version` | `1`. |
| `run_id`, `source_review_pass_id`, `item_id`, `item_revision` | Exact original obligation and immutable criterion revision. |
| `reviewed_proposal` | Accepted source reference with producing generation and SHA-256. |
| `issuer` | `type: reviewer` with selected `agent_execution_id`, or `type: policy` with assigned `policy_id`, `policy_version` and exact `result_receipt`. |
| `review_pass_id`, `decision_id` | The accepted review and delivery identity. |
| `criterion_results` | Each entry has `criterion_id`, `status` (`verified` or `open`), `basis` and exact `evidence` references. Missing entries remain unverified. |
| `expected_previous_decision_id` | Optional CAS base for the same assigned owner; a different current head conflicts. |

Decisions, item state and counter events settle in one transaction. Repeating
an execution/decision delivery key with identical content returns the original
receipt; changing its payload conflicts. Summary, backlog, qualified source
links and the system-manifest reference are also accepted atomically. Input and
output bases retain `check_base` semantics: an unrelated sibling publication is
allowed, while a changed shared base conflicts.

Retained origins remain in that assignment after a later backlog becomes empty
or replaces its visible items. Each assigned item includes its original
`source_review_pass_id`, revision, predecessor and criteria. New selected
executions can revalidate or reopen that original item on the current proposal.
Their exact retained source references are authorized before dispatch.

A backlog item that advances an earlier criterion set explicitly names that
origin with `source_review_pass_id`, `item_revision` and
`previous_item_revision`. The accepted pass keeps omitted siblings of that
origin. Author coverage still names the current backlog pass; indexing follows
each item's explicit origin and never duplicates its answer count.
Unchanged siblings retain their selected reviewers' original authority after
aggregation. Item readback exposes that `decision_authority` without rewriting
the aggregate's immutable scope plan.

All assigned owners must verify all required criteria for an item to become
`verified`. An active negative decision makes it `open`; missing results remain
`unverified`. A new proposal invalidates the current verification gauge while
retaining history. Answer, verification, and reopen counts use distinct durable
identities; delivery retries do not add another event.

`proposal_feedback_coverage` records the author's `addressed`, `unresolved`,
`deferred` and `disputed` categories independently of reviewer decisions.
`answered_item_count` counts unique original items with an author response.
`verified_item_count` is the current-proposal gauge of independently verified
items and decreases on reopening. `reopened_item_count` counts accepted
verified-to-open transitions on that proposal. Repeated negatives without a
new verified state do not add another reopen; old-proposal events do not change
current gauges.

Historical data is not silently promoted to v1. Production legacy runs retain
their frozen inputs, routing and unknown verification values. Ambiguous source
identity does not authorize reconstruction or new enrollment.
Already accepted v1 revisions without explicit obligation metadata retain their
historical evidence and unknown values. Their frozen writer route can continue;
historical-role parity cannot open new enrollment.
An interrupted v1 snapshot without the obligation-schema marker also retains
its original backlog shape during recovery. Its stored snapshot hash must
match. Recompiling or resuming that frozen snapshot does not add the marker;
new enrollment requires the current schema even for an empty backlog.

## Delivery boundary

Ordinary refinement pins these seven inputs together:

1. `idea_brief`
2. `proposal_current`
3. `proposal_review_summary`
4. `review_corpus_bundle_v2`
5. `score_lift_backlog`
6. `proposal_fact_digest`
7. `run_state`

A split-triggered refinement also pins `proposal_decomposition_plan` to the
exact selected transition and attempt. Its candidate IDs and reasons survive
restart. Ordinary refinement excludes an old split plan. A missing cursor,
changed same-name input, or missing required source holds before provider
dispatch. Unrelated sibling publications do not change the pinned input base.

Both file and API runs use immutable input records. File runs retain declared
file outputs through an internal ACP binding that checks the exact output paths
and specifications. File output acceptance mirrors the accepted bytes into the
version store in the same settlement. The API-only input constructor still
rejects file output paths.

Source access is checked for the actual authenticated reader or exact agent
run/stage/role/execution. Accepted input provenance follows trusted engine
generation metadata transitively, so copying a source into a corpus, summary,
backlog, or file mirror does not remove its policy. Initial idea input and
first-review absent observations have distinct engine-recorded provenance;
later missing real outputs cannot turn into optional inputs.

Authorization release and policy changes serialize through the database writer.
A receipt binds the recipient, policy version, and complete source set. A policy
change before release invalidates the receipt. Denial and absence return the
same external `not_found` result. Required-source denial holds the complete
provider request. Providers using a shared OS identity/workspace additionally
hold when the actual agent recipient is denied any source in that run's policy,
even if its current input package does not reference that source. This check is
inside the final policy-serialized admission transaction: an unrelated allowed
package cannot grant filesystem access to a closed projection. A source-restricted
recipient requires enforceable filesystem confinement before that restriction
can be relaxed. Retry and same-session repair repeat the admission check. A source
revocation remains effective for the same durable stage/iteration intent across
retry/resume executions, even when execution or attempt IDs change. Independent
stages/iterations keep independent rights; an explicit grant can authorize the
new recipient. Actual run/stage/role/execution binding is still validated.
Legacy primary and repair dispatches apply this source-policy guard without
creating v1 handoffs or upgrading the frozen workflow. A legacy dispatch lacking
an exact stage identity holds when source policy has been configured.
Current live adapters do not enforce source-specific filesystem read confinement.
Dispatch therefore also holds when another run is protected by a review contract,
source policy or durable review records. An empty projection directory does not
prove that a protected run cannot publish bytes after a foreign agent starts.
The same rule applies to another protected run in the [PostgreSQL store](review-storage.md). Its initial Idea
and frozen inputs exist before the first output. Completing that run does not
remove this restriction. Reusing the durable database for another unconfined
run or steward dispatch remains held while that protection exists.
A different working directory does not make absolute-path reads safe. The same
check covers session continuation and synthetic steward provider dispatch;
attach-only session establishment does not count as a model call. Files and
historical receipts are retained. The guard does not change their ACLs or delete
them to obtain admission.

A denial is recorded only when the check answered. When PostgreSQL leaves it
unanswered (a deadline, a closed connection, an exhausted pool, a lock timeout
or a writer that stopped before commit), the prompt is still withheld, but no
`required_source_access_denied` observation is written and v1 admission stays
enabled. The attempt reports `input_context_review_source_check_unavailable`,
which names no source. The [check classifier](../../control-plane/crates/engine/src/review_source_check.rs)
keeps every unrecognized error on the denial path.

The primary dispatch returns to the queue with the same execution and repeats
the whole check, including for a write-enabled task, because no prompt has been
sent. It uses the existing transient persistence backoff. A repair or a session
continuation does not get this retry: a provider has already worked there, so
the existing reconciliation rules apply.

Each unconfined provider admission also reserves its database owner in that
same writer transaction. The reciprocal check fences creation of a protected
run, its first policy or review records after a foreign provider has already
been admitted. This closes the opposite ordering, including admission before
the provider process actually starts. Durable pre-upgrade launch/session
history is treated as possible continuing access.

Reservations are monotone: a completed prompt or stage does not prove that all
OS readers and kept sessions have terminated. The implementation therefore
does not automatically reclaim an owner's reservation. A database with foreign
unconfined execution history can hold its first protected run; a protected run
can hold subsequent unconfined foreign dispatches even after completion. This
is an explicit availability restriction of the enforce-or-hold contract, not
an OS sandbox or a claim that changing directories provides confinement.

A policy change that would newly deny an already exposed agent recipient also
holds without changing the applied policy or version. Continuing sessions and
retry identities are included in that check. Revocation for mediated principal
reads and restrictions on never-exposed independent agents remain supported.
An unsuccessful OS revocation is never reported as an applied policy change.
Upgrade records an incompatible combination of protected data and unproven
foreign readers as a durable store quarantine. The daemon serves authorized
historical generations, counters, reports, evidence and paged snapshots with
normal credential and source checks. It reports a degraded state and
`unconfined_provider_source_conflict`; readiness stays closed. Reader caches
and audit receipts remain writable, while authoritative source tables are
guarded on every runtime connection. Mutations, provider launches, startup
recovery, projectors, scheduling and administrative writes remain held before
filesystem or external side effects. HTTP and stdio keep the same read contract.
No frozen record is rewritten or deleted and terminal workflow status is not
treated as proof that an OS reader has gone away. These controls assume one
authoritative, trusted daemon database; they do not provide OS isolation from
arbitrary host processes or direct modification of the policy database.

Legacy generic artifacts retain their former behavior only
without a frozen review contract or configured source policy; exact evidence
reads always require an immutable generation.

Legacy summary-only run readback retains its prior caller access. Explicit run
scopes are always enforced. A v1 snapshot or configured source policy closes
that legacy exception; an unscoped restricted caller receives only safe public
status, while exact evidence and artifact access keep their strict checks.

Run and stage status views apply the same source policy to diagnostic JSON,
including query and subscription refreshes. An unavailable source removes raw
indexes, manifests, evidence and recovery payloads. Stage diagnostics retain a
fixed `source_not_found` code, the accepted generation and attempt; public run
and stage status remains available. Nested execution diagnostics cannot bypass
the stage's source check. Runtime timeline frames and retained raw-detail
handles also recheck the authenticated reader's run/source access at release.
An already-open subscription or a handle obtained before revocation does not
retain permission to reveal later denied text or hashes.

The ACP `forge_review_external_waits` block separately indexes external holds
from the accepted backlog, including owner, continuation condition, item
identity and exact source pointer. It supplements the complete pinned inputs.

Ordinary Idea lists, resources and creation replays authorize the entire row
against every protected run that references that Idea. Native immutable outputs
use their recorded producing run to authorize the canonical `input.idea` seed,
including its `idea` alias. This binds the Idea identity without re-hashing
mutable Idea text; historical receipt bytes, selectors and hashes retain their
accepted-generation values. Raw run metadata and side-effect diagnostics apply
the same reader checks to copied titles, routing, project keys and branches.
Candidate IDs are authorized in bounded batches before Idea bodies are read;
side-effect filtering precedes the public result limit and uses ordered cursors.
Physical legacy artifacts without a verified immutable producer binding apply
all protected Idea origins before reading and releasing their file projection.
Verified file generations are read from their own retained bytes, independently
of a later change to the mutable artifact path. Provider attach receipts apply
the same source checks to transcript locators; a source-denied reader receives
only the stable continuation status. Side-effect receipt results, including
idempotent replays, reauthorize the exact accepted native output and its seed
before exposing its identity or digest.

Mission-bearing ordinary and owner outputs inherit `input.idea` through the
producing run's verified frozen compiler contract, including historical records
whose release admissions predate that edge. Current and continued provider
admissions record the seed explicitly. An unrelated declared input does not
erase the source of the actual mission prompt. Genuine frozen contracts without
mission injection or Idea-derived worktree context retain their independent
source semantics. Legacy worktree/cwd context follows the original producing
work item and verified frozen contract; changing a current path cannot erase
that dependency.

## Read interfaces

| Interface | Contract |
|---|---|
| `review_context.get.v1` | Accepted scopes, decisions, proposal identity, answer/verification/reopen counters. |
| GraphQL `reviewContext(runId:)` | The same authorized accepted state. |
| `reports.get` and `report://` | Shared `review_context` section. |
| Delivery receipt `review_context` | Immutable snapshot of the same accepted state, including item revisions, decisions, package metadata and shadow observations. |
| `review_evidence.read.v1` | Exact authorized source fragment and fragment hash. |
| `review_source_access.configure.v1` | Operator compare-and-set source policy replacement. |
| `review_context.admission.get.v1` | Global Operator admission state and proof reference. |
| `review_context.admission.attest.v1` | Run the fixed canonical gate and atomically attest and enable against `expected_revision`. |
| `review_context.admission.enable.v1` | Enable with expected revision and verified system release proof. |
| `review_context.admission.disable.v1` | Stop new enrollment; existing frozen runs retain their version. |

`review_evidence.read.v1` accepts `run_id`, a nested `source`, one nested
`selector`, and optional `snapshot_generation`:

- Workflow source: `type: workflow_output`, `name`, `producing_generation`, `source_sha256`.
- File source: `type: file_generation`, `name`, `generation_id`, `source_sha256`.
- Byte selector: `type: bytes`, `start`, `end`.
- JSON selector: `type: json_pointer`, `pointer`; an empty pointer selects the root token.

The response contains `schema_version: 1`, echoes `run_id`, `source` and
`snapshot_generation`, and supplies `fragment_base64` and `fragment_sha256`.
For workflow sources, snapshot visibility never replaces the producing
generation. File sources reject `snapshot_generation` with `invalid_request`.
Malformed selectors return `invalid_selector`; other malformed request shapes
or unknown fields outside the selector return `invalid_request`.
Other declared errors are `not_found` (including denied sources),
`integrity_mismatch`, `invalid_selector` and `fragment_too_large`.

Accepted state up to 1 MiB remains inline. Larger histories use
`representation: paged_json_v1`, an immutable `snapshot_sha256`, byte size and
page count. MCP accepts `snapshot_sha256` and a zero-based `page`; GraphQL uses
`snapshotSha256` and `page`. Each reply supplies `data_base64` and
`page_sha256`. Concatenated decoded pages reproduce the complete JSON bytes
and snapshot digest. Reports and native receipts retain the same manifest.
Each page rechecks current rights, including old handles after revocation.
Capture, position and source commitments detect substituted or missing pages.
Initial capture streams historical rows through a private spill file, rather
than collecting the entire history in memory. Internal dispatch reads current
scope heads instead of historical evidence bodies.

The `bytes` selector uses `[start,end)`. `json_pointer` returns the original JSON
value token, including quotes, escapes, and internal whitespace. Duplicate keys
are rejected. Successful fragments are at most 64 KiB; oversized fragments
return `fragment_too_large` without truncation. Replies contain
`fragment_base64` and `fragment_sha256`.
Exact file reads use the accepted source extent independently of the generic
1 MiB diagnostic-preview limit. Byte selectors hash the complete confined file
descriptor and retain at most 64 KiB; JSON pointers validate its original token
spans within that accepted extent.

Runtime shadow observations compare actual delivered inputs with accepted
obligations, qualified source edges, scores, blocker count, and frozen
transition. A mismatch or denied source persists `fail/hold` and closes new
enrollment. A passing observation does not enable enrollment by itself.

Native delivery receipts publish a separate system-owned immutable generation.
Their provenance binds the exact receipt hash and all original source versions,
including different generations under the same name. The human file projection
has mode `0600`; API artifact metadata points at the accepted generation.
In the versioned API lane, publication and provenance commit atomically with
native release settlement. The file lane first commits its immutable receipt and
provenance, then publishes the file and settles the effect and artifact index.
The file path comes from the verified frozen snapshot. A private same-directory
temporary file is synchronized before atomic publication without replacement;
an interrupted write cannot leave a partial final file. Reader revocation checks
the original sources again. Receipt retries recover the accepted bytes and
snapshot rather than rebuilding them from later state.

Native first-step evidence records its original input versions and partner
binding before external work starts. A retry that reuses a settled step keeps
those original dependencies in effects, accepted outputs and system receipts.
Unpublished evidence retains a null output generation while checking its exact
input sources. Missing publication indexes cannot turn accepted history into
unpublished evidence or relax its source checks.
Healthy pre-116 native history can use its original per-generation request
hash when the later storage-acceptance ledger is absent. Reconstructed transfer
manifests also pass that original commitment check; they cannot legitimize a
missing equal-byte rewrite or change the producing generation.

For production bootstrap, a global Operator with
`ReviewContextAdmissionConfigure` calls `review_context.admission.attest.v1`
with only `expected_revision`. The engine runs the canonical gate in its
build-time source checkout, with a private report directory and a 30-minute
timeout. It requires exit zero and both actual runtime exports, validates their
shadow hashes and seven/eight input checks, and rejects source changes during
the gate. Callers cannot supply a command, path, receipt body, or success flag.

The immutable database receipt binds the source revision, source and gate
digests, stdout/stderr digests, exit status, both complete runtime proofs, and
the identity of the running executable. On macOS the kernel identifies the
mapped executable by its signed CodeDirectory hash. On Linux the daemon hashes
the executable inode through `/proc/self/exe`. Both lane exports identify their
own test executable, compiled source, shared compiler/configuration fingerprint,
and final-target debug-assertions setting. Both transports must have run in
the same test build. The gate builds and probes the canonical daemon under
the selected Cargo profile. Its source, shared settings and debug-assertions
must agree with both lanes. The gate candidate must match the serving daemon's
linked program. On macOS this uses the linker UUID and mapped instruction
bytes, preserving Xcode's post-link signing path. The newly issued receipt
always binds the serving process's exact signed identity. On Linux the linked
program and deployment identities are the executable SHA-256. The runner also compares the
checkout with its compiled source before and after the gate.
Generated directories named exactly `.chainworks` are excluded from that source
scan. Ordinary source/configuration files, same-name files and near-match
directories remain covered; source symlinks remain errors. Runtime test data
therefore cannot become part of the compiled-source identity.
Replacement requires fresh proof for new runs. Historical immutable receipts
remain readable and existing frozen runs keep their contract.
Receipt insertion and enrollment use one revision-checked transaction. The
admission read operation exposes this native receipt separately from an older
workflow release-proof reference. Closing admission clears its active reference
and preserves the immutable audit record. The first enrolled run still compares
its real delivery; a mismatch holds dispatch and closes further enrollment.

## Rollout declaration

The executable [rollout declaration](../../control-plane/contracts/rollout/review-context/rollout-contract.json)
and its normative fixtures live under `control-plane/contracts/rollout/review-context/`.
Approved payloads reference it with `rollout_contract_sidecar`; they do not carry
an inline duplicate. Retained historical alias: `docs/proposals/113/rollout-contract.json` resolves
frozen payloads to this same canonical asset when the old path is absent. An
existing legacy file retains the ordinary loader and its safety checks; an
unsafe or unreadable legacy path is not replaced by a fallback declaration.
This repository retains only the canonical declaration.

## Verification

The shared `provider_usage` projection separates dispatch attempts, confirmed
calls, unsent preflight failures, unknown sends and pending calls. Usage
dimensions absent from provider evidence remain unknown, with reported-call
counts distinguishing known subtotals. Prompt confirmation occurs at ACP
write/flush, and cumulative usage checkpoints retain already observed tokens
across transport failure or process interruption. Checkpoints accept usage only
from recognized provider envelopes bound to the active prompt or session;
token-like tool arguments and nested content do not become provider usage.
Retries have separate call
identities and repeated observations do not add another billed turn.
Live and resurrected continuation prompts retain their original execution,
attempt, review pass and input generation, with a distinct continuation key.
Claude message usage is deduplicated by message ID and summed within the prompt;
its prompt-wide aggregate is reconciled without counting the messages twice.

`delivery_distribution` retains the last 256 terminal observations per run.
It measures package assembly through confirmed adapter release, including
queue time, and reports separate release/hold nearest-rank p95 values. Known
preflight failures and ambiguous sends do not become successful releases.
These runtime distributions are distinct from the archive harness's narrower
input-verification timing and from the frozen local-model studies.

Run the semantic feature gate:

```bash
./scripts/test-gate.sh review-context
```

It checks declaration fixtures against the feature handlers, durable decisions,
source policy, exact evidence, seven/eight input handoffs, real provider-free
BackgroundExecutor flows in both transports, new-run admission, archival bytes,
and existing routing behavior. Reports include an archive replay with package
verification p95. Empirical local-model and bilingual retrieval studies are
separate from deterministic runtime tests and do not establish independent
verification of a model's claimed fixes.

See [test gates](test-gates.md). Temporary frozen archive, study and
implementation regression trial records were retired to Git history after
implementation.
