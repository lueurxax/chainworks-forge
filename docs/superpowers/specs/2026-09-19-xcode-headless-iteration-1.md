# Headless Iteration 1: Open And Read

Revision 3, 2026-09-19. Normative I1 child of the
[headless design](2026-09-19-xcode-headless-mcp-design.md).
Status: proposed for repeat review; H1 `not_run`. This is a specification,
not an implementation plan, completed experiment or production admission.

## Hypothesis And Decision

H1: with Xcode IDE absent and a supported headless service already running,
Chainworks can select the exact project within an execution root, open it,
receive its workspace identifier, and read that project's known content by
explicit identifier. This remains true for two distinct roots with identical
relative project/file names and after reconnecting only the owned bridge.

H1 tests ordinary project routing and the usable request/result contract. It
does not test or establish adversarial filesystem isolation, ID non-reuse,
atomic mapping validation, a packaged identity or a production provider lease.
No successful example can be extrapolated to those guarantees.

The decision after I1 is whether to keep/adapt the minimal controller and how
to specify I2. The decision is not whether to deploy the complete migration.

## Minimal Implementation Boundary

- Implement project selection and a small headless controller behind injected
  host/process/MCP interfaces, following existing ACP transport patterns.
- Keep the experiment opt-in in a development/test harness. Do not wire it into
  production daemon admission, provider sessions, HTTP leases or shim grants.
  No production flag may disable binding or confinement checks for this path.
- Use an explicit canonical execution root and project selection. Offline cases
  cover the existing repository/dedicated/shared-worktree resolution rules,
  including read-only worktree tasks and missing required worktrees. Live
  fixtures exercise two root slots; this is not engine integration proof.
- Pin the selected installation and independently verified service generation.
  Never select an IDE process or use command text as executable identity.
- Initialize and check the captured schemas for the two exercised tools:
  internal `XcodeOpenWorkspace` and `XcodeRead`. Parse bounded JSON-RPC and MCP
  results, distinguish `isError`, and retain unexpected shapes as deviations.
- Permit read-only CLI status for host readiness and optional mapping readback.
  Inspect populated `status --format json` without assuming an unobserved shape;
  only a structured ID/path association can supply mapping evidence. No extra
  MCP tool is added to obtain it, and unrelated workspace detail is not retained.
- Permit only the harness's fixed fixture paths and internal call sequence.
  There is no caller-supplied arbitrary tool/method/argument passthrough.
- Store an `ExperimentalWorkspaceObservation`: requested canonical project,
  observed service generation, returned ID, optional returned path, mapping
  evidence source/status, and fixture read result. It cannot construct or
  deserialize as a production `VerifiedWorkspaceBinding` or readiness ticket.
- Invoke `XcodeRead` with the explicit returned ID, known fixture project path
  and bounded range. Project-organization paths are not assumed OS paths;
  the fixture layout defines their relationship for this experiment only.

No source editing, builds, tests, preview, snippets, device actions, arbitrary
discovery/listing tools, workspace close/new-project or permission administration
are admitted through MCP. Repository implementation tests still use managed
Cargo; any later Swift work uses canonical gates. UI tests remain remote-only.

## Disposable Fixtures And Side Effects

Prepare two minimal local project fixtures, A and B, each with the same relative
project and file names but different fixed sentinel content. Use fresh dedicated
directories outside the real checkout and existing run worktrees. Fixture
creation writes only these files; thereafter compare source/project digests
before and after the experiment. Record service-generated metadata separately.
Fixtures contain no secrets, external references, packages, symlinks or build
scripts. Do not seed by copying a live application or its private settings.

Opening a workspace changes shared service state and can trigger consent or
indexing; this is not a pure read-only experiment. Before live execution,
obtain explicit authorization for these fixture paths and the actual launch
identity. Approval of this specification alone does not grant OS permissions.
Do not approve folders/agents, reset permissions or use unsafe allow-all
automatically. If consent is unavailable, record `blocked` and stop.

Use one harness at a time for its dedicated fixtures and a bounded request
budget. Record durable local dispatch intent before each open and terminal
result afterward. Missing/unwritable evidence storage means no open dispatch.
After timeout, cancellation, lost response or crash, mark/retain uncertainty:
never automatically replay, reopen, close/reopen or resume that fixture target.
A later attempt on the same target requires explicit operator authorization
after inspecting status and the prior record; inability to reconcile keeps it
blocked. This small experimental record is not the production effect journal.

Leave opened fixtures/workspaces in place and report their paths for later
authorized cleanup; deleting a directory is not a substitute for closing it.
Close/reap only owned bridge processes. Never stop the shared service, close
foreign workspaces, change live daemon state or open Xcode IDE. Abort on service
generation change or observed interference rather than attempting recovery.

