# P117 implementation verification — 11 December 2026

Implementation and scoped source review are complete. Final native and Swift gates passed. The full Rust batch had four budget failures; the entire unchanged DB test binary passed its subsequent rerun. Eight existing current-daemon delivery/restart/archive oracles passed. Relative latency and complete stock-route acceptance remain unproven or failed, so full cutover stays on hold.

## Current results

| Check | Observed result | Evidence |
| --- | --- | --- |
| Final managed Rust workspace V5 | All 138 targets executed: 4,465 passed, four `operating_budget_exceeded` failures, 71 ignored; exit 101 | [Complete aggregate](workspace-attempt-v5.json) · [Log](workspace-final-v5.log) |
| Same DB executable rerun | All four failures passed, then the whole DB binary passed 476 tests, zero failed, 16 ignored; SHA-256 unchanged | [Four cases](workspace-v5-db-budget-recheck.json) · [Entire DB](workspace-v5-db-whole-recheck.json) · [Log](workspace-v5-db-whole-recheck.log) |
| Swift `fast` | App build and 157 tests in 13 suites passed with the final default daemon | [Log](swift-fast-amended.log) · [Binary pin](swift-daemon-pin-amended.json) |
| Focused Swift P117 | 23 tests passed on unchanged Swift source | [Log](final-wave/logs/p117-wave-swift-green.log) |
| Final native behavior | 129 Rust tests in 18 groups and 16 Python checks passed; four fixtures explicitly ignored; all source fences match | [Final report](native-amended/report.json) |
| Final release suffix | Both 13-predicate arms passed; independent API receiver recorded one POST and one effect with matching digest, length, upload ID and operation key | [Release](amended-trials/release.json) |
| Final loaded restart | All six checks passed, including eight replayed commands and stable versions/publication keys | [DB3 comparison](amended-trials/loaded-restart.json) |
| Native R2 load | All 480 commands and outcomes verified, all 528 source publications matched; absolute response and WAL bounds passed; relative DB1 failed at both tiers | [Tier 1](native-r2/acceptance/verify-load-1.json) · [Tier 10](native-r2/acceptance/verify-load-10.json) |
| Final original archive clean/crash | Six cases passed on the final daemon, including API author recovery after SIGKILL and accepted-byte comparison | [Registered inputs](amended-trials/registration.json) · [Summary](amended-trials/summary.json) |

The initial Python-only overlays retained every Rust/Swift/build/example input from the complete V4 run. That [product comparison](workspace-v4-final-product-fence.json) describes source `bde909baf35de48d3b604a5f15ac1f884eabd71ce379094bfa85b2d4866b2abb`. The subsequent two-file compiler amendment has source SHA-256 `aa8c907104c674e1497528d8a70bb59da878bd020e9f722b114305f0f38edb46`. Original and proof trees match across 1,168 inputs and all 41 after-images. [Amended fence](whole-source-fence-after-admission.json) · [Repair report](final-wave/report.md).

## Scoped source review and final admission amendment

The [source re-review](scoped-review.md) closed all 11 original Important findings, the Minor Timeline state and the normal-stack regression. It also found that the new conditional-input guard admitted a writer behind another producer and a P113 writer reached by two alternative edges from one source. The controller explicitly ruled on a bounded exception to the one-wave cap to correct this load-bearing admission error.

The compiler accepts this specialized binding only for a sole phase-zero ordinary writer without system/dynamic work; P113 also requires one source-to-writer edge. Unsupported graphs fail before dispatch. Supported unopted exact-edge and file/P114 controls remain valid. The six invalid graph shapes failed their RED assertions before the guard; all seven new cases and all **214 workflow crate tests passed** after it. [Two-file delta](conditional-order-diff.md) · [Complete workflow log](p117-conditional-order-workflow.log). The scoped reviewer inspected this amendment and recorded zero open Critical, Important or Minor findings.

## Final candidate verification

The final canonical native gate passed with source SHA-256 `aa8c907104c674e1497528d8a70bb59da878bd020e9f722b114305f0f38edb46` at its initial, native and final fences. Its 129 executed Rust tests include all 21 admission cases. Python evidence checks passed 16/16. The normal default daemon was built through managed Cargo with no extra features, optimization 0, debug symbols 1, assertions and overflow checks. Its read-only pin is SHA-256 `71c00864c2c2d1ebcf5b40759f2f0af29f3582944b959fa0152f9070e9f043f8`. [Build/pin provenance](final-default-daemon-pin.json).

