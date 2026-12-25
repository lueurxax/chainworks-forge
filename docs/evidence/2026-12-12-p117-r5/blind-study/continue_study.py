#!/usr/bin/env python3
"""Continue the registered study once, between complete case blocks."""
import argparse
import json
from pathlib import Path
import time

import study


def read(path):
    return json.loads(path.read_bytes(), object_pairs_hook=study.unique)


def checked_prefix(folder, schedule):
    rows = []
    for case, arm in schedule:
        path = folder / case / arm
        row = read(path / "result.json")
        study.require((row["case"], row["arm"]) == (case, arm), "unexpected saved run")
        study.require(row["measured"] and row["status"] in ("failed", "complete"), "unfinished run")
        if row["status"] == "complete":
            saved = read(path / "accepted.json")
            study.require(row["recovery"]["completed"] and
                          set(saved) == set(study.OUTPUTS) and
                          row["outputs"] == {k: study.digest(v) for k, v in saved.items()}, "saved bundle")
        else:
            study.require(row["reason"].startswith("Exhausted:") and len(row["calls"]) == 5,
                          "infrastructure failure")
        for idx, call in enumerate(row["calls"], 1):
            study.require(study.sha256(path / f"answer-{idx}.txt") == call["response"], "saved answer")
        rows.append(row)
    return rows


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument("archives", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    folder = args.out
    reg = read(folder / "registered.json")
    editor, cases = study.prepare(args.archives)
    schedule = [[case, arm] for i, case in enumerate(cases) for arm in study.ORDER[i]]
    study.require(not reg["smoke"] and reg["options"] == study.BUDGET and
                  reg["pin"] == study.PIN and reg["schedule"] == schedule and
                  reg["cases"] == {k: {n: v[n] for n in ("hashes", "required", "prior")}
                                   for k, v in cases.items()}, "registered inputs changed")
    files = [args.binary, study.HERE / "study.py", study.HERE / "supplier.py"]
    def verify():
        study.require({f.name: study.sha256(f) for f in files} == reg["files"], "source drift")

    verify()
    prefix = schedule[:8]
    rows = checked_prefix(folder, prefix)
    slot = folder.joinpath(*schedule[8])
    marker = slot / "RESERVATION.json"
    receipt = read(marker)
    journal = folder.parent / "pause-before-p106"
    study.require(list(slot.iterdir()) == [marker] and not journal.exists() and
                  receipt["reserved_before"] == schedule[8] and
                  receipt["registered_sha256"] == study.sha256(folder / "registered.json"),
                  "reservation changed")
    study.require(all(not folder.joinpath(*pair).exists() for pair in schedule[9:]) and
                  not (folder / "masked").exists() and not (folder / "summary.json").exists(),
                  "refuse to overwrite any run")
    identity = read(folder / "model.json")
    study.require(identity == dict(model_info_sha256=study.check_identity(),
                                   requested=study.DIGEST, tag=study.TARGET), "model drift")
    slot.rename(journal)
    study.save(journal / "continued.json", dict(
        utc=time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        prefix=[study.sha256(folder.joinpath(*pair) / "result.json") for pair in prefix],
        wrapper_sha256=study.sha256(Path(__file__))))
    for case, arm in schedule[8:]:
        verify()
        row = study.trial(folder, case, arm, args.binary, cases[case], editor, study.author)
        rows.append(row)
        if row.get("reason", "").startswith("ValueError: Ollama ") or row.get("failed_at") == "setup":
            break
    verify()
    study.require(checked_prefix(folder, prefix) == rows[:8], "changed prefix")
    study.blind(folder, rows, cases)
    report = study.summarize(rows, cases)
    study.save(folder / "summary.json", report)
    return 0 if report["qualified"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
