"""Replay the retained P117 evidence. A verified failure is not a cutover approval."""
from collections import Counter
import gzip
import hashlib
import json
from pathlib import Path
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import p117_readiness as rr
from p117_load_search import verify_search
from p117_load_trace import command_advances, verify_trace


def read(name):
    return rr.load(HERE / (name + ".json"))


def require(ok, message):
    if not ok:
        raise ValueError(message)


def verify_files():
    names = set()
    for line in (HERE / "SHA256SUMS").read_text().splitlines():
        sha, name = line.split("  ", 1)
        path = HERE / name
        require(name == path.name and name not in names and not path.is_symlink()
                and path.is_file() and rr.sha256(path) == sha, "changed " + name)
        names.add(name)
    require(names == {p.name for p in HERE.iterdir() if p.name != "SHA256SUMS"}, "inventory drift")


def unpack(name, expected):
    require(Path(name).name == name, "unsafe path")
    data = gzip.decompress((HERE / (name + ".gz")).read_bytes())
    require(hashlib.sha256(data).hexdigest() == expected, "window digest " + name)
    return data


def verify_cases():
    data = read("behavior")
    meta = data["summary"]
    groups = rr.indexed(data["checks"], "id")
    require(len(groups) == meta["checks"] and not meta["failures"] and data["status"] == "pass"
            and all(g["exit_code"] == 0 for g in groups.values()), "native test scope")
    for key, rust in [("rust", True), ("python", False)]:
        count = sum(g["executed_tests"] for g in groups.values() if bool(g["passed_tests"]) == rust)
        require(meta[key] == count, key + " total")
    checks = [p for case in data["cases"] for p in case["predicates"]]
    require(len(checks) == meta["credited"] == meta["predicates"] and all(
        p["executed_test"] in groups[p["check"]]["passed_tests"]
        and p["executed_test"].split("::")[-1] == p["expected_test"] for p in checks),
        "predicate coverage")
    extra = read("extra")
    delta = read("readiness-delta")
    transition = read("before-muse")
    require(extra["boundary"]["guard"]["exit_code"] == 0 and
            delta["after"] == transition["before"] == transition["after"]
            and transition["after_muse"] == extra["swift_source"] == extra["source"] == meta["source"]
            and extra["swift"]["exit_code"] == extra["guardrails"]["exit_code"] == 0, "source or guardrail drift")
    earlier = read("source-manifest")
    for change in (transition, delta):
        for path, pair in change["delta"].items():
            require(earlier[path] == pair["after"], "wrong source for " + path)
            earlier[path] = pair["before"]
        require(rr.manifest_digest(earlier) == change["before"], "earlier source mismatch")
    partial = read("first-attempt")
    require(partial["source"] == transition["before"] and partial["failures"]
            and set(partial["attempted"]) < set(partial["planned"]), "incomplete attempt")
    for k, item in partial["windows"].items():
        unpack("first-" + k, item["raw"]["sha256"])
    require(set(delta["delta"]) == {"scripts/p117_readiness.py", "scripts/tests/p117_readiness_test.py"},
            "unexpected changes to the functional candidate")
    again = read("release-timeouts")
    isolated = again["isolated"]
    require(again["before"] == again["after"] == isolated["source"] == isolated["after"] == delta["before"]
            and again["acceptance"] == "not_run" and again["exit_code"] != 0 and len(isolated["tests"]) == 2
            and all(r["success"] and r["exit_code"] == 0 and
                    any(name.endswith("::" + r["test"]) for name in groups["release-recovery"]["passed_tests"])
                    for r in isolated["tests"]), "unmatched reruns")
    runtime = read("regressions")["extra"]["bind-binding4"]
    require(runtime["before"] == runtime["after"] == delta["before"] and
            runtime["test_results"] == [["ok", "14", "0", "0"]] and runtime["exit_code"] == 0, "approval runtime")
    print("Executed", meta["rust"], "Rust and", meta["python"], "Python tests,", len(checks), "predicates")