The eight preregistered existing release, loaded-restart and original archive oracles passed on this pin. Source, binary, archive, supplementary historical inputs and controller hashes matched before and after each trial. The API receiver observed exactly one POST/effect and verified its actual bytes and identities. File-control release observed zero receiver requests; this suffix is a bounded adapter comparison, not full E4 equivalence or stock completion. No unchanged performance window was repeated to seek a pass. [Final trial summary](amended-trials/summary.json).

V5 ran the complete workspace on the amended source and normal stack: 4,465 passed, four failed and 71 ignored across 138 targets. The four DB lifecycle cases returned `operating_budget_exceeded`. The raw exit-101 result remains retained. At subsequent host headroom above 13 GiB, those four passed on the exact same compiled executable, followed by its complete **476 passed, zero failed, 16 ignored** DB run. Its before/after SHA-256 was `c80f007cba0ee426c1e72335f3351f3adc4f8ba0e32c588ba89fd0ebc1bc416e`. This checks the original ordering as well as the four cases. No source, budget, deadline or stack setting changed; the successful rerun does not rewrite the original full-batch result. [Collected summary](final-verification-summary.json).

Before V5, all 129 current test executables were built and recorded by Cargo. Only closed obsolete files in the owned P117 cache and its completed dedicated admission-test cache were evicted. Transparent APFS compression retained every transformed file's SHA-256, mode and nanosecond mtime. During the run, only successful, closed test executable cache entries were evicted after a subsequent target started; the active, failed and future target files were retained. No alternate runner or test argument was introduced for the full Cargo batch. Source, reports, archives, older December 8 binary pins and independent targets were preserved. [Host and limits](workspace-v5-host-before.json) · [Cache records](workspace-v5-unused-artifact-prune.json) · [Object retention](workspace-v5-orphan-object-prune.json) · [Lossless compression](workspace-v5-object-and-owned-pin-compression.json).

## Native trials and retained failures

The [first native attempt](native-first-attempt/report.json) passed its behavior checks. Its controlled release reached both successful 13-predicate suffixes but failed evidence collection when inherited cleanup stopped the daemon a second time. The current adapter captures receipts once before shutdown and preserves the original first-read failure. The [R2 native report](native-r2/report.json) records the successful corrected release, including independently observed receiver bytes. Both attempts remain retained.

Native R2 registered three alternating file/API pairs per tier before execution. Each window sent 20 `approve` and 20 `retry` requests and checked their durable outcomes. Tier 10 observed 20 active test agents. The maximum file percentile at the same tier remains the comparison ceiling.

| Tier | Command | File ceiling p95 / p99, ms | API maximum p95 / p99, ms |
| --- | --- | ---: | ---: |
| 1 | `approve` | 17.576 / 21.890 | 21.031 / 21.161 |
| 1 | `retry` | 18.251 / 19.205 | 18.517 / 21.610 |
| 10 | `approve` | 17.489 / 18.234 | 18.180 / 18.504 |
| 10 | `retry` | 17.175 / 17.433 | 17.189 / 17.579 |

No operator errors, timeouts, unverified outcomes or `database is locked` results occurred. Main WAL maxima were 14,523,032 and 22,095,592 bytes. Those results satisfy the absolute 2-second response and 128-MiB WAL bounds, but **do not satisfy relative DB1**. The later original-archive collector also failed relative DB1 at both tiers; it did not replace these windows. [Both comparison sets](final-load-comparisons.json). The [component observations](db1-component-observations.json) are diagnostic intervals, not a causal explanation or substitute percentile oracle. No threshold was relaxed and no timing-only retry was used to obtain a pass.

## Original historical inputs

The original ZIPs were found in the prior experiment directory and verified against the registered SHA-256 values:

| Archive | SHA-256 |
| --- | --- |
| `forge-refinement-replay-2026-12-07.zip` | `fac5b37b736a9c18b0e482d31ed4af7d6854a0949b0d928391d0c471fc5f5822` |
| `forge-acceptance-replay.zip` | `304687fca5a750fe8e3359836c7411975f8840f85d02f1bb6ff49ec72e3be47a` |

