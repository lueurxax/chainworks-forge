# Review context implementation evidence — 9–10 December 2026

This evidence distinguishes deterministic runtime proof, historical compatibility,
and local model studies. The implemented contract is described in
[review context](../../reference/review-context.md). The semantic feature gate is
`./scripts/test-gate.sh review-context`.

## Runtime and archive proof

The provider-free integration tests use the canonical initial normalizer and
draft, selected review fan-out, aggregation, refinement and decomposition through
the actual BackgroundExecutor. Both frozen transports deliver seven ordinary
inputs and eight split inputs over three review passes. The API lane deletes a
selected source projection after enqueue, then checks exact reconstruction,
authorization, shadow comparison and durable diagnostics before dispatch.

The gate also checks independent criterion decisions, issuer assignments,
author/verification/reopen counters, replay and stale revisions, recipient
revocation, transitive provenance, raw evidence fragments, and shared readback.
Closed admission rejects the actual StartRun before creating a run, work item,
or workspace. The real rollout preflight accepts the approved P113 sidecar under
enforce and holds when a declared fixture is missing.

[Archive replay](archive-replay.json) verifies 48 original SHA-256 values across
four passes, including all seven original inputs in both frozen transports.
The older six-input comparison omitted `run_state`.

| Archive | New-contract result | Preserved behavior |
|---|---|---|
| P106-R4 | Verified handoff | Eleven backlog items; merged item `P106-R4-SL-NB-001` retains three source IDs; 8.7 average, 8.0 minimum, four blockers. |
| P070-R14 | Hold: unknown original identity | Aggregator-created advisory IDs have no literal source identity. Original roles and all seven old inputs remain intact. |
| P070-R4 | Hold: old aggregation omitted source coverage | Original nine obligations and external hold remain intact; four omitted advisory source IDs are not silently added as new obligations. |
| P106-R5 | Hold: empty original source identity | The implementation-review advisory retains its role and explicit empty source list; no reviewer origin is invented. |

These are four original-byte replays, with one v1 handoff and three explicit
legacy compatibility holds. They are not four successful v1 enrollments.
Unknown historical verification never becomes a positive independent decision.

The first saved archive run measured 60 backend package verification samples at
p95 **12.015292 ms**. This uses in-memory SQLite and includes exact-source and
reconstruction checks. It excludes authorization, ACP delivery and model time.
Subsequent gate runs retain their own measured report; the empirical study uses
the fixed [runtime-package snapshot](studies/runtime-package-snapshot.json).

## Empirical studies

The portable [study driver](studies/study.py), source snapshots, model identities
and hashes are under [studies](studies). Both paired arms retain all seven input
bodies. They compare file-style blocks with exact-record blocks. Held historical
packages are standalone legacy model probes and never dispatch through v1.

The retrieval study uses 30 frozen files with 311 items and twelve paired English
and Russian questions. Fresh local `bge-m3` search and `qwen3.8` answers produced:

| Language | Hybrid source in top 3 | Correct source with verified quote |
|---|---:|---:|
| English | 12/12 | 9/12 |
| Russian | 8/12 | 6/12 |

Search quality and answer-with-citation quality are separate outcomes. This
measurement does not turn optional historical search into authoritative evidence.
Model author coverage and applicable patches also remain distinct from an
independent review of actual corrections.

All eight refinement probes completed under the fixed four-turn protocol:

| Packaging | Accepted results | Answered IDs | Newly fully corrected accepted items | Total stage time, including failed attempts |
|---|---:|---:|---:|---:|
| File-style blocks | 3/4 | 29/36 | 11 | 1,361.79 s |
| Exact-record blocks | 2/4 | 16/36 | 7 | 1,173.52 s |

The faster record cohort completed fewer required outputs; this establishes no
performance improvement. Both arms retained identical hashes for all seven
bodies in each pair. The [full study](studies/README.md) records input tokens,
all-call prefill and generation, exact reads, failures and validation retries.

The [independent neutral assessment](studies/independent-judgment.md) checked 45
item/candidate pairs across the five accepted proposals: 20 fully corrected
(including two already satisfied in the baseline), 21 partial, two not
corrected, and two justified external deferrals. Thus 18 accepted items were
newly fully corrected. The assessment covers proposal text; it verifies no
runtime behavior or external prerequisite. Invalid submissions remain
unaccepted, and neither an author receipt nor this study changes live item
verification counters or admission.

## Verification ledger

The final semantic gate passed **73 tests, zero failures** across 13 suites.
Its one ignored test is the separate PostgreSQL settlement lane owned by
`review-storage`. The registry exposes `review-context`, with no proposal-index
alias. [Gate log](review-context-gate.log) ·
[per-suite reports](gate-reports/gate-hpn_fqf8/review-context) ·
[machine-readable verification](verification.json).

