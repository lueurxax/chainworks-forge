# P117 on PostgreSQL · acceptance run 6

**Hold.** The functional gate and all three database trials passed. The acceptance process exited 1. Of 30 registered trials, 26 were observed and four stopped on the shipped workflow. The missing end-to-end proofs preclude a rollout.

The [source manifest](source-manifest.json) contains 1,666 inputs on top of `4add0f6beba2d8d5a545974cf501766bd0feaafa`. The source digest was `7a88bb0633c35e726e35104ecedcd08e0637e03718ce51a47f3aa464e6af2b87`. The daemon digest was `54197371815dfd37e2ddefd4c3e149fb89bb96e5f79a0f236b5c1176867d8125`. The [registration](registration.json) precedes the trials and binds their order, inputs, controls and thresholds. The two retained archives matched. There were 136 history checks, with 52 present records and 84 recorded absences. All times here use UTC.

## Changes and independent checks

The [earlier run](../README.md) exposed missing index entries and incomplete attribution of writer traces. The [next run](../rerun/README.md) exposed repeated advances and a teardown race. Their observations remain separate. The [delta](changes.json) compares the first of those snapshots with this one. Earlier interrupted, input-changing or incomplete attempts contribute no passing windows.

On this candidate the declared output and its index commit together. Once the progress export reaches disk its acknowledgement enters the critical writer lane with the original deadline and monotone frontier check. The writer still coalesces background projection work separately. The [focused check](focused.json) includes the old lane mismatch. The test driver joins the relay before closing the observer. No command percentile or retry allowance was relaxed.

- [Behavioral gate](behavior.json) passed 41 groups, 306 Rust tests, 59 Python tests and 101 bound predicates. The 61 startup cases and 19 proof recovery cases are included.
- [Other checks](extra.json) passed. They cover physical loss and recovery on disposable PostgreSQL, 24 Swift tests and guardrails. The guardrail's branch comparison skipped uncommitted changes. A separate comparison against the full working tree is documented in the audit. [Formatting diagnostics](format.json) remain in three Rust files.
- [Remote UI](remote-ui.json) passed on the approved Mac with Xcode 27.3 (27C47). The package manifest has 1,803 entries. All 1,600 common files matched. The remaining 66 local inputs were documentation. The UI test selected a file and exercised withdrawal. The authenticated server recorded three verified responses. Plans visited three entries at both 100 and 1,000 machine outputs. This is separate evidence. The local driver does not consume remote UI results.
- [Host observations](host-samples.json) are individual samples. The first includes the candidate build. The later samples show the local model service. These are insufficient to establish continuous host exclusivity.

## Operator commands and storage

All 12 registered windows used PostgreSQL in both modes, with 2 or 20 live ACP peers. Each issued 20 approve and 20 retry commands. All 480 commands had verified outcomes, with zero invalid responses or timeouts. There were 528 concurrent publications. Per window, p95 is rank 19 and p99 is rank 20. Each API percentile was checked against the maximum corresponding file percentile at the same concurrency. **24 of 24 comparisons passed**. The highest p95 response in each saturated window was below 2,000 ms.

The table reports the maximum of the three per-window values in milliseconds. Each pair is p95 / p99. The effect for approve is completion. The effect for retry is the new approval. The effect clock includes the time to observe the durable state with a 25 ms polling interval.

| Runs | Command | File response | API response | File effect | API effect |
|---:|---|---:|---:|---:|---:|
| 1 | approve | 84.208 / 89.516 | 58.775 / 73.258 | 392.982 / 496.432 | 149.566 / 152.684 |
| 1 | retry | 81.115 / 107.891 | 41.247 / 53.669 | 167.070 / 239.991 | 101.591 / 117.229 |
| 10 | approve | 100.276 / 125.845 | 85.940 / 93.433 | 1338.916 / 1342.129 | 248.308 / 257.260 |
| 10 | retry | 104.233 / 105.741 | 69.834 / 87.927 | 506.688 / 601.788 | 154.002 / 175.845 |

