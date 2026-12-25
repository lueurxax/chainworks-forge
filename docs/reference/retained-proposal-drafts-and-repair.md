# Retained proposal drafts and targeted repair

Retained drafts and targeted repair are an opt-in Rust control-plane path for `proposal_writer/refine_proposal`. They build on the versioned workflow output store. Select the path in the workflow source before starting a new run.

```yaml
workflow:
  execution:
    artifact_transport: versioned_api
    proposal_repair: targeted_v1
    proposal_repair_backend_profile: proposal_repair_local
```

For a new run, bind that profile to the exact Muse Glimmer model below. A frozen plan keeps the original Qwen4 or Qwen3.8 binding. If that model digest is missing, the adapter stops before dispatch. It never substitutes the new model on resume.

```yaml
backend_profiles:
  proposal_repair_local:
    provider: ollama_text
    model: "muse-glimmer-1.5:30b-nvfp4@sha256:4cf00de1d52460d18f0db1f3af41f2be666c46e95aa6b8f0120d923f9a6b63ab"
    temperature: 0
    max_turns: 1
    structured_output: json
```

The compiler applies `proposal_repair_backend_profile` only to `proposal_writer/refine_proposal` and freezes its provider, model, read-only worktree binding and repair budget. Initial proposal drafting keeps its configured writer and two-output contract. Targeted repair requires `versioned_api`, including when the workflow also selects `atomic_v1` file control. Set `workflow.execution.proposal_repair_budget.max_attempts_per_defect` to 2 and `max_total_attempts` from 1 through 64. The total defaults to 2. [Workflow compiler](../../control-plane/crates/workflow/src/compiler.rs)

## Authority and private history

The first full output submission remains immutable. Migration 112 adds private roots, child revisions, selected heads, grants, receipts, check evidence and provider send records. Migration 123 adds durable per-defect attempt accounting and ordinary retry associations. Migrations 124–127 add admission, process ownership and native file publication metadata. Migration 129 adds the bounded model API receipt. The accepted workflow generation remains unchanged while a draft is being repaired.

A basis binds the run, original stage and agent execution, task, review pass, pinned input generation, every present input hash and the complete read set including absent inputs. Current claims are checked separately from the durable original submission manifest. Recovery records bind successive executions to the original source for the same work item. An ordinary new stage attempt also reuses the selected tip and original budget when the review pass, full input read set and task manifest still agree. Copied submissions do not create a new repair history or budget. An acceptance key binds both the selected revision and settling execution, so a prepared but unaccepted candidate cannot conflict with its recovery successor.

Only the engine issues amendment grants. A grant names a defect, exact parent and output hashes, permitted operations and field pointers. JSON operations support `test`, `add`, `replace` and `remove`. Item-scoped array operations resolve the logical item again after every operation. A unique Markdown range is also supported by the repository API. A bundle grant authorizes an atomic correction across explicitly scoped proposal outputs. A failed operation leaves all previous bytes and the selected head unchanged. Failed requests consume a durable attempt; identical request replay does not. Each permitted defect has at most two short attempts within the frozen overall budget, including across restart, new request keys and new sessions.

`workflow_outputs.amend_draft.v1` requires an operator principal with run access and `WorkflowOutputsSubmit`. The MCP boundary applies the same repository operation and durable receipt as the executor. Replaying the same request returns the original receipt; a changed request with the same key conflicts. A cancelled or superseded execution cannot issue a new amendment.

## Checks and settlement

Refinement validates all declared contracts and the pinned current backlog. Every backlog ID occurs exactly once across addressed, unresolved, deferred and disputed coverage. Unknown IDs, duplicates and missing entries fail. The check record retains a count for every current ID in all four categories, including zero counts. Rich coverage entries preserve grouped `source_issue_ids` and supplied external-wait metadata. Historical string IDs refer to the full immutable backlog row. An external hold remains unresolved or deferred.

Check evidence is bound to the exact private revision and all three hashes. Settlement rechecks the selected head, current source claim, input versions and successful check evidence in the same PostgreSQL transaction that accepts the complete workflow output generation, artifact index, terminal agent status, work-item completion and its unique attempt-bound advancement. A successful private amendment does not itself publish an output.

