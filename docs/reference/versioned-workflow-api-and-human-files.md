# Versioned workflow API and human publications

The Rust control plane owns accepted workflow-output versions. `Run.uses_versioned_outputs()` selects the transport from the saved workflow snapshot. New runs on both executable presets default to `versioned_api`. Old file snapshots retain their mode. An API error does not enable file fallback. [P117](../proposals/117-versioned-forge-api-without-intermediate-files.md) remains active until its separate end-to-end and load acceptance obligations are proven.

## Admission and accepted versions

Both executable presets bind the initial title and body through `input.idea`. [Proposal to Release](../../examples/workflows/workflow.yaml) and [full-mvp-live](../../examples/workflows/full-mvp-live.yaml) are tested as shipped. The historical `input.file` binding remains available on legacy file recovery. A newly authored versioned graph that includes this undeclared binding fails admission.

The compiler validates API input/output names, conditional inputs, transitions, post-approval tasks, dynamic selections and enabled failure escalation against frozen logical bindings and supported provider families. Errors identify the stage, binding and reason before provider dispatch. Engine-owned P077 records are recognized explicitly. Declaring a provider is not evidence that every installed profile has passed the full P117 execution matrix.

The bounded Ollama adapter requires the targeted P114 proposal repair grant and the adapter's pinned model and permissions. A new ordinary author, reviewer, dynamic selection or escalation cannot acquire that grant by selecting an Ollama profile. Previously frozen file bindings remain readable.

To pause new API admissions, start the daemon with `CHAINWORKS_P117_PAUSE_NEW_RUNS=1`. Every set value except `0` pauses new versioned runs. A new `StartRun` records `versioned_workflow_admission_paused` before provisioning. Existing requests keep their journal and frozen inputs. The pause does not rewrite either transport or turn a rejected API request into a file run. Unset the variable and restart the daemon to reopen admission.

The independent P114 `atomic_v1` file control retains its frozen route. Operator readback identifies it as `p114_atomic_file_control`; it does not qualify as strict P117 API-only exchange. Ordinary conditional bindings without an implemented consumer are rejected at admission.

The supported conditional proposal writer is the sole ordinary task at phase zero, with no system or dynamic work in its destination stage. Its accepted inputs are pinned by the producing transition. Other placements are rejected before dispatch. With P113 enabled, the producing source must have one edge to that writer; the unopted exact-edge path remains supported.

Older runs with no snapshot quartet compile their legacy file transport before API admission, even when the current YAML defaults to API. An incomplete or invalid snapshot quartet remains an integrity error. New file-mode approval requests persist their stage-execution relation; historical unlinked file decisions require an unambiguous stage lifetime. Both file and API gates read the decision for their current attempt.

