"""P115 v6. Every verdict can be recomputed from registered, ordered windows."""
from collections import defaultdict
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import runpy
import time
import uuid

REVISION = "review-storage-postgresql-only-v6"
DECLARATION = "d84fa8c76ba0472412cc066b4a50467febd31dcfce581d888d74f6a41087363a"
REFERENCE_SHA256 = "dc3e4e04a34d4627d8d905983190ae74030750a9cb188c413cc2cc8e57e6f267"
ROOT = Path(__file__).resolve().parents[1]
CONTRACT = ROOT / "control-plane/contracts/rollout/review-storage/rollout-contract.json"
TIERS = (10, 1)
REFERENCE = ROOT / "control-plane/crates/engine/src/review_storage_activation/postgresql-reference-v1.json"
COMMANDS = ("retry", "approve")
ENDPOINTS = ("response", "effect")
READER = runpy.run_path(str(ROOT / "scripts/review-storage-execution-readback.py"))
PIPELINE = runpy.run_path(str(ROOT / "scripts/review-storage-window.py"))
OBSERVER = runpy.run_path(str(ROOT / "scripts/review-storage-observation.py"))
HASH = re.compile(r"[a-f0-9]{64}")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(path):
    require(path.is_file() and not path.is_symlink() and path.resolve() == path, "unbound input " + path.name)
    h = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def read(path):
    def unique(pairs):
        row = dict(pairs)
        require(len(row) == len(pairs), "duplicate evidence key")
        return row
    require(not path.is_symlink() and path.resolve() == path, "invalid evidence path")
    return json.loads(path.read_bytes(), object_pairs_hook=unique)


def seal(path, value):
    with path.open("x", encoding="utf-8") as file:
        json.dump(value, file, ensure_ascii=False, allow_nan=False, sort_keys=True, indent=2)
        file.write("\n")
        file.flush()
        os.fsync(file.fileno())
    return digest(path)


def registered_peer(directory, trial):
    peer = directory / "load-peer"
    require(digest(peer) == trial["peer_sha256"], "changed workload peer")
    return peer


def reference():
    require(digest(REFERENCE) == REFERENCE_SHA256, "changed PostgreSQL reference")
    ref = read(REFERENCE)
    require(ref["schema_version"] == "postgresql_reference_v1"
            and ref["backend"] == "postgresql_v1" and ref["numeric_reference_only"] is True
            and ref["publication_p95_limit_ms"] == 439
            and ref["commands_per_kind_per_window"] == ref["publication_waves"] == 20
            and ref["effect_poll_seconds"] == .025 and ref["windows_per_profile"] == 10
            and set(ref["metrics"]) == set(metric_keys()), "invalid PostgreSQL reference")
    return ref


def register(directory, receipt, native_seed):
    ref = reference()
    require(host() == ref["host"] and read(directory/"build-receipt.json")["postgres_image"]
            == ref["postgres_image"], "different host or database image")
    receipt["reference_sha256"] = REFERENCE_SHA256
    require(digest(CONTRACT) == DECLARATION, "unregistered rollout declaration")
    registration = {
        "revision": REVISION, "declaration_sha256": DECLARATION,
        "source_sha256": receipt["source_sha256"], "binary_sha256": receipt["binary_sha256"],
        "trial": uuid.uuid4().hex, "registered_ns": time.monotonic_ns(),
        "peer_sha256": digest(directory/"load-peer"),
        "host": host(), "budgets": receipt["budgets"],
        "reference_sha256": REFERENCE_SHA256,
        "image": read(directory / "build-receipt.json")["postgres_image"],
        "seeds": {"P":digest(native_seed / "manifest.json")},
        "profile": profile(),
    }
    receipt["registration_sha256"] = seal(directory / "trial.json", registration)


def host():
    return dict(sysname=platform.system(), release=platform.release(), machine=platform.machine(),
                python=platform.python_version(), cpus=os.cpu_count(),
                clock=time.get_clock_info("monotonic").implementation,
                host_sha256=hashlib.sha256(platform.node().encode()).hexdigest())


