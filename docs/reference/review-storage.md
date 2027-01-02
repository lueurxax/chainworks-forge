# PostgreSQL execution, recovery and authorized review search

| Field | Current state |
|---|---|
| Contract | `review_storage_v1` |
| Implementation | Forge manages a local PostgreSQL store for execution and review storage. |
| Review body placement | `postgresql_v1` with scoped objects and PostgreSQL metadata |
| PostgreSQL acceptance | Historical qualification trial records were retired to Git history. Production activation requires a provisioned receipt. |
| Search quality acceptance | The fixed RU/EN corpus checks recall, citations and access. User-facing admission remains a separate decision. |
| Gate | `./scripts/test-gate.sh review-storage` |

A qualification record binds the
tested source tree, signed executable and placement decision (temporary trial
evidence was retired to Git history). Deployment
and activation require separate authorization. An isolated run cannot
enable a working operator service.

## Storage ownership and placement

A managed PostgreSQL store owns the frozen run, command journal, work queue,
approval decisions, session generations, progress, publication and search.
The scoped execution schema at revision 151 includes run carry-forward
reservations, immutable bindings and source fences. Administrative Xcode
recovery uses the execution lease, a pinned owner marker, a journal snapshot
and verified project trust before explicit enrollment.

Historical qualification logs (retired to Git history)
identify each past registration, its result and the limits of the evidence.

Execution has no database selector, SQLite fallback, mirror or in-memory
database. A missing owner stops dispatch. The same rule covers background
work, operator commands, search and cold recovery. Changing the route epoch
fences older review candidates and leaves session ownership unchanged.

## Execution and publication

A command that replaces a waiting run must preserve its required progress revision. The [progress publisher](../../control-plane/crates/db/src/session_store/progress.rs) serializes delivery per run. [Approval](../../control-plane/crates/db/src/session_store/authority/native/grant.rs) and [manual retry](../../control-plane/crates/db/src/session_store/authority/native/manual_retry.rs) recheck the checkpoint against the locked source. A conflicting source or a stale attempt blocks the change. A lost response can be reconciled using the original request identity.

Within an owned AdvanceRun, individual [stage writes](../../control-plane/crates/db/src/session_store/authority/native/transition/stage.rs) update the full record and its P113 guard together in PostgreSQL. They require the live claim, run state, policy and any targeted retry authority. The [manual gate and bare end](../../control-plane/crates/db/src/session_store/authority/native/transition/gate.rs) commit both run images, stage and required progress revision together. An ordinary manual gate includes the approval, exact stage binding and inbox entry in that transaction. The per-run permit covers delivery. The P094 boundary retains its existing artifact linkage. File exports can be retried after commit.

The [control transaction](../../control-plane/crates/db/src/session_store/authority/control.rs) commits the command, dispatch actions and scheduler report on the same PostgreSQL connection. A mutation advances the execution frontier within that transaction. A lost commit response fences the owner until verification. The [operator lookup](../../control-plane/crates/db/src/repos/command_journal/postgres.rs) checks the owner and the committed journal entry before returning the original decision.

For ordinary record outputs, the [acceptance statement](../../control-plane/crates/db/src/repos/workflow_outputs/native.sql) rechecks the input generations, producer, claim, route, candidate lease and hashes. The same PostgreSQL transaction records the terminal execution facts, [completes the exact attempt](../../control-plane/crates/db/src/session_store/authority/finish.rs) and queues its continuation. For each output with an artifact schema, PostgreSQL assigns an artifact ID and stores the ID, run, name and checksum in the authorization graph. The [projector](../../control-plane/crates/db/src/repos/workflow_outputs/native.rs) uses the IDs from that settlement on replay. A duplicate request reuses the accepted generation and IDs.

The [native version reader](../../control-plane/crates/db/src/repos/workflow_outputs/native_read.rs) checks the selected version against the recorded settlement. [Private submission and replay](../../control-plane/crates/db/src/repos/workflow_outputs/submissions/native/sources.rs) check explicit sources and inherited denials against the PostgreSQL graph. The [final confined handoff](../../control-plane/crates/db/src/repos/workflow_outputs/submissions/native/handoff.sql) rechecks the claim and graph before delivery. Other [source releases](../../control-plane/crates/db/src/repos/review_source_access.rs) still check the run and policy against the [PostgreSQL owner](../../control-plane/crates/db/src/repos/review_source_access/owner.sql) and record admissions under the same policy version. Loss of the owner blocks even an Idea-only release.

[InvokeAgent admission](../../control-plane/crates/db/src/session_store/authority/native/enqueue.rs) allocates queue order in PostgreSQL. Replaying a pending item requires the same identity, payload bytes, timestamps and scope. [Selection](../../control-plane/crates/db/src/session_store/authority/queue.rs) checks completion holds before the limit and reads the selected payloads in the same PostgreSQL snapshot as their due times. Provider admission rechecks those identities, ownership and P113 policy. The [policy transaction](../../control-plane/crates/db/src/session_store/authority/commit.sql) pins the frontier token and replaces the decision and release grant together.

For a bound run, [stage lookups](../../control-plane/crates/db/src/repos/stages/postgres.rs) match the full control record against its stage guard. Lists order equal start times by stage execution ID. The review handoff selects the latest matching source in descending order of iteration, attempt, start time and insertion sequence. Quarantine blocks invocation enqueue and selection, scheduler reports and new continuations. [Operator projections](../../control-plane/crates/db/src/repos/projections/operator.rs) read stage summaries, pending approvals and their independent invalidation state from PostgreSQL. An empty result still requires a valid owner.

[Publication reads](../../control-plane/crates/db/src/session_store/authority/publication.rs) check the corresponding native generations, origins, acceptance and objects. Accepted pages, search and principal release prepare under a PostgreSQL snapshot before taking shared admission. They verify the original frontier and live P113 authorization at release. A reader that loses its turn releases the connection before retrying under the original deadline. [Search snapshots](../../control-plane/crates/db/src/review_storage/search/snapshots/postgres.rs) and continuations use the bound store. A cold backup includes the committed queue and publication relations. Restore checks the projections before activation and discards disposable search cursors.

Packaged startup [checks the review route](../../control-plane/crates/db/src/review_storage/routes.rs) before dispatch. Runs start at epoch 1 on `postgresql_v1`. Restart verifies the owner, guards and existing routes. No operator control selects a different database.

The route applies to review history. Eligible output names are `proposal_review_*`, `review_item_decision*`, `review_decision_*`, `review_corpus_bundle_v2`, `score_lift_backlog`, `reviewer_scope_plan`, `proposal_fact_digest`, and `review_item_decisions`. Embedded `review_item_decisions` are extracted as independent immutable fragments, including their selector, decision identity, source hash, and scoped body reference. A containing proposal document keeps its ordinary workflow-output placement. Unrelated documents, approvals, and release receipts keep their existing storage contracts.

