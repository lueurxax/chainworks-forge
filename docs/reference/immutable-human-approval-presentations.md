# Immutable human approval presentations

At the implementation approval gate, Forge saves the material that a person decides on: an exact manifest and all its parts. The app opens and verifies those saved bytes before it accepts a decision. The decision names the exact version, and implementation receives exactly the approved proposal. All of it is stored in PostgreSQL. No material body is kept in a file.

New runs of the stock `full-mvp-live` workflow use this contract, named `immutable_v1`. There is no feature switch. A run that has already started keeps the contract in its frozen snapshot.

## Frozen configuration

The stock workflow declares the contract and its inputs at the gate:

```yaml
states:
  state_6_implementation_approval:
    type: manual_gate
    presentation_contract: immutable_v1
    inputs:
      - proposal_current
      - proposal_review_summary
      - proposal_decomposition_plan
      - score_lift_backlog
```

The compiler accepts `immutable_v1` only at this manual gate and only in a workflow with `artifact_transport: versioned_api`. It rejects any other value. Preparation reads the same input list and checks it again. The list must contain the four names above and at most 32 distinct names. A name is 1 to 256 UTF-8 bytes without control characters. The name `presentation` is reserved for the generated text.

A gate without the declaration keeps the `legacy` contract. Forge does not invent presented bytes for it. When an approval of an immutable gate is created, its request row is created in the same transaction. After that the approval stays immutable, even if the run snapshot can no longer be read.

A newly configured app selects the bundled `full-mvp-live` workflow. A workflow path that the operator saved earlier does not change.

## Preparation and versions

Every input must be an accepted output of a completed stage. The review summary, decomposition plan and backlog cannot be older than the displayed proposal. If one of them used the proposal as input, it must have used the displayed one. The decomposition plan must have used the displayed review. The proposal's own earlier inputs are history and are not checked. When something is missing, the request stays in `preparing` with a diagnostic, and no decision is possible.

Each input is pinned by name, generation, SHA-256, producing stage execution and iteration. When a new output changes a pinned input, the request returns to `preparing` in the transaction that accepts the output. A queued run step then prepares the next version. The approval ID stays the same and the version number grows by one. Unchanged pins keep the saved version. Superseded versions stay readable.

All parts of one version may hold 64 MiB together. Forge checks this from metadata before it reads any body. The manifest may hold 256 KiB and name 128 parts. Forge reads and renders outside the write transaction. The write transaction checks the gate and the pins again and then saves the version.

## Saved bytes and retention

The manifest is exact UTF-8 JSON with the schema `human-presentation-manifest.v1`. It lists the parts with their types, lengths and hashes, the reading order, the pinned inputs, the renderer and the disclosure policy. `bundleSha256` is the lowercase SHA-256 of the manifest bytes. Download addresses are not part of the manifest.

The publication, its parts, their 64 KiB chunks and the manifest are written in one transaction. A reader cannot see a version without all its bytes. A full check reads every part and compares chunk hashes, length and digest. If saved bytes are missing or damaged, there is no new decision and no implementation dispatch. A lost database connection is reported as a connection error, not as damage.

The database refuses to change or delete a saved version, its parts, the chunks it uses, its approval request or its decision. There is no expiry date and no automatic purge. [P118](../proposals/118-human-presentation-operator-study-and-retention-policy.md) owns any future retention period.

## Installation and schema revision

