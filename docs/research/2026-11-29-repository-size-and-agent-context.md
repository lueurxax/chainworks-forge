# Repository size and agent context, November 2026

The November 29 baseline is commit `ffce8f65`. The same cloc 2.08 file universe as the previous cleanup contains 704,994 physical lines, including 629,561 code, 22,171 comment and 53,262 blank lines. A 30% reduction requires removing at least 211,499 physical lines and retaining at most 493,495. Keep the same denominator when measuring subsequent work.

## Where the lines are

| Disjoint group | Physical lines |
| --- | ---: |
| Rust, including tests and examples | 473,786 |
| Markdown | 84,560 |
| Swift, including tests | 54,468 |
| JSON | 51,179 |
| Other cloc languages | 41,001 |

All of `docs/` accounts for 126,431 lines across languages. This includes executable fixtures, pinned schema captures and active specifications. Two versioned MCP captures account for 8,437 lines. Their bytes participate in contract checks. The P082 readback fixture accounts for 4,226 lines. A prototype reconstructs the same parsed JSON from 971 lines, but external readers consume the expanded file at its tracked path. The prototype would change that contract.

A syntax-tree pass over all 450 Rust source files identified approximately 232,007 test lines from integration-test files and explicit test-only functions and modules. Some test-only modules live in separate files under `src/`. The classification is deliberately an approximation. The engine accounts for about 91,888 of these lines, the database layer for 43,883, MCP for 23,749 and ACP for 22,803.

## What can be consolidated

- Removing every extra byte-identical, cloc-counted file would save at most 1,945 lines before accommodating distinct consumers.
- Counting each later matched line once, exact sequences of at least 16 trimmed, nonblank lines cover 26,174 repeated Rust lines. An eight-line threshold finds 59,206. In JSON the same thresholds find 16,416 and 20,855. These are gross matches, including assertions and intentionally independent golden data.
- Across 450 Rust files, replacing literals with placeholders and retaining identifier names and operators finds 6,780 test and 1,254 other lines in repeated function bodies of eight or more lines. Different literal values can describe different behavior. This measurement overlaps the line scan.
- Grouping test struct literals by crate, type spelling and field sequence finds 15,321 physical lines occupied by common field values before charging for shared defaults. The estimate includes cross-target differences and overlaps the clone counts. The implemented fixture packages below are measured net savings.
- Top-level statements in integration files and explicit test modules span 192,494 distinct lines. They include 39,133 assertion lines, 45,048 lines in other asynchronous statements, 21,004 in statements constructing JSON, 18,306 in record literals and 7,276 in direct literal SQL operations. Among the latter, 1,861 gross lines use identical SQL and execution methods across multiple statements. Setup, authorization and observable side effects still require independent verification.
- An identifier search found 45 unannotated Rust functions or methods of at least eight lines with a single matching name in the measured source and documentation corpus. They occupy 887 lines. The set includes GraphQL resolvers reached via generated schema registration and public library methods. A bare name count would misclassify those APIs.

## Measured changes

| Step | Commit | Physical lines | Step change | cloc code |
| --- | --- | ---: | ---: | ---: |
| Baseline | `ffce8f65` | 704,994 | — | 629,561 |
| Archive deferred mission design | `55e8992a` | 691,432 | -13,562 | 616,923 |
| Share request setup in ACP integration tests | `a374477f` | 690,319 | -1,113 | 615,809 |
| Archive 23 historical Xcode proof captures | `a59790ce` | 684,782 | -5,537 | 610,280 |
| Restore the full historical catalog and workflow graph | `9476fb6a` | 689,408 | +4,626 | 614,906 |
| Remove unused Swift views and redundant timeline defaults | `c4d039b9` | 688,760 | -648 | 614,293 |
| Share string mappings for 22 domain enums | `c5ef84d6` | 688,400 | -360 | 613,964 |
| Share domain record fixtures in engine tests | `1819c7af` | 685,861 | -2,539 | 611,397 |
| Reuse the records in DB tests | `49a4ce4e` | 684,552 | -1,309 | 610,078 |
| Share parity fixtures across five GraphQL/MCP test families | `b3e02a2f` | 683,335 | -1,217 | 608,867 |
| Send one copy of the idea and test legacy rendering | `bb3d5a4e` | 683,372 | +37 | 608,913 |
| Share the run projection query across three scopes | `abdea8ca` | 683,246 | -126 | 608,786 |
| Archive eight completed implementation plans | `ed7b1c73` | 681,841 | -1,405 | 607,617 |
| Add this research report | this revision | 681,932 | +91 | 607,680 |

The eight plans have current reference owners or recorded closeouts, with links pinned to their historical blobs. The first-green-run plan remains available locally because its live acceptance evidence could not be established.

The original 4,692-line catalog was restored byte-for-byte. A second Rust consumer constructs its filename across multiple source lines, replays the snapshot and checks historical prompts. A 1,158-line prototype passed the two direct tests but omitted three workflow transition destinations. Its reduction did not qualify.