def verify_surfaces(manifest):
    matrix = read("profiles")
    rows = read("adapters")["rows"]
    rr.adapter_rows("\n".join("P117 adapter " + json.dumps(row) for row in rows), matrix)
    expected = rr.route_inventory(matrix)
    index = read("route-index")
    require(len(expected) == read("adapters")["required_routes"] == index["expected"]
            == sum(sum(counts.values()) for counts in index["declarations"].values())
            and index["trials"] == len({key for key, binding in expected})
            and all((wf["nominal_trial"], "") in expected for wf in rr.verify_inventory(matrix).values()),
            "missing nominal or stage requirements")
    receipts = read("release-and-recovery")
    execution_ids, bindings = set(), set()
    for case, sample in index["stock"].items():
        raw = receipts["stock-" + case]
        require(sample["sha256"] == raw["original"]["sha256"] and not raw["completed_stock_route"],
                "inconsistent stock outcome")
        wf = next(w for w in matrix["workflows"] if w["id"] == sample["workflow"])
        require(sample["snapshot"]["workflow_snapshot_hash"] == wf["workflow_snapshot_sha256"],
                "workflow snapshot changed")
        for event in sample["events"]:
            matches = [b["id"] for b in wf["bindings"]
                       if b["stage"] == event["stage"] and event["task"] ==
                       ("dynamic_review_" + b["agent"] if b["task"]["kind"] == "dynamic"
                        else b["task"].get("name"))]
            require(event["matching_declarations"] == matches and len(matches) == 1 and
                    event["same_run"] and event["file_destinations"] == 0, "observed task mismatch")
            bindings.update(matches)
            execution_ids.add(event["execution"])
    require(len(bindings) == 11 and len(execution_ids) == 62, "partial route evidence")
    require(len(receipts["loaded-restart"]["checks"]) == 13
            and all(receipts["loaded-restart"]["checks"].values())
            and all(receipts["release"]["comparison"].values()), "release or loaded recovery")
    rr.census(read("census"))
    observers = read("observers")
    require(set(observers) == {"local", "remote"}, "missing observer")
    for key, item in observers.items():
        phases = rr.inspect_calibration(item["runs"])["phases"]
        require(phases == item["phases"] and not item["qualified_for_e1"]
                and all(phase["controls_observed"] and phase["type_gaps"] and phase["global_gaps"]
                        and not phase["continuous"] for phase in phases), "calibration " + key)
        for run, missing in zip(item["runs"], {"local": (51, 52), "remote": (55, 55)}[key]):
            events = run["ordered"]
            seq = [row[0] for row in events]
            first = next(i for i, row in enumerate(events) if row[-1])
            require(seq == sorted(set(seq)) and seq[-1] - seq[0] + 1 - len(seq) == missing
                    and seq[-1] - seq[first] + 1 == len(seq) - first, "sequence gap location " + key)
    ui = read("remote-ui")
    require(all(k.startswith("docs/") for k in ui["omitted_only_docs"]), "omitted UI source")
    common = {k: v for k, v in manifest.items() if k not in ui["omitted_only_docs"]}
    with tempfile.TemporaryDirectory() as path:
        root = Path(path)
        (root / "ui.json").write_text(json.dumps(ui))
        (root / "remote-manifest.json").write_text(json.dumps(common | ui["additional"]))
        (root / "remote-ui.log").write_text("\n".join(ui["tests"]) + "\n")
        rr.ui(root, manifest)
    print("Profile controls", len(rows), "route obligations", len(expected), "UI passed")


