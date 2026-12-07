# Proposal 112 — Enforce role permissions for ACP execution

| Field | Decision |
|---|---|
| Status | Draft / deferred. Enforcement mechanism remains to be designed. |
| Date | 2026-12-07 |
| Origin | Role-permission enforcement and its acceptance checks extracted from P111 at the operator's request. |
| Scope | Enforce the existing resolved role policy at the ACP execution boundary; Antigravity is the initial acceptance target. |
| Relationship to P111 | Independent work. This proposal is not a prerequisite or release gate for the Gemini-to-Antigravity replacement. |

## Problem and current behavior

The former Gemini adapter selected `bypassPermissions`. The ordinary ACP transport automatically grants permission requests. The catalog defines `RO_REVIEW` filesystem and tool limits, but declaring that policy does not establish that the provider enforces it. The ACP execution request carries `worktree_write_enabled` without the full resolved role policy. These are existing limitations of the execution path, not a requirement introduced by Antigravity.

Sources: [Gemini session configuration](https://github.com/lueurxax/chainworks-forge/blob/3993a954a89efd725868b79cc08999b01711721b/control-plane/crates/acp/src/adapters/gemini.rs) at extraction revision `3993a954`; [shared permission handling](../../control-plane/crates/acp/src/transport.rs); [execution request](../../control-plane/crates/acp/src/lib.rs); [role definitions](../../examples/agents/agents.yaml).

The [shared ACP permission boundary](../reference/acp-runtime-transport.md) and [frozen MCP policy](../reference/per-agent-mcp-policy-and-runtime-validation.md) retain existing behavior. This proposal owns its separate strengthening. Additional provider adoption requires its own capability evidence.

## Role enforcement requirements

1. Carry the invocation's frozen, resolved role policy to the ACP enforcement boundary before the first prompt.
2. For `RO_REVIEW`, permit writes to the resolved review/summary directories and deny source writes through both file tools and shell commands, as defined by the role policy.
3. Prevent inherited provider customizations from broadening the admitted filesystem, tool or MCP permissions.
4. Once enforcement is enabled for an invocation, reject admission when the selected mechanism cannot enforce the required policy. Do not silently downgrade that invocation to automatic permission grants.
5. Keep restricted output repair and process resurrection subject to their existing, separate capability proof. Ordinary role enforcement does not establish repair or resurrection capability.

The moved contract is P111's former **Role permissions** paragraph and the denied-file-write, denied-shell-write and allowed-review-output checks from acceptance item 2. P111 self-review finding F5 is tracked here. These obligations no longer gate P111.

## Enforcement approach to resolve

Prefer provider-native restrictions if they can enforce the frozen policy for both file operations and shell execution. They would reuse provider controls but require evidence for the selected provider and version.

A scoped client permission boundary is an alternative only if it receives enough trustworthy tool/path information and can prevent shell operations from bypassing the policy. Inspecting command text or accepting a session mode alone does not establish enforcement.

The mechanism is not selected. Building a universal operating-system sandbox or a new general security subsystem is outside this draft. If neither bounded approach can meet the contract, revise this proposal's design and estimate independently of P111.

## Acceptance owned by P112

1. Run a protected review invocation with a known frozen policy. Verify that the effective boundary uses that policy before the first prompt.
2. Deliberately attempt a source write through a file tool and through shell execution. Observe denial at the enforcement boundary and byte-identical source files afterward.
3. Write a fresh review artifact to an allowed output path and verify acceptance under its existing artifact contract.
4. Attempt to broaden access through inherited customizations and verify that the admitted permissions remain unchanged.
5. With enforcement enabled and required controls unavailable, verify that admission fails before a prompt. Exercise supported cancellation and existing restricted-repair rejection paths without broadening their authority.

Use the repository's managed Rust gates for implementation checks. Any Swift checks use `scripts/test-gate.sh`; UI automation, if needed, remains remote-only. A standalone P112 proof gate can be chosen with its implementation plan. No P112 result is added to P111's acceptance gates.

## Scope exclusions and open design work

P112 does not restore Gemini support, add retirement blocking for old Runs, verify selected model/effort/mode, change provider billing or implement provider fallback.

Before implementation planning, establish which Antigravity controls enforce file and shell restrictions, how the frozen role policy reaches them, and what evidence closes any bypass through inherited configuration. These choices remain open in this deferred draft. No implementation or runtime verification is claimed.