Reflected diagnostics reuse P079 redaction and fencing. Each source fragment is limited to 2,048 UTF-8 bytes and their aggregate to 8,192 bytes; truncated reflected text carries its original SHA-256 and truncation marker. Ordinary reports expose hashes, check status, lineage, bounded status categories, call counts, timings and usage, while response bodies and raw validator material stay private.

The versioned semantic registry currently recognizes the two exact archived P070-R14 findings and their immutable source rows. It checks status/decision ownership and truthful removal of a forbidden rollout field across all three outputs, and conditional stderr promises including zero-byte writes and the proposed failure/cancellation/usage fixture cases. Evidence records the checker version, implementation/source hashes, original finding, all input hashes and all three output hashes. Every candidate reruns all applicable checks, including previously passing ones. Unknown findings stay with independent review. These are bounded checks of design promises; they do not prove execution of the future system.

## Provider calls and recovery

A received amendment with a malformed `/basis/run_id` remains rejected. Its durable response can supply bounded, P079-fenced field diagnostics to the next permitted attempt, including the trusted expected UUID. This does not normalize identities or authorize a valid foreign UUID. Reading these diagnostics rechecks the current claim and exact selected parent. A transport failure preserves the unresolved send fence across restart.

The engine rebinds the request manifest and reruns source-policy admission before every repair call when the frozen review-context mode is enabled. Revocation holds before a send is reserved. The engine persists a repair reservation before dispatch. It records the actual response before applying a patch. Before another send, it reconciles the original root's pending sends: a saved valid response is applied without another provider request; an unknown outcome or unsafe application holds with `p114_repair_send_requires_reconciliation`. Repeated restart retains the root, selected child, reservations and receipts.

The supported production binding is `ollama_text` on the local Ollama service at `127.0.0.1:11434`. Forge checks the installed model catalog against the frozen digest before sending a single inference request addressed by that digest. The adapter supplies the prepared prompt and pinned input records as text. It grants the model zero filesystem, shell, tool, MCP or host execution authority. The loopback endpoint is fixed and the request carries no ambient proxy or credentials. P114 holds Codex and other unsupported provider bindings before dispatch with `repair_permission_unavailable`. [Ollama adapter](../../control-plane/crates/acp/src/adapters/ollama_text.rs)

The adapter bounds the rendered input to 192 KiB, the model catalog response to 2 MiB, the inference response to 8 MiB and HTTP framing metadata to 16 KiB. It uses a 3-second connection timeout and a 900-second overall deadline that includes local queue time. Inference uses temperature 0, seed 713, disabled thinking, a 65,536-token context and up to 6,144 generated tokens. Profile configuration accepts a single JSON turn with temperature 0 and no effort or runtime override. [HTTP transport](../../control-plane/crates/acp/src/adapters/ollama_text/http.rs) · [Workflow compiler](../../control-plane/crates/workflow/src/compiler.rs)

The terminal text must contain one JSON document with one `CHAINWORKS_OUTPUT` object. Refinement returns exactly `proposal_current`, `proposal_revision_summary` and `proposal_feedback_coverage`. Targeted repair returns exactly `proposal_draft_amendment`. Unknown and duplicate keys, additional documents, and malformed envelopes are rejected. The envelope is capped at 1 MiB, with up to 256 KiB for one output and 512 KiB for all outputs together. Smaller declared file limits also apply. [Output parser](../../control-plane/crates/acp/src/adapters/ollama_text/output.rs)

The engine persists a typed `bounded_model_api` admission receipt before sending the prompt and marks the record complete when the adapter finishes. The record carries no provider PID or ACP session. File capture and restoration hold when completion evidence is unavailable. The adapter issues no automatic retries, and the repair send fence still holds an unknown response for reconciliation. Legacy subprocess receipts require passive proof that all descendants bearing the inherited sandbox label have exited, including those that change process groups. Old write-enabled snapshots with interrupted staged outputs hold with `restore_requires_write_reconciliation`. Existing provider escalation holds remain authoritative. [Provider lifetime and receipts](../../control-plane/crates/engine/src/proposal_process.rs)

