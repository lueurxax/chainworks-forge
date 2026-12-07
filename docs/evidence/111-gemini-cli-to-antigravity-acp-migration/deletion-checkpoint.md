# P111 Gemini CLI deletion checkpoint

The deletion checkpoint is `b69efda931b5c68bbbb1c94ebbc7e496bb2a7e4a` (`Remove Gemini CLI provider before replacement`). Its parent is the installed daemon revision `f430d755592f8d21403361f85ac549b39b8d56bd`. The original checkpoint, `9414cef62df37bb5eb1aabd4b655311dcf034ce2` on parent `3993a954a89efd725868b79cc08999b01711721b`, is preserved on `codex/p111-deletion-original-checkpoint`. The rebase carries forward the installed runtime and migrations 101 and 102, which have identical Git blobs in the deployed baseline and rebased deletion checkpoint. Historical specification: `46cc685bd:docs/proposals/111-gemini-cli-to-antigravity-acp-migration.md`. [Current ACP contract](../../reference/acp-runtime-transport.md)

## Expected build and catalog failures

On `b69efda9`, from `control-plane/`, `../scripts/cargo-managed check --locked --offline -p engine --tests` exited 101. The engine library test target reported two `E0599` errors at `crates/engine/src/capacity.rs:86` and `:107`. Both assertions reference the deleted `ProviderFamily::Gemini` variant. The Swift settings migration also still references `.geminiACP`. Task 2 removes those dependencies.

A YAML linkage check read both committed catalogs directly from Git. The deployed baseline catalog blob is `86e0ee0017bb5432a0c78b2c3abfe0e71575a4d0` and the rebased deletion catalog blob is `8ea73b37cac8b777c71b0f30271ca79bd7f55ad4`.

| Catalog | Gemini runtime profiles | Gemini backend profiles | Unresolved agent bindings | Unresolved escalation selectors or tiers |
| --- | ---: | ---: | ---: | ---: |
| Deployed baseline `f430d755` | 1 | 6 | 0 | 0 |
| Rebased deletion `b69efda9` | 0 | 0 | 8 | 11 |

The unresolved direct bindings affect the UX, UI and macOS proposal reviewers, the proposal-review router, commit/push and archive/upload roles, pre-push review, and Docs Guardian. The catalog still requires the removed provider. The deletion check inspected the YAML and its references. The Cargo command compiled test targets. Neither started a Run.

## Local execution host

- Preflight on 2026-12-07 identified installed daemon build `f430d755` and packaged database migration 102. It found no Forge app, daemon or Gemini CLI process and no listener on the configured MCP socket. The packaged database showed zero nonterminal Gemini stage or execution rows, pending/running work items, continuations, active helper leases or background leases. There was no live Gemini invocation to cancel or lease to release.
- The packaged database contains 176 historical Gemini provider-session rows with stale `process_fate=running` values and no stored PID or process-start identity. The linked executions were terminal, and the last of those rows predates the 2026-11-21 host reboot. The current process scan confirmed absence. The check did not rewrite the durable rows or add process-fate receipts for them. Two older Gemini generation projections on blocked Runs also remain historical records.
- The operator backed up Forge's `provider-settings.json`, disabled the app and daemon launch entries, and removed the npm-owned `@google/gemini-cli@0.72.0` installation. At 17:27:44 UTC the configured launch controls were verified disabled, the package and known executable locations were absent, PATH did not resolve `gemini`, and the two retired launch environment keys were absent. The process recheck found zero matches. The shared `~/.gemini/` directory was preserved.
- The approved remote Mac could not be reached. The configured SSH alias returned connection refused, and direct hostname resolution failed. Remote package, settings, process and launch state remain unverified.

The shared ACP transport and session tests and all published SQL migration files were preserved.