def verify_windows(binary):
    trials = read("trials")["trials"]
    errors = read("diagnostics")
    total = complete = 0
    for tier, group in read("windows").items():
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name)
            marked = read("db2-" + tier)
            require(marked["binary_sha256"] == binary and str(marked["tier"]) == tier, "DB2 binding")
            oracle = read("db2-verification-" + tier)
            raw = unpack(f"marked-{tier}.json", oracle["source"]["sha256"])
            require(marked == json.loads(raw), "search records")
            search = folder / "marked-search.json"
            search.write_bytes(raw)
            require(verify_search(search, binary, int(tier)) == oracle["result"], "search oracle")
            expected = set()
            for rep in range(1, 4):
                for arm in "AF":
                    key = f"load-{rep}-{arm}"
                    trial = f"load-{tier}-{rep}-{arm}"
                    if trials[trial]["status"] == "observed":
                        expected.add(key + ".json")
                    else:
                        require(trials[trial]["status"] == "failed" and trial in errors and
                                errors[trial]["error"] == trials[trial]["error"], "unexplained missing window")
                        if key + ".incomplete.json" in group:
                            expected.add(key + ".incomplete.json")
            require(set(group) == expected | {"verdict"}, "missing or extra window")
            for key in sorted(expected):
                item = group[key]
                data = unpack(f"tier-{tier}-{key}", item["source"]["sha256"])
                obj = json.loads(data)
                require(obj["reader"] == item["reader"] and obj["binary_sha256"] == binary
                        and obj["mode"] == item["mode"] == ("api" if "-A." in key else "files")
                        and len(obj["publications"]) == item["publication_count"] == 8 * int(tier)
                        and item["live"] == obj["initial_live_provider_processes"] == 2 * int(tier), "window shape")
                if key.endswith(".incomplete.json"):
                    try:
                        verify_trace(obj)
                    except ValueError as exc:
                        require(str(exc) == item["trace_failure"], "unexpected trace failure")
                    else:
                        raise ValueError("incomplete window erroneously accepted")
                    attempts = {cmd: dict(Counter(str(x["attempt_count"]) for row in obj["operator"]
                                if row["command"] == cmd
                                for x in command_advances(row, obj["advance_run"][row["request_id"]])))
                                for cmd in ("approve", "retry")}
                    require(attempts == item["attempts"], "redelivery counts")
                    continue
                require(item["waits"] == verify_trace(obj), "writer observations")
                complete += 1
                for cmd in ("approve", "retry"):
                    submissions = [r for r in obj["operator"] if r["command"] == cmd]
                    follow = [r for r in obj["operator_followthrough"] if r["command"] == cmd]
                    require(len(submissions) == len(follow) == 20 and all(r["verified"] for r in follow)
                            and {r["request_id"] for r in submissions} == {r["request_id"] for r in follow},
                            "operator receipts")
                    total += len(follow)
                    for stat, pos in [("p95", 18), ("p99", 19)]:
                        response = sorted(r["latency_ms"] for r in submissions)[pos]
                        outcome = sorted(r["from_send_ms"] for r in follow)[pos]
                        require(response == item["commands"][cmd][stat] and
                                outcome == item["commands"][cmd]["effect_" + stat], "operator clock")
                (folder / key).write_bytes(data)
            require(group["verdict"] is None and trials[f"verify-load-{tier}"]["status"] == "failed",
                    "unrecorded comparison failure")
            try:
                rr.verify_windows(binary, folder, int(tier))
            except FileNotFoundError as ex:
                require(Path(ex.filename).name in trials[f"verify-load-{tier}"]["error"], "wrong missing file")
            else:
                raise ValueError("incomplete population was accepted")
    require(complete == 6 and total == 240 and len(errors) == 6, "load population")
    print("Complete windows", complete, "of 12, verified operator outcomes", total, "comparison unavailable")


def verify_costs(binary):
    costs = read("costs")
    reg = costs["registration"]
    require([[r["tier"], r["arm"]] for r in costs["records"]] == reg["order"]
            == [[1, "F"], [1, "A"], [10, "A"], [10, "F"]]
            and reg["observer"] == rr.sha256(ROOT / "docs/evidence/2026-12-22-p117-pg/final/postgres-costs.py"),
            "cost population or observer")
    for item in costs["records"]:
        if item["status"] == "failed":
            require(item["error"] and costs["exit_code"] != 0, "missing failure record")
        else:
            require(item["status"] == "observed" and item["raw"]["sha256"] == item["window_sha256"]
                    and item["before"]["system_id"] == item["initial"]["system_id"] == item["after"]["system_id"]
                    and item["before"]["vacuum"] < item["after"]["vacuum"], "cost fixture binding")
        if "raw" in item:
            data = unpack("cost-" + item["raw"]["name"], item["raw"]["sha256"])
            require(json.loads(data)["binary_sha256"] == binary, "cost window identity")
            if item["status"] == "observed":
                verify_trace(json.loads(data))
        if "sample_series" in item:
            series = item["sample_series"]
            require(len(series) == item["sample_count"] and
                    series[-1]["inserted"] - series[0]["inserted"] == item["wal_delta"] and
                    max(s["inserted"] - s["redo"] for s in series) == item["peak_distance"], "WAL series")
        else:
            require(item["status"] == "failed", "missing WAL records")


