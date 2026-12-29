# P117 acceptance drivers

`p117_acceptance.py` and its neighbours in `scripts/` import these modules. They came from the retired `docs/evidence` folders and keep the same relative layout.

- `history/` replays the archived P070 and P106 runs in file mode and API mode. It also holds the few records the checks compare against: retained scopes, archive digests and one verified clean replay.
- `study/` is the blind editor study; `p117_study.py` runs it.
- `postgres_costs.py` measures WAL, checkpoints and vacuum in the load windows.
- `observer_probe.c` is the process the file observer is calibrated against.
- `default-api/` runs the shipped preset on the same archives. `load/summary.json` holds the file-mode latency ceilings.

The ACP peer and the source fixture are shared with the review storage gate and live in `scripts/review_storage_pg/`. Archived runs still name their rollout fixtures by the old evidence path; `p117_evidence.rollout_fixture` finds the current file.