def schedule(lane="load"):
    require(lane == "load", "unknown PostgreSQL series")
    return [f"{tier}-{window}-P" for tier in TIERS for window in range(1,11)]


def profile():
    return {"tiers": list(TIERS), "commands_per_kind": 20, "publication_waves": 20,
            "postgresql_isolation": "fresh_initdb_per_window",
            "server_schedule": "before_initdb_wait_while_1m_load_at_or_above_logical_cpus",
            "acp_per_run": 2, "transport": "versioned_api", "peer": "confined_native_load_peer_v1", "poll_seconds": 0.025,
            "command_schedule": "approve then retry, start 1000 ms, spacing 120 ms",
            "response": "client send to verified RPC return",
            "effect": "client send to first successful committed owner observation including polling",
            "publication": "handler arrival to post-commit receipt readiness",
            "resources": "host ps daemon tree every 0.5 s",
            "max_active_workloads": 1, "max_concurrent_observers": PIPELINE["CAPACITY"],
            "required_endpoint": "effect", "absolute_latency_arm": "P",
            "windows_per_profile": 10, "schedule": schedule(), "quantile_ranks": [190, 198],
            "reference_sha256": REFERENCE_SHA256, "publication_p95_limit_ms": 439}


def metric_keys():
    for tier in TIERS:
        for command in COMMANDS:
            for endpoint in ENDPOINTS:
                for q in (95, 99):
                    yield f"{tier}:{command}:{endpoint}:p{q}"