This feature raises the execution schema from revision 150 to 151. The daemon refuses a store with another revision with `incompatible_execution_schema`. Forge has no automatic upgrade for an existing managed PostgreSQL installation. See [schema and role preparation](review-storage.md#schema-and-role-preparation) for the manual step and its limit for the app-managed cluster.

## Reads

All reads below are for operators. A read of one run checks the caller's run scope. A read of saved material also checks access to every source. An ID or an old address does not give access.

| GraphQL or HTTP read | Result |
|---|---|
| Approval fields `presentationContract`, `requestVersion`, `bundleSha256`, `humanFileVersionId`, `presentationState` | The version to open. Version ID and hash are empty and no action is offered until the state is `ready`. |
| `humanFiles(runId)` | Published material, newest first. No bodies and no machine artifacts. |
| `humanFile(versionId)` | The exact `manifestUtf8`, its hash and the parts with download addresses. |
| `/human-files/{version}/components/manifest` and `/human-files/{version}/components/{ordinal}` | Saved bytes with `private, no-store`. Token and source access are checked again for every chunk. |
| `approvalHistory(runId)` | Decided approvals with comment and presented version. |
| `approval(approvalId)` | One approval, pending or decided, with the fields above. `null` when it is unknown or outside the caller's access. |
| `runDiagnosticSummary(runId)` | Run status, pending approvals and failed latest stage attempts at `formedAt`. |
| `operatorPrincipalId`, `executionStoreId` | Who is asking and which store answers. |

MCP `approvals.list` adds the same version fields and a `readback_ref` to the manifest. The material is read as run resources:

```text
run://{run_id}/human-files
run://{run_id}/human-files/{version_id}/manifest
run://{run_id}/human-files/{version_id}/components/{ordinal}/chunks/{chunk}
```

A chunk response holds at most 64 KiB in base64, with offset, total length, part ID, hash and an end flag. One chunk read checks only that chunk. The client must verify every required part against the manifest before a decision.

## Decisions and retries

GraphQL `approveApproval` and `rejectApproval` take a lowercase UUIDv4 in `requestId`; the compatibility mutation `approvalsResolve` takes it in `callerRequestId`. All three accept `requestVersion` and `bundleSha256`. MCP [`approvals.resolve`](mcp-northbound-control-plane-server.md#approvalsresolve) uses `caller_request_id`, `request_version` and `bundle_sha256`. An immutable approval needs the version and hash. A legacy approval must not have them.

| Condition | Result |
|---|---|
| Immutable approval without version, hash or request ID, or decided with an old stage command | `PRESENTATION_CONTEXT_REQUIRED` |
| Other version or hash, changed inputs, or another stage attempt | `APPROVAL_VERSION_CONFLICT` |
| Version or hash sent for a legacy approval | `APPROVAL_CONTRACT_MISMATCH` |
| The same request ID with a different command | `IDEMPOTENCY_CONFLICT` |
| The approval already has a decision | `APPROVAL_NOT_ACTIONABLE` |
| Required saved bytes are missing or damaged | `PRESENTATION_UNAVAILABLE` |
| The same command again, with access still allowed | The first result and journal ID |

Forge verifies the saved bytes before it opens the write transaction. Inside it, Forge checks access, version, stage and pins again. The journal entry, decision, approval, audit row, stage change and next work item are saved together. Two competing decisions leave one result. Access is checked before a repeated command gets its first result. That result does not need the saved bytes any more.

Implementation takes the proposal from the saved material of the latest approval. The order is `decided_at`, then approval ID, both descending. Before every provider turn that uses the approved proposal, Forge verifies the saved bytes and the pins again. This covers work restored after a restart, repairs and continuations. If the check fails, the turn is not sent.

## Files and approval UI

**Files** shows one row per publication, with title, date, approval and version. A row opens the saved text. **Save parts…** lists the parts of the opened version and saves one part to a file after checking its digest. If a version cannot be opened, the text of the previous one leaves the screen. Machine artifacts are in **Stages** and load when that pane or **Timeline** first needs them. **Reports** has its own metadata query.

**Approvals** has one flow: open the current version, read it, then approve or reject. A rejection needs a reason. The first renderer produces selectable text; material without a supported viewer cannot be approved. When a new version replaces the opened one, the old text stays readable, marked as superseded, and its actions are off. The operator must open the new version. A failed load shows an error and never counts as a successful empty result.

Before sending a decision, the app saves the complete command: approval, version, hash, action, comment, request ID, destination and principal. Files are private to the user and synced to disk before the network call. After a lost answer or an app restart, **Retry saved decision** sends the same command. If the server answers that the version changed or the approval is closed, the app keeps the attempt in local history. A new decision then needs a new opening and a new request ID.

The packaged daemon can change its port after a restart. The app trusts it only when the discovery record names the address and the recorded live process owns that local port. It then asks the daemon for `executionStoreId` and `operatorPrincipalId`. A saved decision follows the daemon only to the same store and principal. A manually configured server stays bound to its URL.

**Decision history** lists settled approvals and can open the decided material again. A legacy row says that the presented version was not saved. The Overview pane loads the diagnostic summary only when the operator asks for it.

## Verification and compatibility

The [P116 gates](test-gates.md#p116-immutable-human-material) list the software checks. They do not replace an operator session. [P118](../proposals/118-human-presentation-operator-study-and-retention-policy.md) owns live acceptance, comparison, recall and retention policy.

An older client can still read and decide legacy approvals. For an immutable approval it receives `PRESENTATION_CONTEXT_REQUIRED`. A daemon without this contract refuses a store at revision 151.