Raw review bodies are addressed by access scope and SHA-256, with length and MIME metadata. Equal bytes in different scopes have independent lifetimes. The daemon verifies length and hash up to 64 MiB per body. PostgreSQL stores the accepted bytes. The backup includes the objects required to verify the captured state. Missing required data blocks dispatch until repair or recovery succeeds.

## Session ownership

[Startup](../../control-plane/crates/daemon/src/main.rs) requires an authenticated PostgreSQL profile before acquiring the execution lease or binding an API. The regular daemon and stdio transport use the same execution store. An absent profile, an unavailable owner or an identity mismatch blocks dispatch. Only the isolated fixture profile permits a test owner in an ordinary configuration file.

The [session reader](../../control-plane/crates/db/src/session_store/reader.rs) loads lineages, active generations, usage counters, provider identity and cancellation state on a verified PostgreSQL snapshot. A lost owner blocks even an empty result. [Command views](../../control-plane/crates/db/src/session_store/relational.rs) resolve to the same execution namespace. The [backup](../../control-plane/crates/db/src/session_store/backup.rs) includes the session, queue and policy records required to verify it.

Registration binds the provider to its session generation before prompt
delivery. The source release checks current authorization at handoff.
A lost reply requires reconciliation against the original receipt before
a turn can be delivered or charged again. Recovery reconciles provider
identities and pending cancellation intents before accepting more work.

## AdvanceRun dispatch

The [ordinary claim transaction](../../control-plane/crates/db/src/session_store/authority/native/claim.rs) rechecks the selected attempt, run, stage, cancellation and pending holds. It creates the active agent, source claim and runtime facts with the queue update. An existing preclaim requires a live execution with the same generation. [Session binding](../../control-plane/crates/db/src/repos/artifact_contracts/session.rs) updates both work item generation fields together with the agent and source claim. The escalation ledger still uses the shared writer. Cold restore checks exercise a pending retry in the independent PostgreSQL component.

Before invocation, [input binding](../../control-plane/crates/db/src/session_store/authority/native/pin.rs) locks the running work item and verifies its active claim, stage and input references. Replay of that execution retains its exact generation. A different reviewer pass requires an [immutable assignment](../../control-plane/crates/db/src/repos/review_context/reviewer_assignments/postgres.rs) and a chain of retry authorities. A missing owner or mismatched claim prevents dispatch.

The [broker controller](../../control-plane/crates/db/src/repos/execution_source_scopes/recovery.rs) rotates the PostgreSQL epoch and retires old scope guards together. A directory creation remains pending until preparation consumes the one-use cleanup key and saves the observed layout. A restarted owner can clean up old directories. No receipt recreates a live handle. Detached recovery verifies the outstanding creation and rejects a superseded acknowledgement.

For bound workflows, [confined release](../../control-plane/crates/db/src/repos/review_source_access/confined/postgres.rs) resolves the frozen mission, implicit Idea source, explicit dependencies and inherited policy on the confirmed PostgreSQL frontier. Preflight records no release. Admission locks the current authority and writes one receipt with its original ordering. The observed broker pins the first admitted source graph. The last-byte handoff and private submission repeat their own authorization checks.

After an ordinary native publication, [InvokeAgent](../../control-plane/crates/engine/src/executor.rs) leaves stage settlement and progress to the continuation created in the acceptance transaction. The invocation does not enqueue a second advance. An accepted replay requires the original claim, attempt receipt and exact continuation payload. Other imports still require their own follow-through.

The [orchestrator](../../control-plane/crates/engine/src/orchestrator.rs) resolves the workflow from a verified frozen snapshot for both run-wide and targeted advances, even if neither YAML path is available. If all snapshot fields are absent it can compile a legacy path pair. Only a run-wide advance with no plan uses flat scheduling. An incomplete or inconsistent snapshot fails verification.

The [PostgreSQL dispatcher](../../control-plane/crates/db/src/session_store/authority/advance.rs) owns new continuations. A command stages its continuation in memory until the PostgreSQL transaction commits the command and work together. Ordinary publication inserts its continuation directly in the acceptance transaction. A missing owner stops dispatch. A historical queue entry cannot be claimed as a native continuation.

The [override lookup](../../control-plane/crates/db/src/repos/artifact_contracts/override_lookup.rs) checks the transition target and file export requirement in PostgreSQL. Actual override expiration still rebuilds the affected contract projections. [Steward trigger state](../../control-plane/crates/db/src/repos/steward/postgres.rs) uses the execution store for its pending configuration and completed-run counter. The trigger state is part of the backup. Scheduling the resulting analysis is a separate operation.

The [executor](../../control-plane/crates/engine/src/executor/advance_ownership.rs) starts up to four independent coordinators per claim and keeps at most eight active. It checks both run identities, live owners, pending completion barriers, startup repair and quarantine. Provider admission has its own serialized worker. A slow provider check no longer holds the coordinator lock. A committed continuation wakes the coordinator, and a poll still covers a lost notification.

[Settlement and recovery](../../control-plane/crates/db/src/session_store/authority/advance_lifecycle.rs) match the claimed attempt. A stale completion cannot replace a later claim. Restart and cold verification require one matching PostgreSQL receipt for each completed native continuation. This check covers the item, attempt, run, stage and completion time. [Run lookup](../../control-plane/crates/db/src/repos/runs/postgres.rs) checks the bound PostgreSQL store, run identity, execution frontier, policy guard and frozen plan hashes. The [operator lists and details](../../control-plane/crates/db/src/repos/projections/postgres.rs) read the same store and track live approvals and outstanding summary invalidations. Both paths reject a lost owner.

[Control commands](../../control-plane/crates/db/src/session_store/authority/native.rs) reserve exclusive publication admission before waiting for a PostgreSQL connection. Background progress delivery can wait for a connection before taking admission. Projection delivery checks the shared advisory lock and the durable backup window. A busy snapshot leaves the invalidation and its watermark intact for retry.

[Continuation guards](../../control-plane/crates/db/src/repos/run_continuations.rs)
use the bound owner's read-only snapshot, including the store identity,
execution frontier and quarantine check. This lets approvals and advances
make progress when all ordinary readers are busy. The reservation and source
fence still apply at the write boundary.

## Progress and successful work attempts

Opening [execution storage](../../control-plane/crates/db/src/session_store/execution.rs) verifies the original deployment identity. Provisioning is a separate operator action. Restart cannot create a missing owner.

When a grant completes the current manual gate, [the command](../../control-plane/crates/engine/src/command_handler.rs) returns the run to `running` in the same control commit as the stage, decision and continuation. The [guard](../../control-plane/crates/db/src/repos/runs.rs) checks the attempt, any explicit approval link, cancellation and remaining waits. A post-approval task keeps its existing lifecycle. The next transition can publish ordinary progress without repeating a synchronous checkpoint for an operator who already approved the gate.