The Rust request fixture kept the 77 ACP test cases, including a pre-existing ignored manual case. The Swift change passed 54 P103 tests. The DB fixture change passed all 107 tests in its affected targets. The northbound change passed 40 tests across the ten transport-specific targets. The query consolidation passed 12 projection tests. The domain change preserved 109 persisted spellings and the existing invalid-input error text. Historical and fresh prompt checks run through the `agent-context-skills` gate.

The integrated Swift fast gate passed all 164 tests. The broad engine run over the changed targets also exercised long-standing failing tests. Their names were compared with the baseline in separate worktrees.

## Actual agent input

A local provider-free probe rendered the normalizer task in the bundled full workflow and exercised the owner prompt renderer on the same frozen plan. Each paired rendering shared the run, plan and input text. The V1 mission already carries the authoritative request. The change removes the second copy and keeps the legacy inline request for older plans.

| Idea body, bytes | Task before | Task after | Owner before | Owner after |
| ---: | ---: | ---: | ---: | ---: |
| 1,024 | 7,745 | 6,708 | 6,819 | 5,782 |
| 8,192 | 22,081 | 13,876 | 21,155 | 12,950 |
| 16,320 | 38,337 | 22,004 | 37,411 | 21,078 |

The 8,192-byte case cuts the normalizer prompt by 37.2%. This is a serialized UTF-8 byte measurement on a synthetic body. Provider token billing, latency and output quality require paired live observations.

## Architectural scope of the remaining target

The measured changes cover about one tenth of the requested reduction. Even all 126,431 documentation lines plus the 59,206 Rust lines in the eight-line clone scan would leave a shortfall of 25,862. Both gross values include active contracts and distinct scenarios.

A hypothetical allocation of the original 211,499-line target would require 100,000 test lines (43% of classified Rust tests), 90,000 other Rust lines (37% of the rest of Rust) and 21,499 lines from other languages. These numbers describe the scale of a replacement architecture. A savings estimate requires representative implementations that actually achieve those rates.

Two whole-slice experiments measure the limits of specific designs. A SQL fixture pilot for `work_items.rs` reduced the entire 8,513-line file by 223 lines (2.62%). Its tests contained 787 direct INSERT lines in total. The scoped P058 readback prototype moved common querying into a neutral database layer while keeping both wire adapters. The combined implementation grew by 39 physical lines. Both prototypes stayed outside the rollout.

The complete Swift models, views and P031 boundary plus the Rust GraphQL/MCP source tree together contain 97,135 physical lines, including tests. The P031 Swift boundary contains 2,356 cloc code lines of decoding DTOs and GraphQL documents before accounting for any schema or generators. In P066, legacy rows are intentionally presented differently by GraphQL and MCP. P089 already shares a typed model. These observations limit extrapolation from a single readback.

Further production rewrites should begin with one end-to-end subsystem and a single owner for its data model. Preserve transport authorization, redaction, pagination, subscription behavior and typed Swift decoding. Compare the old and new results for operator, read-only, redacted, historical and missing-data cases. Score the entire slice including helpers, tests and generators. Extrapolate only to files with the same structure.

For test-heavy slices, preserve case names, checked scenarios and assertions. Compare inserted records and side effects as well as test counts. The historical catalog regression demonstrates why matching a path by text or passing one consumer's tests is insufficient. For agent-facing work, record prompt and tool-result bytes on a representative workflow alongside repository cloc. Measure provider input tokens, latency and cost separately when an identical workload is available.

## Reproducing cloc

From a clean checkout of a reported revision, list regular tracked files and nonignored additions, excluding symlinks. Pass the paths to cloc without content deduplication. This project has no tracked names containing newlines.

```sh
git ls-files -z --cached --others --exclude-standard |
  python3 -c 'import os,sys; from pathlib import Path; paths=sorted(set(os.fsdecode(s) for s in sys.stdin.buffer.read().split(b"\0") if s)); print("\n".join(s for s in paths if Path(s).is_file() and not Path(s).is_symlink()))' > /tmp/chainworks-cloc-paths
cloc --quiet --timeout=0 --skip-uniqueness --list-file=/tmp/chainworks-cloc-paths --json
```

Sum `SUM.blank`, `SUM.comment` and `SUM.code`. Moving source to a different directory keeps it in the count. Use this same file universe for subsequent measurements.

## Engine and test architecture follow-up

At `7d2fd38a6` the repository contained 674,477 physical lines. The engine accounted for 174,463, DB 104,002, docs 102,305, ACP 48,708, MCP 45,167 and GraphQL 38,471. Approximately 89,177 engine lines were in integration targets or inline test regions. The gap to the original target at this point was 180,982 lines, larger than the entire engine.

