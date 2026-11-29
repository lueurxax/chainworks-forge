# Claude ACP Upgrade

Date: 2026-09-29. Scope: the installed Claude ACP adapter and its own dependencies,
following the Sonnet 5.5 catalog refresh. Operator explicitly authorized upgrade.

## Installed Versions

| Component | Before | After |
| --- | --- | --- |
| `@agentclientprotocol/claude-agent-acp` | 0.81.2 | 0.84.0 |
| Claude Agent SDK | 0.3.280 | 0.3.284 |
| ACP SDK inside Claude ACP | 1.5.0 | 1.5.1 |
| Bundled Claude Code native CLI | 2.1.280 | 2.1.284 |
| Standalone Claude Code | 2.1.284 | 2.1.284 |

The npm stable tag was resolved to an exact 0.84.0 install, with lifecycle scripts
disabled. The adapter's native binary was resolved from its own SDK dependency,
not from the standalone CLI on PATH. Both version checks returned 2.1.284.
This meets the documented Sonnet 5.5 minimum; it does not prove account access.

## Verification And Cutover

1. Installed the candidate separately under
   `/private/tmp/cw-claude-upgrade-20260929` and verified dependency resolution.
2. Ran only ACP `initialize`, protocol 1, with an empty HOME and environment
   allowlist. No credentials, session/new, prompt, or project MCP access was
   supplied. The candidate returned agent version 0.84.0.
3. Live MCP readback showed P095 run `49e8cb61-9b8c-4682-9546-b56e75602c23`
   blocked, and its latest Claude proposal_writer attempt failed. Daemon logs
   tied execution `1753dbb6-8e97-4e67-960b-0710ffc93798` to quota failure and
   discarded late output. The surviving processes 43286/43288 belonged to that
   attempt's debug path and shared process group 43286. After rechecking process
   identity, terminated only that group with SIGTERM and verified no Claude ACP
   or bundled-Claude process remained before replacing the package.
4. Preserved the old package tree and executable link, reviewed the npm dry run,
   and installed the exact candidate globally. No run cancellation, retry,
   approval, database write, artifact deletion, or daemon restart was performed
   by this maintenance operation. The other active run used Codex and was not
   stopped.
5. Repeated dependency resolution, bundled CLI version, and initialize-only
   checks against `/opt/homebrew/bin/claude-agent-acp`; all passed. Probe processes
   exited and were reaped. The existing executable path remains unchanged.

## Local Evidence

All paths below are under `/private/tmp/cw-claude-upgrade-20260929`.

| Evidence | SHA-256 or Result |
| --- | --- |
| `previous-global-claude-acp.tgz` | `54db3792be30c89537d483e906ce8e04931910f8640a19b03918d12d4592a17c` |
| Candidate `package-lock.json` | `a5fbd1bcabb52d2385739d5867e143b478dc24aa37bd71c97f32ca7b6e038f36` |
| `probe-1790668040022/initialize.json` | candidate: protocol 1, agent 0.84.0 |
| `probe-1790668128368/initialize.json` | installed: protocol 1, agent 0.84.0 |

Authenticated model invocation, resume/cancel interoperability and P095 recovery
were not tested or claimed. Existing frozen runs retain their model assignments.
The previously recorded Claude resume wire mismatch is not declared fixed by
this dependency upgrade.

Sources: [upstream changelog](https://github.com/agentclientprotocol/claude-agent-acp/blob/v0.84.0/CHANGELOG.md),
[Claude Code model requirements](https://code.claude.com/docs/en/model-config).