The collector also registers the supplementary historical run-artifact inputs selected by the original catalog. Fifty-two existing source files were copied read-only to the private proof tree, with original hashes verified before and after. The [copy record](historical-input-frozen-copy.json) records 493,681 bytes. No production database or original archive was modified.

All six original clean/crash comparisons passed: one matched file/API clean comparison and separate file and API crash cases for P070-R14 and P106-R5. The original verifier checked the six archive inputs, byte-identical accepted triple, single API author generation, SIGKILL with a changed daemon PID, durable restore identity and unchanged redelivery. These results cover the author/review prefix, not full stock completion or blind quality acceptance.

The first four stock cases failed before `runs.start` because their frozen historical driver supplied the opaque `private-receiver` sandbox target. That strict native preflight failure is retained. The corrected adapter supplies a private HTTP receiver while running the original stock main, preset, catalog, provider launcher and approval SIGKILL/restart path. It creates no replacement project and preserves historical provider outputs. A completed route must provide a matching independent receiver sidecar; incomplete routes receive no E4 credit.

The [four corrected stock trials](stock-final/summary.json) finished on candidate `bde909…` / daemon `c0271d08b71b`, before the last compiler amendment. Their final source/binary/archive/input fence matched. P070-R14 and R4 expired at implementation; P106-R5 returned from decomposition to a refinement without a subsequent archived repair, and P106-R4 blocked on historical output schema fields. Every approval replay was unique, all four routes remained incomplete, and each receiver observed zero requests. [Compact observations](stock-final-observations.json). Earlier validation, source-claim and retry-binding errors remain separate in the raw reports; the Xcode authority diagnosis explains the broker denial alone.

P070-R14 now reaches implementation approval and starts state 7. Both private daemon startups reported `authority_busy` for the effective account's Xcode coordinator; the implementation profile subsequently failed Xcode broker admission. That coordinator intentionally resolves its location from the OS account, independent of the private fixture HOME, database and port. The launcher did unset the environment flag. The broker's error mentions that flag for both configuration and environment disablement. [Observed lines and owning code](stock-xcode-authority-diagnosis.json). The lock holder was not identified or altered. This host has not qualified the full profile route.

The final approved remote UI connectivity check returned SSH exit 255, connection refused at the configured loopback tunnel on port 2222. [Connectivity log](remote-ui-connectivity-final.log). No local UI tests were run.

## Environment diagnosis

The all-results broad regression attempt exhausted the free disk budget: 0.84 GiB was available while the review-storage guard requires 10 GiB. Five lifecycle unit tests and one integration test returned `operating_budget_exceeded`. The run was interrupted before completion. Only the P117-owned unused Cargo dependency cache was removed; independent concurrent work, reports and sources were preserved.

On the unchanged source snapshot `/private/tmp/p117-final-source-jkyo3316`, with restored free disk headroom:

| Check | Result | Log |
| --- | --- | --- |
| `db --lib review_storage::lifecycle` | 6 passed, 0 failed, 7 PostgreSQL fixtures ignored; all five earlier failing units passed | [Lifecycle](db-lifecycle-headroom.log) |
| `db --test review_storage_lifecycle_completion expired_backup_window_is_reconciled_without_operator_retry_after_restart -- --exact` | 1 passed, 0 failed | [Reopen](db-reopen-headroom.log) |

Both commands used `scripts/cargo-managed test --locked --offline`, serial tests, the shared P117 target and debug symbol level 1. No source, disk-budget or deadline guard was changed. A dedicated sccache server started with persistent `TMPDIR=/private/tmp` avoids retaining an expired build-job temporary directory; the independent shared server was untouched.

The broad run also exposed production debug-stack exhaustion on ordinary continuation/provider paths. [The diagnosis](prefinal-stack-diagnosis.md) records the actual poll frames. The unified fix places selected production futures on the heap; all eight P086 cases and the other original aborting targets passed in the complete default-stack workspace run. The first failing version is unknown.

## Remaining verification

Qualified whole-process file observation, complete stock completion and profile coverage, blind historical quality, relative DB1, search/storage proof and approved remote UI remain holds. The bounded sandbox observer explicitly lacks missing-name stat and arbitrary-path visibility; it cannot establish E1. Generated-history load, original author recovery and the controlled release suffix keep their separate scopes. The last compiler-only amendment has no new relative-latency attestation.