[Progress publication](../../control-plane/crates/db/src/session_store/progress.rs) reads the run and its policy guard and commits the per-run revision in one PostgreSQL statement. Startup compares revisions to committed run records in PostgreSQL. The executor checks the latest run after each advance. It skips a second publication only when that advance already confirmed the same run, status, state and completion time. Versioned delivery receipts still require verification.

The replay worker checks the confirmed revision before delivery. Ordinary publications can join a pending batch until the writer takes it. The downstream writer groups invalidations for the PostgreSQL operator projections. Checkpoints wait for projection and file export. A pending checkpoint can only replay the same status, state and completion time. A different state stops delivery with `progress_checkpoint_source_changed` until the original checkpoint can be verified. Before replacing keys, the writer checks each source's final row and byte counts together. An overflow preserves all prior keys and records which source reached its limit. The acknowledgement cursor advances only through the revision the worker delivered.

A lost PostgreSQL connection can interrupt an advance after a committed transition but before scheduling the next stage. The [advance owner](../../control-plane/crates/engine/src/executor/advance_ownership.rs) returns the same queue item to pending with `progress_publication_pending` and the existing retry backoff. On reclaim, the executor republishes the committed cursor before evaluating the next stage. This path excludes authorization failures and missing bindings.

The [queue transaction](../../control-plane/crates/db/src/session_store/completion.rs) records its own terminal receipt. Verification checks the item, attempt, kind, execution identity and completion time. Native AdvanceRun and InvokeAgent have separate receipt validators. A retry after a lost response must match the same identity and namespace.

## Publication and replay

After a durable reservation, the [physical PostgreSQL writer](../../control-plane/crates/db/src/review_storage/publication/rows.rs)
locks the candidate and checks its lease. It groups up to 500 outputs
and 500 decision fragments per statement. A separate query inside the
same transaction verifies the exact row set, metadata and bytes, including
a replay of a previous insert. An extra row or changed data rolls back
that candidate. Preparation and public acceptance remain separate commits.
The server-side regression
covers unexpected data, repeat delivery, cancellation and batch boundaries.

The command writer serves its two highest-priority write queues in turns. While both contain work, the writer executes one internal barrier and one operator command per turn. Each transaction retains its FIFO position within its queue and the writer still waits for commit before releasing a receipt.

The [scheduler](../../control-plane/crates/db/src/repos/scheduler/owner.rs) reads the most recent service time for all candidate runs in one PostgreSQL query. A started invocation records its service time with the queue report for the running claim. Completion of a natively settled attempt uses its immutable receipt as a unique reporting key. Concurrent replays can create a single pressure transition. Coupled command reports commit with the corresponding control changes. [Recovery](../../control-plane/crates/db/src/session_store/authority/recovery/scheduler.rs) verifies contiguous revisions, pressure transitions, queue totals, wait percentiles and receipt ownership.

An idle backup poll uses a reader. If an active backup window exists, the worker takes the writer to enforce the original deadline and reconcile its state. A backup started after an empty poll is visible on the next poll.

The [MCP run list](../../control-plane/crates/mcp-server/src/tools/runs/list.rs) processes up to 16 rows per page. For a principal without a run scope, two pages can complete their authorization checks concurrently. Both finish before the reader returns results in projection order. An explicit run scope keeps the checks serial. Each released diagnostic retains an individual admission. Protected rows require their own source checks.

The versioned workflow-output API uses the following publication sequence.

1. After authorization, the daemon checks a projected receipt against its PostgreSQL owner before returning an identical replay. Reuse of the key for different bytes is an idempotency conflict.
2. The daemon checks the execution claim and the current source policy. For PostgreSQL review outputs it records the private bytes and digest in `publication_drafts` with the submission. A sealed list in the origin binds the placement of each name. Ordinary file objects keep their own verified object references.
3. PostgreSQL reserves a private candidate with a lease, route epoch, expected generation, inputs, explicit absences and output manifest. Preparation verifies and stores the immutable candidate outside the acceptance transaction. This step consumes no public generation. The review body has no local spool or disk fallback.
4. For ordinary records PostgreSQL verifies the claim, source basis, input and destination versions, absences and lease. Acceptance links the private draft to the exact candidate and clears its private bytes. It commits the generation, receipt, terminal facts, completion and continuation together. When a coupled transaction commits its control changes, the PostgreSQL owner checks the exact execution, generation, manifest and body before replacing identical private bytes with a reference. A repaired output with different bytes must retain the original private submission separately.
5. A separate bounded projector applies accepted generations to the search index. Run advancement does not wait for index catch-up.

An ordinary running transition commits invalidations to PostgreSQL. The projection consumer can restart and replay them. Operator checkpoints publish the state required to act on an approval or a terminal Connect result. A transition that ends an operator override keeps a durable request until the override is closed.

A read of a recently accepted PostgreSQL candidate can use its existing lease if the lease covers the entire bounded remote read and cleanup has not claimed it. Older candidates take an explicit durable reader pin. The final source-policy check still runs before delivery.

For an exact local object read, the daemon returns the database connection before opening the file. At most four physical reads can run. When all four slots are busy, a single detached reader can wait within the original two-second deadline shared with file verification. Borrowed preflights still fail immediately at capacity. The reader verifies the actual length and hash, then the release path rechecks the original authorization receipt.

Internal remote-source validation uses a verified memory cache, limited to 256 MiB and 1,024 entries. A transaction cache miss returns `storage_unavailable` and queues prefetch; it never falls back to filesystem or PostgreSQL I/O while holding the writer. The background loader processes at most 16 bodies, four at once, with a two-second batch bound and one-second polling. A backend replacement cancels the previous loader. Public exact reads continue to verify PostgreSQL even when validation bytes are cached.

Legacy contract repair has a durable per-run queue and cursor. It reads and validates original bytes outside the writer, then rechecks route, epoch, source SHA, producer and active pointer before applying the projection. Unavailable runs back off without preventing other runs from progressing; restart retains pending work. The daemon owns and drains the worker at shutdown.

System approval publication first elects a private random approval identity and request time for the exact accepted source basis. The original identity and frontier survive rollback, restart and concurrent calls. The visible approval, linked request and stage/run changes still commit together; a changed source basis conflicts. This prevents a retry from manufacturing a different output under a durable preparation key.

Processing and final completion errors after commit pass through a shared result boundary before error classification in both `run_loop` and `process_next_item` (four call sites). For stage invocations, it verifies the captured current claim and accepted generation/candidate/manifest identity, repeats the proof inside the registered completion writer, and uses the existing completion CAS. The original receipt, generation and provider execution are preserved; an already completed attempt is an idempotent no-op. Stale, superseded, unaccepted and changed-source attempts retain their guards. A bookkeeping error after the initial strict proof of acceptance produces `accepted_output_completion_pending` and defers completion to the existing terminal sweep. An unfinished work item remains `running`; recovery completes the original attempt and enqueues its canonical advance once. Reconciliation verifies PostgreSQL metadata.

