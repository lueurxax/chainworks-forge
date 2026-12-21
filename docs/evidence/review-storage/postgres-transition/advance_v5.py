"""Diagnostic occupancy of the eight AdvanceRun slots in a retained v5 or v6 trial."""
from collections import Counter, defaultdict
from pathlib import Path
import json
import re
import sys

from readback_v5 import digest, read, report as numeric_report, verify

PHASES = ("claim_returned", "process_started", "process_returned",
          "children_drained", "attempt_settled")
STATES = ("dispatch", "processing", "draining_children", "settlement")


def commands(window):
    """Union of request intervals ending at the later of effect observation and reply."""
    effects = {e["request_id"]: e["observed_monotonic_ns"] for e in window["effects"]}
    zero = round(window["effect_clock_zero"] * 1_000_000)
    intervals = []
    for command in sorted(window["commands"], key=lambda c: c["send_ms"]):
        start = zero + round(command["send_ms"] * 1000)
        end = max(start + round(command["latency_ms"] * 1000),
                  round(effects[command["request_id"]] / 1000))
        verify(start < end, "nonpositive command clock")
        if intervals and intervals[-1][1] >= start:
            intervals[-1][1] = max(intervals[-1][1], end)
        else:
            intervals.append([start, end])
    return intervals


def inspect(folder):
    window = read(folder / "window.json")
    log = folder / "daemon.log"
    verify(digest(log) == window["runtime_events"]["daemon_sha256"], "changed daemon log")
    events, origins, enqueued = defaultdict(dict), {}, {}
    process = 0
    outcomes = Counter()
    for line in log.read_bytes().splitlines():
        if b"P042 paths resolved" in line:
            process += 1
        if b"advance_event" not in line:
            continue
        row = re.sub(rb"\x1b\[[0-9;]*m", b"", line).decode()
        _, _, data = row.partition("advance_event=")
        name = data.split()[0].strip('"')
        fields = dict(re.findall(r'(\w+)="?([\w.-]+)', data))
        claim = (process, fields["run_id"], fields["work_item_id_hash"])
        if name == "enqueue_committed":
            verify(claim not in enqueued, "ambiguous enqueue origin")
            enqueued[claim] = fields["origin"]
            continue
        key = (*claim, int(fields["work_item_attempt"]))
        verify(process and fields["event_version"] == "1" and name in PHASES and name not in events[key],
               "ambiguous worker record")
        events[key][name] = int(fields["event_mono_us"])
        if name == "process_started":
            if "item_id=advance-after-invoke:" in row:
                origins[key] = "after_invoke"
            elif "item_id=advance-after-start:" in row:
                origins[key] = "after_start"
            else:
                origins[key] = enqueued.get(claim, "unclassified")
        if name == "attempt_settled":
            outcomes[fields["outcome"]] += 1
    verify(process == sum(l[0] == "daemon" for l in window["launches"]) and events,
           "missing daemon lifetime")
    # Integrate each half-open interval once. Do not mix service restarts.
    timeline = defaultdict(list)
    for key, times in events.items():
        stamps = [times[n] for n in PHASES]
        verify(stamps == sorted(stamps), "regressed attempt clock")
        timeline[key[0]].extend((stamp, i, key) for i, stamp in enumerate(stamps))
    requests = commands(window)
    spans, phases, roles = Counter(), Counter(), Counter()
    during, causes = Counter(), Counter()
    peak = 0
    for changes in timeline.values():
        active = {}
        last = None
        for stamp, step, key in sorted(changes):
            if last is not None and stamp > last:
                peak = max(peak, len(active))
                verify(peak <= 8, "too many AdvanceRun owners")
                if len(active) == 8:
                    spans["full"] += stamp - last
                    overlap = sum(max(0, min(stamp, r) - max(last, l)) for l, r in requests)
                    spans["full_with_commands"] += overlap
                    for owner, phase in active.items():
                        phases[STATES[phase]] += stamp - last
                        roles[origins[owner]] += stamp - last
                        if overlap:
                            during[STATES[phase]] += overlap
                            causes[origins[owner]] += overlap
            verify(active.get(key, -1) == step - 1, "attempt phase mismatch")
            if step == len(STATES):
                del active[key]
            else:
                active[key] = step
            last = stamp
        verify(not active, "unsettled claim")
    verify(sum(roles.values()) == sum(phases.values()) == 8 * spans["full"], "unaccounted occupancy")
    verify(sum(during.values()) == sum(causes.values()) == 8 * spans["full_with_commands"],
           "unaccounted command overlap")
    return dict(commands_worker_us_by_phase=during, commands_worker_us_by_origin=causes,
                claims=len(events), peak=peak, outcomes=outcomes,
                commands_us=sum(r-l for l, r in requests), full_us=spans["full"],
                full_with_commands_us=spans["full_with_commands"],
                worker_us_by_phase=phases, worker_us_by_origin=roles)


def report(gate):
    baseline = numeric_report(gate, Path(__file__).with_name("postgresql-reference-v1.json"))
    windows = {key: inspect(gate / "load" / key) for key in baseline["windows"]}
    totals = {}
    for tier in ("10", "1"):
        rows = [v for k, v in windows.items() if k.startswith(tier + "-")]
        total = {field: sum(row[field] for row in rows)
                 for field in ("claims", "full_us", "commands_us", "full_with_commands_us")}
        for field in ("worker_us_by_phase", "worker_us_by_origin", "outcomes",
                      "commands_worker_us_by_phase", "commands_worker_us_by_origin"):
            total[field] = sum((row[field] for row in rows), Counter())
        totals[tier] = dict(total, peak=max(row["peak"] for row in rows))
    return dict(diagnostic_only=True, trial=baseline["trial"], receipt_sha256=baseline["receipt_sha256"],
                scope="All daemon claims including setup and drain", totals=totals, windows=windows)


if __name__ == "__main__":
    print(json.dumps(report(Path(sys.argv[1])), indent=2, sort_keys=True))