## Pre-final harness calibration

[This trial summary](prefinal-calibration/summary.json) belongs to the source before the unified final-review fixes. It does not certify the final candidate. All arms used a gate-owned immutable daemon copy (SHA-256 `d3f10031b6a8c27fd801c3dae17ec6de681a7553ac6c806c44b5c3c2bb655a7b`).

The loaded restart comparison completed; eleven of twelve load windows completed, including observed concurrency of 20 agents at tier 10. One file-control window lacked its last public artifact projection at the immediate verification point. Its diagnostic remains failed rather than being replaced. The tier-1 comparison verified 240 operator commands and equal publications; absolute response and WAL bounds passed, while relative latency failed (API retry p99 maximum 19.064 ms versus the 16.055 ms file ceiling). No complete tier-10 comparison is available because of the failed file window.

The sandbox suffix initially failed before any receiver action because the trial adapter installed its client hook too early. After moving the hook to startup, actual peer stderr exposed a missing fixture environment variable at the ACP boundary. The [file](prefinal-receiver-files-stderr.log) and [API](prefinal-receiver-api-stderr.log) errors are retained. The final wave owns these trial adapter corrections; production environment filtering remains unchanged.

The [corrected private launcher recheck](prefinal-receiver-corrected.json) passed both 13-predicate release suffixes on the same pre-final binary. The API arm made exactly one HTTP POST and the independent receiver matched its digest, length, durable key and upload identity. The file arm made no receiver request. This covers the adapter correction and is superseded by final-candidate trials when available.

## First frozen-candidate broad regression

The dirty source snapshot `/private/tmp/p117-final-verified-pv9ke1ki` copied 3,947 files with zero byte drift and matched all 33 final-wave after-images. [Source guardrails](final-source-guardrails.log) passed. The approved remote UI SSH endpoint was rechecked and still refused its connection.

A [symbols-0 attempt](workspace-symbols0-loader-failure.log) failed before tests when macOS rejected the SQLx proc-macro dylib's LINKEDIT alignment. The cause was not assigned to P117. The controller returned to the already verified symbols-1 configuration, with optimization 0, debug assertions and the default stack.

The [symbols-1 broad run](workspace-attempt-symbols1.log) was interrupted with exit130 after 3,174 passes and ten failures. [Its aggregate record](workspace-attempt-symbols1.json) explicitly marks it incomplete. All engine unit/default-stack cases passed. Integration failures cover two undeclared dynamic-review fixture bindings, four post-approval/phase cases, two review-context StartRun cases, one artifact projection case and one P114 recovery scheduler case. The same open fix wave is diagnosing them before its scoped re-review; a current-tree full PASS is not available.

During the run available disk fell below7GiB. Only the controller's own Cargo/test process was stopped. After verifying no open users or lock, only its P117 `debug/deps` cache was removed; available disk recovered to roughly19GB. Source, logs, pinned trial binary, reports and the independent P116 worktree/cache were preserved. The next broad run will start without accumulated focused-test variants. Guards remain enabled.

The subsequent focused reproduction at approximately18GiB free confirmed nine integration failures independently of disk. The StartRun cases were blocked earlier by `verified_connect_receiver=false` for an invalid fixture target. Four post-approval cases exposed a genuine legacy-mode error: loading today's API-default YAML for an old run without snapshots. The correction pins files before compilation/admission and preserves a current-attempt grant. The remaining projection and scheduler tests now wait for their actual consumer/work-item conditions. The [first candidate wave](first-candidate-wave/report.md) and its [full source manifest](first-candidate-source-manifest.json) remain retained alongside the pending corrected candidate.

## Restoring the final validation disk budget

The refreshed 37-file candidate was captured as `/private/tmp/p117-final-verified-_in3yfb3`: 3,962 copied files and zero byte drift. The second broad run had six known review-storage disk-budget failures after free space again fell below10GiB; it was interrupted after1,664 passes. [Log](workspace-attempt-v2-low-space.log) · [Incomplete aggregate](workspace-attempt-v2-low-space.json). No new source cause was assigned to those six failures.

