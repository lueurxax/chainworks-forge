# P117 implementation audit R1

**Status: implementation and scoped source review complete; native P117 and Swift gates passed. The full Rust batch had four budget failures; the entire unchanged DB test binary passed its subsequent rerun. Full acceptance remains open.**

The [proposal](117-versioned-forge-api-without-intermediate-files.md) remains active. A passing declaration or focused native test does not establish full P117 acceptance. The [verification record](../evidence/2026-12-11-p117-implementation/README.md) retains actual results and environment diagnoses.

## Implementation owners

| Scope | Owner and current verification boundary |
| --- | --- |
| Human publications | Migration 137, `db::repos::human_files`, transactional engine approval/finalizer registration and GraphQL/stream handlers. Exact same-run workflow sources, immutable identities, audience checks, known-ID authorization and selected component integrity. |
| Historical approval links | Inline and external P094 questions share verified hash/length and decision identity recovery. Corrupt material cannot establish a publication; restored original bytes may recover the old question. |
| Swift Files and reports | Lazy human list, immutable selected version, authenticated component save and dedicated report metadata. The final corrected client passed 23 native checks, including unloaded Overview and unavailable/retry Timeline states. Guardrails passed on the frozen final candidate; remote UI qualification is held. |
| Frozen API admission | Supported logical bindings, condition grammar, dynamic schemas, enabled profiles and native-task contracts. All 21 focused admission checks and 214 workflow tests passed. Independent P114 file control is distinguished; unsupported conditional consumers and writer topologies are rejected. The unopted stock refinement branch passes its actual queue/grant path. |
| Native sandbox delivery | Actual bounded archive upload, independently verified receiver acknowledgement, current commit-pinned build and GET-only recovery. All task-level source review findings closed after three fix rounds. The unified fix passes the full historical two-task replay, rejects identical bytes from different producing generations or grants, and retains private archives with the run across scratch loss and reopening SQLite. |
| Operator readback | Saved transport and version metadata across reports, MCP, GraphQL and receipts. The unified fix passes public stock start/readback before handoff and artifact-specific receipt attribution after a newer finalizer generation. |
| Native gate | `proposal-117|p117` and `proposal-117-swift` are registered. The final gate passed 129 Rust tests in 18 groups and 16 Python checks, with four ignored fixtures. Initial/native/final source fences match. Separate acceptance trials retain full-cutover hold. |

