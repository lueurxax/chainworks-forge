# Per-Run Workspace Isolation

Stable reference for per-run artifact isolation in the Rust control-plane daemon.

This document describes the implemented system. It is not a proposal or future-state design.

Related stable docs:

- [rust-control-plane.md](rust-control-plane.md)
- [runtime-contract.md](runtime-contract.md)
- [full-mvp-delivery.md](full-mvp-delivery.md)
- [project-workspace-contract.md](project-workspace-contract.md)
- [acp-runtime-transport.md](acp-runtime-transport.md)
- [test-gates.md](test-gates.md)

## Purpose

Results of one run never reach another. Accepted results are versions in PostgreSQL, keyed by run, so sequential and parallel runs on the same workspace cannot read each other's data. A file left in the workspace by an earlier run is not an input and cannot satisfy a transition. [Versioned workflow API](versioned-workflow-api-and-human-files.md)

Each run also owns a private directory for what still lives on disk: provider working data and diagnostic evidence.

## Transition conditions

`exists('name')` and `artifact.field` read the accepted version of the named result within the same run. The engine does not look at the filesystem.

## Per-run directory

The daemon sets `chainworks_meta_root` to `.chainworks/runs/{run_id}` when it creates the run. The value is relative to the workspace root. Callers cannot pass it to `runs.start`. Runs created before migration 013 have no value. Workspace code stays in the run's worktree, outside this directory.

`ExecutionRequest.chainworks_meta_root` carries the value to the ACP adapters. Each adapter resolves it against `workspace_root`, creates the directory, rejects symbolic links and paths that leave the workspace, and sets `CHAINWORKS_META_ROOT` to the absolute path in the provider's environment. The process environment of the daemon is not consulted for a run. Only steward, which works outside the run lifecycle, reads it. [Adapters](../../control-plane/crates/acp/src/adapters/mod.rs) · [Run creation](../../control-plane/crates/engine/src/command_handler.rs)

The catalog's `artifacts` map still gives every logical name a path template such as `${CHAINWORKS_META_ROOT:-.chainworks}/review/prepush.json`. For workflow results the template identifies the contract. Nothing is written to or read from that path.

## Readback

| Surface | Field |
|---|---|
| `domain::Run` and the PostgreSQL `runs` relation | `chainworks_meta_root`, nullable |
| GraphQL `Run` | `chainworksMetaRoot`, nullable |
| MCP `runs.get` and `runs.list` | `chainworks_meta_root` |

## Test gate

```bash
./scripts/test-gate.sh proposal-050
```

The [gate](test-gates.md) runs the focused per-run isolation tests and then the whole Rust workspace.