| Change | Revision | Physical lines | Delta |
| --- | --- | ---: | ---: |
| Preflight terminal persistence and isolated tests | `706cc6f45` | 674,121 | −356 |
| Engine scenario fixtures and durable retry tests | `3c0123cc9` | 672,344 | −1,777 |
| Executor output discovery, settlement and frozen fallback routing | `87d45bb84` | 671,990 | −354 |
| Recovery readback redaction | `68122b3d9` | 671,663 | −327 |
| Derived Xcode inventory | `f6b5cb458` | 670,048 | −1,615 |
| Historical rollout evidence placeholders | `17fa68433` | 668,218 | −1,830 |
| Superseded audit revisions and Goose prototype notes | `a1e4249c7` | 665,230 | −2,988 |
| Split the engine integration test target by capability | `2d42322bf` | 665,252 | +22 |
| Work queue row decoding and transactional recovery | `1513ae05e` | 664,918 | −334 |
| Shared ACP subprocess fixture handshake | `dcfc0bcfc` | 664,279 | −639 |
| Shorter agent instructions and audit | `18e8fed4a` | 664,024 | −255 |
| Archive two historical gate transcripts | `1e12b09fc` | 664,030 | +6 |
| Deterministic queue fixtures and audit | `4beacb396` | 664,060 | +30 |
| Align two P057 fixtures with their trusted artifact root | `01d555d70` | 664,053 | −7 |
| Share lifecycle command transactions and test replay effects | this revision | 663,697 | −356 |

The executor entry fell from 32,774 to 21,913 lines. Its output-discovery module owns its own tests. Frozen fallback routing was compared across 6,930 input combinations. The engine integration entry fell from 21,667 to 308 lines across the round. Each of its 15 scenario files is at most 2,176 lines. All 216 test names still run through the original exact-name selectors. The split adds 22 lines across the repository.

An exact clone scan of Rust at the start of the round found 20,995 repeated engine lines in runs of at least eight trimmed, nonblank lines and 8,044 at sixteen. The same scan after the engine pilots found 18,558 and 6,344. These gross counts include intentionally separate assertions. A migration-fixture pilot saved 150 of 6,651 lines across 87 tests. A DB SQL census found 617 gross duplicate lines. These measurements do not support extrapolating large savings from either approach.

Codex's root instructions fell from 13,386 to 5,302 UTF-8 bytes. Claude's root instructions now import the same source, with 5,732 bytes across both files versus its previous 12,631-byte entry. These values describe the instruction files. Provider input tokens, latency, cost and answer quality were not measured in this round.


The dated P029 and P042 gate transcripts contained 10,009 newline-terminated lines (1,060,715 bytes). The default cloc file types skip these logs, so only the six lines added to the evidence pointers affect the repository metric. Both transcripts can be reconstructed byte-for-byte from the pinned Git revision.

The full 216-case engine integration target was executed in separate baseline and final checkouts. Both runs used eight test threads and a 16 MiB Rust thread stack. The baseline had 44 failures and the run at `4beacb396` had 32. Two subsequent focused P057 tests passed after resolving their fixture outputs under the configured trusted root. The integration cases keep their existing names and assertions. Fresh queue entries become eligible at a whole-second cutoff. Tests expecting an eligible entry now use the existing bounded polling helper. The post-run interval test checks the pending queue before the cutoff to catch an early enqueue.

The 4,226-line P082 readback fixture contains 144 occurrences of a matrix with 18 distinct rows. A prototype data representation recovers all 215,618 original bytes using 887 input lines before charging for the materializer. Both the gate and direct Cargo tests open the existing JSON path. The published fixture retains its original path, format and contents.

Against the original 704,994-line baseline, the measured total reduction is 41,297 (5.86%). Reaching 493,495 lines would require another 170,202. The original code and test semantics limit extrapolation from the completed pilots.

Six engine lifecycle handlers now share the journal transaction, lease acquisition and final compare-and-set. Rollback and enforcement mode also share the replay path for both current and legacy outcomes. Each command owns its admission, business writes, result and post-commit actions. A journal regression test exercises both commands through the public handler and checks that replay preserves the original journal and avoids duplicate writes. Paired public-handler runs also reproduced an existing ForceReconcile failure on the stock schema because migration 052 rejects the handler’s settlement source. Both versions roll back that transaction.

The final integrated run passed 641 engine unit tests, 8 command-journal tests and 186 of 216 integration cases. The original baseline passed 638 of 641 unit tests and 172 of 216 integration cases. All 30 remaining integration failures occurred on the baseline. The retained P083 gate passed, including migrations, engine, GraphQL, MCP and static contracts. The macOS fast gate passed 170 tests on the queue-fixture revision.

## P082, engine and DB follow-up

| Change | Revision | Physical lines | Removed | cloc code |
| --- | --- | ---: | ---: | ---: |
| Starting main | `998b290cc` | 663,697 | — | 590,703 |
| Generate P082 readback and repair its cancellation fixture | `c75984d85` | 660,291 | 3,406 | 587,285 |
| Share engine retry, closeout and backpressure setups | `d7f238c41` | 658,726 | 1,565 | 585,722 |
| Share DB scenario seeds and move work item tests out of the repository implementation | `3b9d0f3ff` | 657,665 | 1,061 | 584,642 |
| Share release leases and settlement transactions | `fc8e8908d` | 657,250 | 415 | 584,214 |
| Share SQLite row decoders and pool/transaction readers | `0ac4c3970` | 656,829 | 421 | 583,792 |
| Reuse ACP subprocess protocol fixtures in engine | `28b5b878f` | 656,573 | 256 | 583,569 |
| Generate 24 P080 negative rollout contracts | `f3b30cfdf` | 654,719 | 1,854 | 581,705 |
| Share P058 escalation scenario fixtures | `c88e58b50` | 653,818 | 901 | 580,812 |
| Consolidate DB metrics and isolate shared test state, including this audit | this revision | 653,647 | 171 | 580,635 |