Before acceptance, an ordinary read-only Forge API invocation can resume its own durable draft without dispatching the provider again. It retains the execution, original idempotency key, bytes and prepared candidate. Current delivery, claim, frozen task/input basis, submission origin and source authority are checked before and after the body read outside the writer. An incomplete or corrupt current draft fails closed. Automatic retry of typed storage-unavailable and queued-writer deadlines requires the captured and current ordinary read-only invocation to match. Write-enabled, P114 and host-owned invocations instead enter the existing durable failure path with `restore_requires_provider_reconciliation`, including when the draft was never inserted. The exception is a primary dispatch whose [source access check](review-context.md) got no answer: nothing was sent, so there is nothing to reconcile and the attempt is requeued. They cannot be automatically reclaimed after restart. Accepted-result reconciliation still runs first.

Review-body preparation occurs outside `DbWriter`. A PostgreSQL outage cannot invalidate an already accepted receipt. Missing accepted data returns `accepted_data_missing`; hash disagreement returns `integrity_mismatch`. `storage_unavailable` is retryable. Route changes and expired candidates have explicit `review_storage_route_changed` and `review_storage_candidate_expired` codes. MCP error envelopes include a safe request ID rather than raw SQL, connection settings, or document bodies.

Startup schedules readback rebuilds asynchronously. Each work queue runs one full rebuild at a time, before submitting the per-run group of six projection writes. Shutdown joins every registered rebuild. A frozen cursor remains frozen until the existing repair procedure clears it.

## Accepted list and authorized search

The [history reader](../../control-plane/crates/db/src/repos/review_source_access/local_generation.rs)
batches immutable generation metadata within a single authorization walk.
It verifies every hash and source policy before release. Historical work tests
(retired to Git history)
measured queries and tuple reads with refreshed planner statistics and
unrelated history. It checks that a denial can hide an earlier integrity
error across a batch boundary.

`review_history.list.v1` and GraphQL `reviewHistoryList` return the mandatory accepted-item list independently of optional text-search admission. The [PostgreSQL page query](../../control-plane/crates/db/src/review_storage/accepted_list/page.sql) selects memberships by run, scope, pass, proposal generation and status. It joins each membership to the exact canonical item revision. A repeatable snapshot covers the recipient, source graph, revision bytes and cursor, with a final policy and frontier check before commit. Missing ownership, a stale policy or inconsistent revision prevents release. The isolated pre-normalization control still verifies historical inline bytes against the original plan and decisions. Only canonical accepted review scope plans and decisions populate it; raw review JSON cannot manufacture accepted items. Every item inherits the current intersection of its source permissions. Opaque page tokens recheck policy before release.

`review_history.search.v1` searches accepted review versions and extracted decision fragments. Prepared or abandoned candidates are excluded. The shared implementation backs MCP and the read-only GraphQL `reviewHistorySearch` query.

The authenticated recipient and source policy are checked before body loading, text matching, ranking, snippets, or counts. A segment with several source references requires access to every source. A final release check also covers zero-hit responses. Callers cannot turn hidden sources into an existence or count probe.

[Principal release](../../control-plane/crates/db/src/repos/review_source_access/principal_release.rs) validates the exact original authorization receipt when supplied and commits the read to `principal_release_admissions` before delivery. Only the PostgreSQL execution store retains these audit rows. They participate in backup and restore, and confer no provider authority. Provider and confined execution handoffs still use the control writer. The global checks on Idea origins remain mandatory.

Human-file lists, details and components retain the original source receipt from their read snapshot and admit release after that snapshot closes. A list admits its deduplicated source union, including an empty result. Inline text and binary streams recheck that original receipt after content verification and before metadata or bytes escape; replacing an allowing policy invalidates an already open reader. Native HTTP downloads also recheck the complete live principal before sending content headers. Freshly authorized reads can reopen the same immutable version.

Requests contain `run_id`, `query`, `language`, `limit`, and optional `review_pass_id` and `cursor`. The maximum query length is 4,096 bytes and the page size is 1–100. `language` accepts `ru`, `en`, and `auto`. PostgreSQL uses a GIN-backed `simple` text-search vector and `plainto_tsquery`. This is lexical search. Only the frozen comparison uses FTS5.

The snapshot generation is the authorized corpus frontier, so a denied-only publication does not change hit metadata. Results contain the run, review pass, item identity/revision, producing and snapshot generations, exact source references, rank, a snippet of up to 320 characters, and a `chainworks://runs/.../workflow-outputs/...` URI. The page carries authorized `total`, opaque `position`, `coverage` (`complete` or `lagging`), and an optional next cursor.

Public search checks the current executed search-admission proof before querying. [Route selection and preflight](../../control-plane/crates/db/src/review_storage/search/snapshots.rs) attempt a confirmed read. If a control commit is pending or crosses a transient read failure, they can read once under shared publication admission within the original timeout. A denial or a mismatch at a stable frontier still fails. Bound searches enumerate output versions and decision membership in one PostgreSQL statement. After retaining the corpus, the [release check](../../control-plane/crates/db/src/review_storage/search/snapshots/postgres.rs) takes shared admission with respect to control changes. The [source graph](../../control-plane/crates/db/src/repos/review_source_access/search_postgres.rs) checks the operator or execution, inherited rules, frozen inputs, producer admissions, file mirrors and Idea identity in the PostgreSQL transaction. The final [PostgreSQL check](../../control-plane/crates/db/src/review_storage/search/snapshots/admit.sql) requires the same confirmed frontier, original policy bytes, run, Idea, route epoch, referenced generations and hashes, and the enabled search revision for public requests. It holds the policy and route through commit.

Source and executable hashing runs in a blocking verifier with one global work permit and a two-second caller deadline. The physical job retains its permit after caller cancellation or timeout, so requests cannot build an unbounded verifier queue or block Tokio workers; overload is retryable. Disabling search invalidates issuance and replay. The isolated test exception requires both `MODE=test` and an installed fixture backend; caller flags cannot grant it.

Cursors live for ten minutes and bind the recipient, request, index version, policy version, and frozen applied corpus. They reauthorize sources before returning another page. Expiry, changed request/recipient, or policy replacement yields `search_snapshot_expired`; later index progress does not silently change a cached result set.

Search stores each frozen corpus once and reuses compact continuations without extending its original expiry. Per recipient it permits 128 live snapshots and 8 MiB; per database, 2,048 and 64 MiB. Ranking work is bounded at 8 MiB and concurrency is limited; exhaustion returns retryable `search_overloaded`. Policy races in MCP and GraphQL return `search_snapshot_expired`.

The [search projector](../../control-plane/crates/db/src/review_storage/search/owner.rs) reads the pending PostgreSQL stream for the bound store. It verifies [accepted versions, fragments and source hashes](../../control-plane/crates/db/src/review_storage/search/owner_segments.rs) before indexing. Under the stream lock it rechecks the candidate and the active route epoch. The index entries, applied generation, event receipt and contiguous cursor commit in one PostgreSQL transaction. A later event cannot close an earlier gap.

