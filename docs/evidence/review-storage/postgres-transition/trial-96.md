# Trial 96 · PostgreSQL v6 · stopped before the first complete window

On 21 December 2026 the merge was requested during the isolated trial.
The previous checkout and the integration with main have different sources.
The gate supervisor received SIGTERM before the first window completed.
It verified cleanup of registered sessions and observed descendants. Final
load ownership readback reported a mismatch after interruption. The process
exited 1. No latency comparison or new reference follows from this trial.

| Recorded field | Value |
| --- | --- |
| Source SHA-256 | `0827874059610c235b759ecae70e7f69dc01cd25284da9dbbd41e981a2261be8` |
| Original receipt SHA-256 | `9da6f5bb967b0f4e464d03e561f47b5b1465f8ae70131634037aa27045b17c5a` |
| Rust test executions | 875 passed, 0 failed |
| Behavior, installation, normalization, recovery | `pass` |
| Load | `fail` · 0 of 20 complete windows |
| Production eligible | `false` |

The original receipt and raw logs stay in the local trial directory.
The production hold still applies to the merged sources.