P082 reconstructs the historical 215,618-byte JSON at its original path before both the canonical gate and the direct engine test read it. Delete the generated file and rerun the exact Cargo test to regenerate it even with a warm build. Its SHA-256 is `4d222c6271c7ecb683a858ff122b0baf2a3904db5a48efc51fb5c2860c3ce5c4`. To export it independently, run `python3 scripts/materialize-p082-fixture.py`. P080's equivalent command is `python3 scripts/materialize-p080-negative-fixtures.py`. Each of its 24 output files has an independent checksum from the original revision. The tracked input, generators and gate wiring count toward cloc. The original expanded files appear on first use.

The engine scenario refactors preserve 331 test selectors and 1,319 ordered assertion expressions in the first package, and another 91 selectors and 384 assertions in P058. The DB suite retains all 87 P082 cases. A paired SQLite comparison verified all columns in 44 representative setup inserts. Seven release scenarios compared persisted state and ordered events, including each adapter failure, a lost lease and transaction rollback. DB reader checks exercised invalid timestamps, uncommitted rows, rollback and both pagination modes. Two engine telemetry fixtures now supply valid required outputs and reach their original token and cost assertions.

The largest groups after cleanup are engine (168,495 physical lines), DB (102,075) and documentation (90,557). The engine executor entry still contained 20,693 lines and the orchestrator 16,503. A byte-exact pilot for the 4,692-line historical catalog saved 1,358 before build integration. Keeping the raw file preserves the archive and compile-time reader contract. The 102 non-Rust test-data files under engine and DB together occupy 2,861 lines. The 7,070 lines of versioned SQL migrations are checksum-bound. At the end of the round, 135 pool/transaction pairs shared 864 gross body lines at 75% similarity or above, when measured on the shorter body. Several similar-looking write paths require different transaction registration and error behavior.

An exact-clone scan across engine and DB on `c88e58b50` found 3,260 repeated production lines and 5,931 test lines in disjoint matches of at least 12 nonblank lines. The threshold of 24 reduced these to 548 and 1,764 respectively. These gross counts precede the cost of calling or parameterizing shared code. The largest engine and DB test family, P039, includes 233 cases across 15,220 cloc code lines. Each future consolidation needs an independent check of its input and outcome. The P080 manifest and narrow Git ignore rules occupy 49 additional physical lines outside the default cloc language set.

The P080 and P082 canonical gates passed on their respective fixture changes. P082 passed again on the final tree, as did all 641 engine library tests, 28 backpressure cases and 12 release cases. The full DB crate passed 870 tests after its scenario refactor. The final DB library passed 448 of 448, and the previously racy metrics group passed 40 of 40 stress runs after failing all 40 on the baseline. Final engine integration passed 189 of 216 with four test threads, compared with 186 of 216 on the starting revision with eight. The same 27 remaining cases failed in both runs. The cancellation, token-budget and cost-budget scenarios now pass. Numerical line coverage, provider tokens, latency and cost were not measured.
This round removed 10,050 physical lines. The overall reduction from 704,994 is 51,347 (7.28%). Reaching the 30% target of 493,495 requires another 160,152 lines.

## November 30 follow-up outside engine and DB

| Change | Revision | Physical lines | Net removed |
| --- | --- | ---: | ---: |
| Starting main | `d5a4f53e2` | 653,647 | — |
| Archive completed implementation handoffs | `047e8d27c` | 651,701 | 1,946 |
| Share GraphQL test setup | `e72e2e367` | 650,865 | 836 |
| Share Swift GraphQL selections and synthesize model initializers | `4e4bda870` | 649,758 | 1,107 |
| Use one portable implementation audit skill | `72c33bc9e` | 648,712 | 1,046 |
| Share MCP fixtures and update report assertions to the public envelope | `5d5da3428` | 648,120 | 592 |
| Share 19 MCP recovery readback scenarios' setup | `79ff5f971` | 647,862 | 258 |
| Retire unreferenced Swift in-memory store, coordinator and placeholder | `41ef442bf` | 647,475 | 387 |
| Share domain readback rules across GraphQL and MCP | `04e5f51ae` | 647,393 | 82 |
| Reuse ACP Xcode bridge pool fixtures | `c5052abb9` | 646,979 | 414 |
| Share Swift timeline, inventory and diagnostics fixtures, including this audit | this revision | 646,615 | 364 |

The Swift client sends byte-identical text for all 17 GraphQL documents. Its local catalog and workflow validators serve the Definitions tab's file pickers. Twelve MCP report tests now reach their original field assertions through the documented `reports` member. The steward test claims the queued item once SQLite makes it eligible. The two versions of the Xcode MCP raw capture total 8,437 lines and differ on four lines. The archive, CLI and compile-time reader require the raw files and both digests. Seven historical documents are available at immutable Git links in the docs index. The standalone audit skill lives in `examples/skills`; exporting the `.agent` alias alone requires its target.