The stream retains its database identity from the original binding. Startup runs the projector independently of workflow advancement. Shutdown signals it through the daemon's watch channel. Materializing search results still requires the live P113 release checks.

Storage correctness, authorization, projection recovery, and load proof are distinct from user-facing search quality. A fixed corpus of 12 source-verified [review-context findings](review-context.md) has a native bilingual comparison with 12 English and 12 Russian questions, top-three retrieval, exact citations, mandatory IDs, Cyrillic preservation and source revocation checks. The final source-bound gate records the measured result. User-facing search admission remains a separate explicit decision; passing a retrieval study does not enable it.

At final list release, a serialization abort while locking the confirmed frontier and policy permits one fresh read inside the original deadline. The [list transaction](../../control-plane/crates/db/src/review_storage/accepted_list/postgres.rs) compares the original page, cursor, authority, sources and lookahead before locking again. It never retries a commit or authorization failure.

## Routes, backup, and recovery

The [PostgreSQL recovery component](../../control-plane/crates/db/src/review_storage/recovery/cold.rs) restores a sealed execution namespace and required objects to a provisioned PostgreSQL database. The operator supplies the trusted deployment identity and recovery point separately from the archive. Neither an archive path nor the contents of a backup can select the database, set the owner or replace a retained receipt.

The offline [execution-admin command](../../control-plane/crates/daemon/src/main.rs) requires an existing principal table, an authenticated global operator with `ReviewStorageManage`, and the exclusive PostgreSQL owner lease. The [administrative operations](../../control-plane/crates/daemon/src/review_storage.rs) run before serving API requests.

| Action | Use |
|---|---|
| `provision` | Initialize a fresh execution namespace in a prepared database without a bound recovery point. |
| `receipt` | Retrieve the current verified recovery point for independent retention. |
| `seal <directory>` | Write and verify a recovery archive and return its recovery point. |
| `recover <directory>` | Restore using the independently protected owner, seal and current recovery witness. |
| `repair <backup-id>` | Repair missing accepted material using the expected last verified backup and archives while the execution journal survives. Gaps block completion. |

During [capture](../../control-plane/crates/db/src/review_storage/recovery/cold.rs), the backup role pins the execution snapshot. A page contains up to 16 candidates and up to 1 MiB of declared bodies and manifests. A larger candidate travels alone. Each candidate retains independent identity, length, digest and completeness checks. Temporary restore verification checks the execution image. The object copy verifies the referenced files independently. The operator must retain the archive, the protected recovery point and the means to authenticate on the destination.

The [archive worker](../../control-plane/crates/db/src/review_storage/recovery/archive.rs) discovers outstanding PostgreSQL events from their current placement and acceptance. Verified pointers and retry times are scoped to the store and event in `review_storage_event_archives`. An event must match the run, generation, candidate and both recorded hashes. The worker seals the verified manifest independently before recording the pointer. The bound store has no local archive queue.

The [continuous archive](../../control-plane/crates/db/src/review_storage/recovery/cold/continuous.rs) records the current and pending recovery points in PostgreSQL. Publication compares against the previous seal and verifies the new state before advancing the journal. Restart reconciles an interrupted append against that journal. A directory entry on its own cannot advance the trusted point. Loss of a current recovery point beyond the 60-second budget stops normal execution.

An operator backup uses a durable freeze with a 60-second deadline and requires at least 10 GiB of free space. Existing windows resume under the original deadline. Failure, cancellation or timeout leaves the previous verified recovery point intact. Promotion requires verification of the captured data and references.

[Projection delivery](../../control-plane/crates/db/src/session_store/authority/native.rs) respects the snapshot pin and the durable backup window through verification. The [restore fence](../../control-plane/crates/db/src/review_storage/lifecycle_restore.rs) prevents publication against incomplete history. An interrupted repair retains the hold until the verified frontier, current policy and candidate inventory agree.

A detached restore verifies the schema revision, namespace and recovery witness before accepting state. It verifies the execution snapshot and required objects, retains the acceptance identities, and rebuilds machine-specific archive pointers on the destination. Repeating an earlier restore cannot overwrite an owner that has since advanced. The focused recovery checks describe the original detached tests (temporary native acceptance records were retired to Git history).

The restartable lifecycle worker resumes cleanup and unfinished backup windows under their original deadline. MCP controls can cancel an identified pending backup, archive an accepted event or repair missing accepted data at the expected recovery point. This repair requires surviving PostgreSQL acceptance and authorization records. Gaps hold dependent routes. The service rechecks live policy, including later revocations, before release.

Cleanup is restartable and scope-qualified. Per-candidate OS ownership spans physical deletion and finalization; process death releases ownership. Retrying the original key after completed cleanup can rematerialize only the same private candidate and request bytes, while a stale finisher cannot remove its replacement. It can retire expired, unaccepted candidates only after checking route state, live readers, and backup barriers. Shared bodies stay live while another candidate references them. Accepted history is retained; no automatic accepted-history retention policy is implied.

## Native configuration and credentials