Workflow outputs retain immutable generations, exact source identities, expected-base conflicts, atomic acceptance and idempotent replay. Agents use scoped `workflow_outputs` tools and `chainworks://runs/{run_id}/workflow-outputs/{generation}/{name}` resources. Private drafts, repair grants and native effect settlement keep their existing acceptance owners. [Retained drafts](retained-proposal-drafts-and-repair.md) · [Review source authorization](review-context.md#accepted-review-data)

An operator with workflow output read access may set `include_accepted_generation: true` on `workflow_outputs.submit`. The usual `staged` receipt then includes `accepted_generation`. The field is null before acceptance. Redelivering the same command after settlement returns the original generation, even after later publications. Forge checks the execution, base, key, complete output names and digests, and authorizes release for every source. A reclaimed execution also needs a recorded link to the original work item. Use that generation to request individual versions. Omitting the option preserves the original response shape and write-only access.

When an escalated V1 execution itself fails, the scheduler checks the profile of the failed attempt against its recorded tier, the frozen policy hash, the execution claim and the active targeted retry. The ledger may already point to the next tier. The original task, prompt and permission checks still apply.

An operator retry of the failed agent uses the tier of the active ledger too, so consecutive retries move to the next provider. It passes the same tier check. When the ledger is paused, for example after a disconnect, the retry leaves the chain and uses the fixed substitute of the task, if there is one.

On a versioned retry with a retained draft, the executor rechecks the supplied draft bytes against the frozen schema. For missing required fields, `retry_diagnostic` in the Forge record binding identifies the source attempt, output name, digest, contract and missing field names. It includes only bounded schema identifiers. Validator prose and local paths stay out of this hint. The draft stays private until settlement.

Validation failures and failed-stage reports use `chainworks://runs/{run_id}/diagnostics/{artifact_id}`. Operator readback binds the report name and digest to that run and producer, checks the sources supplied to the execution, and revalidates the original access receipt and shared Idea origins before release. Diagnostics cannot satisfy workflow inputs or transitions.

## PostgreSQL ownership

Each execution store owns its accepted generations, submission receipts and proof metadata in PostgreSQL. The object directory holds the raw bytes of large outputs and binary proofs. Opening a cold store verifies the snapshot and required objects before exposing any publications. A quarantined source, missing bytes or an integrity mismatch prevents admission.

On retry, a cancelled producer can hand off a private submission only within its original run, stage, work item and base generation. The replacement must hold the live execution claim. Only a proof named by the submitted descriptor transfers. The receipt lookup follows that recorded handoff and checks the accepted generation before reporting success.

A diagnostic read binds its producer, execution sources, recipient and policy version. The final authorization check takes place after reading the payload. A policy change invalidates the original receipt even if a fresh read would succeed.

## Binary workflow proofs

For a declared binary output, use the daemon's MCP HTTP origin with the operator bearer authorized for `workflow_outputs.submit`. The client computes SHA-256 over the binary payload and streams it with an exact `Content-Length` from 1 byte to 256 MiB. The endpoint accepts lowercase hex digests and logical names of up to 256 ASCII letters, digits, dots, underscores or hyphens, excluding `.` and `..`.

```http
PUT /mcp/runs/{run}/workflow-proofs/{stage_execution}/{agent_execution}/{base_generation}/{name}/{sha256}
Content-Type: application/octet-stream
Content-Length: {byte_length}
```

The response contains `status=private`, the execution tuple and an `output` string of the form `chainworks://proofs/v1/{sha256}/{byte_length}`. Submit that exact string under the same output name alongside the other values through `workflow_outputs.submit`. The descriptor is a value, never a storage address. The task's output schema still applies. The engine verifies the object and links it in the transaction accepting the entire generation. Until then, a known digest grants no read access. Machine proofs stay out of Human Files unless separately presented to a person.

Retry an interrupted PUT from the first byte. A complete upload replays for the same execution, base, name, digest and length. Different bytes under that identity conflict. A short body or digest mismatch fails validation. A private upload cannot change an accepted generation. The daemon bounds incoming streams to four simultaneous requests and five minutes per upload.

Read the producing version via the workflow-output resource. Its `sha256` covers the UTF-8 descriptor. The additional `proof` object carries the binary `sha256`, `byte_length`, MIME type and relative `stream_url`. Use the same MCP origin with workflow-output resource access.

```http
GET /mcp/runs/{run}/workflow-outputs/{producing_generation}/{name}/proofs/{sha256}
```

To present a binary attachment, send an empty `POST` to the exact `stream_url` with `/present` appended. This requires both resource and submit access. The caller becomes the sole audience. Repeating the operation returns the same `version_id` for `humanFile`. The list still retrieves metadata only and the selected component reads the original binary without copying it. Source permissions are rechecked before registration and during reads. On recovery of a private submission, only the matching descriptors from the verified original work item follow the new execution claim.

Proof headers, human metadata and component headers are released only after the writer checks the original recipient, policy version and source set. A policy replacement invalidates an in-flight read even if the new policy would allow a fresh request. The list shares one release decision across its visible rows. Each subsequent chunk is checked against the original authorization. A policy change during inline text delivery returns the same absent detail as an unknown version. For principal reads with more than 1,024 sources, the check uses distinct reachable identities and keyed generation lookups. The per-agent limit is unchanged.

Each stream checks the complete digest before returning any bytes, then checks each chunk against that manifest and rechecks source authorization and the live principal. Downloads use at most eight simultaneous readers. Migration 147 stores the execution identity and accepted version link. Retain the internal workflow object directory together with the database when moving the store.

## Human Files API

`humanFiles(runId: ID!)` lists registered human publications. Its rows contain `versionId`, `title`, `publishedAt`, optional `approvalId`, `mimeType`, `sha256` and `byteLength`. It reads publication metadata and checks source authorization without scanning machine-output history or loading component bodies.

`humanFile(versionId: ID!)` opens one immutable publication. Small text has nullable `contentText`; larger or compound material exposes ordered `components`, each with `componentId`, title, MIME type, SHA-256, byte length and a relative authenticated `streamUrl`. `GET /human-files/{versionId}/components/{componentId}` streams the selected component. The HTTP boundary validates the bearer principal and source access again while streaming. Known IDs and deduplicated bytes do not bypass the run/publication/source checks.

Registration requires exact accepted workflow-output sources from the same run. Direct IdeaSeed, LegacyArtifact and file-generation sources cannot establish a publication. Same-key registration replays the original identity; changed material conflicts. Approval pins, native P094 boundary questions and human finalizer results register at their acceptance boundary. An arbitrary machine `run_report` output does not become a human publication.

Migration 137 restores old approval links only where the saved accepted version proves the decision. Historical P094 inline and external bodies pass the same hash/length and producer/stage/key/approval/time verification before publication. Missing or corrupt material cannot create a link; restored canonical bytes may recover the verified original question on a later open. The original decision remains available when its material cannot be reconstructed.

`reportMetadata(runId: ID!)` provides report-index metadata through a dedicated indexed query. It preserves legacy `format=report` entries without loading all machine artifacts or report bodies.

## Native sandbox delivery and readback

The versioned native Connect path sends actual archive bytes only to a configured `sandbox` loopback receiver (`http://127.0.0.1:<port>/<path>`). Forge verifies the artifact digest and length, streams bounded chunks with the durable effect key, and accepts only a matching bounded acknowledgement containing the receiver's upload identity. An unresolved acknowledgement leaves the external effect on reconciliation and cannot authorize an automatic second upload. Unsupported targets or modes fail closed. This adapter does not provide production App Store Connect staging delivery; archive construction retains the existing build-product convention.

Verified build archives are installed in private run-owned storage under `Run.artifact_root` before build settlement. Forge synchronizes the bytes and directories before saving the settled result. These build products are retained with the run, so loss of process scratch between restart and the first upload does not remove a settled archive. An ambiguous external upload still requires verified reconciliation and cannot auto-repeat.

The matched file control opts in by freezing `"sandbox_delivery":{"protocol":"verified_v1"}` in the delivery configuration. Its private receiver must acknowledge the actual bytes and operation key. Existing file snapshots without this option retain their historical behavior. Supervised native builds enforce a deadline, terminate the owned process group on cancellation and reap children before releasing execution capacity.

The run report, MCP and GraphQL expose the saved transport, accepted generation and its base even before a rollout check exists. GraphQL uses camelCase names. Artifact-level release receipt metadata uses that publication's exact producing tuple; later finalizer generations do not rewrite its attribution. A passing rollout declaration cannot establish runtime proof: P117 runtime readback reports `not_run` for an unattested behavioral gate, `hold` for full cutover and the missing proof identities. Local test reports do not silently become installed runtime attestations.

## Verification boundaries

[The P117 gate](test-gates.md#proposal-117p117) exercises the actual native owners and records test counts and source fingerprints. Its default success covers the native predicates named in the report. The optional `--acceptance-trials` mode collects separately registered matched measurements and records each remaining hold. Full P117 acceptance separately requires E1–E4, DB1–DB3, supported workflow/profile coverage and the required UI evidence. Incomplete process-tree visibility, missing original replay archives, an unavailable approved remote UI host or failed relative latency comparisons remain open conditions.