## Output transport and atomic file control

With `artifact_transport: versioned_api`, Forge stages the three output bodies from the strict response and settles them through the versioned store. Set `workflow.execution.proposal_file_control: atomic_v1` alongside `artifact_transport: versioned_api` and `proposal_repair: targeted_v1` to select native file control. Both modes use versions accepted by PostgreSQL for pinned inputs and metadata. In `atomic_v1`, Forge precreates the three output files in a private attempt directory outside the source workspace and worktree. After validating the complete model response, the adapter writes the bodies through the preopened file descriptors and returns the logical name, exact path, SHA-256 and byte count for each output. The engine verifies the references against the files before staging. [Private output files](../../control-plane/crates/acp/src/adapters/ollama_text/private_files.rs) · [File control](../../control-plane/crates/engine/src/proposal_file_control.rs)

The executor validates and persists the provider submission, then prepares a content-addressed catalog and manifest before starting the acceptance transaction. Migration 126 binds that catalog to the accepted generation, with the original submission identity, settling attempt and all output hashes. Acceptance commits alongside the artifact index and work-item settlement. Publication switches a single pointer after the PostgreSQL transaction commits. Startup repairs the pointer from the latest accepted catalog before catch-up work. A concurrently claimed advancement is deferred while publication cannot be repaired. A new read operation holds while its accepted catalog lacks a matching pointer; it never falls back to partially written provider files.

A transition decision, versioned review input batch and code-writer handoff pin their numeric input generation once. File-controlled proposal outputs also use the verified immutable catalog for that generation. Artifact-index URI reads check the same catalog before serving bytes. Readers that started earlier can finish from their pinned generation after the next publication.

## Verification and admission

`./scripts/test-gate.sh proposal-114` and `p114` select the same focused proving path. The gate includes an explicit `p114-crash-proof` build for owned-child SIGKILL checkpoints. Its pause hooks are absent from ordinary daemon builds. Fixture proof, live model quality, provider enforcement and default enrollment are separate admission facts. The rollout starts on HOLD. An opted-in start with missing, stale, digest-mismatched or nonqualifying evidence remains blocked before work is queued. A released start freezes the admission revision and the workflow and catalog hashes. An operator disable closes new admissions and preserves the mode, private history and accepted generations of existing runs. [Test gates](test-gates.md#proposal-114p114) · [Historical evidence](../evidence/2026-12-09-p114/README.md) · [Registered matched comparison](../evidence/2026-12-10-p114-r4/README.md)

A global operator with the explicitly granted MCP capability `p114.rollout.manage.v1` can read policy and metrics, attest receipt bytes with their SHA-256 digests, disable by expected revision, and ingest checker development or maintenance time. `install` uses `p114_behavioral_gate_receipt_v1` and `p114_matched_trial_receipt_v1`. Record the current compiled source fingerprint from `get`, the proven workflow and catalog snapshot hashes, completion times, and the original evidence digests. The gate receipt supplies the artifact digest for each declared hold condition. The trial receipt carries protocol and blind-grade digests, the three primary comparisons, the separate failed baseline and distinct held-out cases. Receipts expire for new admissions after 30 days or when the compiled source or requested snapshot pair changes. Keep the referenced evidence with the attestation.

`get` reports durable totals for released admissions, author send reservations, charged repair attempts, original submissions reused on recovery, complete bundle publications, and holds. End-to-end duration measures start through the last accepted proposal bundle per run. Engineering time is a separate total. Submit a UUID, evidence SHA-256, duration in milliseconds, and the `development` or `maintenance` category. Retrying the same receipt ID with the same contents preserves the total.

Sources: [draft repository](../../control-plane/crates/db/src/repos/workflow_outputs/drafts.rs), [executor](../../control-plane/crates/engine/src/executor.rs), [coverage validation](../../control-plane/crates/engine/src/proposal_refinement.rs), [workflow compiler](../../control-plane/crates/workflow/src/compiler.rs), [file bundle](../../control-plane/crates/engine/src/workflow_bundle.rs).
