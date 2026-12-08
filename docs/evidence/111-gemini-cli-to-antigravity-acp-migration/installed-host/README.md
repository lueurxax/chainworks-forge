# Installed host cutover

The installed signed app, daemon and catalog identify `46cc685bd`. Before replacement, the outgoing app/daemon were absent and managed launch entries disabled. The outgoing bundle was atomically exchanged and removed before the restored app migrated settings. The current SMAppService agent is enabled/running; the legacy restart entry remains disabled. Known Gemini executable and package locations are absent, while shared account state is preserved.

The daemon returned Ready with schema 103 and build `46cc685bd`. Startup persisted settings v2 and produced an intact schema 102 preflight backup. Read-only MCP, report and GraphQL calls preserved literal historical Gemini identities. The readback script compared all 10 historical Gemini event/lease identity tuples with the pre-upgrade snapshot and migration 095 checksum, then checked database integrity.

The receipts omit private paths, raw launchctl output, account state, credentials and provider-native IDs. Forge historical Run, execution, repair and lease IDs remain for before/after comparison. The daemon installation path is represented as `$HOME/.local/bin/agy`.
