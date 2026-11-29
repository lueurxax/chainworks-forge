# Headless Release Evidence Contract

Revision 3, 2026-09-19. Normative production-release child of the
[headless design](2026-09-19-xcode-headless-mcp-design.md).
Owns P2-01 and acceptance of the runtime/wire contracts. Nothing in this
document authorizes a live probe, permission grant, installation or run retry.

## Iteration Applicability

This is the I4 full-migration release gate, not a prerequisite for implementing
or closing [I1](2026-09-19-xcode-headless-iteration-1.md). I1 produces an experiment
record with per-case outcomes and limitations, not this receipt or a release
pass. Cold start, packaged launch/consent, production recovery and full workflow
coverage remain later obligations. Their absence must not be misreported as
I1 failure, but it still prevents a full-migration Ready/release claim.

The original review findings remain tracked across iterations. Moving a check
later changes scheduling, not its result. Any proposed change to required
capabilities or the trust boundary needs explicit review before this release
contract changes; successful fixture reads are not a substitute.

## Required Artifact

Every proposed release has a redacted JSON receipt at
`docs/evidence/xcode-headless/<release-id>/release-receipt.v1.json` and a manifest
of referenced evidence files with SHA-256 digests. Release ID is a source/build
identity, not a mutable `latest` pointer. The normative receipt schema belongs
to the same `control-plane/contracts/xcode-headless/v1/` bundle as the wire DTOs.
No release receipt has been generated for this specification revision.

Receipt object has exactly these fields; all are required:

| Field | Type / contents |
| --- | --- |
| `schema_version` | integer, exactly 1 |
| `release_id` | nonempty bounded string |
| `source_commit` | exact source commit; dirty source requires separate content digest and cannot masquerade as that commit |
| `source_content_digest` | canonical source artifact digest |
| `generated_at` | UTC RFC3339 timestamp |
| `app` | version, build, bundle ID, signing team, designated-requirement digest, artifact digest |
| `daemon` | version/build SHA, artifact digest, signing requirement digest, DB schema version |
| `xcode` | version/build, selected toolchain identity digest, service bundle ID/build |
| `launch_identity` | packaged/development mode, UID pseudonym, daemon/bridge executable digests and signing requirement digests |
| `service_generation` | redacted boot/start identities, PID, bundle/executable identity digests |
| `contract` | manifest, schema bundle, effective policy and binding digests |
| `consent` | `approved\|denied\|unknown`, actual principal and folder-scope digests, evidence reference |
| `capabilities` | required workflow capability rows and their admitted route/evidence |
| `checks` | exactly the named check rows below |
| `unresolved_attempt_count` | nonnegative integer from the durable journal |
| `evidence_manifest` | relative evidence paths and content digests, no external mutable URLs |
| `verdict` | `pass\|hold`; computed, never a manual substitute for failed checks |
| `receipt_digest` | canonical receipt digest, excluding this field itself |

All nested fields in the table are required strings unless a type is stated.
Digests are 64 lowercase hex. Unknown facts use a check with `unknown`, not an
invented value such as `n/a` in a mandatory identity. Raw filesystem paths,
bearer tokens, signing private material and Apple payloads never enter the
release artifact. Use stable receipt-local project/host labels with digests of
the validated identities; privileged local readback retains the actual paths.

## Check Rows And Hold Rule

Each check row has exactly `status`, `observed_at`, `evidence_refs`, `details`
and `source_identity_digest`. Status is `pass|fail|unknown|not_run`.
Details are a bounded redacted explanation, not executable recovery instructions.
A check cannot pass without at least one matching evidence reference.

Required check names:

| Check | Required evidence |
| --- | --- |
| `ide_absent` | IDE absence before and after real broker acceptance; service presence is distinct |
| `packaged_launch_identity` | Actual packaged daemon/bridge signing and launch chain, not development-shell approval |
| `consent_scope` | Agent and exact project folder allowed, unsafe global permission disabled |
| `cold_start` | Controlled-host start with no foreign clients stopped; exact selected service acquired |
| `warm_attach` | Running service connection without IDE or service restart |
| `project_binding` | Structured exact requested/actual path mapping and a scoped read through the broker lease |
| `foreign_project_rejection` | A second distinct project remains inaccessible through the first lease |
| `confinement` | Execution-time guarantee/evidence for every admitted path/handle-sensitive tool |
| `reuse_revalidation` | Stale project/service/policy blocked before reused prompt transmission |
| `broker_shim_exclusion` | Both routes use one coordinator; concurrent effect dispatch rejected/queued |
| `restart_recovery` | Stale leases invalidated; dispatched uncertainty restored; zero automatic replay |
| `effect_dedupe` | Repeated nonce and new key under unresolved hold produce no second effect |
| `public_redaction` | Unauthenticated health and error paths contain no project/generation/attempt detail |
| `mixed_versions` | Old/new Swift/daemon and future enum/version cases match the wire contract |
| `canonical_gates` | Required repository gates and remote-only UI policy respected |
| `required_capabilities` | Every frozen workflow-required Xcode capability has an admitted, tested headless route |

Capability row fields are `capability`, `required_by`, `route`, `status`,
`evidence_refs`. Route is `headless_mcp|canonical_gate|existing_filesystem`.
An unrelated filesystem tool is not a substitute for a required Xcode semantic
operation. Determine required capabilities from actual frozen intent and
workflow proof obligations, not from whatever tools happen to remain enabled.

The validator emits `pass` only when every required field is valid, all check
statuses are pass, all capabilities are covered, consent is approved, artifact
digests match, no unresolved effect exists and sources/identities match the
candidate release. Missing evidence, an unadmitted required tool, unknown,
not-run, stale identity, dev-only consent or a failed check produces `hold`.
There is no skip/waive flag that turns these into success.

Fixture checks and installed-host observations are different evidence types.
A fixture cannot stand in for closed-IDE project access or packaged consent;
a live handshake cannot stand in for the concurrency/fault-injection suite.

## Reproducibility And Fault Boundaries

Record exact source artifact, test gate selection, toolchain and start/end
times with exit/results. Keep ordinary commands and opaque values out of public
messages when they contain host details; store redacted structured evidence.
The receipt digest uses `cw.xcode.receipt.v1` from the wire contract. Validate
referenced file digests and prohibit evidence paths escaping the receipt folder.

Fault-injection evidence records effect counters and journal transitions at:
prepared commit, dispatch fence, host write, terminal response, outcome commit,
response delivery, cancellation, permit release and daemon restart. A pass
must establish zero unintended second dispatch, not merely an expected error.

Test the validator with a missing check, a removed field, modified evidence,
future schema version, dev approval substituted for packaged approval, one
unresolved attempt, forged manual pass, wrong source and redaction violations.
No host mutation is needed to test receipt validation.

## Release And Recovery Ownership

Ops runs the authorized packaged-host lane and owns publication, installation
and any subsequent run retry. The local implementation lane supplies immutable
source/test artifacts and an incomplete receipt until packaged checks finish.
A successful deployment is recorded separately from a successful workflow retry.

Journal migration and authority compatibility run before accepting leases.
If upgrade fails, broker and effectful shim remain unavailable; other daemon
health is reported independently. Never open the IDE to recover headless setup.
Downgrade cannot erase attempt history or enable an older unfenced effect route;
unsupported DB/contract versions require a forward fix. Service/workspace
cleanup is separately authorized and never a receipt-completion shortcut.

## Review State

The contract defines required release evidence, not completed checks. Repeat
review assesses I1 planning-readiness separately from full production/release
readiness. The latter cannot bypass the runtime/wire contracts' unestablished
mapping and confinement guarantees. I1 may investigate behavior before those
guarantees are established because it admits no production operation.