Outside engine and DB on the starting revision, a scan found 11,614 repeated nonblank Rust lines, 839 Swift, 1,240 Markdown, 9,091 JSON/YAML and 517 shell/Python in matching runs of at least 12 lines. A match must contain at least four lines longer than eight characters. Extending the threshold to 24 lines yielded 3,788, 234, 769, 7,068 and 341 respectively. The counts include contractual fixtures and independent assertions, and exclude semantic duplicates written differently.

The 19 P082 MCP scenarios retained 75 assertions. The ACP fixture proof expanded all 14 modified scenarios back to the original tokens, including 119 assertions. In three Swift suites, 98 test declarations, 431 checks and all fields of 106 timeline records were compared. The P031 inventory still emits the same 33 diagnostic lines as the starting revision. Line coverage percentage, provider tokens, cost and latency were not measured.

## Engine, DB and reference architecture, November 30 to December 2

| Published step | Revision | Physical lines | Net removed |
| --- | --- | ---: | ---: |
| Starting main | `9ef75093f` | 646,615 | — |
| Replace the obsolete Swift execution and storage references with links to the implemented owners | `1fec50379` | 645,035 | 1,580 |
| Consolidate the gate index and archive the superseded May roadmap | `2df2681c9` | 643,987 | 1,048 |
| Share integration scenario setup, commands, readback and YAML | `82b524342` | 642,797 | 1,190 |
| Share DB query shapes, write bindings, row decoding and fixture records | `20509fc48` | 641,729 | 1,068 |
| Share engine continuation and replay handling, session fixtures and verified retry setup, including this report | `bbd86eadd` | 640,638 | 1,091 |

The seven rewritten references occupied 113,675 UTF-8 bytes before the change and 55,884 after it. Their historical descriptions are linked at an immutable revision. The link check covered incoming fragments as well as outgoing paths. The Swift fast gate passed 170 tests. The consolidated gate index retained 158 literal expectations from the gate scripts. The P083 evidence check still resolves 120 paths.

The engine integration refactor kept 216 test names, 1,118 assertion and panic sites, six byte-identical YAML inputs and the original sequence of command and database operations. On both the starting and refactored trees, 189 cases passed and the same 27 failed with matching normalized diagnostics. A subsequent fixture correction restores the complete frozen snapshot and hashes for two legacy review branches. Successful retry fixtures now record the execution, its valid outputs and their owning work-item claim. The final integration run passed 194 of 216. The 22 remaining cases also failed on the starting revision. The daemon library passed all 136 tests serially after one parallel test encountered a busy SQLite snapshot.

Nine DB projections now share column lists, four writes share binds across eight existing call paths, and five direct row decoders derive their field mapping. Transaction ownership, write registration, error handling and metrics stay with each caller. Checks compared 35 expanded SELECTs, 60 bindings, 68 expanded fixture structures, 21 SQLite rows and 364 row-decoding cases covering nulls and type errors. The full DB crate passed 870 tests across its library and integration targets.

The continuation worker shares identity, evidence envelopes and reservation order across live reuse and session resurrection. Comparison covered 47 receipt fields, seven envelopes and 71 ordered operations. Six idempotent commands share the path for replaying a journaled outcome. Across 198 real SQLite scenarios the public results and recorded effects matched the old implementation, including the distinct shutdown conflict messages. Positive lease wait times were normalized because the clock was live.

LLVM coverage was collected with the same 641 engine and 448 DB library tests on both revisions. For engine production code, 24,008 of 59,494 lines (40.35%) became 24,008 of 58,775 (40.85%). For DB, 13,024 of 38,350 (33.96%) became 12,970 of 37,870 (34.25%). All 12,943 previously executed DB lines that map directly between revisions still ran. The 54-line net drop in covered DB lines comes from consolidated scheduler and output-repair code. The additional eight journal tests and seven daemon continuation tests passed on each revision. The daemon suite executed all six new continuation helpers.

In the final tree, cloc measured 166,189 physical lines in engine, 101,007 in DB and 86,030 in documentation. A scan across 483 Rust files found 73 engine/DB function names that occur only once in Rust source, spanning about 1,153 lines. They include test entry points and public or schema-related APIs. At the intermediate DB step, exact whole-file duplicates across the measured tree accounted for 887 lines when counted once per redundant copy. The P039 cross-file scan covered 16,092 nonblank engine/DB lines and found at most 104 lines in matching blocks of eight or more in a single file pair. These scans measure specific kinds of duplication and do not bound the savings possible from a new architecture.

Moving the P086 worker alone would lower the size of `executor.rs` while keeping repository cloc essentially flat. Eight of its functions, 2,168 cloc code lines, are located using the canonical gate or five archived file/symbol references. Their present location preserves those consumers. The original repository target is 493,495 lines. The cumulative reduction is 64,356 (9.13%). Another 147,143 lines would meet the target.