## Test Sequence And Observable Criteria

Write focused offline regression tests with the implementation, then complete
the live sequence only after the minimal slice passes them. This does not
require live answers in advance of implementation.

| Case | Expected observation | Evidence boundary |
| --- | --- | --- |
| I1-01: root selection | Exact selected project; missing/ambiguous/foreign selection rejected before open | Offline; covers worktree strategy without changing engine production wiring |
| I1-02: warm attach | Correct service identity, supported negotiation, IDE absent before and after | Live; absent/disabled/unsafe service is blocked, not cold-started |
| I1-03: open A and B | One bounded open per fixture yields valid explicit IDs and records actual result shape | Live; open is an effect, not permission to retry it |
| I1-04: structured mapping | Returned path equals requested canonical package, or a supported structured readback links the same ID to that package | Live; prose/echoed request/ID alone is not authoritative mapping |
| I1-05: scoped reads | Read A, B, then A again by explicit IDs; each returns its own expected sentinel and bounded file/range metadata | Live; fixtures share relative names so a global-current-project default is observable |
| I1-06: reconnect | Replace only the owned bridge, reinitialize and repeat the explicit reads without another open | Live; retain resulting ID behavior, do not assume cross-bridge stability |
| I1-07: denials and uncertainty | Denial, malformed/conflicting results, `isError`, timeout and changed service stop dispatch; an absent optional mapping remains unverified; no open replay | Offline fault fixtures; a naturally occurring live denial is recorded, never manufactured by changing host permissions |
| I1-08: retained boundaries | No provider route, source mutation RPC, build, IDE launch, service stop or foreign cleanup; source/project digests unchanged | Offline dispatch allowlist and live before/after evidence |

I1-04 is reported independently of routing. If optional `workspacePath` is
absent and no supported structured mapping is available, record mapping as
`unverified`; controlled sentinel reads may continue only in this fixture
harness. Never parse prose into authority, fabricate a mapping revision, or
mark a production lease ready. A returned path that contradicts the request
stops that target before its read; it is a failed check, not optional evidence.

No direct service probes of identifier races, path escapes or third-party
projects are in scope. Offline negative cases check our own validation logic.
Neither two sentinels nor rejected synthetic selectors prove service confinement.

## Evidence And Adaptation

For each attempt create an evidence directory under
`docs/evidence/xcode-headless/iteration-1/<attempt-id>/` containing a short
`experiment.md`, bounded redacted exchanges and a file-digest manifest. Record:

- exact source commit and dirty-source content digest, fixture content digests;
- Xcode/server versions, negotiated protocol, schema capture digests and actual
  development launch/signing identity (never substituted for packaged consent);
- service generation and IDE absence before/after, permission outcome;
- requested versus returned project mapping, ID relationships, scoped read and
  reconnect results, local dispatch-intent/outcome evidence for each open;
- per-case expected/actual result, status, evidence reference and limitation;
- deviations, adaptation made, regression test added and next decision.

Do not persist tokens, environment secrets, private project content or unrelated
workspace listings. Public/review evidence uses fixture/host labels and digests;
local privileged paths needed for cleanup are kept separate and referenced by
label. A missing live check remains `not_run` or `blocked`, not a fixture pass.

Use these outcome rules:

| Outcome | Meaning / next action |
| --- | --- |
| H1 supported for tested scenario | All I1 cases pass, including routing/reconnect and observed structured mapping; confinement remains unestablished; propose the next slice for review |
| Partial | Warm open/read works but reconnect or structured mapping differs/is unavailable; document the supported subset and adapt before expansion |
| Refuted | Returned data/path contradicts the selected fixture, or the proposed sequence cannot work on the tested contract; add a regression case and revise implementation/hypothesis |
| Blocked | Consent, host availability or another prerequisite prevents observation; preserve unknowns and request only the specific missing action |

Do not relabel a failed case as optional after the fact. An adapted hypothesis
receives a revision and retains the previous expected/actual record. Finish the
iteration by updating the parent and review disposition with the evidence;
do not convert a development experiment into release acceptance.

## Exit And Review Criteria

I1 is ready to close only when its minimal implementation has focused offline
verification, the authorized live cases have recorded outcomes (including
blocked/partial outcomes), uncertainty/cleanup state is explicit, and the
hypothesis plus next decision are updated. Closing an experiment is not the
same as confirming H1. No live cases have been run for this revision.

The repeat review should check whether the fixture restriction and absence of
production exposure make this implementation scope acceptable, whether the
observable criteria distinguish routing from authority, and whether every
failure has a bounded stop/adapt path. Remaining production guarantees stay
open in the runtime/wire children. Written approval and a reviewed I1 plan
precede implementation; live authorization precedes fixture workspace opening.
