# P114 publication on current main

The publication carries retained proposal drafts and targeted repair together with the required P117 workflow-output, P113 source-authority and P115 storage foundation. The user explicitly accepted the identified integration issues for subsequent MRs. Rollout enrollment remains **HOLD**.

## Source and scope

- Main integration base: `34285a6c2ce4c3216f2adc886a27f1341613f706`. The shared implementation snapshot was prepared as local commit `0233d87f` from `3993a954`; its changes were cherry-picked onto main. The three older local-only commits were not merged.
- Main's extracted modules, Antigravity provider policy, historical SQL materialization and record generation remain authoritative. New P114, review-context and storage hooks were combined with those owners.
- Unrelated Swift/P103 edits in the shared checkout are excluded. Multi-gigabyte review-storage runtime dumps are excluded; only the required small input fixtures are carried.
- Original P114 audits and proof retain their original source pins. [R4](../../reviews/114-retained-proposal-drafts-and-targeted-repair_IMPLEMENTATION_AUDIT_R4.md) records Implemented/Ready for its earlier tested source; this integration has separate results below.

## Checks on the integration

- P114 rollout declaration lint and synthetic fixture/readback validation: **PASS**. Shell syntax of `scripts/test-gate.sh`: **PASS**.
- Workflow refinement binding target: **12 passed / 0 failed**. [Log](workflow-p114.log).
- DB private-draft target: **1 passed / 25 failed**. All failures stop in migration preflight with `UNIQUE constraint failed: _sqlx_migrations.version`. [Log](db-p114.log). This prevents DB initialization until the collision is corrected.
- Workspace compilation: **PASS**, all crates, `check --workspace --locked --offline`. [Log](check-workspace.log). Final source checks are recorded in [verification.json](verification.json). The old canonical 170-pass result is not relabeled as a green result for this integration.

## Deferred follow-up

1. Main already owns migrations `102_p039_expanded_history.sql` and `103_p111_antigravity_repair_family.sql`; the incoming foundation also has `102_workflow_approval_versions.sql` and `103_workflow_diagnostics.sql`. Resolve version/checksum compatibility and test populated upgrades before using this source against a database.
2. Port 42 incoming adjustments to existing engine integration scenarios into the corresponding extracted main test modules. The main modules are retained; new incoming scenarios are preserved separately.
3. Run the full P114 behavioral gate and affected dependency regressions after the integration defects are corrected. Production admission remains HOLD.
