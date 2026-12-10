#!/usr/bin/env python3
"""Paired native daemon placements with actual ACP processes and operator APIs."""
import argparse
import concurrent.futures
import datetime
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import socket
import sqlite3
import subprocess
import sys
import time
import threading

ROOT = Path(__file__).resolve().parents[1]
PUBLICATION_WAVES = 20
COLLECTION_TIMEOUT_SECONDS = 1800
TIERS = (10, 1)
HARNESS = ROOT / "docs/evidence/2026-12-08-p117/native-cutover"
sys.path.insert(0, str(HARNESS))
from common import Lab, Client, generic_catalog, frozen_mode, read, write, version, wait_for
from load import operator_plans, followthrough
from measure import command_request, percentile, verify, writer_timings


class StorageLab(Lab):
    def __init__(self, binary, postgres_port):
        super().__init__(binary)
        self.postgres_port = postgres_port

    def start(self):
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            self.port = reservation.getsockname()[1]
        configuration = self.root / "review-storage-fixture.json"
        write(configuration, {
            "contract_version":"review_storage_v1", "enabled":False, "fixture":True,
            "host":"127.0.0.1", "port":self.postgres_port,
            "database":"review_storage", "username":"postgres",
        })
        configuration.chmod(0o600)
        env = {
            "PATH":"/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin",
            "HOME":str(self.root / "test-process-home"), "TMPDIR":str(self.root / "tmp"),
            "LANG":"en_US.UTF-8", "MODE":"test",
            "DATABASE_URL":f"sqlite://{self.database}?mode=rwc",
            "GRAPHQL_ADDR":f"127.0.0.1:{self.port}",
            "CHAINWORKS_AUTH_PRINCIPALS_PATH":str(self.auth),
            "CHAINWORKS_META_ROOT":str(self.root / "meta"),
            "CHAINWORKS_XCODE_BROKER_DISABLED":"1",
            "CHAINWORKS_TOOLCHAIN_HOME":str(self.root / "test-process-home"),
            "CHAINWORKS_CODEX_CONFIG_PATH":str(self.registry),
            "CHAINWORKS_REVIEW_STORAGE_TEST_CONFIG":str(configuration),
            "GIT_CONFIG_NOSYSTEM":"1", "GIT_TERMINAL_PROMPT":"0",
            "CHAINWORKS_INVOKE_AGENT_GLOBAL_CAP":"20",
            "CHAINWORKS_INVOKE_AGENT_PER_RUN_CAP":"2",
            "CHAINWORKS_INVOKE_AGENT_PROVIDER_CAP_AUGGIE":"20",
            "RUST_LOG":"info,db::writer=debug,db::pool=debug",
        }
        for provider in ("CODEX", "CLAUDE", "AUGGIE", "ANTIGRAVITY", "GEMINI", "JUNIE"):
            env[f"CHAINWORKS_{provider}_ACP_BINARY"] = str(self.provider)
        write(self.root / "client-port.json", self.port)
        with (self.root / "daemon.log").open("ab") as log:
            self.process = subprocess.Popen(
                [str(self.binary)], cwd=self.root, env=env, stdin=subprocess.DEVNULL,
                stdout=log, stderr=subprocess.STDOUT, start_new_session=True,
            )
        def ready():
            if self.process.poll() is not None:
                raise RuntimeError(f"isolated native daemon exited {self.process.returncode}")
            try:
                self.client = Client(self.port, self.token)
                return True
            except (OSError, RuntimeError):
                return False
        wait_for(ready, timeout=30, description="native review storage MCP startup")


