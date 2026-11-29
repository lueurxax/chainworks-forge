# Chainworks Forge

@AGENTS.md

The shared [repository instructions](AGENTS.md) cover build and test commands, source ownership and proposal review.

The local MCP endpoint is `http://127.0.0.1:4000/mcp`. Set `CHAINWORKS_MCP_TOKEN` from the operator principal in `~/.chainworks/auth/principals.json`. The daemon creates this file on first start. The repository's `.mcp.json` sends `Authorization: Bearer ${CHAINWORKS_MCP_TOKEN}`.