def verify_arms():
    data = read("study")
    meta = data["predeclared"]
    rows = data["rows"]
    model = data["pinned_model"]
    pin = model["tag"] + "@" + model["requested"]
    binding = data["binding"]
    require(pin == meta["pin"] == rr.editor.PIN == binding["pin"] == read("profiles")["opt_in_repair"]["model"]
            and model["requested"] == read("muse-probe")["model"]
            and meta["options"] == dict(num_ctx=65536, num_predict=6144, seed=713, temperature=0)
            and not meta["smoke"] and not binding["smoke"] and binding["protocol"] == rr.editor.VERSION
            and meta["files"]["control-plane"] == binding["binary_sha256"], "model pin or budget mismatch")
    scripts = [rr.STUDY / "study.py", rr.STUDY / "supplier.py",
               ROOT / "scripts/p117_study.py", Path(rr.editor.__file__)]
    require(binding["inputs"] == {p.name: rr.sha256(p) for p in scripts}, "editor source drift")
    bounded = data["bounded"]
    pair = bounded["cases"]
    require(bounded["exit_code"] == 0 and len(pair) == 2 and {r["file_control"] for r in pair} == {True, False}
            and all(r["model"] == pin and r["generation"] == 2 and r["bundle_publications"] == 1 and
                    r["author_calls"] == 1 and r["process_kind"] == "bounded_model_api" for r in pair)
            and len(pair[0]["output_hashes"]) == 3 and pair[0]["output_hashes"] == pair[1]["output_hashes"],
            "real model round trip")
    arms = ("api", "files-1", "files-2", "regenerate")
    expected = {(c, arm) for c in (*meta["primary"], meta["supplement"]) for arm in arms}
    require(len(expected) == 16 == len(meta["schedule"]) and set(map(tuple, meta["schedule"])) == expected
            and meta["schedule"][:len(rows)] == [[r["case"], r["arm"]] for r in rows], "study order")
    if data.get("interrupted"):
        probe = read("recovery-probe")
        require(probe["options"] == meta["options"] and probe["model"] == pin
                and probe["match"] is False and probe["error"].startswith("TimeoutError")
                and probe["elapsed"] >= 95, "probe after study")
        require(len({r["initial_prompt_sha256"] for r in rows}) == 1 and
                all(r["calls"][0]["prompt"] == r["initial_prompt_sha256"] for r in rows),
                "unmatched initial prompts")
        answers = [c for r in rows for c in r["calls"] if "response" in c]
        require(len(answers) == 1 and answers[0]["served_model"] == model["requested"] and
                answers[0]["rejected"] and answers[0]["prompt_eval_count"] == 16549 and
                answers[0]["eval_count"] == 2310, "unconfirmed provider response")
        stop = read("model-stop")
        next_pair = data["open_trial"]
        require(data["exit_code"] == 130 and not data["qualified"] and not data["comparable"] and
                not data["assessments"] and len(rows) == stop["records"] == 3
                and all(not r["measured"] and r["status"] == "failed" and
                        r["error_class"].startswith("TimeoutError") and
                        r["calls"][-1]["seconds"] >= 899 for r in rows)
                and [next_pair["case"], next_pair["arm"]] == meta["schedule"][len(rows)]
                and stop["signal"] == "SIGINT", "unconfirmed study interruption")
        assessments = {}
    else:
        require(len(rows) == len(expected), "missing editor arm")
        assessments = rr.indexed(data["assessments"], "id")
    for row in rows:
        calls = row["calls"]
        observed = data["usage"][row["case"]][row["arm"]]
        require(len(calls) <= 5 and observed["calls"] == len(calls)
                and observed["input"] == sum(c.get("prompt_eval_count") or 0 for c in calls)
                and observed["output"] == sum(c.get("eval_count") or 0 for c in calls)
                and observed["rejected"] == sum(c["rejected"] for c in calls), "call counts")
        if row["measured"]:
            require(calls and row["seconds"] > 0 and all(c["served_model"] == model["requested"] for c in calls),
                    "editor identity")
        else:
            require(row["status"] == "failed" and not data["qualified"], "unmeasured delivery")
        if "grades" in row:
            assessment = assessments[row["assessment_id"]]
            require(not assessment["has_error"] and row["grades"] == assessment["grades"]
                    and set(row["grades"]) == set(meta["cases"][row["case"]]["required"])
                    and all(call["served_model"] == model["requested"] for call in assessment["calls"]),
                    "masked grades")
    primary = [r for r in rows if r["case"] in meta["primary"]]
    delivered = sum(r["status"] == "complete" for r in primary)
    require(12 == data["required_primary"] and data["delivered_primary"] == delivered, "primary count")
    ok = delivered == 12 and all(r["coverage_count"] == data["expected_counts"][r["case"]] and r["measured"]
                                 and r["recovery"]["completed"] and r["recovery"]["ack_dropped"] for r in primary)
    ok = ok and all(len({r["initial_prompt_sha256"] for r in primary if r["case"] == c}) == 1
                    for c in meta["primary"])
    require(ok == data["comparable"], "editor controls")
    qualified = False
    if ok:
        times = {a: sum(r["seconds"] for r in primary if r["arm"] == a) for a in arms}
        timing = times["api"] <= max(times["files-1"], times["files-2"]) and times["api"] < times["regenerate"]
        require(times == data["wall"] and timing == data["timing_pass"], "time rule")
        if all("grades" in r for r in primary):
            lost = []
            for case in meta["primary"]:
                keep = {k for k, v in meta["cases"][case]["prior"].items() if v == "F"}
                for row in primary:
                    if row["case"] == case and row["arm"] != "api":
                        keep.update(k for k, v in row["grades"].items() if v == "F")
                api = next(r for r in primary if r["case"] == case and r["arm"] == "api")
                lost.extend(sorted(k for k in keep if api["grades"].get(k) != "F"))
            require(lost == data["full_regressions"] and (not lost) == data["quality_pass"], "full corrections")
            qualified = not lost and timing and len(rows) == 16 and all(r["measured"] for r in rows)
    require(qualified == data["qualified"], "study decision")
    print("Primary deliveries", delivered, "of 12, qualified", qualified)