## December 2 follow-up

| Change | Revision | Physical lines | Net removed |
| --- | --- | ---: | ---: |
| Archive seven historical P039 and P095 proof records | `26400b493` | 639,349 | 1,289 |
| Supply complete frozen inputs and wait for eligible work in engine tests | `2708074a0` | 639,345 | 4 |
| Use one reference index and correct the repository entry point, including this update | `6564f4825` | 639,058 | 287 |
| Retain findings and holds from six superseded reviews and audits | `c1df18969` | 637,928 | 1,130 |
| Share artifact-discovery and validation inputs in executor tests | `8cd2f24c6` | 637,560 | 368 |
| Share the persisted recovery scenario and DB probes in the P082 matrix, including this update | this revision | 637,232 | 328 |

Each historical record keeps its verdict, open conditions and a link to the original at a pinned Git revision. All seven original files were recovered byte-for-byte and checked against SHA-256. A fresh archive of the current revision contains the summaries. The full integration target passed 198 of 216, up from 189 on the initial main. Every remaining failure also occurred on the initial main.

The two entry-point READMEs fell from 41,535 to 14,121 UTF-8 bytes. All 58 previous reference destinations remain reachable. The Swift fast gate passed all 170 tests. Provider input tokens, latency and cost were not measured in this round.

Across 193 orchestrator, rollout-preflight and Xcode unit tests (12,040 physical lines), blocks of 16 or more substantive lines yielded 856 repeated lines after normalizing literals. The gate runner had 116 exact repeated lines at the same threshold when compared with itself and 23 supporting scripts. Fourteen byte-reproducible P041 artifacts (1,041 lines) serve as historical evidence, including a report read directly by Cargo tests.

The six P044, P045, P076 and P096 review summaries retain the original sources at a pinned revision, including the outstanding release holds. P044 and P045 still have active draft specifications. Their discovery paths, artifact types and reviewer IDs matched before and after the edit, and all five audit-plugin tests passed.

In executor tests, expanding the 129 fixture calls reproduced the bodies of all 198 affected tests, including their 764 assertion and panic sites. The engine library passed all 641 tests. A repeat LLVM profile after the fixture change covered the same 24,008 of 58,775 production lines, with zero changes in which lines were exercised. The additional P075 static registry check failed on the same 18 unregistered write-operation names on both revisions.

All 87 DB recovery tests passed and kept their original names, the same 335 ordered assertion and pattern checks, and all 188 distinct expectation messages. SQLite traces from 58 fresh databases matched across 1,178 statements, including bound values and statement order. The comparison normalized generated UUIDs and clocks while preserving identity links and time offsets.

Final cloc in this round measured 165,817 physical lines in engine, 100,668 in DB and 83,586 in documentation. Of those, at least 85,742 engine and 40,412 DB lines are in test code or test fixtures, including inline test modules. The largest production source files are `engine/src/executor.rs` (20,245) and `engine/src/orchestrator.rs` (16,503). The cumulative reduction from 704,994 is 67,762 (9.61%). Another 143,737 lines would reach 493,495.

## Executor, orchestrator and queue scenarios

| Step | Revision | Repository physical lines | Removed |
| --- | --- | ---: | ---: |
| Share phase dispatch, retry authority, approval handling and workflow fixtures | `efa388077` | 636,300 | 932 |
| Consolidate output repair, stale-mediation handling and repair prompts in the executor | `349faebe6` | 635,690 | 610 |
| Share queue, session, approval and recovery scenario setup, including this report | this revision | 634,682 | 1,008 |

Starting at `5231728b9` (637,232 lines), 55 orchestration scenarios reproduced all 6,593 ordered SQLite operations and event publications after normalizing clocks and generated identifiers. Checks compared 139 payload fields, 50,000 scheduling choices and 240 repair prompts. The extracted repair owner reproduced 128 admission and 12 terminal settlement cases. A new SQLite regression covers active, superseded, missing and unreadable mediation records. The engine unit suite went from 641 to 642 passing tests. Production unit coverage went from 24,008/58,775 to 23,937/57,859 mapped lines. Every previously executed line matched to an unchanged line in the same function was still exercised at both production steps.

The queue and retry fixtures preserve all 119 P058/P061 test names and 587 assertion and panic expressions. The session and transition fixtures reproduce six Python provider scripts and three generated workflow YAML inputs byte-for-byte. Release tests now inspect the queued task name and exercise a duplicate advance. A retry scenario tests recovery both with and without a source claim for a completed execution. The integration suite passed 202 of 216, up from 198 of 216 on the starting tree. Fourteen earlier failures remain. Integration coverage in the fixture step retained all 23,219 previously hit production lines and exercised 90 additional lines. The P075, P078 and P087 source gates already had failures at the starting revision.

Reading both requested Rust source files together with the extracted repair module requires 1,453,920 UTF-8 bytes, down from 1,615,235. This byte count measures source size. The cumulative reduction from 704,994 is 70,312 (9.97%). Another 141,187 physical lines would reach 493,495.

