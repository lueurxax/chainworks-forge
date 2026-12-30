# Blocked-Run Carry-Forward

The Rust control plane preserves an eligible blocked run's working material in
a distinct successor, compiled against current definitions and entering fresh
review. This is not retry, resume, a snapshot rewrite, or transfer of historical
execution authority.

Admission is disabled by default. This document describes implemented behavior;
deployment and live acceptance are separate from the
[offline integration evidence](https://github.com/lueurxax/chainworks-forge/blob/b07ff5317a3ae33683ba027d2f3a3cbe0a60c113/docs/evidence/p039-durable-integration.md).
The [live rollout record](https://github.com/lueurxax/chainworks-forge/blob/b07ff5317a3ae33683ba027d2f3a3cbe0a60c113/docs/evidence/p039-live-rollout-2026-09-21.md) distinguishes
deployed capability from a completed transfer. The subsequent
[authorized lifecycle correction](https://github.com/lueurxax/chainworks-forge/blob/b07ff5317a3ae33683ba027d2f3a3cbe0a60c113/docs/evidence/p095-legacy-reconciliation-2026-09-21.md)
records a manual one-run repair and the remaining historical-reference budget
hold; it does not establish a general cleanup API.

## Eligibility And Source Protection

The supported profile is `implementation_restart_v1`. Its closed legacy adapter
recognizes implementation preparation, implementation-loop and review frontiers
of the supported proposal-to-release topology. A matching workflow name or state
label alone is insufficient. Release/publish admission, unsupported frozen
topology, missing provenance or unavailable authenticated historical bytes hold
the operation.

Reservation and activation recheck canonical ownership under the database writer
transaction. Source work, shared effective checkout resources, indirect
stage/agent/session owners, pending approvals and unsettled provider, repair,
release, cancellation or headless effects prevent admission. Unknown ownership
is not absence. The same idea cannot acquire a second runnable head.

Every agent process of the source must have a recorded end. The daemon records
it when the process and its process group are gone; see
[Agent process end](execution-truth-and-recovery.md#agent-process-end). Provider
records without that proof remain admission holds even when the live session
manager is empty: records made before the daemon stored process numbers, a
process that is still running, and an `identity_ambiguous` fate. A blocked run
status or terminal stage does not reconcile them. Preserve the source and
establish lifecycle evidence before re-preview; do not clear historical statuses
through bulk SQL or infer missing process IDs.

An agent session that can be reused stays open after its turn. Preview accepts
such a session of the source if this daemon holds it and no prompt is open.
Prepare closes it after the plan hash is confirmed and before the reservation.
Reservation, the end of preparation and activation accept no open session. If the
end is not recorded in time, prepare returns `source_busy`; repeat it with a new
`caller_request_id`. An idle session of another run on the same checkout still
holds the source.

An escalation record stays `active` after its agent succeeds. It does not hold
the source once its stage has ended (`completed`, `failed`, `cancelled`,
`blocked` or `skipped`): a transfer can only start work through its stage, and
the same check covers stages, agent executions and queued work. A record without
a known stage, or with an unknown status, still holds.

Persisted source fences protect ordinary command, dispatch, recovery and SQL
write paths. Activation makes the original run historical without rewriting its
blocked status or deleting its evidence. Fences do not expire by timeout.
Unrelated work can progress: an ordinary queue claim skips protected candidates
without changing their history. An unresolvable, otherwise unowned candidate can
be quarantined with `p039_queue_owner_unresolved`; this grants no dispatch rights.

## Operation Lifecycle

1. Preview reads current source files, index, canonical history and current
   target definitions. It writes no files, directories, journals or database
   rows. All inventory pages bind the same complete plan and source witness.
   Changed observations return a stale preview; insufficient evidence returns
   a typed hold, not an invented eligible plan.
2. Prepare reserves the source and idea, persists command identity and queues
   preparation. It does not create a successor. The tracked lane has one active
   preparation and at most three queued; the deadline includes queue wait.
3. The worker journals intent before each effect and checks its generation
   before further work or publication. Uncertain effects retain evidence and
   enter a hold. Restart does not replay them automatically.
4. Activation verifies the immutable manifest, source witness, target and current
   policy, then atomically installs one successor, input lineage, a historical
   source fence, a command result and exactly one `AdvanceRun`.
5. Reconciliation records verified state or a hold without repeating external
   effects. Pre-activation abort revokes the worker generation and releases the
   reservation only after worker/effect settlement. It preserves files and does
   not resume the source. Activated operations cannot be aborted as preparation.

## Files And Input Authority

The successor checkout is independent and pinned to the source HEAD, not silently
rebased onto current main. Preservation includes staged and unstaged bytes,
untracked product files, deletions, renames, executable modes and the original
index. Explicit machine-path exclusions are recorded, not deleted from source.
Unsafe links, unsupported Git filters/LFS/submodules and exceeded budgets hold
instead of silently discarding work or hydrating objects from the network.

Operation-owned private storage contains the checkout, preserved evidence and
metadata. Paths are server-owned; callers cannot supply arbitrary destinations.
The manifest binds content hashes and directory identities. The engine's
in-process metadata-root capability is tied to that manifest and the owned
execution; serialized fields, environment variables and paths alone grant no
authority. Ordinary ACP workspace confinement remains unchanged.

Installed inputs have two roles:

- `execution_seed` supplies the selected proposal until a valid fresh successor
  output takes precedence.
- `reference_only` retains mandatory findings and historical context, without
  satisfying provider-output contracts, gates or approval decisions.

Both roles retain immediate-source and original artifact ancestry. Installation
does not fabricate successful provider artifact rows. Fresh outputs require the
exact frozen producer and settled output evidence; fallback outputs also require
their bound authorized fallback decision.

When the current definition uses `artifact_transport: versioned_api`, the
successor reads its inputs from the workflow output store instead of canonical
files. The first review transition commits the verified seed there once, as a
system record rather than a provider output. Altered seed bytes stop the
transition. Agents receive current records and the historical references as
separate, labelled inputs. An input that only states before the review produce,
such as `idea_brief`, is reported as absent instead of blocking the agent.

A source run whose own outputs are in the workflow output store is continued
from its accepted versions. The store never changes a version, so the manifest
carries its `chainworks://` address, digest and size, and nothing is copied: the
successor's metadata root receives no input files. Selection proves that the
version belongs to the run and matches the indexed name, producer, digest and
size. Every later read checks the digest and size again. A version that is
carried through several successors stays at its original address. Content that
does not match its index entry returns an `artifact_provenance_invalid` hold. A
file workflow hands its agents paths, so it cannot continue such a run: preview
returns `target_policy_incompatible`.

Historical structured declarations resolve through retained, hash-verified
original catalogs, not the current catalog or a hash of a schema name. Removed
current declarations do not redefine stored inputs. Missing mandatory older
generations remain a hold. Arbitrary removed-original-tool compatibility is not
guaranteed, and legacy external skills without authenticated bytes are not
reconstructed from present-day files.

The explicit `selection.reference_inputs` request remains limited to 128. The
server-expanded union of selected and mandatory historical references supports
512 distinct input identities, plus one execution seed. Pagination does not
reduce that set. Preparation, installed-input reads, report provenance and a
subsequent fork use the same ceiling; over-limit reads fail rather than return a
truncated prefix. Equal content does not collapse distinct historical identities.
Other independent bounds, including the 128-ID witness lists, remain in force.

The finalization intent v2 binds the complete input set by canonical SHA-256 and
count, keeping its journal row within 64 KiB. Per-input intents and the immutable
manifest retain the full descriptors. Existing v1 prepared manifests remain
readable. Agent context batches historical references as lossless JSON snapshots
(`carry_forward_reference_context_v1`), preserving each input name/identity,
historical path, full content, size and SHA-256 with `authority: none`. The existing
ACP snapshot sealing, read-root checks, 64 KiB prompt, 128 snapshot entries,
16 MiB/source and 64 MiB context ceilings are not raised. Large escape-heavy
records can use the existing individual-snapshot path; an exceeded byte budget
still stops dispatch without dropping history.

## Fresh Review And Approval

The successor uses current compiled definitions with explicit headless policy.
Old shell/Xcode labels, project trust, approvals, successful tests and reusable
provider sessions do not grant new execution authority.

Fresh review reads the successor checkout. Ordinary approval binds the exact
stage execution, manifest, proposal and snapshot identity. Code/index/snapshot
freshness remains required until matching persisted `PromptSent` evidence;
queue admission or snapshot publication is not proof that execution started.
Legitimate later implementation writes do not retroactively invalidate that
started entry. A later review/gate requires a new binding, not reuse of the old
grant. Engine-owned preparation snapshots are recognized only through the exact
activated profile and pinned artifact identity, never by task name alone.

In API mode the frozen proposal must have the same content hash that the
operator approved. A continued run never uses the direct grant path of ordinary
API runs, because that path does not check this binding: a grant given before
the reviewed code changed is refused.

Headless project trust and native consent remain separate requirements. There is
no copied trust, implicit native consent or IDE fallback. See
[xcode-headless-runtime.md](xcode-headless-runtime.md).

## MCP And Readback

| Tool | Purpose |
| --- | --- |
| `runs.continuation_preview` | Read-only plan, inventory and eligibility |
| `runs.continue_blocked` | Reserve and queue preparation |
| `runs.continuation_get` | Canonical operation and paginated manifest readback |
| `runs.continuation_activate` | Verify and atomically activate the successor |
| `runs.continuation_reconcile` | Record verification or a hold without effect replay |
| `runs.continuation_abort` | Revoke and settle pre-activation preparation |

Each tool requires its explicit capability. Mutations require a global Operator;
a restricted Operator, agent, observer or automation does not qualify. Existing
explicit allowlists and default principals do not expand on upgrade. Detailed
reads require source access and, after activation, successor access. Every replay
is freshly authorized; foreign and missing operation IDs have identical denials.

Strict versioned DTOs reject duplicate/unknown fields and malformed identifiers.
Mutations use caller-supplied lowercase UUIDv4 request IDs with durable intent and
result binding. Same-key replay returns the original outcome without another
successor or queue item, even after database reopen. An unknown outcome requires
the same request key, not an automatic new-key retry. A denied prepare can persist
its audit receipt while leaving source authority, files and index unchanged.

Compact `run_carry_forward_links_v1` readback has independent incoming and
outgoing links across GraphQL, MCP, reports and release receipts. Aborting a
middle run's outgoing operation clears that current link while preserving its
incoming history. Projections and notifications do not replace canonical links
or authorize dispatch; rebuilding them does not repeat activation.

## Admission And Recovery

`CHAINWORKS_RUN_CARRY_FORWARD_ENABLED` defaults to `false`. Enabled installations
require a private, owned, non-symlink `run-carry-forward` directory under the
daemon's application-support root. Disabled startup does not create that storage.
The service is shared by both northbound transports.

Disabling admission prevents new preparation and activation. It does not disable
persisted fences, readers, reconciliation, lineage or successor protection.
Before an upgrade, verify the [managed backup](review-storage.md#native-configuration-and-credentials).
The daemon checks the execution schema revision and refuses an incompatible
store. Use a compatible diagnostic build for rollback. Preserve source fences,
historical run snapshots and unrelated work.

The installed-input ordinal range is 0..512. Input identity, installation
state, provenance and uniqueness survive the upgrade. A schema upgrade does
not retry a held operation.

The retained `proposal-039|p039` gate covers offline integration; the narrower
`proposal-039-i1|p039-i1` alias covers only the first provider-free experiment.
Their scope is documented in [test-gates.md](test-gates.md#proposal-039p039).
Passing them does not establish native consent, live provider execution,
deployment or a completed production transfer.
