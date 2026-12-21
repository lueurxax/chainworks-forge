"""Reproduce the numeric PG reference offline, without building any old executable.

Usage: python3 -B postgresql_reference.py path/to/gate-76
The active gate consumes only the pinned JSON. This utility grants no admission.
"""
from bisect import bisect_right
from collections import Counter
import hashlib
import json
from pathlib import Path
import sys


def require(test, message):
    if not test:
        raise ValueError(message)


def read(path, expected=None):
    raw = path.read_bytes()
    if expected is not None:
        require(hashlib.sha256(raw).hexdigest() == expected, str(path))
    return json.loads(raw)


def quantile(values, q):
    return sorted(values)[(q * len(values) + 99) // 100 - 1]


def limits(windows, q):
    """Exact block bootstrap. Draw N whole windows with replacement.

    For a cutoff x, the kth order statistic is <= x iff at most (size-k)
    samples exceed x. Count admissible sequences using integer convolution.
    """
    blocks = [sorted(w) for w in windows]
    n = len(blocks)
    require(n and blocks[0] and len(set(map(len, blocks))) == 1, "unequal blocks")
    data = sorted(x for block in blocks for x in block)
    reference = quantile(data, q)
    cap = len(data) - (q * len(data) + 99) // 100
    mass = Counter()
    previous = 0
    for x in sorted(set(data)):
        counts = Counter(len(b) - bisect_right(b, x) for b in blocks)
        if min(counts) * n > cap:
            continue
        ways = {0: 1}
        for _ in range(n):
            new = Counter()
            for left, multiplicity in ways.items():
                for right, frequency in counts.items():
                    if left + right <= cap:
                        new[left + right] += multiplicity * frequency
            ways = new
        cumulative = sum(ways.values())
        mass[abs(x - reference)] += cumulative - previous
        previous = cumulative
    require(previous == n**n, "incomplete distribution")
    total = 0
    for spread, frequency in sorted(mass.items()):
        total += frequency
        if total * 100 >= 95 * n**n:
            return dict(reference_ms=reference, spread_ms=spread, limit_ms=reference + spread)
    raise ValueError("unreachable rank")


def extract(root):
    receipt = read(root / "receipt.json", "db3c8179b2fc20227abe36be9a701e159402a706b447fc889264e9eb47f757fc")
    require(receipt["revision"] == "review-storage-postgresql-only-v3" and
            receipt["production_eligible"] is False and receipt["load"] == "fail",
            "expected original historical HOLD")
    trial = read(root / "trial.json", receipt["registration_sha256"])
    replay = read(root / "matrix-replay.json", receipt["matrices_sha256"])
    load = root / "load"
    report = read(load / "comparison.json", replay["qualification_sha256"])
    registration = read(load / "registration.json", report["registration_sha256"])
    require(registration["trial_sha256"] == receipt["registration_sha256"] and
            trial["binary_sha256"] == receipt["binary_sha256"] == registration["binary_sha256"],
            "registration mismatch")
    pg = {w["directory"]: w for w in report["windows"] if w["backend"] == "postgresql_v1"}
    require(set(pg) == {f"{t}-{i}-P" for t in (1, 10) for i in range(1, 11)}, "PG windows")
    metrics, bodies, search, publications = {}, {}, {}, {}
    seen = set()
    for tier in (10, 1):
        blocks = {(kind, end): [] for kind in ("retry", "approve") for end in ("effect", "response")}
        searches, pubs, hashes = [], [], set()
        for i in range(1, 11):
            name = f"{tier}-{i}-P"
            row = pg[name]
            stamp = read(load / name / "collection.json", row["collection_sha256"])
            w = read(load / name / "window.json", row["window_sha256"])
            require(stamp["name"] == name and stamp["binary_sha256"] == trial["binary_sha256"]
                    and stamp["window_sha256"] == row["window_sha256"]
                    and stamp["registration_sha256"] == report["registration_sha256"]
                    and w["concurrency"] == tier and w["active_acp"] == tier * 2
                    and w["backend"] == "postgresql_v1" and not w["errors"]
                    and len(w["accepted"]) == 40 * tier and w["effect_poll_seconds"] == .025, name)
            hashes.add(row["bodies_sha256"])
            pub = quantile([r["fresh_publication_ms"] for r in w["accepted"]], 95)
            require(pub == row["fresh_publication_p95_ms"], "publication")
            pubs.append(pub)
            searches.extend(s["elapsed_ms"] for s in w["review_observations"]["search"])
            effects = {s["request_id"]: s for s in w["effects"]}
            require(len(w["commands"]) == len(effects) == len(w["effects"]) == 40, name)
            sample = {key: [] for key in blocks}
            for c in w["commands"]:
                key = c["request_id"]
                e = effects[key]
                require(key not in seen and c["accepted"] and e["verified"]
                        and c["kind"] == e["command"] and all(c[k] == e[k] for k in
                            ("run_id", "journal_id", "original_stage_execution_id")), name)
                seen.add(key)
                delay = (e["observed_monotonic_ns"] / 1e9 - w["effect_clock_zero"]) * 1000 - c["send_ms"]
                sample[c["kind"], "effect"].append(delay)
                sample[c["kind"], "response"].append(c["latency_ms"])
            for key, values in sample.items():
                require(len(values) == 20 and min(values) >= 0, name)
                blocks[key].append(values)
        require(len(hashes) == 1, "changed workload")
        bodies[tier] = hashes.pop()
        publications[tier] = max(pubs)
        search[tier] = dict(count=len(searches), p95_ms=quantile(searches, 95))
        for (command, end), windows in blocks.items():
            for q in (95, 99):
                key = f"{tier}:{command}:{end}:p{q}"
                result = limits(windows, q)
                require(result["reference_ms"] == report["metrics"][key]["right_ms"], key)
                metrics[key] = dict(**result, required=end == "effect")
    return dict(schema_version="postgresql_reference_v1", backend="postgresql_v1",
                origin="gate-76/load/*-P", source_verdict="HOLD", numeric_reference_only=True,
                source_sha256=trial["source_sha256"], binary_sha256=trial["binary_sha256"],
                comparison_sha256=replay["qualification_sha256"], host=trial["host"],
                postgres_image=trial["image"], bodies_sha256=bodies,
                windows_per_profile=10, commands_per_kind_per_window=20, publication_waves=20,
                effect_poll_seconds=.025, spread="exact_window_bootstrap_p95_absolute_deviation",
                publication_p95_limit_ms=publications[10], publication_max_window_p95_ms=publications,
                search_diagnostic=search, metrics=metrics)


if __name__ == "__main__":
    print(json.dumps(extract(Path(sys.argv[1])), sort_keys=True, indent=2, allow_nan=False))
