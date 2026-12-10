# Review context implementation plan

> **For agentic workers:** Use superpowers:subagent-driven-development. Track task outcomes in `.superpowers/sdd/review-context/progress.md`.

**Goal.** Implement the accepted P113 contract and a feature gate named `review-context`.

**Architecture.** Extend the Rust control plane's accepted workflow output store. Engine-owned manifests pin review sources, durable criterion assignments govern independent decisions, and the same recipient policy protects exact API reads and provider input release. Frozen snapshots select the contract and preserve legacy behavior.

**Tech stack.** Rust, SQLite/sqlx, existing MCP/GraphQL/ACP, YAML workflow/compiler, managed Cargo and canonical shell gates.

**Spec.** `docs/reference/review-context.md`, digest `73872ede697bfbf01ae972e9b5ed550e` at implementation intake.

## Global constraints

- `review-context` is the canonical gate. Replace the proposal-index gate references in P113's declaration.
- Preserve pre-existing dirty changes, including the P117 implementation used by this feature.
- Use managed Cargo. UI proof, if needed, uses the approved remote host.
- Source and context delivery inherit run and source permissions, with revocation serialized at release.
- Exact fragments are original bytes, capped at 64 KiB. No partial success after truncation.
- Existing frozen v1 runs keep their behavior, unknown independent verification stays unknown.

## Review focus

- A selected reviewer supplies an older output under the same name. The system manifest must retain the actual selected producer.
- A writer marks a merged item addressed while one criterion remains unexamined. Independent verification must remain incomplete.
- A previously cached excerpt is revoked before provider release. No restricted bytes may enter the new request.
- A split-only reason is absent from the ordinary seven inputs. The eighth input must survive restart without contaminating an ordinary retry.
- A delayed decision addresses a previous proposal generation. It must preserve history without changing current counters.

## Tasks

### Task 1 — Durable review decisions and provenance

Owner `review_context_storage`. New domain and DB review_context modules, migration 110, integration tests. Interfaces are `SourceReference`, `ReviewItemRevision`, `ReviewerScopePlan`, `ReviewItemDecisionV1`, `accept_scope_plan_tx`, `accept_decision_tx`, `record_author_answers_tx`, and `readback`.

- [x] Write and run regression tests for merged criteria, issuer assignment, replay, CAS, stale decisions and restart.
- [x] Implement transactional persistence, state transitions and current-revision gauges against accepted workflow records.
- [x] Run domain and DB review_context tests with managed Cargo.

### Task 2 — System manifest and complete handoff

Owner `review_context_handoff`. Extend frozen workflow/compiler contract and engine fan-in/enqueue; preserve legacy None version. Explicitly opted-in new snapshots select v1; the canonical default remains closed. The engine is sole publisher of the corpus. Summary and backlog pin its exact version. Ordinary refine requires seven inputs and actual split-trigger refinement binds the accepted eighth input.

- [x] Add failing ownership, producer-substitution, source-loss, seven-input and split-restart tests.
- [x] Wire acceptance validation and complete input manifests through the normal workflow path.
- [x] Run workflow/engine targeted tests and existing routing/versioned handoff regressions.

### Task 3 — Authorized exact evidence and machine readback

Owner `review_context_api`. New source access migration 111 and repo, auth helper and MCP exact-fragment tools. Expose readback through MCP and GraphQL using Task 1's store. Recipient/source release authorization returns a durable policy-version receipt.

- [x] Add failing fragment/raw-token/duplicate-key/limit and same-run differing-access tests.
- [x] Implement policy configuration, exact source lookup, hidden missing/denied response, and readback.
- [x] Run API/auth targeted tests.

### Task 4 — Integration, gate and proof

Owner root. Integrate task APIs in engine settlement and immediately before provider release, including file context. Reports consume the same accepted state. Gate runs the implementation tests and validates normative fixtures against actual handlers. Update feature references and canonical docs.

- [x] Add integration checks that cover normal dispatch/settlement and persistent report parity.
- [x] Register `review-context` in the canonical gate script and update P113 rollout sidecar.
- [x] Run `review-context`, declared archive/transition/replay checks and relevant regression suites. Measure proof outputs with actual results.
- [x] Run a fresh independent implementation review, address material findings and repeat affected checks.
- [x] Record exact passing commands, remaining evidence limits and implementation scope.
