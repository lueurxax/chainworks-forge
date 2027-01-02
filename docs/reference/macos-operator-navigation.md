# macOS Operator Navigation and Read-Model UX

Stable reference for the implemented macOS operator shell, consolidated navigation, run workbench, and release proof lane.

## Scope

The macOS app has four top-level operator surfaces:

1. `Runs`
2. `Ideas`
3. `Definitions`
4. `Settings`

The app remains a governed thin client. It reads workflow truth from GraphQL projections, resolves human approval gates through the approved GraphQL approval mutations, and keeps non-approval command/control paths outside SwiftUI. MCP, broad GraphQL mutations, local workflow mutation, SwiftData truth fallback, and raw artifact-directory truth are not UI authority.

This reference owns the durable navigation and read-model UX behavior. Adjacent owners remain:

- [operator-experience.md](operator-experience.md) for the broader operator shell baseline.
- [query-projections-and-client-consumption-contract.md](query-projections-and-client-consumption-contract.md) for GraphQL projection and subscription shape.
- [thin-client-read-model-affordance-contract.md](thin-client-read-model-affordance-contract.md) for approval/actionability and payload/freshness affordances.
- [run-surface-information-architecture-and-artifact-hierarchy.md](run-surface-information-architecture-and-artifact-hierarchy.md) for run detail panes, timeline placement, and artifact hierarchy.
- [test-gates.md](test-gates.md) for the retained historical alias names `proposal-036` / `p036`, `proposal-093` / `p093`, and `proposal-103` / `p103`.

## Navigation Shell

`ContentView.Tab` exposes only `Runs`, `Ideas`, `Definitions`, and `Settings`.

Legacy routes remain compatibility inputs, not top-level destinations:

| Legacy route | Current target |
|---|---|
| `runsHome`, `Runs Home` | `Runs` |
| `approvals`, `Approvals` | `Runs`, focused on the waiting-approval lane |
| `agentCatalog`, `Agent Catalog` | `Definitions`, Agents segment |
| `workflowInspector`, `Workflow Inspector` | `Definitions`, Workflows segment |
| `pilotReadiness`, `Pilot Readiness` | `Settings` |
| `providerSettings` | `Settings` |

The same mapping applies to `CHAINWORKS_UI_TEST_INITIAL_TAB`, `chainworksSelectTab` notifications, and `chainworks://` deep links. The `chainworks://approvals` path posts the waiting-approval focus request before Runs renders so the selected lane survives the tab-switch render cycle.

`chainworks://approvals/<approval id>` opens the saved material of that approval. Older material is saved under the approval's own ID. Otherwise the app asks `approval(approvalId:)` for the saved version and opens that one.

## Surface Responsibilities

### Runs

Runs is the canonical operator workbench for run lifecycle inspection. It owns:

- attention lanes: waiting approval, blocked or failed, running, recently completed, and status unknown;
- selected run summary and freshness/readback state;
- stage topology and stage occurrence cards;
- inline approval rows with fail-closed P085 actionability;
- material published for people in Files, machine artifacts in Stages and report metadata in Reports;
- recovery/evidence rows and daemon/system readiness context;
- stage-grouped Timeline readback with parallel agent execution lanes.

`RunsWorkbenchPresentationModel` is the typed presenter boundary between GraphQL/P085 read models and SwiftUI rows. SwiftUI views consume presentation rows rather than interpreting raw GraphQL, P085, filesystem, or local workflow state directly.

### Ideas

Ideas is read-first. It shows idea metadata and compact run status strips sourced from daemon projections. It does not expose executable SwiftUI create, configure, archive, launch, start-run, or local workflow-write controls.

Run status strips use the typed run-lane vocabulary. Unknown server statuses render as an explicit `Status Unknown` deferred lane rather than being bucketed heuristically.

Absolute workspace paths outside `$HOME` are redacted to `<redacted>` when shown as reference metadata.

### Definitions

Definitions combines Agent Catalog and Workflow Inspector in one segmented surface. Agent grouping is deterministic: explicit supported group field, then mode, then profile, then role, then `Other`. Workflow ordering starts at the initial state, follows declared transition order, avoids cycles, preserves stable source-order tie breaks, places branch-only states after the primary traversal, and places unreachable states after a separator.

### Settings

Settings owns System Readiness, provider health, scheduler health, daemon lifecycle state, diagnostics, and configuration paths. [Provider setup and settings migration](provider-platform.md) owns account setup, executable diagnostics and nonblocking startup errors. Blocked or failed Runs can route operators to System Readiness without performing remediation inside SwiftUI. The Settings path may expose a return affordance back to the originating run.

Raw PID and similar technical diagnostics remain hidden behind an explicit diagnostics-detail toggle.

## Approval and Payload Affordances