The executor and orchestrator module trees occupy 47,625 physical lines including inline tests, child modules and fixture helpers. A scan for shared GraphQL/MCP setup across eight-line substantive blocks in their Rust src directories found 1,544 gross repeated physical lines with literals preserved, or 333 after excluding test-only code. This count precedes the cost of extracting shared code.

## Boundary, SQLite and domain cleanup, December 3

| Change | Commit | Physical lines | Lines removed |
| --- | --- | ---: | ---: |
| Starting main | `d27fb8f9e` | 634,682 | — |
| Share boundary fixtures for validation, rollout, workflow conflicts and parity | `8c9c28572` | 633,465 | 1,217 |
| Share test-only SQLite execution and scalar reads across four crates | `7f5e64724` | 632,380 | 1,085 |
| Share operator, session and recovery request scenarios | `dc6eac303` | 631,281 | 1,099 |
| Archive 16 September reports, including this audit | `d701fe27d` | 629,277 | 2,004 |
| Share carry-forward repository and reservation setup | `21c620cbe` | 628,823 | 454 |
| Declare domain variants and their wire spellings together, including this audit | this revision | 627,821 | 1,002 |

Both boundary suites passed all 779 tests with one ignored doctest. The fixture changes preserved all 3,135 ordered test assertions and panic checks. A comparison of 13 executable scenarios matched 102 SQLite rows and 1,633 normalized values. The scenario builders preserve 173 GraphQL requests, 61 P080 payloads with their principals, and 72 session inserts. LLVM recorded the same 4,933 of 11,001 GraphQL production lines and 10,266 of 16,538 MCP production lines in the unit suites.

The SQL fixture crate is a development dependency. All 483 applications preserve query text, output type, executor and 606 ordered bind expressions. Across 43 affected engine and DB targets, 1,873 tests passed, one was ignored and the same 15 engine tests failed on the starting revision. LLVM unit coverage retained every previously executed production line in both engine (23,932 of 57,859) and DB (12,969 of 37,870).

The carry-forward fixtures preserve 1,306 assertion and panic expressions, five preview inputs, eight reservations and 24 ordered database writes. The P039 suites passed 78 DB and 154 engine tests. The one headless native-consent failure had the same expected and actual output at the original revision. The full workspace compiled with all targets.

For 79 domain enums and 417 variants, both implementations emitted identical bytes on 4,097 serialization, parsing and formatting cases. Rustdoc retained all 52 public methods of these enums. All 394 domain tests passed.

At `dc6eac303`, all 498 tracked Rust files have a static inclusion path from one of 138 Cargo targets across supported configurations. All 123 Swift files belong to Xcode targets. One 3,406-line headless example exposes a developer CLI and 37 named tests.

The September report index retains the original Git objects and SHA-256 digests. Both raw Xcode protocol captures remain directly readable. Across this round the repository shrank by 6,861 physical lines. The cumulative reduction from 704,994 is 77,173 (10.95%). Another 134,326 lines would reach 493,495.

## Xcode Headless I1 retirement, December 7