The [bundled service](local-daemon-lifecycle-supervision-and-packaging.md#postgresql-startup-safety)
creates its profile before handing off to the execution owner. Its
[installer](../../control-plane/crates/daemon/src/review_storage/managed.rs)
authenticates the signed component, runs `initdb` on a private staging
directory and provisions the catalog and restricted roles. It disables
the one-time administrator login before opening the service. A protected
Keychain journal binds the owner, PostgreSQL system identifier, configuration
and component version. The service completes interrupted enrollment under
an exclusive lock. It refuses to create an empty replacement for an
existing binding. Enrollment does not activate placement or search.

A stopped physical backup contains PGDATA and the owner's entire execution
directory. This includes both accepted objects and the continuous archive.
A copy with just the objects can pass an object check and still fail
when the daemon opens the PostgreSQL-bound archive head. The service
opens the copied cluster, verifies the owner and inspects the execution
image. For an established store it also verifies the cold recovery point.
The initial snapshot precedes the first continuous checkpoint. Keychain
holds digests for both trees. A changed or missing copy blocks startup.
The daemon leaves the original store intact.

Manual deployments can supply a profile through `CHAINWORKS_REVIEW_STORAGE_CONFIG`.
The managed LaunchAgent rejects profile overrides. The profile must be a regular
file owned by the daemon user, at most 8 KiB and protected against group and
world writes. Its final path component cannot be a symlink. Unknown fields,
including `enabled`, passwords and DSNs, cause rejection.

```json
{
  "contract_version": "review_storage_v1",
  "fixture": false,
  "host": "127.0.0.1",
  "port": 5432,
  "database": "review_storage",
  "username": "review_storage_runtime"
}
```

The packaged configuration requires the runtime identity, a nonzero port and a literal loopback IP (`127.0.0.1` or `::1`). A missing configuration blocks execution. Passing profile checks alone grants no production admission.

The runtime checks native macOS code signing before Keychain access: identifier `chainworks-forge-daemon`, team `R859U8DTY9`, a valid Apple-anchored signature, hardened runtime, no active debugger, and no debug or permissive runtime entitlements accepted by the loader. An ad-hoc/debug candidate is not a credential proof.

The runtime uses two generic-password items under Keychain service `com.chainworks.forge.review-storage`.

| Account | Protected data |
|---|---|
| `review_storage_runtime` | Non-empty UTF-8 runtime password, at most 4,096 bytes |
| `review_storage_runtime_connection` | The connection-binding JSON below |

Both items require descriptor `Chainworks Forge review-storage runtime`, an exact trusted signed-daemon reader ACL, and an equally restricted ACL owner. A broad reader or same-user unrestricted ACL owner is rejected. The loader compares complete native ACL subjects. Owner, decrypt and change-ACL rights require the fixed product signature and the exact running image CodeDirectory hash (CDHash). An identically signed byte-for-byte copy can use the same permission; another program with the same team, identifier and pathname cannot. The informational requirement URI is stable and grants no path-based permission. The native requirement constructor is resolved dynamically from Security.framework; an unavailable API fails closed. Normal Keychain PartitionID entries must contain only the product team, while the independent exact-image owner/read/change-ACL requirement remains mandatory. A broad, mixed or malformed partition is rejected. A changed executable CDHash requires provisioning matching item ACLs before enrollment. The repository does not ship a general production credential rotation command; a generic `security ... -T` recipe is insufficient for this owner ACL.

```json
{
  "contract_version": "review_storage_v1",
  "host": "127.0.0.1",
  "port": 5432,
  "database": "review_storage",
  "username": "review_storage_runtime",
  "execution_store_id": "<deployment UUID>",
  "tls_root_certificate_pem": "-----BEGIN CERTIFICATE-----\n...\n-----END CERTIFICATE-----"
}
```

Replace the UUID and certificate placeholders with the values provisioned for this deployment. Both protected connection bindings require the same non-nil `execution_store_id`. For cold recovery the runtime binding also needs `recovery_point` from independent custody. Its owner must match the store. Keep both fields out of the ordinary JSON file. The binding is limited to 64 KiB, with a PEM root of at most 32 KiB. It is non-secret but integrity-protected by Keychain. Every endpoint field must match the ordinary configuration before a password is loaded. The client forces `VerifyFull` with the protected PEM; the server certificate must validate for the literal loopback IP. SQLx also retains its compiled WebPKI anchors, so the supplied root is not represented as a replacement for every compiled trust anchor. Old password-only provisioning and plaintext or mismatched endpoints fail closed.

The password is passed directly to native database options, never to workflow snapshots, environment variables, argv, or provider launch specifications. Both ACP capability probes and executions start with a closed environment allowlist. Explicit `PG*`, review-storage, and database credential injection is rejected; inherited service variables are excluded. Normal backend initialization also refuses ambient `PG*` defaults and does not load `pgpass`.

### Schema and role preparation

Schema preparation is an administrative operation. `db::review_storage::initialize_backend(&PgPool)` installs the execution catalog, command views, scheduler and publication functions, archive relations and search schema. Normal production initialization calls the read-only `verify_backend` path. The restricted role cannot install the schema.

The execution schema is at revision 151. [Immutable approval presentations](immutable-human-approval-presentations.md) raised it from 150. The daemon accepts only its own revision and refuses any other store with `incompatible_execution_schema`. The refusal changes no data.

Forge has no automatic upgrade for an existing managed installation. A store at revision 150 stays refused until an administrator applies the schema again. Stop the daemon first and keep a [physical backup](#native-configuration-and-credentials) of the PostgreSQL data and the whole execution directory. Then run two parts in one transaction, as `review_storage_migration` with `search_path` set to `public`:

1. [`authority/schema.sql`](../../control-plane/crates/db/src/session_store/authority/schema.sql), which adds the indexes for saved material. Its statements skip objects that already exist.
2. The output of the `execution-schema` program, which replaces the command views, functions, triggers and grants and sets the new revision. From `control-plane/`, `../scripts/cargo-managed run --quiet --locked -p db --bin execution-schema` prints it. The program only prints SQL. It takes no connection and no credentials, and its output does not contain the indexes of part 1.

No gate runs this upgrade from 150 to 151. Try it on a copy of the database first.

These steps need a login that can take the migration role. The PostgreSQL that the app installs for itself has none after setup: `postgres` cannot log in, the migration role has no password, and `pg_hba.conf` admits only the runtime and backup roles. The daemon also refuses to start when that file was changed. So Forge has no supported way to upgrade an app-managed store at revision 150. The store stays in place and is not used.

The runtime identity is fixed to `review_storage_runtime`. It must have no superuser, role/database creation, replication, or bypass-RLS attributes; no role memberships; no create privilege in application schemas; and no table/column access to unrelated application relations. The [role allowlist](../../control-plane/crates/db/src/review_storage/backend.rs) includes both `public.principal_release_admissions` and `public.steward_runtime_state`. Existing test installations require the administrative schema and grant update before startup. The loader verifies these restrictions rather than accepting a privileged login under a different name.

`review_storage_migration` and `review_storage_backup` are separate administrative identities. The schema/role provisioning helpers and three-role privilege checks live in `db::review_storage::backend`. Runtime initialization creates no schema and loads no migration password.

Explicit backup operations use a separate native loader and a short-lived `review_storage_backup` SQLx pool. Provision Keychain accounts `review_storage_backup` (password) and `review_storage_backup_connection` (the same protected connection JSON shape, with the backup username), both under service `com.chainworks.forge.review-storage` and descriptor `Chainworks Forge review-storage backup`, with the signed daemon reader/owner ACL. The loader requires TLS `VerifyFull` and verifies the backup role can read the immutable history tables and cannot mutate them. Missing backup provisioning rejects the backup operation; production never falls back to the runtime pool. No password is written to a temporary file or passed to a subprocess. Unverified fixture pools retain an explicitly separate test path.

### Isolated fixtures and credential proof

`MODE=test` requires a single isolated profile at `CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG`. Supply `contract_version` set to `review_storage_v1`, `fixture` set to `true`, a non-nil `fixture_owner` UUID, a literal loopback IP, a nonzero port, database `review_storage` and username `postgres`. If provided, `fixture_receipt` must belong to this owner. The harness must prepare the schema. This path cannot qualify production access. Supplying both configuration paths is invalid.

The current candidate executable implements `--review-storage-credential-probe`. It returns safe JSON observations. A valid positive path checks the real runtime item's ACL metadata without reading its password, creates a disposable synthetic Keychain item, verifies signed-self access and denial to an ad-hoc provider identity, attempts a provider-side PostgreSQL connection without a password using the protected binding, and verifies self access still works afterward. Missing storage, a locked Keychain, or a failed network connection is not counted as authentication denial.

A development candidate can be built and inspected through the managed Cargo policy:

```bash
source scripts/cargo-cache-env.sh
./scripts/cargo-managed build --manifest-path control-plane/Cargo.toml -p daemon --bin control-plane
"$CARGO_TARGET_DIR/debug/control-plane" --review-storage-credential-probe
```

The ordinary development build is unsigned/ad-hoc and must report ineligible. This command does not sign, install, or enable a production helper.

The narrow `--review-storage-provider-keychain-probe` and `--review-storage-provider-connection-probe` flags are internal child-probe interfaces. They return booleans/static codes, never credential bytes. They are not provisioning commands or caller-supplied admission attestations.

## Background normalization

The [current worker](../../control-plane/crates/db/src/review_storage/local_normalization.rs) alternates between accepted-list and reviewer assignment records on the execution PostgreSQL pool. It checks quarantine before each step and finishes when both cursors converge. Unverifiable originals remain intact. A storage error defers the next attempt. An outage blocks a retry that needs to read an assignment.

## PostgreSQL normalization

The [runner](../../scripts/review-storage-gate.py) records the current
PostgreSQL accepted-list, assignment, generation and lifecycle tests in
`normalization-measurements.json`. Replay checks test counts and log digests.
It uses the registered native corpus, including 12 accepted occurrences and
15 original sources. Public readback checks their identities before and after
recovery. Assignment retry retains its original lineage and performs a fresh
access check. Changing the placement epoch fences older unpublished candidates
without changing database engines.

Previous trial results (retired to Git history)
retain their original scope. The current gate requires no legacy database,
SQLite importer, comparison checkout or calibration program.

## Operator surfaces and admission

| Surface | Operation |
|---|---|
| MCP `review_history.list.v1`, GraphQL `reviewHistoryList` | Indexed source-authorized accepted-item list |
| MCP `review_history.search.v1` | Source-authorized accepted-history search |
| MCP `review_storage.get.v1` | Source-authorized route and recovery readback |
| GraphQL `reviewHistorySearch`, `reviewStorage` | Read-only equivalents for operator readers |
| MCP `review_storage.backup.v1` | Resume/create verified backup at a daemon-owned destination; no caller path |
| MCP `review_storage.backup.cancel.v1` | Cancel a pending window by `backup_id` |
| MCP `review_storage.archive.v1` | Archive an accepted `event_id` to daemon-owned storage |
| MCP `review_storage.restore.v1` | Restore `expected_backup_id`; gaps return `hold` and exact missing generations |
| MCP `review_storage.admission.get.v1` | Read current revision and effective admission |
| MCP `review_storage.admission.attest.v1` | Execute the fixed native gate with `expected_revision` and operating budgets |
| MCP `review_storage.admission.disable.v1` | Revision-fenced closure of new PostgreSQL enrollment |

Management operations require a global operator with `ReviewStorageManage`; a run-scoped operator or provider principal cannot perform them. Read/search still require the appropriate capability, run access, and source policy. There are no matching GraphQL management mutations or new dedicated macOS management screens.

`admission.attest.v1` runs the server-owned gate against the current executable and source tree. It does not accept a caller success flag or evidence path. Enablement requires a verified native backend, unchanged compiled/current source fingerprint, exact binary hash, matching registered budgets, passed behavior/load/recovery, and a positive credential-boundary result. A stale stored success is ineffective. The gate currently requires the matching source checkout; an unavailable or different checkout cannot be treated as proof for a packaged binary.

Disabling production admission stops new work. Recover from physical loss with the sealed PostgreSQL archive and its protected recovery point. A downgrade cannot read this format safely.

## Recovery and worker ownership

Repair checks every accepted candidate and its required ancestors against the surviving PostgreSQL journal. A missing ancestor holds dependent generations. An empty search result or an incomplete candidate set cannot release the route.

Replacing an expired private preparation retains its old physical materialization
in a durable cleanup mark. Current and shared bodies remain protected. Cleanup
must serialize with physically active producers so a late local installation or
PostgreSQL commit cannot recreate an already retired preparation.

Both HTTP shutdown and stdio EOF join the initializer and current storage workers,
including the continuous archive, lifecycle backup, repair, projection, prefetch and PostgreSQL normalization workers.
Only after those owners finish does the daemon complete the writer drain. A
storage worker that misses the shutdown deadline produces `EX_TEMPFAIL` (75),
retaining the previous verified backup and the interrupted window's identity and
deadline for restart. It does not publish a clean shutdown.

## Verification and admission

Run the semantic gate through the repository entry point:

```bash
./scripts/test-gate.sh review-storage
```

The safe `--review-storage-build-identity` query returns the compiled review-storage source
fingerprint and exact executable SHA-256 before database or credential startup.
The gate checks that identity for a supplied signed candidate before qualification
and repeats the artifact binding afterward. A trusted signature alone does not
establish correspondence to the current source checkout.

The server-owned admission path selects `provisioned-read-only` credential
verification. It reads the normal runtime/backup bindings, validates their ACLs,
endpoint/CA and effective role privileges, and tests provider denial without
creating, replacing or deleting the operator's four Keychain entries. Standalone
isolated qualification retains its owned temporary credential and negative-control
fixtures. Missing, mixed or invalid provisioning holds admission.
Both bound database roles must independently reject the unsigned provider's
passwordless connection with an explicit PostgreSQL authentication denial. A
network failure or a successful connection for either role cannot qualify.

The production attestation owns its full gate job through caller cancellation,
timeout and daemon shutdown. Its operator wrapper drains the registered native
sessions and only its uniquely labelled test containers. An unconfirmed physical
cleanup returns `review_storage_attestation_cleanup_unconfirmed` and retains a
fence against another attempt, including after restart. Cancellation cannot turn
an incomplete job into an accepted proof.

The gate preserves an already trusted supplied executable byte-for-byte. It may sign a newly built local candidate before recording its hash. Temporary normally discoverable Keychain items are created only when all four fixed accounts are absent, without changing the default Keychain or search list, and only the owned items are removed afterward. A strict synthetic identity test checks same-identifier replacement with a different CDHash as well as a byte-identical copy. These qualification helpers do not overwrite existing operator credentials.

The gate requires the native [execution source-isolation proof](execution-source-isolation.md),
including signed bridge and restart checks. It validates the
[rollout declaration](../../control-plane/contracts/rollout/review-storage/rollout-contract.json),
checks the dependency graph and exercises storage, publication, lifecycle,
API, credential, installation and recovery paths. The [coverage rules](#postgresql-qualification-under-v6)
distinguish observer limitations from missing or inconsistent proof.

Attestation currently supports exactly the live lifecycle limits below. Different budgets are rejected with `operating_budget_exceeded`; the service does not attest limits it cannot enforce.

The [operating budget](../../scripts/review_storage_pg/trial-budgets.json) requires
RPO 60 seconds, RTO 120 seconds, a backup pause of at most 60 seconds,
10 GiB of free space and no new paid services.

### PostgreSQL qualification under v6

The [measurement gate](test-gates.md#review-storage) binds the declaration,
source, retained binary, host, workload peer, corpus, image, budgets and
[frozen PostgreSQL reference](../../control-plane/crates/engine/src/review_storage_activation/postgresql-reference-v1.json).
It collects 20 new windows. Each gets a disposable PostgreSQL cluster.
The collector reads the server identifier before and after measurement and
verifies the matching owner after shutdown. Replay requires distinct cluster
identities, the same accepted seed, 4,400 verified publications, a full
runtime log and committed effects for every request. It checks installation
and both outage cases separately from latency.

The [gate](../../scripts/review-storage-gate.py) records behavior after
isolation. Recovery requires public cold startup and both outage cases.

The [P113 source bridge](../../control-plane/crates/acp/src/source_confinement/runtime.rs)
streams the full executable into the same SHA-256 implementation as the
archive verifier. It retains the original descriptor through the identity
check and rejects growth or truncation. The paired measurement
compares both digests on the same signed file.

The [verifier](../../scripts/review-storage-v6.py) computes all 16 comparisons
from raw windows. The eight effect limits are inclusive. Relative reply
overruns are diagnostic. Each window must pass the absolute latency limits.
Each profile includes ten windows with twenty waves per window.
The ten-run profile precedes the single-run profile. Each wave includes a
retry and an approval. For each command and profile the verifier takes
the 190th and 198th sorted observations out of 200 for p95 and p99.
A retry must reach a new pending approval. An approval must complete its run.
The observer checks for each effect every 25 ms and reconciles its request,
attempt, journal entry and receipt against one durable transition.

Each window requires separate retry and approval response p95 values below
2,000 ms. List, queue and write-lock p95 values must each stay below 500 ms.
At ten runs each fresh-publication p95 must be strictly below 439 ms.
The registered reference remains unchanged after a candidate run.

The [load peer](../../control-plane/crates/acp/examples/review_storage_peer.rs)
is a managed Cargo example. The gate retains one copy with its digest in
`trial.json`. All 20 windows pin that executable through the source broker.
The ten-run profile uses ten Codex, eight Claude and two Antigravity roles.
The single run uses one Codex and one Claude role. Each process runs the
local peer under the corresponding source policy. The peer receives only the current role's outputs and controls. The relay
checks its private bootstrap, task and process identity, staged receipt,
repeat and terminal event. Replay matches the peer process IDs to the
registered code identity in every P window. The [Python peer](../../scripts/review_storage_pg/peer.py)
remains in its other fixtures with the interpreter dependency checks.
Changes to the load fixture require a fresh registration.

The collector requests daemon process tree CPU, RSS and process count over
a private socket from a parent outside the observed command. The registered
sampling interval is 0.5 seconds in both profiles. The collector waits
for the sample before requesting the list. This keeps the host resource
helper separate from the observed daemon and its descendants.

The [list reader](../../control-plane/crates/mcp-server/src/tools/runs/list.rs)
retains the input order and P113 checks. It can check up to six unscoped
rows concurrently. Restricted scopes keep serial checks. The list sampler
runs through publication after the last command effect. Each P window
records request and page timings in `list-intervals.json`. Overlapping
checks contribute their elapsed critical path to response time.

For `runs.list` and the runs resource, [continuation readback](../../control-plane/crates/engine/src/run_carry_forward/readback.rs)
filters the page by run scope before querying either direction of a link.
It reads up to 64 keys per query in one read-only owner snapshot, checks
visibility of both endpoints and attaches the same compact fields as the
detail request in the original row order. The snapshot requires a matching
store, digest, revision and confirmed frontier, synchronous commit, a primary
server and a clear quarantine check.

After measurement, the [shutdown exercise](../../scripts/review-storage-shutdown.py)
waits for two in-flight tasks per run and complete receipts for prior
advances. It checks rejection before acceptance, observes the stopped
owner, restarts the daemon, waits for completion and checks PostgreSQL
again after exit. The new attempts must match the pending work. Missing
evidence, unresolved work, duplicate effects and lost work each block
admission. The snapshots and request witness are in `shutdown.json`.

Each PostgreSQL window retains `operator-intervals.json`. The client and
daemon use Darwin uptime. Per-request hashes identify HTTP phases and
journal hashes identify transaction phases. The verified command links
those hashes. Request transport includes client preparation and HTTP parsing
up to the first middleware timestamp. Response transport includes transmission
and client decoding after the server constructs the reply. Bearer resolution
is measured directly. Tool dispatch includes its capability checks. Engine
guards, journal preparation, the command, queue, transaction and COMMIT
are separately timed. The end-to-end effect measurement includes observation
of the durable result. It can overlap the response interval.

The gate checks the operator recording first, then replays it with the
packaged probes, service outage, restarts and every P window. The
`observation` directory retains compressed filesystem and process events
with path hashes. Child lifetimes are matched against independent peer
starts. A SQLite dependency or observed call holds qualification with
`sqlite_execution_dependency`. A missing signature, changed recording,
conflicting exit status, absent peer witness or incomplete recovery blocks
qualification independently. Only the [listed coverage gaps](../../scripts/review-storage-coverage-gaps.json)
are diagnostic. Python replay and Rust activation check that a gap is
reported with `trace_complete=false` and `execution_trace_incomplete`.

When available, the [observer](../../scripts/review-storage-observation.py)
starts `estrace` before the command. A private FIFO feeds an in-memory
normalizer. Each `<scope>.es.gz` holds kernel and per-event-type sequence
numbers, Mach timestamps and process generations. A sidecar binds the
declaration, source, executable, code identity, recording hash and launch.
The collector discards environment, arguments and raw paths. If the
recorder is unavailable at preflight, the gate records this explicitly and
launches the command once. No fabricated file stream or event time is used.

Timed windows subscribe to process events, open, close,
create, access, stat, mmap, rename, unlink, truncate, clone, copyfile,
link and exchangedata. They omit lookup, getattrlist, readlink, readdir
and individual write events. Replay checks the exact subscription and
records `timed_file_events_limited`. Those omitted events remain enabled
for the operator, installation, outage and denial control. The change
reduces observer work during load. A difference in elapsed time from a
previous build cannot be attributed to the database alone.

[Window supervisors](../../scripts/review-storage-window.py) serialize
workloads. After daemon exit and a sealed completion marker, one
older recording can finish delivery while the next workload runs.
The gate waits for all recordings before deciding placement.
Sidecars separate process exit, last kernel event, last delivery,
compression and close, and hash verification. The sum of overlapping
delivery times can exceed the wall time. The deadline for a complete
attestation remains five hours.

When an independent `<scope>.calls.gz` stream is supplied, the verifier
requires a valid signature and a matching recording. File events alone
cannot rule out memory or pre-VFS calls. The gate reports this limitation.
The denial control exercises the verifier without linking or loading SQLite.

Registered qualification results (historical trial logs retired to Git history)
distinguish isolated qualification from production enablement. The attestation
owner replays a successful provisioned receipt before release. The service
checks revision, hash bindings, budgets, both execution verdicts and placement
again before the revision-fenced admission transaction.