Approval rows use P085 freshness and disabled reason state before enabling any action. Stale, projection-lag, unauthorized, redacted, unavailable, unsupported, conflict, duplicate, already-resolved, and ambiguous states render explicit deferred rows and disable approval buttons.

An immutable approval has no inline buttons. The operator [opens the current saved version](immutable-human-approval-presentations.md#files-and-approval-ui) in Approvals and decides there. An older version that is already open stays readable without actions.

Redacted approval rows suppress body text, copy items, follow-up identifiers, and upstream accessibility labels that may contain sensitive detail. VoiceOver receives a generic restricted label instead of the raw server text.

Artifact and report rendering follows server payload availability and authorized detail reads. Metadata-only, deferred, unauthorized, redacted, stale, and schema-mismatch states fail closed and do not fall back to filename extension or filesystem probing.

Stages, Timeline and Reports read their rows only while they are open. A run update reads the open section again. The rows on screen stay until the new ones arrive, and also when that read fails.

## Timeline

The Runs workbench Timeline combines existing GraphQL execution readback and
runtime subscriptions. `P103TimelinePresentationModel` groups entries into
`TimelineStageLaneGroup` and `TimelineAgentLane` values. Parallel executions are
visible together within their stage; an agent selector is not required to see
concurrent progress. Active stages expand, settled and non-current stages
default to collapsed summaries, and older entries inside an active lane are
available through an accordion.

This is a read-only presentation surface. Stage, execution, and terminal outcome
truth remains control-plane-owned. Timeline adds no GraphQL mutations, MCP
commands, orchestration authority, database migration, or persisted event log.
Approval actions remain the separate approved UI write path.

### Execution Identity and Subscription Recovery

Each lane has the compound identity `stageExecutionID + agentExecutionID +
attemptIndex + optional sessionGenerationID`. Session generation alone is not
an attempt identity because a retry can reuse a provider session.

`TimelineAttemptCorrelator` attributes incoming events before they reach
`P036RuntimeTimelineBuffer` or response-chunk merging:

- durable stage topology and execution lineage seed attribution;
- cold open, incomplete history, and reconnect invalidate unproven attribution;
- ambiguous events remain standalone unattached entries, never merged into an
  active response;
- attributed entries retain their execution identity across later refetches;
- a delayed terminal event settles only its own attributed attempt, not a newer
  attempt that shares the session generation;
- stream or buffer loss is surfaced as an observation gap and triggers
  readback recovery, not silent history continuity.

Refreshing the same Run preserves its subscription selection epoch. Selected
detail writes use a monotonic request fence so stale responses cannot replace
newer detail. Switching Runs changes the selection identity and replaces the
subscriptions.

### Turns, Status, and Artifacts

The presenter distinguishes live work turns, settled outputs, and superseded
attempts. Live turns have an accent and streaming indication. Settled outputs
show a compact summary, terminal outcome, and matching artifact links.
Superseded attempts remain inspectable with muted styling, reduced opacity
(`0.65`), and an explicit attempt badge. An execution's status is not borrowed
from a parallel peer or a later retry.

Inline escalation uses the lane's exact `agentExecutionID` and matching
execution metadata. Chain-level context does not assign current escalation or
pause status to a predecessor. Missing metadata leaves attribution
indeterminate; the presenter never selects an unrelated first active chain.

Artifact links require matching Run, stage, stage attempt, stage execution,
and agent execution provenance. They select the existing artifact inspector;
stage-only matches and unattributed-event fallbacks do not attach an artifact
to a lane.

### Observation and Reading Protection

Quietness uses the client receipt clock (`lastObservedReceiptAt`), not server
timestamps. A connected stream with at least 30 seconds without a new observed
event can show a neutral `No new observed events` age. Disconnection or
reconnection instead shows `Observation interrupted` and an accessibility
announcement that live updates are paused. Silence, a failed execution, and
stream loss never synthesize `Stalled` or watchdog-expiry status.

Expanding an entry or placing keyboard/VoiceOver focus on it establishes an
inspection hold, even when the focused entry is collapsed. While held:

- incoming events on any lane cannot auto-scroll the viewport;
- FIFO trimming preserves the held entries;
- a stage containing a held entry does not auto-collapse on settlement;
- response-to-terminal-summary replacement transfers the inspection and focus
  identity to the replacement row.

A floating `Follow live` control on the viewport explicitly resumes the single
follow anchor. Keyboard activation and VoiceOver labels expose stage, agent,
attempt, outcome, and observation state. Styling uses `ForgeColor` and
`ForgeSpacing`; Reduce Motion disables pulsing and spatial transitions.

### Buffering and Detail

After attribution, runtime events pass through the bounded main-actor buffer:

- response chunks append into one live row for the same attributed attempt;
- terminal response/session events collapse only that attempt's chunks into a summary;
- provider/tool action starts collapse with matching completion events into one
  terminal action card instead of leaving adjacent `in_progress` and
  `completed` rows;
- publication occurs at most once every two seconds unless a terminal event forces it;
- the 40-row visible limit preserves held entries and response/session attention;
- out-of-order tool finishes reconcile with matching starts when possible and otherwise render as diagnostic session events.

Entries within a lane are newest-first. Each card is collapsed by default and expands
on click, keyboard action, or accessibility action. Only one card is expanded at
a time; expanding another card collapses the previous one. Expanded cards render
a bounded formatted preview for readable markdown/code/JSON-like content and
keep the full or retained raw detail available through explicit copy actions.
State, time, provider, agent, and event identity remain available as metadata
without turning the collapsed card into a dense log row.

Raw detail retention is byte-budgeted. Inline retained raw detail is capped at
512 KiB by UTF-8 byte count, with truncation/readback fields indicating whether
the full raw content is available through the daemon-owned raw-detail resolver.
Swift treats raw-detail handles as opaque control-plane tokens and does not
probe local filesystem paths or artifact directories to recover raw content.

## Metrics and Readiness Signals

The retained metric names use the historical `p036` prefix:

- `p036_tab_route_resolution_total{source_tab,target_tab,result}`
- `p036_global_attention_indicator_total{attention_kind,count_bucket,freshness_state}`
- `p036_inline_approval_render_total{freshness_state,actionability_state}`
- `p036_operator_task_attempt_total{task_id,result,blocked_reason}`
- `p036_timeline_batch_flush_total{entry_count,flush_latency_bucket,reduce_motion}`
- `p036_timeline_card_collapse_total{agent_status,collapse_reason}`
- `p036_artifact_payload_state_total{payload_availability_state,render_kind}`
- `p036_projection_gap_deferred_total{surface,gap_class}`

UI counters mirror to `UserDefaults` so `MetricsCollector` can read UI event totals and operator task-attempt label buckets even when the thin GraphQL UI cannot mutate a SwiftData `Run`.

Timeline lane counters also persist through `UserDefaults` and increment on
actual lane rendering, prevented identity scrambling, and suppressed
auto-scroll during inspection:

- `macos_runs_home_timeline_lanes_rendered_total`
- `timeline_lane_identity_scramble_prevented_total`
- `timeline_autoscroll_inspection_protection_total`

Release and focused Timeline evidence for this shell is retained under:

- historical dogfood validation, remote UI accessibility proof, live rollout readback (2026-05-21), P093 remote UI proof (2026-05-22), and timeline lane closeout evidence (2026-09-22) were retired after closeout and are retained in Git history

Historical P036 operator-readback and negative fixtures were retired after closeout and are retained in Git history.

### Timeline Rollout and Rollback

The retained [timeline rollout contract](../../control-plane/contracts/rollout/p103-rollout-contract.json)
owns the command allowlist, three metrics, and five hold conditions: a Timeline
mutation path, execution identity scrambling, inspection focus theft,
synthetic watchdog status, or conflation of stream loss with agent silence.
The four-lane operator-readback fixture covers `run_report`, `mcp`,
`release_receipt`, and `graphql`; these are rollout evidence lanes, not four UI
columns or extra UI transports. The Timeline reads workflow state over GraphQL.

Rollback is a code revert to the prior flat Timeline rendering
(`revert_to_p036_flat_timeline_rendering`), not a new runtime switch. It changes
presentation only, with no server-state migration or data-loss risk.

## Verification

The canonical proof aliases remain:

```bash
./scripts/test-gate.sh proposal-036
./scripts/test-gate.sh p036
./scripts/test-gate.sh proposal-093 # retained historical alias
./scripts/test-gate.sh p093 # retained historical alias
./scripts/test-gate.sh proposal-103 # retained historical alias
./scripts/test-gate.sh p103 # retained historical alias
```

On local hosts, the retained gates run the build plus focused non-UI P036/P031/timeline slices. On the approved remote UI host, the same proof lanes also run the UI smoke/accessibility flow for navigation, Runs inspection, approval context, Ideas-to-Runs handoff, Definitions segments, Settings readiness, and heavy Timeline behavior.

For stage-grouped lanes, the retained historical alias `proposal-103` / `p103`
runs rollout/fixture and read-only-boundary checks plus the Timeline,
subscription-recovery, and GraphQL read-boundary suites. Its approved-host UI
case exercises parallel lanes, keyboard/focus protection, accessibility labels,
and artifact selection. A local non-UI pass does not replace that native proof.

Retained historical alias names such as `proposal-036`, `p036`, `proposal-093`, `p093`, `proposal-103`, `p103`, `P036DeferredState`, `P036RuntimeTimelineBuffer`, and `P103TimelinePresentationModel` are implementation and proof identifiers. The stable behavioral source of truth is this reference document, not retired proposal files.