[Windows and waits](windows.json) contains all repetitions and writer queue, write lock and advance waits. The compressed records preserve response-to-effect identifiers. [Command diagnostics](command-diagnostics.json) provides a second view. The [trial driver](trials.json) owns the decision.

Peak observed WAL distance stayed below 128 MiB. At 1 and 10 runs respectively, the two commands pending at release finished within 85.981 and 188.323 ms. The marked generation was visible after 348.203 and 887.052 ms while writes continued. Exact reads succeeded during lag. See [one run](db2-1.json) and [ten runs](db2-10.json).

The [companion series](costs.json) used four extra fresh clusters in registered order. It contributes no DB1 samples. The [observer](postgres-costs.py) also records advance outcomes before shutdown. WAL growth is the difference of insert LSNs. Peak distance is the largest observed insert LSN minus redo LSN in a sample. Dead tuples are PostgreSQL estimates before and after explicit vacuum on each disposable cluster.

| Runs | Mode | WAL growth, bytes | Peak distance, bytes | Dead tuples |
|---:|---|---:|---:|---:|
| 1 | files | 6,335,048 | 20,648,000 | 2,892 → 0 |
| 1 | API | 2,987,960 | 14,070,872 | 2,026 → 0 |
| 10 | API | 13,751,880 | 26,334,912 | 5,011 → 0 |
| 10 | files | 17,586,544 | 33,523,360 | 7,991 → 0 |

All 13 comparisons in the [loaded restart](release-and-recovery.json) passed. Eight requests were delivered with unread responses. Four were durable and four were blocked by the write interlock when the daemon stopped. Replay preserved versions, decisions and receiver effects against the uninterrupted control.

## What remains unproved

[Stock and targeted outcomes](release-and-recovery.json) distinguish the original route from the narrower repair, restart and delivery experiments.

| Original replay | Last state | Observation |
|---|---|---|
| P070-R14 | 7, blocked | The route passed approval and encountered unavailable Xcode journal identity. Earlier validation recorded an unknown `rollout_contract_v1.status_vocabulary`. |
| P070-R4 | 7, blocked | The same Xcode identity error followed approval. Earlier feedback coverage omitted `P070-OBSROLL-R4-003`. |
| P106-R4 | 5, blocked | The archived rollback disposition includes four unsupported fields. |
| P106-R5 | 5, running at cutoff | Decomposition returned the proposal to refinement. This pass supplies no subsequent repair. |

On both P070 routes, `persistent_identity_unavailable` is an authority failure. A [separate compatibility probe](../additional-checks.json) on an earlier source also found no advertised `XcodeRead`. Neither the UI test nor the host build number grants headless access. The earlier probe cannot identify the cause of the authority failure.

The narrow P070-R4 repair covered nine items. The two recovery scenarios retained the original version after losing an acknowledgement. The controlled suffix had one action per receiver. None of the four original routes established the full paired result. E2, E3 and E4 remain failed.

[Negative controls](negative-controls.json) blocked the legacy read and child rename but did not observe the missing stat. The [separate observer calibration](../estrace.json) detected parent and child operations with sequence gaps in both runs. Complete attribution across the process tree and restarts is unproved. E1 is partial.

[Profile inventory](profiles.json) contains two executable workflows and one compact reference, 25 profiles and three runtime adapter families. It records admission decisions. Real exchanges and recovery across the whole matrix are unverified. The second executable preset still defaults to files.

[Operator readback](census.json) observed eight active runs with implicit file transport on 23 December. Three were running and five were blocked. Two list calls agreed and all eight details matched. These are counts visible to the operator. No run was changed. The [cleanup check](cleanup.json) found none of the 107 distinct recorded test containers still present, including stopped containers. Its scope is limited to the recorded IDs.

## Editor comparison

The [study](study.json) started on 22 December and closed on 23 December. All 16 arms ran with the registered local Qwen4 digest, one editor, five author messages, 65,536 context tokens and up to 6,144 generated tokens per call. The bounded API and file probe produced the same hashes for all three outputs. Those two deliveries do not count toward the main comparison.