def verify_repeat(source, binary):
    data = read("independent")
    require(data["source"] == source and data["binary"] == binary, "repeat binding")
    schedule = read("registration")["schedule"]
    require(data["load_schedule"] == [t for t in schedule if t["kind"] in ("load", "verify-load")]
            and set(data["trials"]) == {t["name"] for t in schedule}
            and set(data["failed"]) == {name for name, row in data["trials"].items() if row["status"] == "failed"},
            "repeat schedule")
    require(data["exit_code"] == 1 and len(data["failed"]) == 17 and set(data["windows"]) == {"1", "10"},
            "repeat population")
    for tier, group in data["windows"].items():
        expected = {"marked-search.json"}
        if tier == "1":
            expected.update(f"load-{rep}-A.json" for rep in range(1, 4))
        require(set(group) == expected, "unmatched repeat windows")
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name)
            for key, item in group.items():
                if key == "verdict":
                    continue
                raw = unpack(f"repeat-{tier}-{key}", item["original"]["sha256"])
                obj = json.loads(raw)
                require(key == Path(key).name and obj["binary_sha256"] == binary
                        and obj["tier"] == int(tier), "repeat window identity")
                (folder / key).write_bytes(raw)
                if key == "marked-search.json":
                    oracle = verify_search(folder / key, binary, int(tier))
                    require(not oracle["passed"] and oracle["status"] == item["status"] == "failed"
                            and oracle["reason"] == item["error"] ==
                            "ValueError: no accepted review source at reader release", "repeat search result")
                else:
                    require(verify_trace(obj) == item["waits"] and item["mode"] == obj["mode"] == "api"
                            and len(obj["operator"]) == len(obj["operator_followthrough"]) == item["outcomes"] == 40
                            and all(r["verified"] for r in obj["operator_followthrough"])
                            and len(obj["publications"]) == item["publications"] == 8, "repeat timing evidence")
            if "verdict" in group:
                result = rr.verify_windows(binary, folder, int(tier))
                require(json.loads(json.dumps(result)) == group["verdict"], "repeat comparison")
            else:
                require(data["trials"]["verify-load-" + tier]["status"] == "failed", "missing comparison")
    diag = read("independent-diagnostics")
    require(diag["arms"]["files"]["outcome"] == {"state": "state_11_manual_release", "status": "blocked"}
            and not diag["checks"]["all_completed"]
            and data["trials"]["release"]["status"] == data["trials"]["loaded-restart"]["status"] == "failed",
            "non-reproducible release and recovery not recorded")
    controls = [v for key, v in diag["windows"].items() if key.endswith("-F")]
    delays = [e for row in controls for e in row["events"]
              if e.get("lane") == "coalesced_projection" and e["event"] == "deadline expired"]
    require(len(controls) == 6 and all(v["counts"]["Failed to rebuild startup read projections"] for v in controls)
            and len({d["store_hash"] for d in delays}) == 5 and len({d["write_id_hash"] for d in delays}) == 11
            and all(int(e["deadline_ms"]) == 1000 < int(e["queue_wait_ms"]) for e in delays)
            and Counter(e["operation_name"] for e in delays) == {"projections.refresh_run_list_readbacks": 2,
                "projections.rebuild_artifact_noise_summary": 8, "projections.rebuild_runtime_health_summary": 1},
            "observed startup error paths")
    events = diag["windows"]["load-10-1-A"]["events"]
    barrier = next(e for e in events if e["operation_name"] == "p114.runtime_hold" and
                   e["event"] == "write failed" and int(e["tx_duration_ms"]) == 3397)
    later = [e for e in events if e["event"] == "deadline expired" and e["lane"] == "operator_command"
             and (e["store_hash"], e["actor_seq"]) == (barrier["store_hash"], barrier["actor_seq"])
             and 0 < int(e["event_mono_us"]) - int(barrier["event_mono_us"]) < 7000]
    require(Counter(r["operation_name"] for r in later) == {"command.RetryStage": 2, "command.ResolveApproval": 2}
            and all(int(e["queue_wait_ms"]) > int(e["deadline_ms"]) == 2000 for e in later),
            "operator timeouts changed")
    print("Independent run", len(data["trials"]), "trials,", len(data["failed"]), "failed")


