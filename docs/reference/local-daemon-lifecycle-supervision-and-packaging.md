# Local Daemon Lifecycle, Supervision, and Packaging

This document is the implemented contract for the local Rust control-plane daemon as a macOS product component. It replaces the retired proposal-era daemon lifecycle document as the stable source of truth.

| Field | Value |
|---|---|
| Implementation status | Implemented |
| Implementation readiness | Ready |
| Release packaging readiness | Pending release-host packaging evidence |
| Implementation gate | `./scripts/test-gate.sh proposal-042` |
| Release-host gate | `./scripts/test-gate.sh proposal-042-packaging` |
| Implementation evidence | [Recorded 2026-04-20 gate result](../evidence/042-local-daemon-lifecycle/README.md#implementation-evidence) |
| Release evidence directory | `docs/evidence/042-local-daemon-lifecycle/` |

The gate names retain the historical `proposal-042` and `p042` aliases because the test runner and proof logs use those stable identifiers. They are operational gate names, not active proposal dependencies.

## Scope

The local daemon contract covers:

- typed lifecycle state and failure readback;
- `/health`, `/ready`, GraphQL `daemonStatus`, and GraphQL `daemonStatusChanged`;
- macOS packaged-app and packaged-helper supervision;
- singleton PID locking, crash-loop budget handling, and graceful shutdown;
- packaged-mode path resolution, loopback binding, `daemon.port`, and `build-sha.txt`;
- PostgreSQL profile and owner checks, recovery, and failed-serve mode
- log routing, redaction, retention, diagnostics export, and request-id correlation;
- implementation and release-host proof lanes.

It does not cover:

- multi-host daemon deployment;
- remote orchestration or clustering;
- thin-client UI cutover ownership;
- GraphQL projection read-model ownership beyond daemon lifecycle status;
- production release side effects for workflow release stages.

## Runtime modes

| Mode | Owner | Paths | Restart behavior |
|---|---|---|---|
| `dev` | Developer process | Packaged storage and authentication paths | Manual restart |
| `packaged-app` | Chainworks Forge app using `SMAppService.Agent` | `$HOME/Library/Application Support/Chainworks Forge/` and `$HOME/Library/Logs/Chainworks Forge/` | App-owned supervision |
| `packaged-helper` | Per-user LaunchAgent | Same app-support and log roots as packaged app | launchd `KeepAlive` plus daemon-side crash budget |
| `test` | Test harness | Isolated PostgreSQL profile and temporary roots | Harness-owned |
| `mcp` | MCP stdio transport | Packaged storage and authentication paths | Caller-owned |

Packaged modes chdir to `$HOME` before serving so relative defaults cannot reach back into a source checkout or launcher's working directory. [Execution mode selection](../../control-plane/crates/daemon/src/main.rs) maps dev and stdio transports to packaged execution. The isolated test transport keeps its own paths.

## Lifecycle state

The shared lifecycle shape is owned by `domain::lifecycle` and consumed by the daemon, GraphQL server, MCP server, Swift app, and tests.

| State | Meaning | Liveness |
|---|---|---|
| `not_started` | Process object exists but lifecycle has not entered startup | Not live |
| `starting` | Startup is in progress and status probes are reachable | Live, not ready |
| `ready` | Daemon can serve normal work | Live and ready |
| `degraded` | Daemon is alive but a subsystem is impaired | Live, not ready |
| `restarting` | Restart transition is being observed | Not ready |
| `failed` | Current process hit a terminal daemon-owned failure | Terminal |
| `shutdown` | Graceful shutdown is in progress or complete | Terminal |

`DegradedKind` and `FailureKind` are intentionally separate types. Recoverable degraded conditions cannot accidentally become terminal failure reasons, and terminal failures cannot be reported as degraded warnings.

`DaemonStatus.failure` is populated only when `state == failed`. `DaemonStatus.degraded` is non-empty only when `state == degraded`.

During `starting`, `DaemonStatus.startup_phase` and
`DaemonStatus.startup_phase_started_at` identify the current startup step, such
as `startup_recovery` or `http_full_handoff`. These fields are cleared when the
daemon leaves `starting`.

## Readback surfaces

| Surface | Auth | Starting | Ready | Degraded | Failed |
|---|---|---|---|---|---|
| `GET /health` | Unauthenticated loopback probe | HTTP 200 with status JSON and startup phase | HTTP 200 with status JSON | HTTP 200 with degraded JSON | HTTP 503 with failure JSON |
| `GET /ready` | Unauthenticated loopback probe | HTTP 503 with status JSON | HTTP 200 with status JSON | HTTP 503 with degraded JSON | HTTP 503 with failure JSON |
| GraphQL `daemonStatus` | Operator bearer auth | Available after full server handoff | Typed status | Typed status | Typed status with `failure` |
| GraphQL `daemonStatusChanged` | Operator bearer auth | Available after full server handoff | Pushes every transition | Pushes every transition | Pushes every transition |

The daemon binds a probe listener and writes the endpoint snapshot before
startup recovery enters its longer work. While that probe listener is active it
serves only `/health` and `/ready`; GraphQL, MCP, subscriptions, and work
claims remain unavailable until the full server handoff completes and
`/ready` returns HTTP 200.

Clients that need live lifecycle state use the snapshot-plus-subscribe pattern:

1. Call `daemonStatus` to get the current snapshot.
2. Subscribe to `daemonStatusChanged`.
3. On subscription lag, disconnect, call `daemonStatus` again, then resubscribe.

Subscription frames and snapshot responses carry the same logical `DaemonStatus` shape. A client must not infer daemon lifecycle state from arbitrary request failures.

## Supervision

### PID lock

Packaged modes acquire `daemon.pid` under Application Support before binding HTTP.

| Outcome | Behavior |
|---|---|
| Lock acquired | Rewrite the file with current PID and continue startup. |
| Lock held by live peer | Exit 0. This is a duplicate-healthy singleton outcome, not daemon failure. |
| Lock held but recorded PID is dead | Exit 75. This is supervisor-owned because the daemon cannot bind readback surfaces before the lock succeeds. |

The lock file is both the advisory mutex and the owner-PID record. The implementation uses open-or-create plus non-blocking exclusive flock; it does not use `O_EXCL`, because duplicate and stale-lock branches must be inspectable.

### Crash-loop budget

Packaged modes track crashes in `crash-budget.json`.

Five crashes within 60 seconds put the daemon into failed-serve mode with `FailureKind::CrashLoopBudgetExhausted`. The process stays alive and serves status surfaces instead of exiting into an infinite supervisor respawn loop.

A clean `ready` period of 5 minutes clears the budget. The Swift app also exposes an operator reset flow that terminates the daemon, removes `crash-budget.json`, and re-registers the packaged agent.

### Graceful shutdown

SIGTERM and SIGINT trigger a two-phase shutdown:

1. Emit `shutdown`.
2. Signal in-progress temporary artifact inventory scans to cancel cooperatively (`scanner::request_global_shutdown()`; see [managed-temporary-artifact-inventory.md](managed-temporary-artifact-inventory.md#8-scanner-reliability-and-resource-bounds)).
3. Drain in-flight background work with a 5-second deadline.
4. Gracefully stop HTTP servers with a 5-second deadline.
5. Close the PostgreSQL execution pool.
6. Release the PID lock and execution lease by dropping their guards.

Exit code 0 means clean drain. Exit code 75 means drain timeout.

## Packaged paths and binding

Packaged daemon binaries live next to the Swift app executable:

```text
Chainworks Forge.app/Contents/MacOS/Chainworks Forge
Chainworks Forge.app/Contents/MacOS/chainworks-forge-daemon
```

The Swift app discovers the daemon relative to `Bundle.main`; no absolute source-checkout path is used.

Packaged daemons bind loopback only. If port 4000 is occupied by a non-packaged listener, the daemon falls back to an ephemeral loopback port and writes the selected port to:

```text
$HOME/Library/Application Support/Chainworks Forge/daemon.port
```

The Swift client reads `daemon.port` before connecting and falls back to port 4000 only when the file is absent.

## Retired-provider upgrade and recovery

Stop outgoing dispatch and settle owned processes, continuations and leases through the installed lifecycle controls. Quit the old app, disable managed restart entries and retain a pre-migration settings copy. Keep the host stopped through provider removal and cleanup. Install a matched app, daemon and catalog, and retarget managed launch entries before first restored-app launch. Build the production app with `./scripts/test-gate.sh build Release` and use the packaged signing contract below.

If an old app overwrites migrated settings, stop it, restore the saved copy and let the restored application reapply version-2 cleanup. Remove only files owned by Gemini CLI; Antigravity’s account state under `~/.gemini/` is shared replacement state. This is forward recovery; retired-provider execution support is absent.

## PostgreSQL startup safety

The packaged LaunchAgent starts the signed daemon in `packaged-app` mode.
The [packaging step](../../scripts/review-storage-embed-postgresql.sh) supplies
a relocatable PostgreSQL component in `Contents/Resources/ForgePostgreSQL`.
The [managed service](../../control-plane/crates/daemon/src/review_storage/managed.rs)
verifies the package, embedded tools and signed daemon before enrollment.
The user needs no shell profile, external database server or container runtime.
For manual deployments see [native configuration](review-storage.md#native-configuration-and-credentials).

The service takes an exclusive preparation lock, reserves space, enrolls
a loopback TLS endpoint and checks the owner before opening the execution
lease. The daemon then acquires its PID lock and enforces the P113 quarantine.
The normal service profile lives in `ManagedPostgreSQL/profile.json` under
the app support directory. A missing bound cluster, incorrect profile or
untrusted signing identity holds startup before a listener can serve work.
Keep the original data and protected accounts intact during recovery.

`postgresql-status.json` in the same app support directory records service
health, the last verified physical copy, WAL use, checkpoints and the last
startup refusal. App updates with an unchanged daemon identity verify a
restored copy before continuing. A changed daemon CodeDirectory hash requires
authorized credential rebinding. Unsupported major upgrades hold startup.
The [service proof](../../scripts/review-storage-installation.py) uses a
dedicated signed test shell and a separate temporary keychain. It stops
the test service, moves its original data aside and reopens the verified
copy with the original profile. It then reads the idea through the API
and repeats the command with its original idempotency key. A different
receipt, missing idea or duplicate fails the check.

## Failed-serve mode

Failed-serve mode is the daemon-owned terminal readback state for failures that occur after the daemon can still bind a status listener.

It serves:

- `/health`;
- `/ready`;
- GraphQL `daemonStatus` only;
- MCP JSON-RPC error envelopes for work requests.

Non-status GraphQL requests and work-producing MCP calls are refused with typed protocol envelopes. Failed-serve mode still uses bearer auth for protected status surfaces and resolves bearer tokens through the daemon's live principal source, so revocation and auth-source unavailability are honored while the daemon is in failed-serve mode.

Failure-detail fields (`kind`, `detail`, `backup_path`) are disclosed only to authenticated callers. The `/mcp` JSON-RPC refusal envelope includes the full `failure` payload only when the request carries a valid bearer token; unauthenticated callers receive `state` alone. The catch-all route for unknown paths returns `{ error: "daemon_in_failed_state", state }` without `failure` to avoid disclosing diagnostic detail or filesystem paths to any caller that can reach an arbitrary URL.

## Logs, diagnostics, and request correlation

Packaged mode writes JSON logs under:

```text
$HOME/Library/Logs/Chainworks Forge/daemon.log
```

The log writer applies write-time redaction for bearer tokens, principal tokens, home-rooted absolute paths, and packaged database paths. Retention is bounded by age, count, and total bytes.

Inbound GraphQL, MCP HTTP, `/health`, and `/ready` requests receive a safe `X-Request-ID`. The same request id is available to handlers, log spans, MCP error payloads, and command-journal rows.

The Swift diagnostics bundle can be exported even when the daemon is failed or unavailable. It reads local files, redacts principal tokens, includes build/status/log evidence when present, and avoids network calls during export.

## Proof lanes

### Implementation gate

Use:

```bash
./scripts/test-gate.sh proposal-042
```

This gate runs:

- 126 focused Rust tests across `domain`, `engine`, `graphql-server`, `daemon`, `db`, and `mcp-server`;
- the Swift focused lane for daemon lifecycle client, diagnostics bundle, packaged binary checks, supervisor behavior, and crash-budget reset;
- full Rust workspace regression.

The [recorded 2026-04-20 gate result](../evidence/042-local-daemon-lifecycle/README.md#implementation-evidence) links to the
original passing log.

### Release-host packaging gate

Use on a configured release host only:

```bash
./scripts/test-gate.sh proposal-042-packaging
```

This lane requires `scripts/packaging.env` with release-host credentials and expected Team ID. It verifies:

- Release archive/export;
- embedded daemon binary presence and executable bit;
- `codesign --verify --deep --strict`;
- matching Developer ID Application authority between app and embedded daemon;
- expected Team ID;
- notarization staple;
- Gatekeeper assessment;
- launch-to-Ready from the packaged app.

Each successful release-host run writes a timestamped evidence log under `docs/evidence/042-local-daemon-lifecycle/`.
