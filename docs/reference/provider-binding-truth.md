# Provider Binding Truth

Stable reference for frozen provider/model truth, Codex planned variants,
provenance, dispatch intent, and run-surface labels.

## Purpose

Run surfaces distinguish the frozen planned binding from mutable settings and
from provider-accepted or actual execution truth. A planned binding records the
compiled request intent; it does not prove that a provider accepted or used the
requested model or effort.

The operator must be able to distinguish:

1. backend-profile intent from the catalog,
2. the planned provider/model/effort frozen at run start,
3. configured, accepted, or actual provider truth when separately available,
4. where each claim came from.

## Scope

This reference covers:

- frozen binding snapshot storage,
- frozen provenance storage,
- the byte-pinned Codex planned-variant policy,
- new-Run admission and historical snapshot compatibility,
- best-effort Codex effort dispatch,
- existing GraphQL readback normalization,
- Overview and Stages planned-label presentation,
- run-surface display rules,
- cross-family mismatch handling,
- historical truth after settings drift.

Related stable docs:

- [provider-platform.md](provider-platform.md)
- [operator-experience.md](operator-experience.md)
- [runtime-contract.md](runtime-contract.md)
- [test-gates.md#codex-planned-variant-slice](test-gates.md#codex-planned-variant-slice)

## Frozen binding rule

The planned provider choice freezes at run start.

The run snapshot stores resolved binding data such as:

- provider family,
- resolved model,
- effort,
- configured provider instance,
- adapter/runtime metadata,
- runtime profile identifier when present,
- resolved adapter family.

Run-centric surfaces must prefer this frozen snapshot over mutable current provider settings.

## Codex planned-variant policy

The canonical policy is
`examples/agents/codex-model-variant-matrix.v1.json`. The 2026-09-29
content revision retains schema/policy V1 and is UTF-8 with one final LF,
exactly 2,436 bytes, and SHA-256
`e708303e1acf80e5efced00d4fdae0f07648fe50848c827a807cc8ffc4e10b56`.
This coordinated catalog, Rust pin, and Swift resource/pin refresh supersedes
the original append-only-content rule. Content changes require a reviewed
pin update and matching app/daemon rebuild; schema changes require a new
schema/policy version. There is no runtime acceptance of arbitrary file edits.
The previous 1,479-byte digest
`b6ad3f2047466a34da42241eae6b790f60bb835d9e6826cb77b51eb3fc558911`
is historical release evidence, not the current new-Run admission policy.
The 2026-09-07 revision (1,994 bytes,
`e2e78059d4d03936d4c88e0009435b8b9540611cd2fb1c08707004bd154d26b0`)
is also superseded for new-Run admission.
The 2026-09-27 revision (2,269 bytes,
`954628a831f307e177be92f21970fc7b42cddded3619a5dc69cd66683a64fa5d`)
is likewise historical release evidence, not the current admission policy.

The production matrix is:

| Backend profile | Planned model | Effort |
|---|---|---|
| `codex_orchestrator_high` | `gpt-6.1-sol` | `high` |
| `codex_architect_high` | `gpt-6.1-sol` | `high` |
| `codex_audit_high` | `gpt-6.1-sol` | `high` |
| `codex_writer_high` | `gpt-6.1-sol` | `high` |
| `codex_builder_high` | `gpt-6.1-sol` | `high` |
| `codex_orchestrator_acp` | `gpt-6.1-sol` | `high` |
| `codex_ops_low` | `gpt-6-luna` | `high` |
| `astra_orchestrator_critical` | `gpt-6-astra` | `high` |
| `astra_audit_critical` | `gpt-6-astra` | `high` |
| `astra_builder_critical` | `gpt-6-astra` | `high` |

The historical `codex_ops_low` identifier remains stable. All three Sol versions
and historical Terra allow `low`, `medium`, `high`, `xhigh`, `max`, and `ultra`;
both Luna generations and the unchanged local Astra policy allow the same set
except `ultra`. Generic model IDs, unknown variants, and
Luna/Astra `ultra` are not valid production rows. These are locally admitted
planned assignments, not evidence of provider acceptance or account access.
GPT-5.6 Sol/Terra/Luna and GPT-6 Sol remain known variants for historical
presentation and effort dispatch, but no current production profile selects
them. GPT-6.1 Sol displays as `Sol 6.1`; GPT-6 Sol and Luna retain the labels
`Sol 6` and `Luna 6`.

`domain::codex_model_variant_policy` owns the strict Rust parser and pinned
loader. It distinguishes the authored catalog provider `codex_acp` from the
canonical resolved/request/readback provider `codex`. The parser rejects
unknown fields, duplicate keys or IDs, undeclared production models,
unsupported efforts, and malformed UTF-8. The pinned loader checks final LF,
length, and digest before parsing.

The same fixture is an explicit app resource.
`CodexModelVariantPolicyLoaderV1` is the only Swift policy authority. Missing,
unreadable, truncated, malformed, digest-mismatched, or undecodable resource
bytes produce unavailable presentation; Swift contains no fallback matrix.

### 2026-09-29 Sol refresh

Six Sol profiles now select `gpt-6.1-sol`, preserving explicit `high` effort.
Luna, critical Astra, Claude, Gemini, profile identifiers, agent assignments,
prompts, permissions, MCP lists, and escalation order are unchanged by this
refresh. GPT-6 Sol remains available for historical presentation and dispatch;
verified frozen snapshots replay their original model without re-admission.

The [Codex model guide](https://learn.chatgpt.com/docs/models) recommends
GPT-6.1 Sol for complex coding and agentic work. The
[migration guide](https://developers.openai.com/api/docs/guides/latest-model)
advises preserving effective reasoning effort during migration. Codex and API
effort vocabularies are not identical: this ACP policy uses the Codex catalog,
not the Responses API effort table. The local Codex cache fetched at
2026-09-29T18:56:56Z by client 0.159.0 lists `gpt-6.1-sol` with `low`, `medium`,
`high`, `xhigh`, `max`, and `ultra`. Its default does not override our explicit
`high` assignment.

Availability metadata and provider-free admission/serialization tests do not
prove authenticated provider acceptance. The installed Codex ACP 1.13.1 uses
Codex 0.156.1, independently of the desktop cache version; it was not upgraded
or exercised against the provider as part of this refresh. Deploy the catalog,
matrix, rebuilt daemon, and rebuilt app together because the byte pin changed.
This source update does not restart services or rewrite existing Run snapshots.

### 2026-10-05 OpenAI revalidation

The [OpenAI changelog](https://developers.openai.com/api/docs/changelog) and
[Codex model guide](https://learn.chatgpt.com/docs/models) still identify
`gpt-6.1-sol` as the current balanced coding model, with `gpt-6-luna` for
focused work and `gpt-6-astra` for the most demanding work. The existing six
Sol, one Luna, and three critical Astra profiles already use these model IDs;
no further model replacement is required by the documented releases.

The latest documented coding-model release is GPT-6.1 Sol on September 29;
the [September 28-October 2 update](https://learn.chatgpt.com/docs/whats-new/september-28-october-2-2026)
announces that same model, not a newer model ID. The
[October 1 Codex release](https://learn.chatgpt.com/docs/changelog)
updates CLI 0.160.0; it does not require another model migration.

The local Codex cache fetched at `2026-10-04T21:14:27.924287Z` by client
`0.160.0` advertises all ten configured model/`high` pairs. The cache also
advertises Astra `ultra`, but the local pinned policy remains intentionally
narrower; this revalidation does not expand effort admission or change
configured effort, profile IDs, prompts, permissions, or other providers.
The matrix bytes and Rust/Swift digest pins are unchanged. Catalog metadata
does not prove authenticated ACP execution or deployed daemon/app bindings;
no provider request, snapshot rewrite, or service restart is part of this
revalidation.

### 2026-09-29 Sonnet refresh

The three Sonnet profiles (`claude_builder_high`, `claude_docs_medium`, and
`claude_retrospective_medium`) now select `claude-sonnet-5-5`, released on
September 28. Opus 5.5, Codex, Gemini, profile identifiers, agent assignments,
permissions, prompts, and escalation order are unchanged. This catalog-only
update does not alter the pinned Codex matrix or existing frozen Run snapshots.
See the [Sonnet 5.5 release](https://www.anthropic.com/claude-sonnet-5-5) and
[model ID](https://platform.claude.com/docs/en/models/sonnet-5-5/overview).

The Chainworks Claude adapter forwards the explicit model ID without a local
model allowlist. It still does not forward effort, thinking, or sampling
overrides; a profile's `high` suffix is not evidence of the provider's effort.
Claude Code requires version 2.1.284 or newer for Sonnet 5.5. Verify the runtime
actually used by ACP, not only a standalone `claude` binary. The September 29
operator-authorized upgrade installed ACP 0.84.0 with Claude Agent SDK 0.3.284;
its bundled CLI and standalone Claude Code both report 2.1.284. The previous
ACP 0.81.2 embedded CLI was only 2.1.280. Both isolated and installed-adapter
initialize-only probes passed. This satisfies the documented version minimum,
not authenticated Sonnet 5.5 acceptance or a successful workload.
See [Claude Code model configuration](https://code.claude.com/docs/en/model-config)
and the [migration guide](https://platform.claude.com/docs/en/models/sonnet-5-5/migration-guide).
See [upgrade evidence](../evidence/claude-acp-upgrade-2026-09-29.md).
No authenticated provider request, run retry, or daemon restart was performed.

### 2026-09-27 catalog refresh

Seven Codex profiles move from GPT-5.6 Sol/Terra/Luna to GPT-6 Sol/Luna;
seven Claude profiles move from Opus 5 to `claude-opus-5-5`. The three
critical Astra profiles, three Sonnet 5 profiles, and six Gemini profiles
are unchanged. Profile identifiers, agent assignments, prompts, permissions,
MCP lists, escalation order, and configured Codex `high` effort are preserved.

OpenAI released GPT-6 Sol and Luna on September 22 and recommends Sol for
complex coding and Luna for focused repeatable work. Sol replaces both
previous general-purpose Sol and Terra allocations; critical Astra remains
a separate tier. See the [OpenAI changelog](https://developers.openai.com/api/docs/changelog)
and [Codex models](https://learn.chatgpt.com/docs/models).

Anthropic released Opus 5.5 on September 22, including Claude Code access.
Sonnet 5 was current at that refresh. Fable is a separate higher-cost tier, not a routine
replacement for these profiles. See [Claude models](https://platform.claude.com/docs/en/models/overview)
and the [Opus 5.5 release](https://www.anthropic.com/claude-opus-5-5).
Opus 5.5 always uses adaptive thinking and defaults to medium effort. The
Chainworks Claude adapter passes the model but does not pass effort, thinking,
or sampling overrides; profile names ending in `high` do not enforce high
reasoning. Compatibility of the installed external ACP/Claude SDK still needs
provider-access testing; local gates cannot prove it. See the
[migration guide](https://platform.claude.com/docs/en/models/opus-5-5/migration-guide).

Gemini 3.8 Flash and 3.5 Flash-Lite remain the relevant text models. September
Live/TTS releases are not replacements for these ACP tasks. See the
[Gemini changelog](https://ai.google.dev/gemini-api/docs/changelog).

The local Codex model cache fetched on 2026-09-27 advertised both new model
IDs and `high` effort; Luna did not advertise `ultra`. This is availability
metadata, not an observed provider execution. Deploy the YAML, matrix, rebuilt
daemon, and rebuilt app together: an older binary rejects the new digest.
This source refresh does not restart services or modify any frozen Run.

### Previous refresh (2026-09-07)

That refresh selected Sol/high for orchestration, architecture and audit,
Terra/high for proposal writing, Sonnet 5 for code writing, Opus 5 for selected
deep review/security roles, and Gemini 3.8 Flash for fast review/docs work.
Astra/high is a final critical fallback, not the default for every task.
Gemini 3.5 Flash Lite handles routing and release operations.
The retained Luna profile stays at `high`, including its historical
`codex_ops_low` identifier. That catalog refresh removed unused Junie and
Auggie backend profiles and the Junie startup requirement. Live provider
retirement happened separately. See the
[provider platform](provider-platform.md) for current admission.

All 25 agents retain their prompts, skills, contracts, permissions, and
session/approval boundaries. Twelve P058 policies now have three
single-attempt backend tiers followed by human pause, with the existing
7,200-second ceiling and trigger vocabulary. The first tier matches the
assigned role. Stage 7 selects separate lead and code-writer policies;
stage 10 narrows the code-writer selector so docs keep the docs chain.
Pre-push review has its own chain; side-effecting release agents have none.

Claude/Gemini `effort` and all `temperature` overrides are omitted because
the current adapters do not forward them. Retained `max_turns` is catalog
metadata, not proof of an enforced provider-call budget. This is a model
allocation change: it does not change quota pools, implement provider
entitlements, or fix unrelated lifecycle/output-contract failures.

Model IDs were checked against official
[Codex models](https://learn.chatgpt.com/docs/models),
[Claude models](https://platform.claude.com/docs/en/models/overview),
[Gemini 3.8 Flash](https://ai.google.dev/gemini-api/docs/models/gemini-3.8-flash),
and [Gemini 3.5 Flash Lite](https://ai.google.dev/gemini-api/docs/models/gemini-3.5-flash-lite).
Deployment requires matching rebuilt app/daemon artifacts and a separately
authorized provider-access smoke test. Provider-free gates below prove local
admission, role selection, serialization, and replay, not remote acceptance.
Existing frozen snapshots and live sessions must not be rewritten.

## New-Run admission

`compile_for_new_run_v1` is the typed production entrypoint used by
`StartRun`. It reads workflow and catalog sources once into owned bytes,
rejects duplicate YAML mapping keys before typed decoding, compiles from the
checked values, and validates the exact ten-row Codex matrix before any
Run, Stage, or work insertion transaction opens.

The resulting `NewRunAdmissionV1` contains the compiled plan and snapshot
payloads. The raw catalog snapshot preserves authored provider `codex_acp`;
the resolved plan, work payload, and `ExecutionRequest` use canonical provider
`codex` while preserving model, effort, and backend-profile bytes.

There is no YAML switch, environment override, app preference, rollout flag,
or production bypass. Test-only relaxed fixtures remain behind `#[cfg(test)]`
and are not linked into the daemon.

## Frozen snapshot compatibility

`workflow::snapshot_integrity::verify_complete_pair_v1` is the shared engine
and GraphQL authority for stored workflow/catalog snapshots. It returns only:

- `Absent` when all quartet fields are absent,
- `Verified(pair)` when both UTF-8 JSON payloads and both canonical lowercase
  SHA-256 values are complete and exact,
- typed `Invalid(reason)` for partial, blank, malformed, tampered, mismatched,
  or unparseable state.

Verified historical pairs, including generic and custom model/effort values,
replay byte-for-byte and do not acquire current matrix admission. Snapshot-less
legacy Runs retain their existing mutable live-path recompilation behavior and
receive no planned-label claim. Invalid quartet evidence fails closed to empty
topology and no active-row plan enrichment; stored snapshots never fall back to
live YAML.

## Codex dispatch intent

For policy-admitted rows, the existing production bridge carries the canonical
provider and exact unsuffixed model through the work payload,
`ExecutionRequest`, and `AcpSessionNewSpec` into
`session/new.params.model`. The Codex adapter sends the exact effort once in a
separate best-effort `session/set_config_option` request for
`reasoning_effort`.

Effort requests use exactly one lane:

| Input | Lane | Behavior |
|---|---|---|
| Exact policy model plus exact allowed effort | exact best-effort | send admitted effort bytes once |
| Legacy, generic, custom, combined, case-varied, or unsupported explicit value | legacy fuzzy | preserve the established normalized best-effort behavior |
| No effective effort | none | send no effort configuration request |

`reasoning_effort` never becomes required. Method-not-found or generic
rejection of the best-effort request does not suppress the prompt and does not
create an accepted/configured/actual claim. Provider fallback, silent remote
defaults, and later provider-side changes do not rewrite the frozen planned
pair.

## Existing readback contract

Planned-variant readback uses the existing GraphQL schema and defines no new
root, field, document, identifier, or authorization path.

- `runStageTopology` compiles only a verified frozen snapshot pair.
- The plan-enrichment part of `activeAgentExecutions` uses the same verifier.
- Overview selects exactly one frozen occurrence whose canonical provider and
  model match the active execution and takes provider/model/effort together
  from that occurrence.
- Missing, ambiguous, owner-only, dynamic-unrepresented, or mismatched
  occurrences render unavailable rather than combining fields from different
  sources.
- Health fallback or retry may show planned identity only when the unique
  frozen occurrence still matches the effective binding.
- Resolver-local normalization emits `codex` only for registered Codex aliases
  in active execution readback. Stored rows, snapshot bytes, stage-scoped
  `agentExecutions.provider`, non-Codex aliases, and unknown providers remain
  byte-identical.
- The Overview current-stage filter hides unresolved, completed,
  mapped-noncurrent, and stale rows and never reassigns them to another stage.

The existing presentation does not claim distinct row identity for concurrent
same-agent executions.

## Planned-label presentation

Overview and Stages use one Swift formatter. Policy-known values render:

```text
Sol · gpt-5.6-sol · max · planned
Terra · gpt-5.6-terra · high · planned
Luna · gpt-5.6-luna · high · planned
```

The full help and accessibility value includes provider context, for example
`Codex · Sol · gpt-5.6-sol · max · planned`.

Recognized generic or missing-effort states remain explicit:

```text
Codex · gpt-5.6 · high · planned
Codex · Sol · gpt-5.6-sol · Planned effort not recorded
Planned assignment unavailable
```

Unknown model or effort text is never interpolated into planned copy. Non-Codex
copy remains unchanged. For regular Dynamic Type sizes the complete planned
assembly is visible. At accessibility sizes the separate Sol/Terra/Luna token
remains visible while only the suffix may truncate; Help and VoiceOver retain
the complete value. Each represented Stage occurrence exposes the planned
value exactly once in the accessibility tree.

The implementation preserves existing topology geometry, selection, keyboard
focus, status-only refresh identity, and provider lifecycle. It adds no button,
menu, shortcut, capsule, badge, feature flag, or disable path.

## Frozen provenance rule

The run also stores per-agent provenance for how the resolved model was chosen.

Supported provenance states:

- `backendProfileDefault`
- `configuredProviderDefault`
- `runOverride`
- `unverifiable`

Historical explanation must come from frozen provenance, not from reverse-engineering current settings later.

## Coherence policy

Cross-family model/provider mismatches must not silently normalize into ordinary truth.

Rules:

- start/preflight validate family/model coherence where possible,
- unusual bindings are surfaced explicitly as warnings,
- run-centric surfaces show that the binding is unusual instead of flattening it into a neutral label.

Example of what must not happen:

- showing `claude_acp · gpt-5-codex` as if it were an ordinary expected binding without warning or provenance.

## Run-surface expectations

Run-centric surfaces present these facts:

- frozen planned provider family,
- frozen planned model and effort,
- the `planned` qualifier when only compiled request intent is known,
- runtime profile / adapter family when they materially differ from the catalog default execution lane,
- provenance source,
- mismatch warning state when applicable.

This applies to:

- idea detail / run detail,
- workflow map side panels,
- run comparison,
- immutable run reports,
- latest run summary.

## Historical truth after drift

Current machine settings may change after a run completes.

Therefore:

- historical run surfaces must not recompute origin from current provider settings,
- the frozen snapshot remains authoritative,
- `unverifiable` is valid and preferable to invented certainty.

## Verification

`./scripts/test-gate.sh codex-planned-variant-slice` is the retained stable
proof gate. It is provider-free and covers the pinned policy, exact-ten
new-Run admission, snapshot compatibility, production ACP bridge, closed
effort lanes, GraphQL normalization and topology, shared Swift formatting,
resource failures, geometry, Dynamic Type, accessibility, selection, and focus.
Every selected Rust and Swift filter must execute at least one test.

## Cross-doc contract

This document extends the stable provider baseline in
[provider-platform.md](provider-platform.md) with planned-binding admission,
historical truth, dispatch-intent, and presentation requirements.

It also feeds:

- [operator-experience.md](operator-experience.md) for reports and comparison,
- [run-control.md](run-control.md) because cancelled/failed history must remain truthful,
- [provider-platform.md](provider-platform.md) because remediation should improve provider truth rather than hide it.