def main():
    verify_files()
    manifest = read("source-manifest")
    source = rr.manifest_digest(manifest)
    trials = read("trials")
    reg = read("registration")
    assessment = read("assessment")
    binary = trials["binary"]
    require(rr.source_manifest() == manifest and source == reg["source_sha256"] == trials["source"]
            == read("behavior")["summary"]["source"] == assessment["source_sha256"] == read("census")["source_sha256"]
            == read("costs")["registration"]["source"] == read("study")["binding"]["source_sha256"],
            "source mismatch")
    require(binary == reg["binary_sha256"] == assessment["binary_sha256"] == read("census")["binary_sha256"]
            == read("study")["binding"]["binary_sha256"] == read("costs")["registration"]["binary"],
            "binary mismatch")
    require(trials["registration_sha256"] == reg["original"]["sha256"] == read("census")["registration_sha256"]
            and set(trials["trials"]) == set(rr.indexed(reg["schedule"], "name"))
            and set(trials["failed_trials"]) == {k for k, v in trials["trials"].items() if v["status"] == "failed"},
            "trial identities")
    verify_cases()
    verify_surfaces(manifest)
    verify_windows(binary)
    verify_costs(binary)
    verify_arms()
    verify_repeat(source, binary)
    cleanup = read("cleanup")
    require(not cleanup["present"] and cleanup["receipts"] == cleanup["distinct"] == 88
            and cleanup["interrupted_starts"] == 2, "test containers")
    passed = {"DB3", "E2", "E3", "E4_receiver", "adapters", "behavior", "candidate", "legacy", "presets", "remote_ui"}
    failed = {"DB1", "DB2", "E1", "E1_calibration", "E2_E3_E4_stock", "blind_study", "population",
              "profile_matrix", "stock_comparison", "storage_costs"}
    require({k for k, v in assessment["checks"].items() if v["passed"] is True} == passed
            and {k for k, v in assessment["checks"].items() if v["passed"] is False and v["reason"]} == failed
            and len(trials["trials"]) == 30 and len(trials["failed_trials"]) == 12, "gate population")
    print("Qualification checks", len(passed), "passed,", len(failed), "failed")
    require(assessment["full_cutover_status"] == "hold" and trials["gate"]["exit_code"] != 0
            and not all(c["passed"] for c in assessment["checks"].values()),
            "failed evidence may not qualify the candidate")
    print("Packet verified. Cutover remains on hold.")


if __name__ == "__main__":
    main()
