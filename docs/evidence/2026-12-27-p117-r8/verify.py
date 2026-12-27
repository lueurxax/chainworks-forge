"""Replay the retained P117 R8 evidence. A verified hold is not a cutover approval."""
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


def verify_candidate():
    reg, behavior = read("registration"), read("behavior")
    require(rr.manifest_digest(read("source-manifest")) == reg["source_sha256"] == behavior["source_sha256"]
            and reg["binary_sha256"] == behavior["binary_sha256"] and reg["archives"]["available"],
            "candidate binding")
    checks = rr.indexed(behavior["checks"], "id")
    require(behavior["status"] == "pass" and not behavior["failures"]
            and all(c["exit_code"] == 0 for c in checks.values()), "behavioral scope")
    predicates = [p for case in behavior["cases"] for p in case["predicates"]]
    require(predicates and all(p["executed_test"] in checks[p["check"]]["passed_tests"]
            and p["executed_test"].split("::")[-1] == p["expected_test"] for p in predicates), "predicates")
    print("Checks", len(checks), "predicates", len(predicates))
    return reg["binary_sha256"]


def verify_windows(prefix, table, trials, binary):
    """Recompute every percentile from the raw windows, and the verdict when a tier is complete."""
    for tier in (1, 10):
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name)
            windows = 0
            for key, row in table.items():
                if not key.startswith(f"{prefix}-{tier}-"):
                    continue
                data = gzip.decompress((HERE / (key + ".gz")).read_bytes())
                require(hashlib.sha256(data).hexdigest() == row["sha256"], "window digest " + key)
                stem = key.removeprefix(f"{prefix}-{tier}-")
                if "mode" in row:
                    windows += 1
                    raw = json.loads(data)
                    require(raw["binary_sha256"] == binary and raw["tier"] == tier
                            and raw["mode"] == row["mode"] == {"A": "api", "F": "files"}[stem[2]], "window identity " + key)
                    for command in ("approve", "retry"):
                        values = sorted(r["latency_ms"] for r in raw["operator"] if r["command"] == command)
                        require(len(values) == 20 and [round(values[18], 3), round(values[19], 3)] ==
                                [row[command]["p95"], row[command]["p99"]], "percentiles " + key)
                    stem = "load-" + stem
                (folder / stem).write_bytes(data)
            require(windows == sum(t["status"] == "observed" for k, t in trials.items()
                                   if k.startswith(f"load-{tier}-")), "window population")
            verdict = HERE / f"{prefix}-{tier}-verdict.json"
            if windows < 6:
                require(not verdict.exists(), "verdict without a complete tier")
                print(prefix, "tier", tier, "windows", windows, "no comparison")
                continue
            actual = json.loads(json.dumps(rr.verify_windows(binary, folder, tier)))
            require(actual == rr.load(verdict), "recomputed verdict")
            passed = actual["db1_response_thresholds"] and actual["db2_thresholds"]
            require((trials[f"verify-load-{tier}"]["status"] == "observed") == passed, "tier status")
            print(prefix, "tier", tier, "windows", windows, "DB1", actual["db1_response_thresholds"], "DB2", actual["db2_thresholds"])


def verify_costs(binary, source):
    data = read("costs")
    require(data["registration"]["binary"] == binary and data["registration"]["source"] == source, "cost binding")
    require([[r["tier"], r["arm"]] for r in data["records"]] == data["registration"]["order"], "cost population")
    for row in data["records"]:
        series = row["sample_series"]
        require(len(series) == row["sample_count"] and series[-1]["inserted"] - series[0]["inserted"] == row["wal_delta"]
                and max(s["inserted"] - s["redo"] for s in series) == row["peak_distance"], "cost samples")


def verify_trace(binary):
    data = read("file-trace")
    require(data["binary_sha256"] == binary, "trace binding")
    for arm in data["arms"]:
        found = sum(x["finding_count"] for x in arm["launches"])
        gaps = sum(x["gaps"] for x in arm["launches"])
        require(gaps == 0 and (found > 0) == (arm["mode"] == "files"), "trace " + arm["case"] + " " + arm["scenario"])
        print("Trace", arm["case"], arm["scenario"], arm["mode"], "findings", found)


def main():
    verify_files()
    binary = verify_candidate()
    trials = read("trials")
    verify_windows("gate", read("windows")["gate"], trials, binary)
    other = read("independent")
    verify_windows("series", other["windows"], other["trials"], other["binary_sha256"])
    source = read("registration")["source_sha256"]
    verify_costs(binary, source)
    verify_trace(binary)
    rr.census(read("census"))
    require(read("census")["registration_sha256"] == read("registration")["registration_sha256"], "census binding")
    assessment = read("assessment")
    passed = sorted(k for k, v in assessment["checks"].items() if v["passed"])
    require(assessment["binary_sha256"] == binary
            and assessment["source_sha256"] == read("registration")["source_sha256"]
            and (assessment["full_cutover_status"] == "passed") == (len(passed) == len(assessment["checks"])),
            "assessment binding")
    calibration = rr.inspect_calibration(read("observer")["runs"])
    require(calibration["continuous"], "calibration")
    print("Assessment", assessment["full_cutover_status"], len(passed), "of", len(assessment["checks"]))


if __name__ == "__main__":
    main()
