# P117 approval acknowledgement latency

## Previous registered windows

On frozen binary `d7752e27b912`, the maximum of 20 approvals selected the registered p99. API repetitions 1 and 3 reached **24.151 and 19.881 ms** against the **18.430 ms** maximum file p99. The first approval supplied both maxima. The extra time relative to the paired files accrued before the command's writer started. [Registered summary](../native-cutover/candidate-d7752e27b912/load-summary.json) · [Request-linked observations for all 120 approvals](p99-previous-windows.json)

The table gives milliseconds for ordinal 0, including repetition 2 where later approvals set both maxima. “To journal” ends when the engine constructs the journal entry in memory. “Preflight to writer” starts at entry to the approval handler. The intervening journal-to-handler step lasted 0.007–0.026 ms.

| Pair | Frozen mode | To journal | Preflight to writer | Writer start to commit | Commit to reply | End to end |
|---|---|---:|---:|---:|---:|---:|
| 1 | API | 6.686 | 7.857 | 8.528 | 1.067 | **24.151** |
| 1 | Files | 3.990 | 4.563 | 8.538 | 1.313 | **18.430** |
| 2 | API | 2.251 | 5.001 | 7.490 | 0.885 | 15.634 |
| 2 | Files | 2.097 | 3.845 | 4.818 | 0.859 | 11.639 |
| 3 | API | 5.198 | 5.072 | 8.280 | 1.318 | **19.881** |
| 3 | Files | 3.118 | 4.614 | 9.266 | 1.190 | **18.206** |

- In pair 1, the API added 2.696 ms before journal construction and 3.294 ms between approval-handler entry and writer start. The writer took 0.010 ms less and the response took 0.246 ms less. The paired end-to-end difference was 5.721 ms.
- In pair 3, the same two intervals grew by 2.080 and 0.458 ms. The writer took 0.986 ms less and the response took 0.128 ms more. The paired difference was 1.675 ms. The difference from the registered ceiling was 1.451 ms.
- Both peak API requests recorded writer queue and SQLite lock waits below the one-millisecond logging resolution, with zero busy retries. Writer start to lock acquisition measured 0.468 and 0.485 ms. The DB writer first executed an output submission 35.447 and 46.678 ms **after** the approval reply. On API1 the first peer finished MCP initialization just after the approval writer started. On API3 both peer initializations finished after the reply. Each peer requests the tool list only after initialization completes. Peer initialization start and host scheduling remain unobserved. [Peer client](../native-cutover/peer.py) · [MCP HTTP handler](../../../../control-plane/crates/mcp-server/src/http.rs)
- API1 also missed the **18.186 ms file p95**. Ordinal 3 took 20.717 ms and ordinal 5 took 18.914 ms. Removing the first approval would still leave two API1 requests above the original file p99. At one active run, the same binary measured API p99 16.672 ms and files p99 17.977 ms. All registered decisions retain ordinal 0. [One-run pair](../native-cutover/candidate-d7752e27b912/control-one/load-summary.json)

## Controlled calibration

Eight fresh private daemons ran 128 fresh approvals. Each carried a byte-identical copy of a registered API or file plan. A balanced Latin square crossed plan mode with two simultaneous peer discoveries or quiet peers. Separate Python processes used the registered MCP client's `initialize` and `tools/list` calls. The operator initialized its own MCP client before timing and opened one loopback TCP connection per measured call, as in the load driver. Every injected discovery trial overlapped the approval with at least one peer RPC. This calibration measured the effect of discovery in isolation. Each official window also had ten workflow runs, twenty ACP processes, publication traffic, polling and a pinned WAL reader. [Calibration driver](p99_profile.py) · [Frozen seeds](p99-profile-seeds.json) · [Raw client and peer clocks](p99-profile-raw.json)

The table uses normal daemon logging. Each median covers 16 calls on four daemons. The paired difference matches discovery and quiet approvals of the same mode within each block.

| Mode | Quiet median, ms | Discovery median, ms | Median paired difference, ms | Discovery slower |
|---|---:|---:|---:|---:|
| API | 11.523 | 11.387 | −0.010 | 8/16 |
| Files | 10.002 | 12.459 | +2.890 | 13/16 |

Across those 64 calls, median TCP connect time was 0.262 ms, the last request send to journal construction was 2.170 ms, and writer commit to the decoded reply was 0.943 ms. The peers themselves spent a median 1.769 ms in `initialize` and 17.643 ms in `tools/list`, each across 64 peer calls. The controlled API result varied in both directions. [Per-request and per-condition analysis](p99-profile-analysis.json)

