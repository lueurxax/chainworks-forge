# Review context audit fixes implementation plan

> **For agentic workers:** Use superpowers:subagent-driven-development. Execute each task with a failing regression, minimal fix, focused green tests and independent review.

**Goal:** Resolve all eight P113 R2 audit findings and earn an independently evidenced Implemented/Ready verdict.

**Architecture:** Preserve accepted source/revision authority. Enforce source policy on every disclosure path, make valid accepted state readable, retain actual-call measurements, and bind admission to executing code. Keep existing frozen legacy semantics and unknown historical authority explicit.

**Tech stack:** Rust, SQLite, ACP, MCP, GraphQL, managed Cargo.

**Spec:** `docs/reference/review-context.md`; defects and acceptance scenarios in its `IMPLEMENTATION_AUDIT_R2.md`.

## Global constraints

- Preserve unrelated dirty work; no commit, push, deployment or admission enablement is requested.
- Use scripts/cargo-managed and semantic review-context gate; no local target cache.
- Existing safe holds are not substitutes for promised success proofs.
- Use source-authorized, immutable generations; no invented historical reviewer authority.
- Retain earlier audits; generate R3 after the implementation stabilizes.

## Review focus

- A recipient denied an unrelated source must not read its shared filesystem projection.
- Revocation must affect already-open timeline subscriptions and old detail handles.
- Continuing one item must preserve unchanged verified/open siblings.
- Valid large/accumulated decision history must remain readable and receipt-safe.
- Rejected calls/retries and historical deferred items must retain distinct durable accounting.

## Tasks

### Task 1: Durable decisions and archive proof (REL-001, READY-001)

Files: engine/review_context_settlement.rs, db/repos/review_context*, engine/orchestrator/tests/review_context_archives.rs and focused integration tests.
Consumes accepted source/revision model; produces stable sibling authority and actual four-archive/next-review proof.
- [ ] Reproduce verified/open sibling loss; fix authority preservation and prove restart in both transports.
- [ ] Execute four historical frozen behavioral flows and P070-R4 deferred next review without fabricating source identity.
- [ ] Run focused suites; independent review.

### Task 2: Readback boundaries (SEC-002, API-001)

Files: graphql-server/review_context*, schema.rs, MCP review_context/report projections, native receipt snapshot and focused tests.
Consumes existing source-policy admission; produces source-checked timeline/handles and readable supported accepted state/history.
- [ ] Reproduce denied inline/old-handle/open-subscription access and large accepted readback/receipt failure.
- [ ] Fix shared release boundaries and compatible bounded contract without silent truncation.
- [ ] Prove ordinary authorized routes and restart; run focused suites; independent security/API review.

### Task 3: Actual-call and delivery measurements (PERF-001, PERF-002)

Files: executor usage/completion sections, DB usage/sample repositories/migrations, review_context delivery projection, report fields and tests.
Consumes actual provider results and package release outcomes; produces durable replay-safe all-call tokens and end-to-end package samples/p95.
- [ ] Reproduce rejected+successful retry usage loss and missing delivery distribution.
- [ ] Persist complete attributable measurements and expose them through report/API.
- [ ] Run focused suites; independent performance review.

### Task 4: Filesystem admission and build proof (SEC-001, OPS-001)

Files: source-access repository and provider admission; review_context_activation/admission proof; focused tests.
Consumes actual recipient and source policies; produces hold for unenforceable filesystem access, and executing-build-bound admission.
- [ ] Reproduce allowed-package/denied-workspace-source bypass and stale build proof acceptance.
- [ ] Enforce source-equivalent workspace access or hold, including revocation/resume; invalidate mismatched build proof for new enrollment.
- [ ] Preserve positive authorized flow and frozen active contracts; run focused suites; independent security/ops review.

### Task 5: Integration and audit

- [ ] Update canonical reference/evidence and semantic gate selections for new regressions.
- [ ] Run review-context and relevant broad Rust regression on the final tree.
- [ ] Perform fresh independent six-lens audit, resolve confirmed residuals, and write R3 with an atomic requirement matrix and evidence.
