# Execution-scoped source isolation

Forge can run fresh API-only Codex, Claude and Antigravity ACP executions inside a
native macOS source sandbox. This path separates a provider's source authority
from the daemon's operator, database and credential authority. It uses the
ordinary staged-output publication and settlement paths.

## Eligibility and installation

The daemon's trusted `CHAINWORKS_SOURCE_PROVIDER_PINS` installation selects exact
provider executable SHA-256 values using the closed
`execution_source_provider_pins_v1` format. Malformed, duplicate, unknown or
unsupported selections stop startup. Work-item payloads and provider names do
not install a sandbox or prove confinement.

The supported source path requires a fresh execution and an exact frozen API
binding. Filesystem, worktree, ordinary MCP, Xcode, network/auth acquisition and
session-reuse grants require a separately enforceable implementation. Unsupported
selected combinations stop before the prompt. Unselected providers retain the
ordinary source authorization path, including P113's unconfined workspace
reservations. A source sandbox does not certify ordinary RO_REVIEW shell/file
policy or P114's stronger production repair restrictions.

Native executables require a closed executable dependency set. The model-free
qualification peer also supports the verified immutable Apple Command Line Tools
Python runtime, launched with `-I -S -B`. This support does not certify arbitrary
installed Node, Python or stock provider dependency trees. It does not imply a
paid model invocation. The confined Antigravity launch uses `acp` with a private
home and configuration directory. The workload fixture uses an approved
local peer with the same provider pin checks.

## Native boundary and lifetime

Each execution receives private state, control and sealed directories. Its
profile denies access by default and admits the exact executable closure, private
state contents and its private broker socket. The pinned state directory itself
retains its native mode, flags and identity; the provider cannot change that
metadata. The provider receives a closed environment,
private HOME/provider configuration, no operator bearer or database credentials,
and no inherited host descriptors. The bridge image is a sealed copy of the
trusted signed daemon; its signature alone cannot override the source profile.

Only ACP's live opaque observation can establish a confined root. Checks bind the
actual kernel process identity, start time, lifetime label, executable and audit
token, including the PID version. Same-user outsiders, endpoint/config copies,
PID reuse, stale epochs and exited roots cannot substitute for that observation.
PostgreSQL retains scope receipts for diagnosis. Reading a receipt grants no authority.

Before the first protected prompt character, Forge prepares the encoded ACP
frame outside the writer. It waits for pipe readiness before the transaction, then checks
the exact execution claim, epoch, current Agent policy and live native proof under
the registered writer. A bounded nonblocking write crosses the protected boundary.
Framing-only short writes and backpressure require another current check before
protected text. Slow transfer of the remainder runs outside the writer.

The scope remains owned through the canonical provider and settlement lifetime.
Cancel, supersession, completion and epoch replacement revoke it. Close stops
broker admission, closes accepted streams, joins cancelable handlers and drains
physical I/O and native descendants. Blocking preparation and physical reads
retain their bounded permits until the operating system operation actually ends.
A transient cleanup failure remains a visible retry obligation.

## Execution broker

The provider uses the daemon's `execution_source_broker_v1` private stdio bridge.
Its closed config contains public scope/epoch and native endpoint identity,
including the daemon audit token. It contains no bearer. Before forwarding MCP
bytes, the client authenticates the socket's actual `LOCAL_PEERTOKEN` against the
controller and checks its scope greeting. The server requires a live descendant
of the genuinely observed execution.

| Tool | Authority |
|---|---|
| `workflow_inputs.read_exact` | Exact declared or server-derived prompt source references for this execution |
| `workflow_outputs.submit` | Exact frozen run/stage/attempt/execution, output set and ordinary staged receipt |

Every source release and submission, including replay, rechecks the current Agent
source basis and active claim. Protected broker responses use the same serialized
first-byte fence as ACP prompts. Body fetch, JSON serialization, readiness waits
and slow transfer remain outside PostgreSQL transactions. Requests are bounded by
stream/operation budgets, framing, metadata, nesting, token and output limits.
Malformed input produces fixed diagnostics without raw prompt/error payloads.

Successful first staging commits publish the original first-frame-byte timing
marker from the independent PostgreSQL writer before acknowledging the caller.
Cancellation after commit preserves that timing origin. Replay emits no new
marker. Host fixtures cannot submit for a provider after its prompt completes.

## Restart and cleanup

Creation custody is recorded before allocating the native layout. The private
cleanup key authenticates a marker and grants cleanup authority only. It never
appears in provider configuration, scope observations, prompts or public readback.
The scope insert atomically transfers the creation obligation to the scope's
ordinary revocation queue. Replacement controllers process bounded batches of
prior-epoch obligations outside the writer, fencing completion/retry writes on
the current epoch and previous attempt.

Recovery requires positive native evidence that the old controller has died and
that the exact runtime identity belongs to the obligation. A live or ambiguous
controller, unsealed partial layout, unrelated directory or changed identity
remains pending. Recovery never searches and deletes arbitrary `cws-` directories.

## Qualification

```sh
./scripts/test-gate.sh execution-isolation
./scripts/test-gate.sh review-storage
```

The isolation gate runs actual native adapters and observed broker peers, current
policy/claim races, public publication and P113 workspace regressions, restart
cleanup and a signed owned-Keychain canary. The canary requires identical outside
positive controls and an independent kernel permission denial on the existing
backing file; a missing-item status alone cannot pass. It preserves the default
Keychain/search list and removes only its owned fixture item.

The gate retains a controlled same-source build of the canonical bridge and the
ignored normalization daemon test entry. Their exact hashes and source fingerprint
are in `build-receipt.json`. A receipt records the controlled build; it is not a
provider capability. Every selected Rust stage must execute tests, and source
changes invalidate the run.

`review-storage` composes this proof with the original PostgreSQL comparison and
local normalization measurements. Passing isolation alone cannot enable
PostgreSQL. See [review storage](review-storage.md) for admission, original workload
and operating budgets, and ordinary role-policy follow-up
for the remaining independent policy scope.

Implementation: [ACP](../../control-plane/crates/acp/src/source_confinement.rs),
[broker](../../control-plane/crates/engine/src/execution_broker/mod.rs),
[dispatch](../../control-plane/crates/engine/src/execution_source_dispatch.rs),
[durable scopes](../../control-plane/crates/db/src/repos/execution_source_scopes.rs).