Starting at 627,821 physical lines, moving coverage to the runtime brought the tree to 628,419 (+598). Removing the example and its exclusive fixtures brought it to 624,914 (−3,505), including this entry. The net reduction was 2,907 lines. The [37-test migration record](https://github.com/lueurxax/chainworks-forge/blob/b07ff5317a3ae33683ba027d2f3a3cbe0a60c113/docs/evidence/xcode-headless-i1-test-migration.md) identifies the surviving checks and experiment-specific cases. Domain retains the original Apple capture.

## Rust command handling, SQLite repositories and fixtures, December 7

| Change | Physical lines | Net removed | Code lines |
| --- | ---: | ---: | ---: |
| Starting main at `a74a205` | 624,914 | — | 554,571 |
| Share DB fixtures and recovery assertions | 623,906 | 1,008 | 553,604 |
| Share engine journal and execution paths, SQLite queries and test records | 622,620 | 1,286 | 552,365 |

The DB fixture step retained all 254 tests across 12 targets. The engine step exercises redaction and preservation on all 31 command variants and injects SQLite failures to check journal and lease atomicity. The heartbeat readback queries returned identical rows in 400 before-and-after comparisons.

## Swift, API fixtures and historical evidence, December 7

| Change | Physical lines | Net removed | Code lines |
| --- | ---: | ---: | ---: |
| Starting main at `91fbc51` | 622,620 | — | 552,365 |
| Deduplicate the historical Xcode protocol capture and archive the retired Swift/Goose MVP plan | 617,767 | 4,853 | 547,654 |
| Remove unreachable Swift components and share GraphQL, MCP and ACP test records | 615,966 | 1,801 | 546,006 |

The capture materializer reconstructs all 220,366 historical bytes and verifies the source and destination SHA-256 values. Domain passed all 394 tests. The retired MVP plan remains available at its pinned revision. For API tests, reverse expansion preserves all fields of 60 records and all 2,220 ordered assertion and panic sites. Swift reachability checks found no constructors or call sites outside the removed components. The remaining GraphQL redaction DTOs decode the original wire fields. Their dedicated accessibility rendering is follow-up work.

## GraphQL schema and ACP transport, December 7

| Change | Physical lines | Net removed | Code lines |
| --- | ---: | ---: | ---: |
| Starting main at `f7b4e60` | 615,966 | — | 546,006 |
| Share approval resolution, lifecycle mappings, session guards and transport receipt construction | 615,558 | 408 | 545,616 |

GraphQL now has one approval-settlement path for its three resolver surfaces and one inventory for each of four lifecycle enums. ACP uses its existing wire permission-roundtrip type directly and shares receipt contexts, unsafe-repair settlement and prompt result types. Reverse expansion preserves the original ACP tokens, including 12 fixtures and 230 assertions. The GraphQL test module is byte-identical. An independent scan found roughly 980 gross repeated production lines across the two files before helper costs. Distinct authorization, audit, watchdog and subscription contracts account for the remaining branches, so this pass's net reduction falls below the requested thousand-line scale.

## Architectural duplication and historical migrations, December 7

| Change | Physical lines | Net removed | Code lines |
| --- | ---: | ---: | ---: |
| Starting main at `c727762` | 615,558 | — | 545,616 |
| Share immutable SQL fence and migration fragments through a Rust materializer | 614,545 | 1,013 | 544,472 |

The materializer reconstructs thirteen original migration paths and verifies their frozen SHA-384 SQLx checksums. All 102 migrations retain their original bytes. DB builds prepare the sources before SQLx embeds them, and the domain inventory test prepares its own raw SQL scan. Independent checks cover concurrent writers, unchanged mtimes, damaged outputs, corrupt sources and stale temporary files. An original-Git version-101 database upgrades to 102 with its historical data. Production builds use Rust and the existing SHA-2 dependency.

## One P041 control-file owner, December 7

| Change | Physical lines | Net removed | Code lines |
| --- | ---: | ---: | ---: |
| Replace the test-only Rust protocol mirror and repeated gate writers with the actual Python gate owner | 613,967 | 578 | 544,102 |

The original ten Cargo selectors retain independent literal expectations through a test-only bridge, with a new native-owner regression. Typed Rust marker readback and WAL checkpoint behavior remain unchanged. The gate now records its long-lived Bash owner and reads Darwin's actual process-birth structure. Signal, timeout, descendant-drain, boundary and durability checks cover the real gate. All 643 engine unit tests, managed workspace all-targets checks and guardrails pass. P041 integration retains the same 18 passing tests and three existing replay failures before and after this change; their missing pinned policy and later fixture/runtime-authority drift are separate from the control-file refactor.

## Warm-cache migration materialization, December 7

| Change | Physical lines | Net removed | Code lines |
| --- | ---: | ---: | ---: |
| Resolve the current Cargo package at build-script and CLI execution time, with relocation regressions | 614,057 | -90 | 544,180 |

A reused compiled build script retained its original checkout path and could omit thirteen SQL files from a new checkout. Both entrypoints now use Cargo's runtime package directory; standalone CLI use retains its previous fallback. Two regressions execute the same compiled entrypoint in two separate package roots and verify every pinned SHA-384. Both fail against their original entrypoint. A real warm-cache checkout also recovered all thirteen files without compiler-cache bypasses. This corrective step increases the measured source size.

## Retire the unused plan-evidence producer, December 7

| Change | Physical lines | Net removed | Code lines |
| --- | ---: | ---: | ---: |
| Remove the retired Junie plan pipeline and enforce retirement at ACP start/reuse | 612,574 | 1,483 | 543,020 |

The collector's private content redactor, path helpers, protected directory creator and DB updater had no remaining consumers. Historical domain, DB, GraphQL, MCP and Swift readers consume stored evidence without these functions. Live transport/prompt sanitizers and every P090 classifier remain unchanged. The ACP guard prevents registered retired adapters or mismatched reuse from reviving the deleted producer; active and custom fixture adapters still work. Thirty-one tests exclusively covering the retired producer were removed; 186 retained executor unit bodies are byte-identical. All 612 engine unit tests pass; ACP passes 262 unit tests in serial and all integration targets; one manual latency case remains ignored. The parallel ACP unit run exposed an existing shared-environment race. Compatibility tests cover stored plan metadata and an actual queued Junie startup-error receipt with fixture identity and complete DB/file readback; the old directory symlink check now protects the live output writer.

## Frozen reviewer retry scenarios, December 7

| Change | Physical lines | Net removed | Code lines |
| --- | ---: | ---: | ---: |
| Share one frozen reviewer retry fixture across existing orchestrator scenarios | 612,254 | 320 | 542,705 |

The fixture owns linked run/stage/failed-invoke/escalation records and the frozen snapshot quartet. Seven before-action DB witnesses covering 58 rows remain equivalent after UUID/clock normalization; each raw snapshot hash quartet is valid. Budget-case JSON formatting and hashes change, while parsed fields and identity links stay the same. All 82 original selectors and 320 ordered assertions/panic sites remain unchanged, with four worktree tests unchanged separately. The full 86-test orchestrator scope passes before and after the fixture refactor.
