# P113 closeout publication on main

This publication completes the P113 documentation and closeout handoff on base `49a40ce2d6be8dad35080d31407a66a2156c4361`.

## Scope

The P114 integration already carries the implemented [review-context contract](../../reference/review-context.md), semantic runtime declaration/fixtures, safe legacy sidecar fallback, source-root relocation, retained audit/history pointer and repaired P115/P117 operational dependencies. This publication adds the final closeout evidence, two dated P113 implementation plans and two targeted README/index pointers. Main's current documentation structure is preserved. Rust, scripts, examples, migrations, canonical references and Swift are unchanged.

## Verification

- All **184** entries in the copied P113 artifact inventory match their recorded byte counts and SHA-256 values; the inventory itself matches the shared accepted closeout package.
- The retirement ZIP passes integrity checking and all **9** original entry hashes match. Retired proposal-side paths remain absent.
- All **7** pinned P114 historical originals remain byte-exact.
- Fresh [documentation checks](docs-checks.json) pass with zero active proposal residue errors and zero P113-related broken links. The **38 unrelated existing link findings** are retained separately; the result is scoped to this closeout.
- Whitespace validation passes with `core.whitespace=-blank-at-eof`; verbatim Cargo proof logs preserve their original final blank lines and pinned hashes.
- The production-source diff against the publication base is empty. Rust and UI suites were **NOT RUN** for this documentation-only publication.

[Verification metadata](verification.json) records the source boundaries and check results.

## Proof boundary and rollout

The accepted [P113 post-retirement proof](../2026-12-10-review-context/closeout/README.md) remains **178 passed / 0 failed / 2 intentional ignores**, on original HEAD `3993a954a89efd725868b79cc08999b01711721b` and source fingerprint `63515afbc24fbc3f86548ceef3078595b6881a3511f30a473816963898965839`. Its original metadata, logs, source manifests and runtime exports are preserved byte-for-byte. That result is not a fresh runtime verdict for current main.

The [P114 main integration record](../p114-main-integration/README.md) owns the already-deferred migration-lineage collisions and omitted extracted integration-scenario updates. This publication does not change their disposition. Rollout enrollment remains **HOLD**; no deployment or admission enablement is performed.