The complete initial `cargo-managed test --workspace --no-fail-fast` run retained
91 failures in eight targets. Every initially failing target then received a
complete passing rerun after its correction; the original nonzero result remains
visible in the [workspace log](rust-workspace.log).

| Final check | Observed result | Evidence |
|---|---:|---|
| `test-gate.sh review-context` | 73 passed, 1 separate PostgreSQL test ignored | [log](review-context-gate.log) |
| `test-gate.sh guardrails` | PASS | [log](guardrails.log) |
| `cargo-managed test -p engine --lib` | 654 passed | [log](engine-lib-rerun.log) |
| `cargo-managed test -p db --lib` | 450 passed, 2 isolated-PostgreSQL tests ignored | [log](db-lib-final.log) |
| Engine integration, fresh managed build and resulting test binary | 219 passed | [log](independent-checks/engine-integration-full-final.log) |
| Engine P041 parity | 22 passed | [log](proposal-041-final.log) |
| GraphQL library | 183 passed | [log](api-libs-rerun-3.log) |
| MCP library, default stack | 388 passed | [log](mcp-lib-final-default-stack.log) |
| MCP P082 recovery readback | 19 passed | [log](mcp-readback-security-rerun-3.log) |
| MCP P113 evidence/privacy | 9 passed | [log](mcp-readback-security-rerun-3.log) |
| Workflow integration | 53 passed | [log](workflow-integration-after.log) |
| Owned Rust formatting | 19 roots and child modules passed | [log](rustfmt-final.log) |

The eight corrected target results total 1,988 passing tests and two declared
PostgreSQL-only skips. This is target-by-target reconciliation, not a claim that
the earlier workspace command exited zero. The combined API log records the
GraphQL success and the earlier MCP stack abort; the separate final MCP log
supersedes that failed MCP result.

Managed Cargo used the bounded shared target. Broad serial unit runs used
`RUST_MIN_STACK=16777216`; the semantic gate and integration binary used at least
8 MiB. Final MCP library proof used the default stack with `RUST_MIN_STACK` unset.
`CHAINWORKS_CARGO_SCCACHE=auto RUSTC_WRAPPER=/usr/bin/env` bypassed the environment's
broken sccache socket while retaining the managed Cargo policy and the tests'
intended fake-sccache behavior.

The final archive export retains 48 original hashes and 60 backend package
samples with p95 **14.69325 ms**. Its narrow measurement scope is unchanged;
the local model study still uses its separately frozen earlier snapshot.
No live admission, daemon deployment, commit or push is part of this work.

The [independent implementation review](implementation-review.md) closed all five
material findings with focused regression checks. Its logs are retained under
`independent-checks/`. The final two receipt regressions reproduce frozen-path
drift and an interrupted projection write, then verify exact accepted-byte
recovery without replacing an existing corrupt file.

The first broad workspace attempt exposed an existing auth registry
contradiction: the compatibility test and live GraphQL schema included four
provider lifecycle mutations, but principal-file validation recognized only the
two approval mutations. The unchanged HEAD had the same contradiction. A
two-line fix reuses the existing complete mutation-name registry; bootstrap
permissions remain approval-only, and unknown names are still rejected. The
targeted test and all 118 auth library tests passed. The initial failure is
retained in [its log](rust-workspace-auth-baseline-failure.log); the complete broad
attempt uses `--no-fail-fast` to exercise every test target. Its initial failures
are retained in [the workspace log](rust-workspace.log) and
[the failure inventory](workspace-initial-failure-inventory.json). The corrected
DB unit target passed all 446 tests in [its rerun](db-lib-rerun.log). All eight targets are reconciled in the final table above.

The resumed checks also exposed a build-cache defect. For a long process table,
`is_cargo_running` stopped `awk` at its first match. Under `pipefail`, the feeding
`printf` received SIGPIPE and returned 141, so cleanup incorrectly treated an
active build as absent. The saved maintenance log recorded deletion of shared
`debug` and gate targets; subsequent builds reported missing or zero-length
artifacts. The fix consumes the full process list. Its new dry-run regression
[failed before the fix](cache-long-process-red.log) and
[passed afterward](cache-long-process-green.log), as did
[canonical guardrails](guardrails.log). The existing cache test now isolates
`TMPDIR` and invokes a copy of the real cleaner under a private scratch
repository, so fake process lists cannot authorize cleanup of real local or
worktree caches. Independent recheck closed that additional harness finding.
Its first unisolated attempt touched temporary DerivedData and is retained in
[the harness log](cache-harness-temp-isolation-failure.log).
No manual shared-cache cleanup was used to recover these builds.