def quantile(values, q):
    require(values and all(type(value) in (float, int) and math.isfinite(value) and value >= 0
                           for value in values), "invalid observation")
    return sorted(values)[(len(values) * q + 99) // 100 - 1]


def distribution(values):
    return {"count": len(values), **{f"p{q}_ms": quantile(values, q) for q in (50, 95, 99)},
            "max_ms": max(values)}


def calculate(windows):
    require(set(windows) == set(schedule()), "incomplete or unexpected PostgreSQL windows")
    limits = reference()["metrics"]
    results, failed = {}, []
    for key in metric_keys():
        tier, kind, endpoint, rank = key.split(":")
        rows = [windows[f"{tier}-{n}-P"][kind] for n in range(1,11)]
        require(all(len(w) == 20 for w in rows), "incomplete PostgreSQL endpoint")
        value = quantile([r[endpoint + "_latency_ms"] for w in rows for r in w], int(rank[1:]))
        control = limits[key]
        required = endpoint == "effect"
        require(control["required"] is required, "changed metric role")
        results[key] = dict(**control, candidate_ms=value, count=200,
                            difference_ms=value-control["reference_ms"], within=value <= control["limit_ms"])
        if required and value > control["limit_ms"]:
            failed.append(key)
    return results, failed


def reply_diagnostics(metrics):
    return [key for key, row in metrics.items() if ":response:" in key and not row["within"]]


def classify_window(summary, failures):
    blocking = list(failures)
    for kind in COMMANDS:
        if summary["operator"][kind]["response"]["p95_ms"] >= 2000:
            blocking.append(kind+":response_exceeds_2s")
    if summary["concurrency"] == 10 and summary["fresh_publication_p95_ms"] >= reference()["publication_p95_limit_ms"]:
        blocking.append("fresh_publication_p95_regressed")
    return blocking


def operator_intervals(folder, window):
    """Use one host clock. A duration is attributed only once, including reply transport."""
    patterns = {
        "operator HTTP intervals": ("ingress_us", "handler_us", "auth_start_us", "auth_end_us",
                                    "dispatch_us", "reply_ready_us"),
        "operator command preparation": ("engine_start_us", "journal_ready_us"),
        "PostgreSQL command executing": ("queued_mono_us", "progress_ready_us", "event_mono_us"),
        "PostgreSQL command locked": ("ordering_started_us", "event_mono_us"),
        "operator PostgreSQL COMMIT": ("commit_start_us", "commit_end_us"),
        "PostgreSQL command committed": ("event_mono_us",),
    }
    events = defaultdict(dict)
    ansi = re.compile(rb"\x1b\[[0-9;]*m")
    with (folder / "daemon.log").open("rb") as stream:
        for raw in stream:
            if b"operator " not in raw and b"PostgreSQL command " not in raw:
                continue
            line = ansi.sub(b"", raw).decode(errors="replace")
            for pattern, fields in patterns.items():
                if pattern not in line:
                    continue
                tag = "operator_request_hash" if pattern == "operator HTTP intervals" else "write_id_hash"
                key, = re.findall(r"\b" + tag + r"=([0-9a-f]{16})\b", line)
                require(pattern not in events[key], "duplicate command timing")
                values = []
                for field in fields:
                    value, = re.findall(r"\b" + field + r"=(\d+)\b", line)
                    values.append(int(value))
                events[key][pattern] = values
    def key(value):
        return hashlib.sha256(value.encode()).hexdigest()[:16]
    names = ("request_transport", "handler_entry", "request_preflight", "bearer_authorization",
             "rpc_decode", "tool_dispatch_and_policy", "engine_guards_and_journal", "command_preparation",
             "progress_permit", "scheduler_wait", "transaction_until_order", "order_wait",
             "transaction_after_order", "commit", "commit_return", "reply_preparation", "reply_transport")
    result = []
    used = set()
    for command in window["commands"]:
        request, journal = key(command["request_id"]), key(command["journal_id"])
        require(request != journal and not used.intersection((request, journal)), "ambiguous command identity")
        used.update((request, journal))
        ingress, *phases, ready = events[request]["operator HTTP intervals"]
        server = [v for k in list(patterns)[1:] for v in events[journal][k]]
        sent = round(window["effect_clock_zero"] * 1e6) + round(command["send_ms"] * 1000)
        reply = sent + round(command["latency_ms"] * 1000)
        stamps = [sent, ingress, *phases, *server, ready, reply]
        require(stamps == sorted(stamps) and len(stamps) == len(names)+1, "operator clocks or interval order differ")
        durations = {name: b-a for name, a, b in zip(names, stamps, stamps[1:])}
        require(sum(durations.values()) == reply - sent, "double counted operator interval")
        result.append(dict(kind=command["kind"], ordinal=command["ordinal"], request_hash=request,
                           journal_hash=journal, stamps_us=stamps, durations_us=durations))
    require(len(result) == 40, "missing operator intervals")
    return result


def list_intervals(folder, window):
    """Match every timed list RPC to one ingress, projection and response.

    The two pages may overlap. Retain all page timestamps and split the
    critical path by selecting the final page of each joined pair.
    """
    http, reads = {}, {}
    ansi = re.compile(rb"\x1b\[[0-9;]*m")
    for raw in (folder / "daemon.log").read_bytes().splitlines():
        if b"run list HTTP intervals" not in raw and b"run list projection intervals" not in raw:
            continue
        line = ansi.sub(b"",raw).decode()
        def field(name):
            value, = re.findall(r"\b" + name + r"=(\d+)\b", line)
            return int(value)
        ingress = field("ingress_us")
        if "run list HTTP intervals" in line:
            require(ingress not in http, "duplicate list ingress")
            http[ingress] = [field(k) for k in ("list_rpc","handler_us","auth_start_us",
                                               "auth_end_us","dispatch_us","reply_ready_us")]
        else:
            require(ingress not in reads, "duplicate list projection")
            pages = json.JSONDecoder().raw_decode(line.split("page_spans=",1)[1])[0]
            reads[ingress] = (field("list_start_us"),field("projection_us"),field("list_end_us"),
                              field("wait_us"),field("list_count"),pages)
    requests = window["run_list_requests"]
    require(len(requests) == len(window["run_list_latencies_ms"]) > 0, "missing list request")
    last_effect = max(e["observed_monotonic_ns"] for e in window["effects"])
    result = []
    used = set()
    for request, latency in zip(requests,window["run_list_latencies_ms"]):
        start, end = request["start_ns"]//1000, request["end_ns"]//1000
        require(latency == (request["end_ns"]-request["start_ns"])/1e6 and start < end
                and HASH.fullmatch(request["ordered_ids_sha256"]), "changed list duration or order")
        ingress, = [t for t,h in http.items() if h[0] == request["rpc"] and start <= t <= end]
        _, handler, auth, authorized, dispatch, reply = http[ingress]
        begin, projection, done, wait, count, pages = reads[ingress]
        bounds = [start,ingress,handler,auth,authorized,dispatch,begin,projection,done,reply,end]
        require(bounds == sorted(bounds) and ingress not in used and wait <= projection-begin
                and count == request["rows"] and len(pages)==(count+15)//16, "unbound list timing")
        used.add(ingress)
        stages = dict(transport_in=ingress-start, handler=auth-ingress, bearer=authorized-auth,
                      decode_dispatch=begin-authorized, projection_wait=wait,
                      projection_read=projection-begin-wait, metadata=0, preparation=0,
                      policy=0, coordination=0, reply_preparation=reply-done, transport_out=end-reply)
        previous = projection
        for offset in range(0,len(pages),2):
            pair = pages[offset:offset+2]
            for span in pair:
                require(len(span)==4 and span==sorted(span) and previous<=span[0]<=span[3]<=done,
                        "invalid list page timing")
            a,b,c,d = max(pair,key=lambda span:span[3])
            stages["metadata"] += b-a
            stages["preparation"] += c-b
            stages["policy"] += d-c
            stages["coordination"] += a-previous
            previous = d
        stages["coordination"] += done-previous
        require(sum(stages.values())==end-start, "list timing overlaps")
        wall = lambda ns: (window["wall_at_zero"] + (ns/1e9-window["effect_clock_zero"]))*1000
        lo, hi = wall(request["start_ns"]), wall(request["end_ns"])
        waves = sorted({int(p["stage"].split("_")[1]) for p in window["accepted"]
                        if p["received_at_ms"] <= hi and p["accepted_at_ms"] >= lo})
        result.append(dict(**request, ingress_us=ingress, stamps_us=bounds, pages_us=pages,
                           durations_us=stages, publication_waves=waves,
                           after_last_effect=request["start_ns"] > last_effect))
    require(len(used)==len(requests) and not any(requests[0]["start_ns"]//1000<=i<=requests[-1]["end_ns"]//1000
            and i not in used for i in http), "unmatched list request")
    return result


def check_profile(window, name, trial, load):
    tier, _, arm = name.split("-")
    tier = int(tier)
    require(name in schedule() and arm == "P", "unregistered workload")
    require(window["peer_sha256"] == trial["peer_sha256"], "different workload peer")
    setup = window["review_observations"]["setup"]
    resources = window["resource_samples"]
    require(resources and all(m["process_count"] >= 1 and m["rss_bytes"] > 0
                              and math.isfinite(m["cpu_percent"]) and m["cpu_percent"] >= 0
                              for m in resources)
            and max(m["cpu_percent"] for m in resources) == window["cpu_peak_percent"]
            and max(m["rss_bytes"] for m in resources) == window["memory_peak_bytes"],
            f"{name}: invalid daemon resource measurements")
    seed = trial["seeds"]["P"]
    require(window["concurrency"] == tier and type(window["concurrency"]) is int
            and window["backend"] == "postgresql_v1"
            and window["active_acp"] == 2*tier and len(window["native_saturation"]["peers"]) == 2*tier
            and setup["manifest_sha256"] == seed and window["effect_poll_seconds"] == 0.025
            and window["effect_endpoint"] == "First successful committed owner read on host monotonic clock including polling and query time",
            f"{name}: workload or authority changed")
    for row in window["commands"]:
        require(row["command"] == row["kind"] and type(row["ordinal"]) is int
                and row["scheduled_ms"] == 1000 + 120*(row["ordinal"]*2 + (row["kind"] == "retry"))
                and row["latency_ms"] == round(row["reply_ms"] - row["send_ms"], 3)
                and row["writer_timing"]["busy_retries"] == 0, f"{name}: command schedule or owner error")
    outputs = window["accepted"]
    per_run = defaultdict(list)
    for row in outputs:
        per_run[row["run_id"]].append((row["stage"], row["name"]))
        require(row["fresh_publication_ms"] == row["accepted_at_ms"] - row["received_at_ms"]
                and HASH.fullmatch(row["sha256"]), f"{name}: publication timer or hash")
    shape = sorted((f"wave_{i}", item) for i in range(20) for item in READER["TIMED_OUTPUTS"])
    require(len(per_run) == tier and all(sorted(entries) == shape for entries in per_run.values()),
            f"{name}: expected complete publication waves")
    for q in (50, 95, 99):
        require(window[f"fresh_publication_p{q}_ms"] == quantile([r["fresh_publication_ms"] for r in outputs], q),
                f"{name}: publication rank")
        for field in ("queue", "lock"):
            values = [c["writer_timing"][field+"_wait_ms"] for c in window["commands"]]
            require(window["writer_"+field][f"p{q}_ms"] == quantile(values, q), f"{name}: writer rank")
    require(window["run_list_p95_ms"] == quantile(window["run_list_latencies_ms"], 95), f"{name}: list rank")
    return load["item_identity"](sorted((r["stage"], r["name"], r["sha256"]) for r in outputs))


def verify_runtime(home, raw, trial):
    path = home.with_suffix(".server.json")
    record = read(path)
    require(home.name in schedule(), "unexpected workload")
    PIPELINE["verify_slot"](record["samples"], trial["host"]["cpus"])
    require(digest(path) == raw["server_sha256"]
            and record["trial_sha256"] == digest(home.parent.parent/"trial.json")
            and record["window"] == home.name and record["lane"] == home.parent.name
            and record["cpus"] == trial["host"]["cpus"]
            and record["backend"] == "postgresql_v1"
            and re.fullmatch("[a-f0-9]{64}",record["container_sha256"])
            and trial["registered_ns"] < record["samples"][0]["observed_ns"]
            and record["samples"][-1]["observed_ns"] <= record["launch_ns"]
            < record["ready_ns"] < raw["effect_clock_zero"]*1e9, "unbound server start")
    events = PIPELINE["runtime_events"](home/"daemon.log")
    require(events == raw["runtime_events"], "changed daemon runtime evidence")
    return events


def window_summary(folder, window, trial, load):
    name = folder.name
    bodies = check_profile(window, name, trial, load)
    samples = load["committed_command_samples"](window)
    summary = {k: window[k] for k in ("backend", "concurrency", "active_acp", "effect_clock_zero",
             "run_list_p95_ms", "fresh_publication_p95_ms", "writer_queue", "writer_lock",
             "wal_peak_bytes", "wal_peak_growth_bytes", "postgres_wal_delta_bytes")}
    summary["global_lock_p95_max_ms"] = window["global_writer_health"]["max_observed_lock_p95_ms"]
    summary["errors"] = window["errors"]
    summary["runtime_events"] = verify_runtime(folder, window, trial)
    summary["until_both"] = {kind: distribution([max(s["effect_latency_ms"],s["response_latency_ms"])
                           for s in samples[kind]]) for kind in COMMANDS}
    summary.update(directory=name, window_sha256=digest(folder/"window.json"),
        daemon_log_sha256=digest(folder/"daemon.log"), bodies_sha256=bodies,
        instance=window["review_observations"]["setup"]["store_instance"]["database_id"],
        operator={kind: {target: distribution([sample[target+"_latency_ms"] for sample in samples[kind]])
                         for target in ENDPOINTS} for kind in COMMANDS},
        warnings=[key for key, value, limit in (
            ("runs.list", window["run_list_p95_ms"], 350),
            ("queue", window["writer_queue"]["p95_ms"], 100),
            ("lock", window["writer_lock"]["p95_ms"], 100)) if value >= limit])
    shutdown = runpy.run_path(str(ROOT/"scripts/review-storage-shutdown.py"))
    summary["shutdown"] = shutdown["verify"](folder,window,read,digest)
    listing = list_intervals(folder,window)
    require(listing == read(folder/"list-intervals.json"), "changed list timing")
    summary["list_intervals_sha256"] = digest(folder/"list-intervals.json")
    summary["list_after_last_effect"] = sum(row["after_last_effect"] for row in listing)
    summary["list_ms"] = {phase:distribution([r["durations_us"][phase]/1000 for r in listing])
                          for phase in listing[0]["durations_us"]}
    intervals = operator_intervals(folder, window)
    require(intervals == read(folder/"operator-intervals.json"), "operator intervals changed")
    summary["intervals_sha256"] = digest(folder/"operator-intervals.json")
    summary["intervals_ms"] = {kind: {stage: distribution([entry["durations_us"][stage]/1000
            for entry in intervals if entry["kind"] == kind]) for stage in intervals[0]["durations_us"]}
            for kind in COMMANDS}
    return samples, summary


def registration(directory, lane="load"):
    trial = read(directory / "trial.json")
    registered_peer(directory, trial)
    require(digest(CONTRACT) == trial["declaration_sha256"] == DECLARATION and trial["revision"] == REVISION
            and trial["profile"] == profile() and trial["reference_sha256"] == REFERENCE_SHA256
            and trial["host"] == reference()["host"] and trial["image"] == reference()["postgres_image"],
            "missing or changed registration")
    return {"schema_version": "review_storage_matrix_registration_v6", "lane": lane,
            "trial_sha256": digest(directory/"trial.json"), "reference_sha256": REFERENCE_SHA256,
            "tiers": list(TIERS), "windows_per_profile": 10, "schedule": schedule(lane),
            "binary_sha256": trial["binary_sha256"],
            "budget": trial["budgets"], "profile": profile()}


def observation(directory, home, stamp, trial, raw):
    PIPELINE["verify_marker"](home,stamp,globals())
    label = home.name.lower()
    require(home.name in schedule(), "unregistered trace")
    meta = directory/"observation"/(label+".json")
    stream = meta.with_suffix(".es.gz")
    binding = read(meta)
    timing = OBSERVER["timeline"](binding)
    observed = OBSERVER["capture_digest"](stream, binding, {}, directory)
    require(binding["scope"] == label and binding["events"] == OBSERVER["events_for"](label)
            and binding["source_sha256"] == trial["source_sha256"]
            and binding["declaration_sha256"] == DECLARATION
            and binding["binary_sha256"] == binding["end_binary_sha256"] == stamp["binary_sha256"]
            and stamp["start_ns"] < binding["started_ns"] < raw["effect_clock_zero"]*1e9
            and stamp["end_ns"] <= timing["driver_exit_ns"]
            and all(row["exit_ns"] <= stamp["end_ns"] for row in timing["target_exits"])
            and observed == binding["es_sha256"], f"{label}: observer, workload or input changed")
    return dict(**timing, started_ns=binding["started_ns"], launch=binding["launch"],
                records=binding["records"], binding_sha256=digest(meta), es_sha256=observed)


def evaluate(directory, lane, load):
    """Reconstruct all observations, elapsed time bounds, ranks and per-window budgets."""
    folder = directory / lane
    trial = read(directory/"trial.json")
    require(read(folder/"registration.json") == registration(directory, lane), "registration changed")
    first_ns = trial["registered_ns"]
    require({path.parent.name for path in folder.glob("*/window.json")} == set(schedule(lane)),
            "incomplete, substituted or surplus windows")
    summaries, samples, failures, seen = [], {}, [], set()
    for name in schedule(lane):
        home = folder / name
        raw = read(home / "window.json")
        READER["bind_server"](raw, seen)
        stamp = read(home/"collection.json")
        binary = trial["binary_sha256"]
        require(stamp["name"] == name and stamp["binary_sha256"] == binary and
                stamp["registration_sha256"] == digest(folder/"registration.json") and
                stamp["window_sha256"] == digest(home/"window.json") and
                stamp["host"] == trial["host"] and stamp["trial"] == trial["trial"]
                and first_ns < stamp["start_ns"] < raw["effect_clock_zero"]*1e9 < stamp["end_ns"],
                f"{name}: wrong host, invalid collection time, reused or changed window")
        first_ns = stamp["end_ns"]
        samples[name], summary = window_summary(home, raw, trial, load)
        timing = observation(directory,home,stamp,trial,raw)
        require(sum(w["observation"]["verified_ns"] > stamp["start_ns"] for w in summaries)
                < PIPELINE["CAPACITY"], "observer pipeline overflow")
        summary.update(collection_sha256=digest(home/"collection.json"), observation=timing,
                       started_ns=stamp["start_ns"], ended_ns=stamp["end_ns"])
        summaries.append(summary)
        for group, values in (
                ("observation", [timing["launch"]]), ("store", [summary["instance"]]), ("request", [c["request_id"] for c in raw["commands"]]),
                ("journal", [c["journal_id"] for c in raw["commands"]]),
                ("run", {r["run_id"] for r in raw["accepted"]})):
            for value in values:
                require((group, value) not in seen, "reused " + group)
                seen.add((group, value))
        blocking = classify_window(summary, load["validate_windows"]([raw]))
        if summary["runtime_events"]["blocking"]:
            blocking.append("runtime_error_or_timeout")
        failures.extend(name + ":" + f for f in blocking)
    for s in summaries:
        require(s["bodies_sha256"] == reference()["bodies_sha256"][str(s["concurrency"])],
                "different publication data")
    metrics, regressions = calculate(samples)
    if regressions:
        failures.append("placement_metric_regression")
    return {"schema_version":"review_storage_comparison_v6", "phase":lane, "revision":REVISION,
            "declaration_sha256":DECLARATION, "registration_sha256":digest(folder/"registration.json"),
            "reference_sha256":REFERENCE_SHA256, "passed":not failures, "failures":failures,
            "metrics":metrics, "regressions":regressions, "windows":summaries,
            "response_diagnostics":reply_diagnostics(metrics)}


def verify_owners(directory, lane):
    owners = directory / f"{lane}-owners.json"
    READER["verify"](directory/lane, read(owners))
    return digest(owners)


def verify_installation(directory,receipt):
    file=directory/"installation.json"
    proof=read(file)
    labels=runpy.run_path(str(ROOT/"scripts/review-storage-installation.py"))
    launches=proof["launches"]
    require(receipt["installation_sha256"]==digest(file)
            and proof["schema_version"]=="review_storage_installation_v6"
            and proof["revision"]==REVISION and proof["passed"] is True
            and proof["production_eligible"] is False
            and proof["initial_profile"]=="empty" and proof["package_plist_sha256"]==digest(labels["LAUNCH"])
            and proof["binary_sha256"]==receipt["binary_sha256"] and proof["source_sha256"]==receipt["source_sha256"]
            and HASH.fullmatch(proof["component_sha256"]) and HASH.fullmatch(proof["confirmed_journal_sha256"])
            and sorted(proof["checks"])==sorted(labels["CHECKS"])
            and [r[2] for r in launches]==[1,1,1,1,0,1,1,1,0,1,0,1,0,1,0]
            and len({r[1] for r in launches})==len(launches)
            and all(len(r)==3 and r[0]=="daemon" and type(r[1]) is type(r[2]) is int and r[1]>0 for r in launches),
            "unverified service installation, backup, update or restart")


def verify_prerequisites(directory,receipt):
    verify_installation(directory,receipt)
    tree=directory/"dependency-tree.log"
    require(receipt["dependency_tree_sha256"]==digest(tree) and tree.stat().st_size>0
            and not re.search(r"(?i)\b(?:libsqlite3[-_]sys|rusqlite|sqlx-sqlite|sqlite3?)\b",tree.read_text()),
            "unverified native dependency graph")
    path=directory/"normalization-measurements.json"
    data=read(path)
    groups={"normalized-list","storage","lifecycle","assignment-references"}
    require(digest(path)==receipt["normalization_sha256"]
            and data["backend"]=="postgresql_v1" and data["source_sha256"]==receipt["source_sha256"]
            and set(data["counts"])==set(data["logs"])==groups
            and set(receipt["behavior_counts"])=={"postgresql"}, "unbound normalization")
    for group in groups:
        log=directory/(group+".log")
        results=re.findall(r"(?m)^test result: ok\. (\d+) passed; 0 failed;",log.read_text())
        require(digest(log)==data["logs"][group] and type(data["counts"][group]) is int
                and sum(map(int,results))==data["counts"][group]==receipt["behavior_counts"]["postgresql"][group]>0,
                "changed PostgreSQL normalization or generation checks")


def verify_matrices(directory, receipt):
    """Recompute all ranks, runtime failures and ownership after fixture disposal."""
    load = runpy.run_path(str(ROOT / "scripts/review-storage-load.py"))
    trial = read(directory / "trial.json")
    require(receipt["schema_version"] == "review_storage_gate_receipt_v6"
            and receipt["revision"] == REVISION and receipt["declaration_sha256"] == DECLARATION
            and receipt["registration_sha256"] == digest(directory / "trial.json") and
            trial["reference_sha256"] == receipt["reference_sha256"] == REFERENCE_SHA256
            and digest(directory/"control-plane") == receipt["binary_sha256"]
            and trial["seeds"]["P"] == receipt["accepted_manifest_sha256"]
            and all(trial[key] == receipt[key] for key in ("declaration_sha256", "revision",
                "binary_sha256", "source_sha256", "budgets")), "trial identity changed")
    verify_prerequisites(directory,receipt)
    placement = evaluate(directory,"load",load)
    require(placement == read(directory/"load/comparison.json"), "placement recalculation differs")
    runtime = {s["directory"]:s["runtime_events"] for s in placement["windows"]}
    require(len(runtime) == 20, "incomplete runtime logs")
    runtime_failures = sorted(k for k, v in runtime.items() if v["blocking"])
    return {"revision":REVISION, "windows":20, "reference_sha256":REFERENCE_SHA256,
            "runtime_verified_windows":len(runtime), "runtime_failures":runtime_failures,
            "qualification_sha256":digest(directory/"load/comparison.json"),
            "qualification_owners_sha256":verify_owners(directory,"load"),
            "placement_failures":placement["failures"],
            "response_diagnostics":placement["response_diagnostics"],
            "regressions":placement["regressions"],
            "passed":placement["passed"] and not runtime_failures}


def verify_qualification(directory):
    receipt = read(directory/"receipt.json")
    require(receipt["schema_version"] == "review_storage_gate_receipt_v6"
            and receipt["credential_mode"] == "provisioned-read-only"
            and receipt["production_eligible"] is True
            and all(receipt[lane] == "pass" for lane in ("behavior","normalization","recovery","load","installation"))
            and receipt["revision"] == REVISION and receipt["declaration_sha256"] == DECLARATION
            and receipt["binary_sha256"] == digest(directory/"control-plane")
            and receipt["matrices_sha256"] == digest(directory/"matrix-replay.json")
            and receipt["execution_sha256"] == digest(directory/"execution-boundary-final.json"),
            "invalid qualification receipt")
    gate = runpy.run_path(str(ROOT/"scripts/review-storage-gate.py"))
    require(digest(CONTRACT) == DECLARATION and gate["fingerprint"]() == receipt["source_sha256"]
            and directory == Path(receipt["evidence_directory"]), "different qualification source or path")
    boundary = runpy.run_path(str(ROOT/"scripts/review-storage-execution-boundary.py"))
    replay = boundary["assess_final"](directory, receipt)
    require(replay == read(directory/"execution-boundary-final.json")
            and boundary["verified_boundary"](replay, final=True)
            and read(directory/"matrix-replay.json")["passed"] is True, "incomplete qualification replay")