def fixture(lab, ordinal, backend, waves=PUBLICATION_WAVES):
    names = ("proposal_review_alpha", "proposal_review_beta")
    catalog = generic_catalog({name:".json" for name in names},
        profiles={"alpha":"codex_writer_high","beta":"fixture_claude" if ordinal<8 else "fixture_gemini"})
    stages = {"ready":{"type":"manual_gate","label":"Ready for placement","owner":"alpha",
                       "approval":"required","transitions":[{"to":"wave_0","when":"approval.granted == true"}]}}
    specifications = {}
    hashes = {}
    for wave in range(waves + 1):
        stage = f"wave_{wave}" if wave < waves else "tail"
        tasks = []
        task_specs = {}
        for lane, role in enumerate(("alpha", "beta")):
            task = stage + "_" + role
            tasks.append({"agent":role,"task":task,"inputs":[],"outputs":[names[lane]] if wave < waves else []})
            if wave < waves:
                number = 0 if wave == 3 else wave
                size = 32768 if (ordinal + number + lane) % 4 == 0 else 4096
                text = (f"проверка source evidence {ordinal}-{number}-{lane} " * (size // 32 + 1))[:size]
                body = json.dumps({
                    "review_pass_id":f"pass-{number}", "score":8.0,
                    "items":[{"id":f"item-{lane}","item_revision":number+1,"summary":text}],
                }, ensure_ascii=False).encode()
                hashes[(stage, names[lane])] = hashlib.sha256(body).hexdigest()
                task_specs[task] = {
                    "outputs":{names[lane]:lab.put(body)},
                    "release_offset":1 + 2 * wave + .35 * ordinal,
                    "submit":True, "repeat":wave == 1,
                }
            else:
                task_specs[task] = {"hold":True}
        next_stage = f"wave_{wave+1}" if wave + 1 < waves else "tail"
        stages[stage] = {
            "label":stage,"owner":"alpha","run":{"parallel":tasks},
            "transitions":[{"to":next_stage if wave < waves else "done","when":"true"}],
        }
        specifications[stage] = {"tasks":task_specs}
    for kind in ("approve", "retry"):
        stages[kind] = {"type":"manual_gate","label":kind,"owner":"alpha","approval":"required",
                        "transitions":[{"to":"operator_done","when":"approval.granted == true"}]}
    stages["operator_done"] = {"type":"end","label":"Operator result","owner":"alpha"}
    stages["done"] = {"type":"end","label":"Done","owner":"alpha"}
    workflow = frozen_mode({"schema_version":1,"workflow":{"id":"review-storage-load","name":"Review storage"},
                            "initial_state":"ready","states":stages}, "api")
    result, workspace = lab.spawn(
        f"review-storage-{ordinal}", workflow, catalog, {"mode":"api","stages":specifications},
        "Controlled native review-history workload",
    )
    run = result.get("id")
    if not run:
        raise RuntimeError(f"native run admission failed {str(result)[:500]}")
    wait_for(lambda: lab.read("SELECT id FROM approvals WHERE run_id=? AND decision='requested'", (run,)),
             timeout=40, description="initial native placement gate")
    lab.client.call("review_storage.route.v1", {
        "run_id":run, "expected_epoch":1, "backend":backend,
    })
    approval = lab.read("SELECT id FROM approvals WHERE run_id=? AND decision='requested'", (run,))[0]["id"]
    lab.client.call("approvals.resolve", {
        "approval_id":approval, "resolution":"approve", "caller_request_id":str(__import__("uuid").uuid4()),
    })
    return run, workspace, hashes



def postgres_statistics(container):
    if not container:
        return {"measured": False}
    query = """SELECT json_build_object('measured',true,
      'wal_bytes',(SELECT wal_bytes FROM pg_stat_wal),
      'wal_directory_bytes',(SELECT COALESCE(sum(size),0) FROM pg_ls_waldir()),
      'database_bytes',pg_database_size(current_database()),
      'table_bytes',(SELECT COALESCE(sum(pg_relation_size(relid)),0) FROM pg_stat_user_tables),
      'index_bytes',(SELECT COALESCE(sum(pg_indexes_size(relid)),0) FROM pg_stat_user_tables),
      'dead_rows',(SELECT COALESCE(sum(n_dead_tup),0) FROM pg_stat_user_tables),
      'live_rows',(SELECT COALESCE(sum(n_live_tup),0) FROM pg_stat_user_tables),
      'vacuum_count',(SELECT COALESCE(sum(vacuum_count+autovacuum_count),0) FROM pg_stat_user_tables),
      'oldest_snapshot_age_seconds',(SELECT COALESCE(max(extract(epoch from now()-xact_start)),0) FROM pg_stat_activity WHERE backend_xmin IS NOT NULL AND pid<>pg_backend_pid()));"""
    result = subprocess.check_output(["docker","exec",container,"psql","-U","postgres",
        "-d","review_storage","-Atc",query],text=True,timeout=10)
    return json.loads(result)


def postgres_resources(container):
    value=json.loads(subprocess.check_output(["docker","stats","--no-stream","--format","{{json .}}",container],text=True,timeout=10))
    return {"observed_at_ms":int(time.time()*1000),"cpu_percent":float(value["CPUPerc"].removesuffix("%")),
        "memory_usage":value["MemUsage"],"memory_percent":float(value["MemPerc"].removesuffix("%")),
        "pids":int(value["PIDs"]),"block_io":value["BlockIO"]}


def process_resources(pid):
    output = subprocess.check_output(["ps","-axo","pid=,ppid=,%cpu=,rss="],text=True,timeout=3)
    rows = [line.split() for line in output.splitlines()]
    selected = {pid}
    while True:
        added = {int(row[0]) for row in rows if int(row[1]) in selected}
        if added <= selected:
            break
        selected |= added
    values = [row for row in rows if int(row[0]) in selected]
    return {"cpu_percent":sum(float(row[2]) for row in values),
            "rss_bytes":sum(int(row[3])*1024 for row in values),"process_count":len(values)}


def tree_bytes(path):
    return sum(entry.stat().st_size for entry in path.rglob("*") if entry.is_file()) if path.exists() else 0


def native_work_item_failures(lab, initial_failed):
    return [row for row in lab.read(
        "SELECT id,kind,run_id,stage_id,last_error FROM work_items WHERE status='failed' ORDER BY id"
    ) if row["id"] not in initial_failed]


def window(binary, port, backend, tier, output, container=None):
    lab = StorageLab(binary, port)
    output.mkdir(parents=True)
    write(output / "fixture.json",{"root":str(lab.root),"publication_waves":PUBLICATION_WAVES})
    start_clock = time.monotonic()
    start_wall = time.time()
    postgres_before = postgres_statistics(container)
    resource_samples = []
    postgres_resource_samples = []
    postgres_resource_errors = []
    stop_sampler=threading.Event()
    def sample_postgres():
        if not container:
            return
        while not stop_sampler.is_set():
            try:
                postgres_resource_samples.append(postgres_resources(container))
            except Exception as error:
                postgres_resource_errors.append(type(error).__name__)
            if stop_sampler.wait(5):
                return
    sampler=threading.Thread(target=sample_postgres,daemon=True)
    sampler.start()
    list_latencies = []
    exact_latencies = []
    last_sample = 0
    reader = None
    initial_failed = set()
    try:
        lab.start()
        runs = [fixture(lab, index, backend) for index in range(tier)]
        targets = lab.command_targets(20, "review-storage-operator")
        operator_plans(lab, runs[0][0], targets)
        initial_failed = {row["id"] for row in lab.read("SELECT id FROM work_items WHERE status='failed'")}
        def saturated():
            events = [event for event in lab.log_events() if event["type"]=="begin" and event["stage"]=="wave_0"]
            pids = {event["pid"] for event in events}
            for pid in pids:
                try:
                    os.kill(pid, 0)
                except ProcessLookupError:
                    return False
            return len(pids) == tier * 2
        wait_for(saturated, timeout=120, description="live native ACP saturation")
        clients = [Client(lab.port, lab.token) for _ in range(40)]
        reader = sqlite3.connect(f"{lab.database.as_uri()}?mode=ro", uri=True)
        reader.execute("BEGIN")
        reader.execute("SELECT COUNT(*) FROM command_journal").fetchone()
        zero = time.monotonic() + .3
        (lab.root / "window-start").write_text(str(zero))
        wall_at_zero = time.time() + zero - time.monotonic()
        wal = Path(str(lab.database) + "-wal")
        peak = 0
        release = None
        marked = []
        accepted_at_release = None
        visible_at = None
        continued_visibility_at = None
        last_visibility_check = 0
        with concurrent.futures.ThreadPoolExecutor(max_workers=40) as workers:
            jobs = []
            for ordinal, pair in enumerate(targets):
                for lane, command in enumerate(("approve", "retry")):
                    future = workers.submit(
                        command_request, clients[ordinal*2+lane], pair[command],
                        zero, 1 + .12 * (ordinal*2+lane), command, ordinal,
                    )
                    jobs.append((command, future))
            deadline = time.monotonic() + COLLECTION_TIMEOUT_SECONDS
            while True:
                peak = max(peak, wal.stat().st_size if wal.exists() else 0)
                if time.monotonic()-last_sample >= .5:
                    last_sample = time.monotonic()
                    failed_items = native_work_item_failures(lab, initial_failed)
                    if failed_items:
                        write(output / "native-failure.json", {"failed_work_items":failed_items})
                        with sqlite3.connect(lab.database) as source, sqlite3.connect(output / "failure.db") as target:
                            source.backup(target)
                        raise RuntimeError(f"native work item failed: {len(failed_items)}")
                    resource_samples.append(process_resources(lab.process.pid))
                    began = time.monotonic()
                    lab.client.call("runs.list",{})
                    list_latencies.append((time.monotonic()-began)*1000)
                if release is None and time.monotonic() >= zero + 4:
                    reader.rollback()
                    reader.close()
                    reader = None
                    release = time.monotonic()
                    marked = lab.read(
                        "SELECT v.run_id,v.name,MAX(v.generation) AS generation FROM workflow_output_versions v "
                        "WHERE v.run_id IN (" + ",".join("?" for _ in runs) + ") "
                        "AND v.name IN ('proposal_review_alpha','proposal_review_beta') GROUP BY v.run_id,v.name",
                        [run for run,_,_ in runs])
                    accepted_at_release = lab.read("SELECT COUNT(*) AS n FROM workflow_output_generations WHERE run_id IN (" + ",".join("?" for _ in runs) + ") AND agent_execution_id IS NOT NULL",[run for run,_,_ in runs])[0]["n"]
                    if not marked:
                        raise RuntimeError("DB2 release point had no accepted generation")
                if release is not None and continued_visibility_at is None and time.monotonic()-last_visibility_check>=.5:
                    last_visibility_check=time.monotonic()
                    visible=True
                    for mark in marked:
                        began=time.monotonic()
                        exact=version(lab.client,mark["run_id"],mark["generation"],mark["name"])
                        exact_latencies.append((time.monotonic()-began)*1000)
                        if exact["generation"]!=mark["generation"]:
                            raise RuntimeError("DB2 exact pinned read differs")
                        page=lab.client.call("review_history.search.v1",{
                            "run_id":mark["run_id"],"query":"проверка","language":"ru","limit":100})
                        if not any(hit["producing_generation"]==mark["generation"]
                            and any(source["name"]==mark["name"] for source in hit["sources"]) for hit in page["hits"]):
                            visible=False
                    post_release_count = lab.read("SELECT COUNT(*) AS n FROM workflow_output_generations WHERE run_id IN (" + ",".join("?" for _ in runs) + ") AND agent_execution_id IS NOT NULL",[run for run,_,_ in runs])[0]["n"]
                    if visible and visible_at is None:
                        visible_at=time.monotonic()
                    if visible and post_release_count > accepted_at_release and post_release_count < tier*PUBLICATION_WAVES*2:
                        continued_visibility_at=time.monotonic()
                count = lab.read(
                    "SELECT COUNT(*) AS n FROM workflow_output_generations WHERE run_id IN (" +
                    ",".join("?" for _ in runs) + ") AND agent_execution_id IS NOT NULL",
                    [run for run, _, _ in runs],
                )[0]["n"]
                if count >= tier * PUBLICATION_WAVES * 2 and all(future.done() for _, future in jobs):
                    break
                if time.monotonic() >= deadline:
                    raise RuntimeError(f"native publication/operator completion timed out {count}/{tier*PUBLICATION_WAVES*2}")
                time.sleep(.025)
            commands = [{**future.result(), "kind":kind} for kind, future in jobs]
        wait_for(lambda: all(row["verified"] for row in followthrough(lab, targets)),
                 timeout=240, interval=.1, description="durable operator effects")
        effects = followthrough(lab, targets)
        traces = writer_timings(lab,0,epoch_zero=wall_at_zero)
        for entry in commands:
            case=targets[entry["ordinal"]][entry["kind"]]
            journal_ok,domain_ok,journal=verify(lab,case,entry["kind"])
            if not journal_ok or not domain_ok:
                raise RuntimeError("operator command lacks one verified native journal/result")
            entry["request_id"]=case["args"]["caller_request_id"]
            entry["journal_id"]=journal
            entry["writer_timing"]=traces.get(hashlib.sha256(journal.encode()).hexdigest()[:16])
            if entry["writer_timing"] is None:
                raise RuntimeError("native DbWriter trace missing for command")
        events = lab.log_events()
        accepted = []
        for run, _, hashes in runs:
            for (stage, name), expected in hashes.items():
                row = lab.read(
                    "SELECT g.generation,g.agent_execution_id,g.created_at,s.received_at_ms FROM "
                    "workflow_output_generations g JOIN workflow_output_submissions s "
                    "ON s.run_id=g.run_id AND s.agent_execution_id=g.agent_execution_id "
                    "JOIN workflow_output_versions v ON v.run_id=g.run_id AND v.generation=g.generation "
                    "JOIN stage_executions e ON e.id=g.stage_execution_id "
                    "WHERE g.run_id=? AND e.stage_id=? AND v.name=?", (run, stage, name),
                )
                # Each parallel stage contains two independent native generations.
                matching = []
                for record in row:
                    value = version(lab.client, run, record["generation"], name)
                    if value.get("agent_execution_id") == record["agent_execution_id"] and value["sha256"] == expected:
                        matching.append((record, value))
                if len(matching) != 1:
                    raise RuntimeError("native accepted generation or body differs")
                record, value = matching[0]
                if hashlib.sha256(value["content"].encode()).hexdigest() != expected:
                    raise RuntimeError("accepted content checksum differs")
                accepted.append({
                    "run_id":run,"stage":stage,"name":name,"generation":record["generation"],
                    "agent_execution_id":record["agent_execution_id"],"sha256":expected,
                    "received_at_ms":record["received_at_ms"],
                })
        log = (lab.root / "daemon.log").read_text(errors="replace")
        commit_times = {}
        arrival_times = {}
        for line in log.splitlines():
            if "review_storage_native_arrival" in line:
                clean=re.sub(r"\x1b\[[0-9;]*m", "", line)
                execution=re.search(r"agent_execution_id[=:]\s*([0-9a-f-]{36})",clean)
                stamp=re.search(r"native_received_at_ms[=:]\s*(\d+)",clean)
                if execution and stamp:
                    arrival_times.setdefault(execution[1],int(stamp[1]))
            if "review_storage_native_acceptance" not in line:
                continue
            clean = re.sub(r"\x1b\[[0-9;]*m", "", line)
            execution = re.search(r"agent_execution_id[=:]\s*([0-9a-f-]{36})", clean)
            stamp = re.search(r"native_accepted_at_ms[=:]\s*(\d+)", clean)
            if execution and stamp:
                commit_times[execution[1]] = int(stamp[1])
        for record in accepted:
            stamp = commit_times.get(record["agent_execution_id"])
            arrival=arrival_times.get(record["agent_execution_id"])
            if not stamp or not arrival:
                raise RuntimeError("native arrival/commit timing receipt missing")
            record["database_received_at_ms"]=record["received_at_ms"]
            record["received_at_ms"]=arrival
            record["fresh_publication_ms"] = stamp - arrival
            if record["fresh_publication_ms"] < 0:
                raise RuntimeError("native timing clock moved backwards")
        visible_wall_ms=(wall_at_zero + (continued_visibility_at or time.monotonic())-zero)*1000
        continued_verified=continued_visibility_at is not None and any(commit_times[row["agent_execution_id"]]>visible_wall_ms for row in accepted)
        if abs((time.time()-start_wall) - (time.monotonic()-start_clock)) > .05:
            raise RuntimeError("measurement clock drift exceeds 50ms")
        # Run after primary timings: observe checkpoint catch-up separately from WAL file allocation.
        checkpoint_started=time.monotonic()
        with sqlite3.connect(lab.database,timeout=2) as checkpoint_connection:
            checkpoint=checkpoint_connection.execute("PRAGMA wal_checkpoint(PASSIVE)").fetchone()
        checkpoint_ms=(time.monotonic()-checkpoint_started)*1000
        postgres_after=postgres_statistics(container)
        result = {
            "postgres_before":postgres_before,"postgres_after":postgres_after,
            "postgres_resource_samples":postgres_resource_samples,"postgres_resource_errors":postgres_resource_errors,
            "postgres_wal_delta_bytes":postgres_after.get("wal_bytes",0)-postgres_before.get("wal_bytes",0),
            "resource_samples":resource_samples,
            "cpu_peak_percent":max(row["cpu_percent"] for row in resource_samples),
            "memory_peak_bytes":max(row["rss_bytes"] for row in resource_samples),
            "disk":{"sqlite_database_bytes":lab.database.stat().st_size,
                "local_files_total_bytes":tree_bytes(lab.root),
                "postgres_database_bytes":postgres_after.get("database_bytes"),
                "postgres_history_bytes":postgres_after.get("table_bytes"),
                "postgres_index_bytes":postgres_after.get("index_bytes")},
            "checkpoint":{"busy":checkpoint[0],"wal_frames":checkpoint[1],"checkpointed_frames":checkpoint[2],"elapsed_ms":checkpoint_ms},
            "run_list_p95_ms":percentile(list_latencies,95),
            "exact_read_p95_ms":percentile(exact_latencies,95),
            "backend":backend,"concurrency":tier,"active_acp":tier*2,
            "accepted":accepted,"commands":commands,"effects":effects,"wal_peak_bytes":peak,
            "fresh_publication_p50_ms":percentile([row["fresh_publication_ms"] for row in accepted],50),
            "fresh_publication_p95_ms":percentile([row["fresh_publication_ms"] for row in accepted],95),
            "fresh_publication_p99_ms":percentile([row["fresh_publication_ms"] for row in accepted],99),
            "operator":{},
            "errors":len([event for event in events if event["type"] in ("submit_error","fixture_error")]) + sum(not row["accepted"] for row in commands) + len(native_work_item_failures(lab, initial_failed)),
            "fixture_root":str(lab.root),"wall_at_zero":wall_at_zero,
            "db2_marked_generations":marked,"db2_accepted_at_release":accepted_at_release,
            "db2_continued_publication_after_visibility":continued_verified,
            "db2_continued_visibility_after_release_ms":(continued_visibility_at-release)*1000 if continued_visibility_at else None,
            "db2_visible_after_release_ms":(visible_at-release)*1000 if visible_at else None,
            "db2_last_pending_response_after_release_ms":max(
                [row["reply_ms"]-(release-zero)*1000 for row in commands
                 if row["send_ms"]<=(release-zero)*1000<row["reply_ms"]],default=0),
        }
        writer_queues=[row["writer_timing"]["queue_wait_ms"] for row in commands]
        writer_locks=[row["writer_timing"].get("lock_wait_ms",0) for row in commands]
        result["writer_queue"]={f"p{n}_ms":percentile(writer_queues,n) for n in (50,95,99)}
        result["writer_lock"]={f"p{n}_ms":percentile(writer_locks,n) for n in (50,95,99)}
        result["writer_health"]="critical" if result["writer_queue"]["p95_ms"]>=500 else "warning" if result["writer_queue"]["p95_ms"]>=100 else "healthy"
        for kind in ("approve", "retry"):
            values = [entry for entry in commands if entry["kind"]==kind]
            durations = [entry.get("elapsed_ms",entry.get("latency_ms",entry.get("duration_ms"))) for entry in values]
            if any(value is None for value in durations):
                raise RuntimeError(f"command timing result shape unsupported {list(values[0])}")
            result["operator"][kind] = {"p50_ms":percentile(durations,50),"p95_ms":percentile(durations,95),"p99_ms":percentile(durations,99)}
            outcomes = []
            for value in values:
                observed = next(row for row in effects
                    if row["command"] == kind and row["run_id"] == targets[value["ordinal"]][kind]["run"])
                finished = datetime.datetime.fromisoformat(observed["followthrough_utc"].replace("Z", "+00:00")).timestamp() if kind == "approve" else None
                if finished is None:
                    pending = lab.read("SELECT requested_at FROM approvals WHERE run_id=? AND decision='requested'", (observed["run_id"],))
                    if len(pending) != 1:
                        raise RuntimeError("retry effect missing exact approval")
                    finished = datetime.datetime.fromisoformat(pending[0]["requested_at"].replace("Z", "+00:00")).timestamp()
                outcomes.append((finished-wall_at_zero)*1000-value["send_ms"])
            result["operator"][kind]["effect_p95_ms"] = percentile(outcomes,95)
            result["operator"][kind]["effect_p99_ms"] = percentile(outcomes,99)

        write(output / "window.json", result)
        shutil.copyfile(lab.root / "daemon.log", output / "daemon.log")
        return result
    except BaseException as error:
        # Preserve evidence before finally removes the owned fixture, including
        # RPC failures that prevent the next native-failure poll from running.
        diagnosis = {"error_type": type(error).__name__, "error": str(error),
                     "measured_window_started": (lab.root / "window-start").exists(),
                     "elapsed_seconds": time.monotonic() - start_clock,
                     "resource_samples": resource_samples,
                     "postgres_resource_samples": postgres_resource_samples,
                     "postgres_resource_errors": postgres_resource_errors,
                     "run_list_latencies_ms": list_latencies}
        try:
            if lab.database.exists():
                diagnosis["failed_work_items"] = native_work_item_failures(lab, initial_failed)
                failure_db = output / "failure.db"
                if not failure_db.exists():
                    with sqlite3.connect(lab.database) as source, sqlite3.connect(failure_db) as target:
                        source.backup(target)
        except Exception as capture_error:
            diagnosis["capture_error_type"] = type(capture_error).__name__
        write(output / "collection-failure.json", diagnosis)
        raise
    finally:
        if reader is not None:
            try:
                reader.rollback()
            except sqlite3.Error:
                pass
            reader.close()
        stop_sampler.set()
        sampler.join(timeout=12)
        lab.stop()
        if (lab.root / "daemon.log").exists():
            shutil.copyfile(lab.root / "daemon.log", output / "daemon.log")
        if lab.root.exists():
            shutil.rmtree(lab.root, ignore_errors=True)


def compare(windows):
    failures = []
    for tier in (1, 10):
        control = [row for row in windows if row["concurrency"]==tier and row["backend"]=="sqlite_indexed_v1"]
        trial = [row for row in windows if row["concurrency"]==tier and row["backend"]=="postgresql_v1"]
        if len(control)<3 or len(trial)<3:
            failures.append(f"insufficient paired repeats at {tier}")
            continue
        if tier==10:
            limit=max(row["fresh_publication_p95_ms"] for row in control)
            if any(row["fresh_publication_p95_ms"]>=limit for row in trial):
                failures.append("fresh_publication_p95_regressed")
        for kind in ("approve","retry"):
            for percentile_name in ("p95_ms","p99_ms","effect_p95_ms","effect_p99_ms"):
                limit=max(row["operator"][kind][percentile_name] for row in control)
                if any(row["operator"][kind][percentile_name]>limit for row in trial):
                    failures.append(f"{tier}:{kind}:{percentile_name}:response_regressed")
            if any(row["operator"][kind]["p95_ms"]>=2000 for row in trial):
                failures.append(f"{tier}:{kind}:response_exceeds_2s")
    if any(row["db2_visible_after_release_ms"] is None or row["db2_visible_after_release_ms"]>30000 or
           not row["db2_continued_publication_after_visibility"] or
           row["db2_continued_visibility_after_release_ms"] is None or
           row["db2_continued_visibility_after_release_ms"]>30000 or
           row["db2_last_pending_response_after_release_ms"]>30000 for row in windows):
        failures.append("search_or_pending_commands_exceed_30s_after_release")
    if any(row["writer_queue"]["p95_ms"]>=500 or row["writer_lock"]["p95_ms"]>=500 for row in windows):
        failures.append("writer_wait_exceeds_storage_health_500ms")
    if any(row["run_list_p95_ms"]>=500 for row in windows):
        failures.append("run_list_exceeds_storage_health_500ms")
    if any(row["postgres_resource_errors"] or not row["postgres_resource_samples"] for row in windows):
        failures.append("postgres_resource_measurement_failed")
    if any(row["errors"] for row in windows):
        failures.append("native_fixture_errors")
    if any(row["wal_peak_bytes"]>=128*1024*1024 for row in windows):
        failures.append("sqlite_wal_warning")
    return {"passed":not failures,"failures":failures,"windows":windows}


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("--binary",required=True,type=Path)
    parser.add_argument("--postgres-port",required=True,type=int)
    parser.add_argument("--postgres-container",required=True)
    parser.add_argument("--out",required=True,type=Path)
    parser.add_argument("--budgets",required=True,type=Path)
    args=parser.parse_args()
    args.out.mkdir(parents=True,exist_ok=True)
    budgets=read(args.budgets)
    registration={"binary_sha256":hashlib.sha256(args.binary.read_bytes()).hexdigest(),
                  "tiers":list(TIERS),"publication_waves":PUBLICATION_WAVES,"pairs":3,"order":["SP","PS","SP"],"budgets":budgets,
                  "collection_timeout_seconds":COLLECTION_TIMEOUT_SECONDS,
                  "tier_order_reason":"saturated native recovery is checked before low-concurrency repeats",
                  "providers":{"alpha":"codex", "beta_first_eight":"claude", "beta_last_two":"gemini"},
                  "scheduler":"native daemon default capacity, matched in both arms",
                  "endpoint":"API handler arrival through native post-SQLite-commit receipt readiness"}
    write(args.out/"registration.json",registration)
    windows=[]
    try:
        for tier in TIERS:
            for repeat,order in enumerate(("SP","PS","SP"),1):
                for arm in order:
                    if shutil.disk_usage(ROOT).free<budgets["minimum_free_disk_bytes"]:
                        raise RuntimeError("operating_budget_exceeded: free disk")
                    backend="sqlite_indexed_v1" if arm=="S" else "postgresql_v1"
                    print(f"Native tier={tier} pair={repeat} backend={backend}",flush=True)
                    windows.append(window(args.binary,args.postgres_port,backend,tier,args.out/f"{tier}-{repeat}-{arm}",args.postgres_container))
                    write(args.out/"comparison.json",compare(windows))
        comparison=compare(windows)
        write(args.out/"comparison.json",comparison)
        return 0 if comparison["passed"] else 1
    except Exception as error:
        result=compare(windows)
        result["passed"]=False
        result["failures"].append(str(error))
        write(args.out/"comparison.json",result)
        raise


if __name__=="__main__":
    raise SystemExit(main())
