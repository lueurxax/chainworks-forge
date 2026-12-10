# Engine integration regression triage

10 December 2026. Scope: `engine/tests/integration.rs`, plus the one confirmed
baseline SQL placeholder defect described below. Production queue timing,
source authority, frozen-snapshot validation and current-output validation are
retained.

The original complete integration run in [rust-workspace.log](rust-workspace.log)
finished **168 passed, 50 failed**. The first three failures were also reproduced
individually using the existing managed test binary; their logs are under
[independent-checks](independent-checks/).

The first correction pass separates these causes:

- Immediate-dispatch fixtures enqueued at wall clock now, before the production
  whole-second due cutoff. Their sole pending item is made due within the exact
  test run and work kind, with exactly one affected row asserted.
- Positive frozen-run fixtures stored only JSON, or an old profile fragment,
  without the authenticated quartet. Actual workflow fixtures now hash their
  exact frozen JSON. Historical raw retry/profile fixtures use a valid minimal
  legacy frozen pair, preserving the original profile values and legacy input
  protocol. Dedicated invalid/partial/missing/v1-contract fixtures are retained.
- Completed-output recovery fixtures lacked the exact run/stage/agent/work
  source-generation claim; one also lacked valid runtime facts. They now seed
  that accepted-output ownership explicitly, retaining completion and authority
  assertions.
- The catalog retrofit expected one stage policy although the current and HEAD
  catalog contain two. Exact stage-policy identities and the full frozen policy
  identity list remain asserted.
- P117 dynamic-review fixtures changed live YAML to API transport but did not
  freeze that choice. They now freeze the real API pair while retaining a
  regular file at the artifact root and rejection of earlier-attempt outputs.
- Phase tests searched the entire work payload for a future task name, which
  also occurred inside the current prompt. They now select the actual parsed
  `task_name`; distinct sequential work IDs and existing order/settlement
  assertions remain.
- Startup projection refresh is intentionally detached. Its test waits for the
  actual projection update, then performs its existing value assertions.
- Two retry tests asserted targeted behavior while omitting the explicit
  execution target. They now name the failed execution; full-stage `None`
  coverage remains in the separate full-stage and P091 tests.

## Confirmed production defect

`requeue_running_preclaimed_invoke_for_stage_tx` compared `ae.status` with SQL
parameters 3 and 4 (work kind and work status), although Completed/Failed are
parameters 5 and 6. Startup therefore requeued valid terminal targeted invokes,
including a P092 diagnostic candidate which must remain owned by its existing
attempt. The saved original P092 diagnostic failure is the RED evidence.
The correction changes only `IN (?3, ?4)` to `IN (?5, ?6)`. The added integration
regression covers valid Completed and Failed targeted outputs (unchanged), plus
Running, invalid-output and non-targeted invokes (requeued with the preclaim
removed). Existing run/stage/hold predicates remain in place.

A second baseline startup defect became visible once valid completion reached
its post-invoke queue step: `complete_targeted_advance_runs_with_existing_invokes`
completed the typed post-invoke Advance because its Invoke already existed.
That suppresses the stage-settlement step. The correction retains only typed
`PostInvokeCompletion` / `PostInvokeFailure` Advances after the existing payload,
authority and owner checks. Entry dispatch duplicates still complete. The
extended DB regression also preserves wrong-target and wrong-owner quarantine.

## Verification

The [managed build](independent-checks/integration-fixtures-build.log) succeeded.
The [first complete rerun](independent-checks/engine-integration-full-rerun-1.log)
finished **207 passed, 12 failed** in **305.72 seconds**, including the new
five-case terminal-preclaim regression passing. The original 50 failures were
reduced to 12, with frozen-contract negative cases and the earlier-attempt
P117 rejection still passing.

The 12 remaining failures were resolved with the post-invoke queue distinction,
the early MCP error settlement, a bounded empty-output discovery receipt for
known frozen tasks, six explicit frozen empty-output ACP fixture bindings, two
fixture paths moved inside the trusted artifact root, and a release fixture
which explicitly freezes file transport instead of inheriting the live API
default. The release fixture preserves compiler-authenticated embedded skill
bytes and the current mission marker. A raw external-skill catalog was correctly
rejected during preflight; the final fix does not downgrade that contract.

The [focused 12 rerun](independent-checks/engine-integration-focused-12-rerun.log)
finished **11 passed, 1 failed**, identifying the remaining P044 transport
mismatch. Its [final isolated rerun](independent-checks/engine-integration-p044-final-2.log)
then passed **1/1**. The
[final managed build](independent-checks/integration-fixtures-build-5.log) and
[complete final integration rerun](independent-checks/engine-integration-full-final.log)
finished **219 passed, 0 failed, 0 ignored** in **247.41 seconds** with
`RUST_MIN_STACK=8388608`, `RUST_TEST_THREADS=1` and `--test-threads=1`.
The [extended DB queue regression](independent-checks/post-invoke-advance-retention-green.log)
also passed **1/1**, preserving dispatch-duplicate completion and both
wrong-target/wrong-owner quarantine cases.

No production queue timing, authority validation, frozen integrity, required
output validation or quarantine was weakened. This is a fresh complete engine
integration result; the parent owns the semantic feature gate and the broader
workspace closeout.

A local scoped-formatting mistake briefly clipped three pairs of neighboring
test functions and was caught by compilation. The corrected file passed a full
parse and subsequent managed builds. The
[preservation audit](independent-checks/integration-fixture-preservation-audit.json)
states the evidence limits, reproduces current function deltas and records the
parent's reviewed scope; it is not misrepresented as a raw pre-error snapshot.
