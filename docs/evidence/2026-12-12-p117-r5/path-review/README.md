# Linux trace path review

This supplemental review covers the recorded synthetic replay in [tree-restart](../tree-restart/README.md). The broad [purposes](../tree-restart/purposes) preceded execution. The per-path rules were written after collection. This distinction matters for admission.

Run `python3 -B path_attribution.py ../tree-restart | cmp - inventory.json` in this directory. The checker verifies the exact set of 48 compressed streams against the uncompressed digests recorded in the original analysis. It resolves relative arguments against descriptor paths, includes failed operations, groups threads by the launched image and reports descriptor and path observations. One operation may reference multiple paths. A shared writable memory mapping counts as a potential write even when a page was never changed.

The [inventory](inventory.json) resolves 682 distinct path names in 35,892 recorded events. Fourteen paths have a potential writer and a reader in different processes. Six belong to the main database or search database, including WAL and shared memory. The other eight contain supplier code, private fixture configuration, workflow or catalog inputs written by the supervisor. Neither supplier wrote a regular file. The two private SQLite temporary objects had a single daemon thread, exclusive creation, immediate unlink and no observed reader. Empty run scaffolding directories existed.

The hashes detect changes to the saved captures. They cannot detect a syscall omitted before the original digests were calculated. This is path-level evidence, without inspection of byte transfers through shared mappings. The two-stage Linux workload lacks the stock Xcode and release stages. The full E1 criterion remains open.