See the [implemented-system reference](../reference/versioned-workflow-api-and-human-files.md) and [gate reference](../reference/test-gates.md#proposal-117p117). Their scope does not declare full cutover accepted.

## Review and intermediate evidence

All four task-level review loops closed their source findings. The whole-change review found 11 Important integration issues and one Minor Timeline failure state. The unified wave addresses them and the production async-stack failure reproduced during broad regression. Before its last admission amendment, V4 passed **4,462 tests, zero failed, 71 ignored across 138 targets**. Earlier failed and interrupted runs remain retained. The first failing version of the original stack issue is unknown. [Regression history](../evidence/2026-12-11-p117-implementation/README.md#completed-third-run-and-final-source-fence).

After that run, Python-only corrections excluded exact generated runtime projection/auth paths, captured release evidence once before shutdown, and supplied an explicit loopback receiver to the original stock driver. The Python suite passed 16/16 checks, preserving source/fixture mutation detection, first-read failures and approval crash/restart behavior.

The scoped re-review then identified an unsupported conditional-writer topology in the changed admission guard. The two-file amendment now requires a sole phase-zero writer without system/dynamic work and rejects ambiguous P113 source/destination edges. Six invalid graphs reproduced the compiler gap; all seven new cases and the complete 214-test workflow crate passed. File/P114 and supported unopted/P113 controls passed. All original findings, the stack regression and the additional admission finding are addressed: [scoped source review](../evidence/2026-12-11-p117-implementation/scoped-review.md). No Critical, Important or Minor source finding remains open.

Both trees match across 1,168 registered inputs; all 41 unified after-images match. The final source digest is `aa8c907104c674e1497528d8a70bb59da878bd020e9f722b114305f0f38edb46`; the fix manifest digest is `96a34ff464431c0d467cf1f366c0005aae1ac3d67495877b8c102c54d2d78627`.

On that source the complete V5 Rust batch executed all 138 targets: **4,465 passed, four failed with `operating_budget_exceeded`, 71 ignored; exit 101**. The four failures passed when repeated on the exact same DB unit executable. The entire same binary then passed **476 tests, zero failed, 16 ignored**, with unchanged SHA-256 `c80f007cba0ee426c1e72335f3351f3adc4f8ba0e32c588ba89fd0ebc1bc416e`. No source, budget, deadline or stack setting changed. The original full-batch failure remains a failed record; the successful owner rerun is recorded separately. [Final verification summary](../evidence/2026-12-11-p117-implementation/final-verification-summary.json).

The final canonical native P117 gate passed **129 Rust tests and 16 Python checks**. Canonical Swift `fast` passed app build and **157 tests in 13 suites** using the current default daemon pinned read-only at SHA-256 `71c00864c2c2d1ebcf5b40759f2f0af29f3582944b959fa0152f9070e9f043f8`. Its Cargo profile has no extra features, optimization 0, debug symbols 1 and debug assertions. Focused P117 Swift remains 23/23 on unchanged Swift files. [Current Swift evidence](../evidence/2026-12-11-p117-implementation/README.md#swift-and-default-daemon-pin).

Eight existing non-performance oracles passed again on that final daemon: controlled release, loaded restart and all six original P070/P106 clean/crash cases. The API receiver independently observed one POST and one effect with matching digest, byte length, upload ID and operation key. Both release arms passed 13 checks; loaded restart passed all six checks. Final source/binary/archive/input/controller fences matched. These are bounded results, not full stock-route acceptance. [Current trials](../evidence/2026-12-11-p117-implementation/amended-trials/summary.json).

Human-publication evidence includes 6 DB tests, 3 GraphQL/Axum tests and 1 ordinary-daemon live principal-reload test. Focused verification includes 15 engine P117 checks, 21 admission checks, 12 native release/recovery checks, 2 public readback checks and 23 Swift checks. All 8 P086 cases and every other original default-stack abort passed after production heap boundaries were introduced. All four paired-manifest cases and the historical quarantine upgrade passed. Actual public MCP and GraphQL paths were exercised. [Fix report and retained logs](../evidence/2026-12-11-p117-implementation/final-wave/report.md). Native behavior and full-acceptance verdicts remain separate.

The all-results broad regression attempt ran out of disk headroom. All six affected backup/restore failures passed on unchanged source after removing only the unused P117 Cargo dependency cache. The protected 10 GiB minimum remains intact. [Unchanged-source diagnostic logs](../evidence/2026-12-11-p117-implementation/README.md#environment-diagnosis)

## Open acceptance

| Obligation | Evidence still required |
| --- | --- |
| E1 | Qualified complete process-tree observation, both negative/loss controls, restarts and zero workflow-interchange attempts through the full stock route. An authorized isolated observation host has not been supplied. |
| E2–E3 | Both original ZIPs were found and matched their registered hashes. All six original P070/P106 clean/crash comparisons passed, including SIGKILL, durable author recovery and exact accepted bytes. Complete stock route, blind quality and remaining independent cut points still require proof. |
| E4 | The final controlled sandbox suffix passed both 13-predicate arms; its API receiver observed one verified POST/effect. All four original stock cases on the pre-amendment candidate failed to complete: P070 stopped at implementation/Xcode, P106 at decomposition or historical output schema validation. Each approval replay was unique; each receiver observed zero requests. Those failures and their matching final input fence remain retained. Full E4 is unproven. |
| DB1 | The pre-amendment registered tiers each verified 240 commands and outcomes, with 20 live agents at tier 10. Absolute response and WAL bounds passed; relative p95/p99 failed both tiers. The later original-archive collector reproduced the failure. No threshold was relaxed or timing-only rerun used to obtain a pass. The final compiler amendment has no new relative-latency attestation. |
| DB2 | Continued-write WAL, writer queue and authorized marked-search catch-up after releasing a long reader. |
| DB3 | The current loaded restart comparison passed all six checks, including eight replayed commands and stable versions/publication keys. Complete receipt comparison and independently owned P115 storage/search placement proof remain open where applicable. |
| Supported profiles | Every admitted workflow/profile and reachable binding must pass its actual adapter route. Current P070-R14 reached implementation, where the effective account's Xcode authority is busy. Its lock holder was not altered. |
| UI | Approved remote UI host must be reachable. Its SSH endpoint refuses connection; no local UI substitute is permitted. |

The [rollout declaration](../evidence/rollout-contract/versioned-workflow-api/README.md) remains a design contract. Runtime readback retains full-cutover hold until independent proof satisfies these obligations. Existing file and API runs retain their saved transport and accepted history.