Four other daemons traced SQL statements for 64 approvals. The HTTP response request ID identifies each command's SQL events. Every traced approval performed eight audit-budget reads, an approval provenance lookup, three P083 replay/intent lookups and a run lookup before the writer started. The engine then checked the frozen workflow and catalog hashes and compiled the plan to find any post-approval tasks. The queue is inside the final interval. [Audit budget reads](../../../../control-plane/crates/db/src/repos/audit_log.rs) · [Approval dispatch](../../../../control-plane/crates/mcp-server/src/tools/approvals.rs) · [Engine preflight and write](../../../../control-plane/crates/engine/src/command_handler.rs)

| Diagnostic interval | Median, ms |
|---|---:|
| Last client send to estimated first SQL start, including loopback delivery, HTTP parsing, bearer authentication, policy and pool acquisition | 0.642 |
| Eight audit-budget reads, including waits between statements | 3.733 |
| Last audit read to completed approval provenance lookup | 0.671 |
| Lookup completion to engine journal construction | 0.524 |
| Approval-handler entry through three idempotency reads | 1.341 |
| Final idempotency read through frozen-run lookup | 0.658 |
| Run lookup completion through snapshot compile and writer admission | 3.284 |

SQL statement logging increased the overall median from 11.249 to 30.383 ms across the two calibration groups. These detailed intervals describe the diagnostic configuration. One traced call also opened a SQLite pool connection during its audit reads, recording 4.774 ms for the initialization statement. The old registered windows support joined timing through the journal and writer boundaries. They have insufficient timestamp resolution inside preflight to attribute their excess separately to authentication, audit, idempotency, plan compilation, kernel scheduling or a pool connection open. [Trace extraction and checks](p99_timing.py) · [Reduced native records and statement times](p99-profile-analysis.json)

## Registered repeat after Git receipt recovery

The six full windows on `28e0660b08a6` verified every request through its unique command journal. The maximum API approval p99 was 19.440 ms, inside the registered file ceiling of 20.065 ms. API approval p95 exceeded the 17.024-ms file ceiling in pairs 2 and 3. Within pairs, API approval p99 was lower in 1 and 3 and higher in 2. At one active workflow the API/file p99 values were 17.599/18.279 ms for approval and 16.824/18.779 ms for retry. [Six full windows](candidate-28e0660b08a6/approval-retry-timing.json) · [Light pair](candidate-28e0660b08a6/approval-retry-timing-light.json)

Each row shows its actual maximum retry among 20 requests. The three timed segments sum to the client latency, subject to rounding.

| Pair and mode | Ordinal | Send to writer, ms | Writer, ms | Commit to reply, ms | Client p99, ms |
|---|---:|---:|---:|---:|---:|
| 1 API | 6 | 5.234 | 22.903 | 2.346 | 30.483 |
| 1 files | 7 | 5.981 | 10.937 | 1.410 | 18.328 |
| 2 files | 2 | 2.198 | 5.843 | 0.782 | 8.823 |
| 2 API | 9 | 4.852 | 13.190 | 1.221 | 19.263 |
| 3 API | 8 | 5.550 | 12.031 | 1.684 | 19.265 |
| 3 files | 17 | 5.816 | 12.374 | 1.306 | 19.496 |

Relative to the file ceiling request (pair 3, ordinal 17), the 30.483-ms API retry spent an additional 10.529 ms inside the writer. From acquisition of the idempotency lease to completion of the retry journal entry, the respective intervals were 17.129 and 9.612 ms. This accounts for 7.517 ms of that difference. That interval includes retry bookkeeping and scheduler summary refresh. The official workload did not time its SQL statements individually. Both requests had zero recorded busy retries and lock waits below 1 ms. [Request IDs, writer boundaries and durable checkpoints](candidate-28e0660b08a6/approval-retry-timing.json)

## Reproduction

Run the following from the repository root with the retained private fixture directories available. The calibration creates and stops its own local daemons. The two extractors only read the selected SQLite databases and daemon logs. The recorded native SQL tuple fields are statement group, completion time in epoch microseconds and SQLx elapsed nanoseconds.

```sh
evidence=docs/evidence/2026-12-08-p117
report="$evidence/receipt-recovery"
python3 -B "$report/p99_timing.py" registered "$evidence/native-cutover/candidate-d7752e27b912" /tmp/p117-recomputed-previous.json
python3 -B "$report/p99_timing.py" profile "$report/p99-profile-raw.json" /tmp/p117-recomputed-profile.json
python3 -B "$report/p99_timing.py" registered "$report/candidate-28e0660b08a6" /tmp/p117-repeat-tails.json --retry-tail
python3 -B "$report/p99_timing.py" registered "$report/candidate-28e0660b08a6/control-one" /tmp/p117-light-tails.json --retry-tail
python3 -B "$report/p99_profile.py" /path/to/frozen/control-plane /tmp/p117-new-calibration.json
```