Only **8 of 12 primary arms delivered**. The server requires exactly one structured disposition for every backlog item, including an external hold. On P070-R4 the API submission mentioned `P070-OBSROLL-R4-003` in notes and omitted it from the disposition lists. The next three calls hit their output limit. The second file arm also omitted the disposition. No unsuccessful arm was replaced. The nine backlog items for this case and its eight graded rubric IDs are distinct populations.

| Case | API, s | Files 1, s | Files 2, s | Regenerate, s | Delivered |
|---|---:|---:|---:|---:|---:|
| P070-R14 | 47.80 | 168.41 | 126.36 | 194.38 | 4/4 |
| P070-R4 | 302.74 | 304.50 | 296.20 | 299.22 | 0/4 |
| P106-R5 | 58.20 | 58.17 | 143.03 | 121.17 | 4/4 |
| P106-R4, supplemental | 120.98 | 65.81 | 72.50 | 177.61 | 4/4 |

Eleven distinct masked packets were assessed. Only two responses contained both grades and reasons. Nine returned bare grade strings. The original validator rejected them. The primary cohort cannot support either a timing or quality decision. The separate P106-R4 comparison concerns editing a proposal. It does not repair the archived full workflow. The packet retains hashes, per-call usage, structured failure evidence and validated grades. Model transcripts and proposal contents stay outside the report.

## Verification and new trials

From the checkout run `python3 -E -B docs/evidence/2026-12-22-p117-pg/final/verify.py`. The reader verifies checksums, source binding, the behavioral population, UI manifest, native windows, marked searches, restart comparisons, study records and limits. It uses no external services. Successful readback verifies this retained **hold**. The checksums are local integrity checks.

New trials require the original archive pair and retained input records, approved remote macOS, disposable PostgreSQL via Docker, a discoverable `psql`, and the local model digest in [study.json](study.json). Use fresh private output paths for every attempt. Run the model and cost probes separately after the registered trials have stopped. The local gate preserves incomplete results and returns a nonzero exit on hold.

```sh
export CHAINWORKS_SHARED_CARGO_TARGET_DIR="$HOME/Library/Caches/Chainworks Forge/cargo-target/p117"
export CARGO_TARGET_DIR="$CHAINWORKS_SHARED_CARGO_TARGET_DIR"
export CHAINWORKS_XCODE_CARGO_TARGET_DIR="$CARGO_TARGET_DIR"
export CHAINWORKS_AUTO_CACHE_CLEANUP=0 CHAINWORKS_CARGO_SCCACHE=0 CHAINWORKS_CARGO_INCREMENTAL=0
export CARGO_BUILD_JOBS=3 RUST_MIN_STACK=8388608 PYTHONDONTWRITEBYTECODE=1
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export CARGO_PROFILE_DEV_STRIP=none CARGO_PROFILE_TEST_STRIP=none
export CHAINWORKS_P117_DB2_DOCKER=1
./scripts/test-gate.sh guardrails
./scripts/test-gate.sh proposal-117-swift
./scripts/test-gate.sh proposal-117 --acceptance-trials --out "$OUT" --archives "$ARCHIVES"
```

The trial host appended the installed PostgreSQL client directory to PATH. The remote invocation was `./scripts/test-gate.sh proposal-117-ui` inside the verified test copy on SMacBook. Local UI execution is excluded.

```sh
python3 -E -B docs/evidence/2026-12-22-p117-pg/final/postgres-costs.py "$OUT/control-plane" "$COSTS"
python3 -E -B scripts/p117_study.py "$OUT/control-plane" "$ARCHIVES" "$STUDY"
```

The bounded probe ran with its own PostgreSQL store and evidence destination using `scripts/p117_postgres.py` around `./scripts/cargo-managed test --locked --offline --manifest-path control-plane/Cargo.toml -p engine --test p114_executor p114_ollama_text_real_stock_task_api_and_native_file -- --ignored --nocapture --test-threads=1`. Its two deliveries are excluded from the blind comparison.
