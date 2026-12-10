# P114 implementation audit R1

Superseded by [final audit R2](114-retained-proposal-drafts-and-targeted-repair_IMPLEMENTATION_AUDIT_R2.md). This file preserves the earlier implementation checkpoint.

Audit date: 9 December 2026. Working-tree implementation; no commit, push or live daemon rollout performed. Verdict: **verification in progress; default admission HOLD**.

## Implemented boundaries

- Opt-in compiled `proposal_writer/refine_proposal` binding on versioned API transport; initial drafting preserved.
- Immutable original submission manifests, private roots/children, scoped single-output and atomic bundle amendments, durable replay receipts and exact current claims/input readsets.
- Durable original-source associations across repeated recovery; provider-send reservation, response persistence and reconciliation before further calls.
- Exact-once current backlog coverage, grouped sources and external waits; bounded P079 diagnostic reflection.
- Versioned checks for the exact archived P070-R14 status/decision and stderr findings, bound to source rows and all three output hashes. Unknown findings remain on independent review.
- Atomic selected-revision verification inside existing SQLite acceptance/settlement. MCP authorization reuses operator/run access and WorkflowOutputsSubmit.
- Separate immutable accepted-generation filesystem export with pinned readers. Native API runtime does not call the filesystem exporter.
- Safe run-report projection for revision hashes/checks, source/settling identities, provider calls, durations and usage.

Canonical behavior is documented in [retained proposal drafts and repair](../reference/retained-proposal-drafts-and-repair.md). The active proposal remains because default admission and production provider proof are separate gates.

## Verification ledger

| Check | Evidence at this checkpoint |
|---|---|
| Rollout declaration/schema and negative/readback fixtures | PASS: canonical lint and validate-p114-fixtures.py --self-test |
| Guardrails | PASS: /tmp/p114-guardrails.log, exit 0 |
| Frozen task permissions | Focused workflow 6/6 PASS |
| Draft persistence, patch scope, replay, current claims and recovery | Final snapshot DB 21/21 PASS; absent-input regression reproduced RED then GREEN |
| Coverage/diagnostic module | Focused 13/13 PASS |
| Format planner/prompt | Focused 7/7 PASS |
| Versioned semantic witnesses | Focused 9/9 PASS |
| File export and crossing readers | Focused 7/7 PASS; additional physical file-control suite 5/5 PASS |
| Actual executor and abrupt crash | Focused 16/16 PASS, 1 ignored child helper invoked by SIGKILL parent; includes same-generation readset and semantic cases |
| MCP amendment authorization | PASS3/3: routing, wrong run and missing capability |
| Full fresh proposal-114 gate | Snapshot and original working checkout PASS92 active tests,2ignored child helpers invoked by parent tests; [receipt](../evidence/2026-12-09-p114/behavioral-gate.json), [log](../evidence/2026-12-09-p114/behavioral-gate.log) |
| Live paired format and heldout trials | v5 registered; actual timed model execution in progress |
| Live substantive witness and all-three-output blinded grading | 31 candidates registered for the same all-three-output blinded assessment; inference follows the16 live arms |
| Historical comparison variants | Verified readback in [historical-comparison.json](../evidence/2026-12-09-p114/historical-comparison.json); explicitly historical timing and proposal-only grading |

## Independent review and corrected defects

The first implementation review found three P1 defects: mutable original task lookup after repinning, repeated restart selecting a copied submission as a new root, and a durable provider response ignored before another send. Immutable source manifests, durable recovery associations and original-root send reconciliation resolve those paths. The original source and repeated-restart regressions were observed failing before the fixes and passing after them.

A fresh independent audit found a P2 retained-prompt issue: comparing both generations through the current input list missed changes to absent inputs. Retained lookup now requires the immutable original/current task readsets, exact output list, active claim and same stage iteration before decoding bytes. Its added absent-input regression was observed failing and then passing. The final semantic audit found a P2 checker-provenance gap. The implementation digest now includes delegated canonical validator/lint/schema dependencies; a regression changes only validator bytes and confirms that the digest changes. No other concrete P0–P2 was found in the reviewed core and semantic paths.

The repair dispatch also reruns the existing review-context source admission after rebinding its manifest, before reserving or sending a new provider request. Independent source review confirmed that revocation fails before either call. The existing copied-source revocation regression is included in the final P114 gate.

## Scope and known proving limits

The native permission proving provider is deterministic `fixture`. Existing production adapters with advisory-only restrictions fail before dispatch. No production-provider capability is inferred from local no-tools model research.

Recovery fixtures use the stock task/agent/schema names and a frozen test catalog with escalation disabled for the isolated P114 proof. A separate case proves that active stock escalation still holds. The SIGKILL proof terminates a test process running the real executor; it does not restart the user's daemon.

One existing detached projection rebuild printed a Tokio-runtime-shutdown panic during fixture teardown while all P114 assertions passed. No sleep or production lifecycle change was introduced to hide it.

The additional standalone file-control suite passed five active cases with one ignored child helper. It exercises SIGKILL during the second private output, after all three private files and generation/index inserts are present but before SQLite commit, after commit before export, and after pointer switch. API/index producer and hashes, rollback, idempotent reconstruction and pinned consumer adapters are asserted. Native targeted file transport remains denied; migrated production legacy/review/reconciliation readers are not claimed. The A-to-B case now also interrupts B before staging, repeats B, and restores exact B hashes without an additional author call.

The shared checkout is concurrently receiving P113 and P115 changes. The model experiment uses the [recorded frozen proving copy](../evidence/2026-12-09-p114/proving-snapshot.json) to avoid changing predicates between calls. Snapshot-only compile corrections and the two compile-only P115 SQLx dereferences also applied to the working tree are recorded there. A fresh original-checkout gate reached workflow6/6, DB21/21 and Bundle1/1, then encountered concurrent P115 Manifest.decisions compilation errors. The later shared-checkout retry also passed92/92 with2ignored helpers ([working-tree receipt](../evidence/2026-12-09-p114/working-tree-behavioral-gate.json), [log](../evidence/2026-12-09-p114/working-tree-behavioral-gate.log)).

A broader DB run returned 442 PASS/3 FAIL. The metric declaration case passes alone and races process-global metric resets. The two P091 quarantine cases also fail serially: their source is byte-identical to the pre-P114 snapshot, and they schedule fresh work at now/now+1ms while the scheduler intentionally uses a one-second age cutoff. A broad workflow run also hit the existing implementation-auditor Git prompt assertion. These are separate from P114 and do not count as passing regressions.

## Rollout decision

Remain **HOLD** pending measured model quality/time results and production permission/readback admission. The frozen-source behavioral gate has passed92 active tests. The rollout declaration's synthetic four-channel readback is a schema fixture, not evidence that a production daemon, GraphQL consumer, MCP client and macOS app have all enrolled the feature. Retain private/accepted history when disabling admission. No default enrollment, production provider rollout, proposal retirement or publication is authorized by this audit checkpoint.