After stopping only that run and confirming no users of its cache, APFS transparent compression reclaimed3.421GiB from298 owned cache artifacts. Every installed file retained identical SHA-256, mode and nanosecond mtime. Dynamic libraries, source, reports and other cache trees were excluded. [Verified per-file records](verified-apfs-cache-compression.json). The [compressed Mach-O smoke](compressed-executable-smoke.json) successfully listed the auth tests. A plain `ditto` probe cloned rather than compressed; the successful operation used `--noclone --hfsCompression`. No tested bytes, default stack, assertions or protected disk threshold changed.

The third broad run reused that identical source and cache content with restored headroom. [Fresh source guardrails](final-source-guardrails-v2.log) passed.

## Completed third run and final source fence

The [third broad run](workspace-attempt-v3.log) completed with exit 101: 4,453 passed, nine failed and 71 ignored across 138 targets. [Complete aggregate](workspace-attempt-v3.json). The failures are retained; this result is not a full PASS.

Three fixture failures involved an impossible historical P091 request timestamp and a shared-token harness that exhausted its polling count before the scheduler cutoff. Four paired-manifest failures required a real build project and sandbox receiver, followed by exact-source replay expectations. The schema 127 quarantine fixture incorrectly called the current schema 136 writer. The unified wave corrects only those test fixtures. Its Python load adapter also establishes exact approval-attempt links before the measured window, with atomic rollback coverage. Production Rust and Swift are unchanged relative to the third run. [Fix report and logs](final-wave/report.md).

The remaining MCP lifecycle failure returned `operating_budget_exceeded` after available host disk fell below the protected 10 GiB minimum. The same compiled executable passed its exact test after headroom recovered. This diagnostic does not replace a complete final run.

All 40 final after-images match the source checkout and the [proof snapshot manifest](final-source-manifest.json). The manifest SHA-256 is `75ed318dc2d34d30fdd92189f0965041dc517b5201da888508e05ecd5f23f1cf`. The [owner check](snapshot-final-owner-check.json) identifies the six test/driver files changed after the third run. A [current-binary full-workspace build](workspace-v4-build.jsonl) completed successfully and reported 129 test executables.

Before the fourth run, [Cargo's artifact records](current-cargo-artifact-prune.json) identified two obsolete executable cache variants, which were removed only after confirming no open users. [A second verified compression pass](current-artifact-compression.json) reclaimed 2.889 GiB from 100 current owned artifacts, preserving every file's SHA-256, mode and nanosecond mtime. The [fourth complete regression](workspace-final-v4.log) passed with exit 0: **4,462 passed, zero failed, 71 ignored across 138 targets**. [Complete aggregate](workspace-final-v4.json). It used optimization 0, debug symbols 1, debug assertions, serial test execution and the default stack. All nine preceding failures passed. No test threshold or disk guard was weakened.

The whole-source comparison then exposed a gate fingerprint defect: its source scan also enrolled generated run-state/index exports and a mutable local daemon credential store. [The 109 runtime differences](whole-source-fence-runtime-negative.json) are retained. The Python-only correction excludes just those exact UUID-owned projection paths, their atomic temporary files and the one crate-local credential path. Fourteen evidence checks passed, including genuine Rust, nearby hidden JSON and named-fixture mutation detection. No runtime file was removed. All 41 after-images now match; original and proof trees match across 1,168 canonical inputs at source SHA-256 `056340b547e0d6cebb96c02a39345688536109d915e019eaad044e6a3e9e7d1d`. [Final fence](whole-source-fence.json). Rust and Swift were unchanged by this Python overlay; the [workspace input manifest](workspace-v4-source-manifest.json) preserves the exact pre-overlay state.

## Swift and default daemon pin

Canonical `scripts/test-gate.sh fast` passed build and 157 tests in 13 suites. Its [initial run](swift-fast.log), [default-daemon repeat](swift-fast-default.log) and [native-R2 repeat](swift-fast-current.log) remain historical evidence. The [final repeat](swift-fast-amended.log) passed with current default daemon `71c00864c2c2d1ebcf5b40759f2f0af29f3582944b959fa0152f9070e9f043f8`. [Final pin and build provenance](swift-daemon-pin-amended.json). The focused P117 gate covers 23 tests on identical Swift files. The approved remote UI host remains unavailable; these are native unit/build results.

The canonical native gate builds and pins its own current Cargo-reported executable before measurements. Build-only preparation and cache maintenance do not count as executed behavioral evidence.
