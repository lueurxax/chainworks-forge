"""Synthetic replay contracts. No generated row here is evidence of a candidate run."""
from pathlib import Path
import copy
import hashlib
import json
import runpy
import tempfile
import unittest
from unittest.mock import patch


HERE = Path(__file__).resolve().parent
rules = runpy.run_path(str(HERE/"review-storage-v6.py"))
boundary = runpy.run_path(str(HERE/"review-storage-execution-boundary.py"))
observer = boundary["observer"]


class WindowIsolation(unittest.TestCase):
    def test_isolated_server_cannot_change_or_return_in_a_later_series(self):
        reader = rules["READER"]
        data = {"system_identifier": "7491734053434366789"}
        window = {"postgres_before": data, "postgres_after": data.copy()}
        seen = set()
        self.assertEqual(reader["bind_server"](window, seen), data["system_identifier"])
        with self.assertRaisesRegex(ValueError, "reused PostgreSQL"):
            reader["bind_server"](window, seen)
        window["postgres_after"]["system_identifier"] = "7491734053434366790"
        with self.assertRaisesRegex(ValueError, "changed PostgreSQL"):
            reader["bind_server"](window, set())
        del window["postgres_before"]["system_identifier"]
        with self.assertRaisesRegex(ValueError, "changed PostgreSQL"):
            reader["bind_server"](window, set())

    def test_owner_requires_same_server_and_verified_seed_after_shutdown(self):
        reader = rules["READER"]
        data = {"system_identifier": "7491734053434366789","seed_seal":"a"*64}
        window = {"postgres_before": data, "postgres_after": data,
                  "physical_postgresql_instance":"fresh_initdb",
                  "review_observations":{"setup":{"store_instance":{"accepted_snapshot_sha256":"a"*64}}}}
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name)
            with self.assertRaises(FileNotFoundError):
                reader["window_owner"](folder, window)
            proof = folder / "postgresql-owner.json"
            proof.write_text(json.dumps({"system_identifier":"7491734053434366790"}))
            with self.assertRaisesRegex(ValueError, "owner server"):
                reader["window_owner"](folder, window)
            proof.write_text(json.dumps(data))
            self.assertEqual(reader["window_owner"](folder, window), data)


class RuntimeEvidence(unittest.TestCase):
    def test_idle_slot_before_launch_does_not_skip_or_retry_a_busy_window(self):
        pipe = rules["PIPELINE"]
        with patch.object(pipe["os"], "getloadavg", side_effect=[(8,3,2),(9,2,1),(7,4,3)]), \
             patch.object(pipe["time"], "sleep") as pause:
            record = pipe["host_slot"](8)
        self.assertEqual(pause.call_count, 2)
        self.assertEqual([x["load_1m"] for x in record], [8,9,7])
        pipe["verify_slot"](record, 8)
        with self.assertRaises(ValueError):
            pipe["verify_slot"](record[:-1], 8)
        with self.assertRaises(ValueError):
            pipe["verify_slot"](record, 16)

    def test_runtime_requires_the_registered_launch_and_original_daemon_log(self):
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name).resolve()
            home = folder/"load"/"10-1-P"
            home.mkdir(parents=True)
            signal = b" INFO control_plane: SIGTERM received\n"
            log = home/"daemon.log"
            log.write_bytes(signal * 3)
            trial = {"host":{"cpus":8},"registered_ns":1}
            expected = rules["PIPELINE"]["runtime_events"](log)
            server = {"window":home.name, "lane":"load", "cpus":8,
                      "trial_sha256":rules["seal"](folder/"trial.json",trial),
                      "backend":"postgresql_v1","container_sha256":"a"*64,
                      "launch_ns":3,"ready_ns":4,"samples":[{"observed_ns":2,"load_1m":1.0}]}
            path = home.with_suffix(".server.json")
            raw = {"server_sha256":rules["seal"](path,server),
                   "effect_clock_zero":1.0,"runtime_events":expected}
            self.assertEqual(rules["verify_runtime"](home,raw,trial),expected)
            log.write_bytes(signal * 3 + b" WARN timed out\n")
            with self.assertRaisesRegex(ValueError, "changed daemon"):
                rules["verify_runtime"](home,raw,trial)
            path.write_text(json.dumps(dict(server,window="10-1-R")))
            raw["server_sha256"] = rules["digest"](path)
            with self.assertRaisesRegex(ValueError, "unbound server"):
                rules["verify_runtime"](home,raw,trial)

    def test_background_deadline_is_independent_of_command_status(self):
        check = rules["PIPELINE"]["runtime_events"]
        signal = b" INFO control_plane: SIGTERM received\n"
        deferred = b" WARN Deferred cleanup timed out before begin\n"
        err = b" ERROR db::writer: DbWriter: write failed\n"
        stop = b" ERROR engine::executor: Work item failed error=source_dispatch_stopping\n"
        normal=signal*3
        with tempfile.TemporaryDirectory() as name:
            path=Path(name)/"daemon.log"
            path.write_bytes(normal+stop)
            self.assertEqual(check(path)["blocking"],[4])
            path.write_bytes(deferred+err+normal)
            self.assertEqual(check(path)["blocking"],[1,2])
            path.write_bytes(normal+deferred)
            self.assertEqual(check(path)["blocking"],[4])
            path.write_bytes(signal)
            with self.assertRaisesRegex(ValueError,"stop"):
                check(path)


class PeerBinding(unittest.TestCase):
    def test_registered_peer_required_for_every_series(self):
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name).resolve()
            trial = {"peer_sha256": hashlib.sha256(b"first").hexdigest()}
            path = folder / "load-peer"
            path.write_bytes(b"first")
            self.assertEqual(rules["registered_peer"](folder,trial),path)
            path.write_bytes(b"second")
            with self.assertRaisesRegex(ValueError, "changed workload peer"):
                rules["registered_peer"](folder,trial)
            path.unlink()
            path.symlink_to(folder/"second")
            (folder/"second").write_bytes(b"first")
            with self.assertRaisesRegex(ValueError, "unbound input"):
                rules["registered_peer"](folder,trial)


def native_reader_fixture():
    """Exercise Python serialization and the Rust consumer with sub-ms precision."""
    windows, samples = [], {}
    for index, name in enumerate(rules["schedule"]()):
        tier = int(name.split("-")[0])
        samples[name] = {}
        operators = {}
        for kind in rules["COMMANDS"]:
            data = [dict(response_latency_ms=10.4 + (index + i)/7,
                         effect_latency_ms=33.2 + (index + i)/11) for i in range(20)]
            samples[name][kind] = data
            operators[kind] = {key: rules["distribution"]([s[key+"_latency_ms"] for s in data])
                               for key in ("response", "effect")}
        windows.append(dict(directory=name, backend="postgresql_v1", concurrency=tier,
                            active_acp=tier*2, instance=str(index), errors=0,
                            window_sha256=hashlib.sha256(name.encode()).hexdigest(),
                            started_ns=2*index+1, ended_ns=2*index+2, wal_peak_bytes=1,
                            writer_queue=dict(p95_ms=2), writer_lock=dict(p95_ms=3),
                            run_list_p95_ms=4, global_lock_p95_max_ms=5, operator=operators,
                            fresh_publication_p95_ms=438, runtime_events=dict(blocking=[]),
                            shutdown=dict(passed=True, interrupted=tier*2, resumed_receipts=tier*2,
                                          rejected_without_effect=1, accepted=tier*40)))
    metrics, regressions = rules["calculate"](samples)
    return dict(schema_version="review_storage_comparison_v6", revision=rules["REVISION"],
                declaration_sha256=rules["DECLARATION"], reference_sha256=rules["REFERENCE_SHA256"],
                phase="load", windows=windows, metrics=metrics, passed=not regressions,
                failures=[], regressions=regressions, response_diagnostics=rules["reply_diagnostics"](metrics))


class Statistics(unittest.TestCase):
    def setUp(self):
        self.rows={name:{kind:[dict(effect_latency_ms=1,response_latency_ms=1) for i in range(20)]
            for kind in ("retry","approve")} for name in rules["schedule"]()}

    def test_calendar_and_reference(self):
        self.assertEqual(list(self.rows),[f"{t}-{n}-P" for t in (10,1) for n in range(1,11)])
        ref=rules["reference"]()
        self.assertEqual(ref["publication_p95_limit_ms"],439)
        self.assertEqual(len(ref["metrics"]),16)
        self.assertEqual(sum(int(name.split("-")[0])*rules["READER"]["PUBLICATIONS_PER_RUN"]
            for name in self.rows),4400)

    def test_fixed_limits_and_ties_for_each_rank(self):
        for key in rules["metric_keys"]():
            tier,kind,endpoint,rank=key.split(":")
            threshold=rules["reference"]()["metrics"][key]["limit_ms"]
            rows=copy.deepcopy(self.rows)
            data=[r for name in rows if name.startswith(tier+"-") for r in rows[name][kind]]
            target=190 if rank=="p95" else 198
            for row in data[target-1:]:
                row[endpoint+"_latency_ms"]=threshold
            summary,failed=rules["calculate"](rows)
            self.assertEqual(summary[key]["candidate_ms"],threshold)
            self.assertEqual(summary[key]["count"],200)
            self.assertTrue(summary[key]["within"])
            self.assertNotIn(key,failed)
            for row in data[target-1:]:
                row[endpoint+"_latency_ms"]+=0.1
            summary,failed=rules["calculate"](rows)
            self.assertFalse(summary[key]["within"])
            self.assertEqual(key in failed,endpoint=="effect")
            self.assertEqual(key in rules["reply_diagnostics"](summary),endpoint=="response")

    def test_absolute_p95_and_strict_publication(self):
        check=rules["classify_window"]
        window=dict(concurrency=10,fresh_publication_p95_ms=438.99,
            operator={k:{"response":{"p95_ms":1999.99}} for k in ("approve","retry")})
        self.assertFalse(check(window,[]))
        window["fresh_publication_p95_ms"]=439
        self.assertIn("fresh_publication_p95_regressed",check(window,[]))
        window["concurrency"]=1
        self.assertFalse(check(window,[]))
        for kind in window["operator"]:
            window["operator"][kind]["response"]["p95_ms"]=2000
            self.assertIn(kind+":response_exceeds_2s",check(window,[]))

    def test_bad_values_and_incomplete_windows(self):
        for v in [True,None,-1,float("inf"),float("nan")]:
            rows=copy.deepcopy(self.rows)
            rows["10-1-P"]["retry"][0]["response_latency_ms"]=v
            with self.assertRaises(ValueError):
                rules["calculate"](rows)
        self.rows["1-1-P"]["approve"].pop()
        with self.assertRaises(ValueError):
            rules["calculate"](self.rows)
        del self.rows["1-1-P"]
        with self.assertRaises(ValueError):
            rules["calculate"](self.rows)

    def test_stale_reference_or_receipt_is_never_accepted(self):
        with tempfile.TemporaryDirectory() as name:
            folder=Path(name).resolve()
            forged=folder/"modified.json"
            forged.write_text(json.dumps({**rules["reference"](),"publication_p95_limit_ms":500}))
            with patch.dict(rules["reference"].__globals__,REFERENCE=forged):
                with self.assertRaises(ValueError):
                    rules["reference"]()
            for v in range(1,6):
                (folder/"receipt.json").write_text(json.dumps({"schema_version":f"review_storage_gate_receipt_v{v}"}))
                with self.assertRaises(ValueError):
                    rules["verify_qualification"](folder)

class TraceReplay(unittest.TestCase):
    def setUp(self):
        self.meta = {"records":6, "launch":"a"*32, "invalid":0, "cdhash":"b"*40}
        self.launches = [["daemon",20,0]]
        self.raw = [
            [1,0,10,"exec",19,1,20,2,19,1,"b"*40,"daemon"],
            [2,0,11,"open",20,2,[["c"*64,"file"]]],
            [3,0,13,"fork",20,2,21,3,20,2,"b"*40,"other"],
            [4,0,15,"close",21,3,[["c"*64,"file"]]],
            [5,0,16,"exit",21,3,9],
            [6,1,18,"exit",20,2,0]]
        self.api = [[0,9,20,2,"attach","a"*32], [1,12,21,3,"attach","a"*32],
                    [2,17,21,3,"detach","a"*32], [3,19,20,2,"detach","a"*32]]

    def check(self):
        return observer["replay"](self.raw,self.meta,self.launches,[21],self.api)

    def test_matrix_checks_each_timed_observer_binding_against_its_subscription(self):
        timing = {"driver_exit_ns": 10, "target_exits": [{"exit_ns": 8}]}
        stamp = {"start_ns": 1, "end_ns": 9, "binary_sha256": "a"*64}
        trial = {"source_sha256": "b"*64}
        with tempfile.TemporaryDirectory() as tmp, \
                patch.dict(rules["PIPELINE"], verify_marker=lambda *_: None), \
                patch.dict(rules["OBSERVER"], timeline=lambda *_: timing, capture_digest=lambda *_: "c"*64):
            directory = Path(tmp).resolve()
            (directory/"observation").mkdir()
            for name in rules["schedule"]():
                label = name.lower()
                events = observer["events_for"](label)
                binding = dict(scope=label, events=events, source_sha256=trial["source_sha256"],
                               declaration_sha256=rules["DECLARATION"], started_ns=2,
                               binary_sha256="a"*64, end_binary_sha256="a"*64,
                               es_sha256="c"*64, records=4, launch="d"*32)

                def check(**changes):
                    meta = directory/"observation"/(label+".json")
                    meta.write_text(json.dumps({**binding, **changes}))
                    return rules["observation"](directory, directory/name, stamp, trial,
                                                {"effect_clock_zero": 5e-9})

                self.assertEqual(check()["records"], 4)
                for change in ({"events": observer["EVENTS"]}, {"events": events.split(",", 1)[1]},
                               {"started_ns": 6}, {"es_sha256": "e"*64}, {"scope": "operator"}):
                    with self.assertRaisesRegex(ValueError, "observer, workload or input changed"):
                        check(**change)

    def test_timed_windows_keep_process_and_file_evidence_with_a_fixed_subscription(self):
        for label in ("identity-initial", "denial-control", "operator", "outage",
                      "installation", "10-11-p", "10-0-p", "10-1-p-other"):
            self.assertEqual(observer["events_for"](label), observer["EVENTS"])
        for tier in (10, 1):
            for window in range(1, 11):
                events = observer["events_for"](f"{tier}-{window}-p")
                self.assertEqual(set(observer["EVENTS"].split(",")) - set(events.split(",")),
                                 {"lookup", "write", "readlink", "getattrlist", "readdir"})
                self.assertTrue({"exec", "fork", "exit", "open", "close", "create", "access", "stat",
                                 "mmap", "rename", "unlink"} <= set(events.split(",")))
        self.meta.update(scope="10-1-p", events=events)
        self.raw[1][-1][0][1] = "sqlite"
        result = self.check()
        self.assertIn("timed_file_events_limited", result["gaps"])
        self.assertEqual(result["attempts"], 1)
        self.assertEqual(result["sqlite_file_events"], {"open": 1})
        self.meta["events"] = "exec,fork,exit"
        with self.assertRaises(ValueError):
            self.check()
        self.meta["events"] = events
        self.raw[1][3] = "lookup"
        with self.assertRaises(ValueError):
            self.check()

    def test_missing_exit_is_diagnostic_but_wrong_exit_blocks(self):
        self.raw.pop()
        self.assertIn("missing_launch_event",self.check()["gaps"])
        self.assertNotIn("launch_or_exit_mismatch",self.check()["gaps"])
        self.raw.append([6,1,18,"exit",20,2,9])
        self.assertIn("launch_or_exit_mismatch",self.check()["gaps"])

    def test_complete_replay_and_event_or_child_loss(self):
        self.assertEqual(self.check()["gaps"],[])
        original = self.raw[:]
        for i in range(len(original)):
            self.raw = original[:i] + original[i+1:]
            self.assertTrue(self.check()["gaps"])
        self.raw = [row for row in original if row[4]!=21 and row[3]!="fork"]
        self.assertIn("missing_acp_child",self.check()["gaps"])

    def test_relay_pid_requires_the_registered_executable(self):
        def replay(code):
            return observer["replay"](self.raw, self.meta, self.launches, [21], self.api, peer_cdhash=code)
        self.assertIn("missing_peer_exec", replay("b"*40)["gaps"])
        self.raw[2][3] = "exec"
        self.raw[2][1] = 1
        self.assertFalse(replay("b"*40)["gaps"])
        self.assertIn("acp_image_mismatch", replay("e"*40)["gaps"])

    def test_incomplete_stream_preserves_later_witnessed_attempt(self):
        self.api[1] = [2,14,21,3,"entry","memory"]
        result = self.check()
        self.assertIn("api_sequence_or_identity",result["gaps"])
        self.assertEqual(result["sqlite_api_entries"],{"memory":1})
        self.assertEqual(result["attempts"],1)

    def test_positive_attempt_and_gap_remain_independent(self):
        for kind in ("memory","before_vfs","background_write","open"):
            self.api.insert(2,[2,14,21,3,"entry",kind])
            self.api[3][0],self.api[4][0] = 3,4
            result = self.check()
            self.assertEqual(result["attempts"],1)
            self.assertFalse(result["gaps"])
            self.api.pop(2)
        self.raw[1][-1][0][1] = "sqlite"
        self.api = []
        result = self.check()
        self.assertEqual(result["attempts"],1)
        self.assertIn("api_including_memory_and_pre_vfs",result["gaps"])

    def test_mismatched_executable_pid_or_truncated_crash_tail(self):
        for index, field, value in [(0,10,"f"*40), (3,5,4), (5,6,9), (3,1,9)]:
            old = self.raw[index][field]
            self.raw[index][field] = value
            self.assertTrue(self.check()["gaps"])
            self.raw[index][field] = old
        del self.api[2]
        self.assertTrue(self.check()["gaps"])

    def test_scope_and_final_replay_require_every_production_launch(self):
        # Substitute unrelated backup, platform and database checks only in
        # this unit test. The scope decision must still replay each event.
        with tempfile.TemporaryDirectory() as work:
            root = Path(work).resolve()
            receipt, operator = runpy.run_path(str(HERE/"review-storage-execution-boundary-test.py"))["_gate"](root)
            receipt.update(schema_version=boundary["V6"], declaration_sha256=rules["DECLARATION"],
                           revision=rules["REVISION"], credential_mode="isolated-fixture")
            operator.update(schema_version="review_storage_operator_check_v2",
                            postgres_archive_event_ids=list(range(1,19)))
            (root/"operator/operator-check.json").write_text(json.dumps(operator))
            (root/"operator/daemon.log").write_text("")
            rules["seal"](root/"execution-audit.json", {"negative_control":{"fixture":True}})
            receipt["matrices_sha256"] = rules["seal"](root/"matrix-replay.json", {"passed":True})
            evidence = {}
            def inspect(directory, data, label, hashes, *, control=None):
                result = observer["replay"](evidence.get(label,self.raw), self.meta, self.launches, [21], self.api)
                return dict(result, launch=hashlib.sha256(label.encode()).hexdigest()[:32])
            # runpy returns a copy. Patch globals of the loaded functions.
            env = boundary["assess"].__globals__
            with patch.dict(observer, inspect=inspect), patch.dict(env,
                    _cold_restore=lambda data: {}, _audit_gaps=lambda *args: [],
                    verify_outage=lambda *args: {}, _check_matrix=lambda *args: {},
                    runpy=unittest.mock.Mock(run_path=lambda path: {**rules,"verify_matrices":lambda *args: {"passed":True}})):
                scope = boundary["assess"](root,receipt)
                self.assertEqual(scope["trace_gaps"],[])
                self.assertTrue(scope["passed"])
                self.assertEqual(set(scope["observations"]), {"denial-control","operator"})
                rules["seal"](root/"execution-boundary.json", scope)
                final = boundary["assess_final"](root, receipt)
                self.assertTrue(final["passed"],final["trace_gaps"])
                required = {"denial-control","operator","outage","identity-initial","identity-final","installation",
                            "packaged-initial","packaged-negative","packaged-credential"}
                required.update(name.lower() for name in rules["schedule"]("load") if name.endswith("-P"))
                self.assertEqual(set(final["observations"]), required)
                evidence["1-10-p"] = self.raw[:-1]
                evidence["outage"] = [row for row in self.raw if row[4] != 21 and row[3] != "fork"]
                failed = boundary["assess_final"](root, receipt)
                self.assertTrue(failed["passed"],failed)
                self.assertFalse(failed["trace_complete"])
                self.assertEqual(failed["hold_reasons"], [])
                self.assertEqual(failed["diagnostics"], ["execution_trace_incomplete"])
                self.assertTrue(boundary["verified_boundary"](failed,final=True))
                for change in (dict(trace_complete=True), dict(diagnostics=[]), dict(operator_verified=False),
                               dict(evidence_errors=["es_digest_mismatch"]), dict(trace_gaps=["unknown"]),
                               dict(schema_version="review_storage_execution_boundary_final_v5"),
                               dict(sqlite_physical_lock_count=1), dict(observations={})):
                    self.assertFalse(boundary["verified_boundary"](dict(failed,**change),final=True), change)
                self.assertIn("1-10-p:es_missing_start_or_exit",failed["trace_gaps"])
                self.assertIn("outage:missing_acp_child",failed["trace_gaps"])
                self.assertTrue(boundary["assess"](root, receipt)["passed"])
                evidence["operator"] = copy.deepcopy(self.raw)
                evidence["operator"][1][-1][0][1] = "sqlite"
                self.assertEqual(boundary["assess"](root, receipt)["hold_reasons"],["sqlite_execution_dependency"])
                final = boundary["assess_final"](root, receipt)
                self.assertEqual(final["hold_reasons"],["sqlite_execution_dependency","native_behavioral_proof_missing"])
                self.assertIn("operator_capture_changed",final["evidence_errors"])
                evidence.clear()
                (root/"matrix-replay.json").unlink()
                missing = boundary["assess_final"](root,receipt)
                self.assertEqual(missing["hold_reasons"], ["native_behavioral_proof_missing"])
                self.assertIn("matrix_replay_unverified",missing["evidence_errors"])

    def test_only_coverage_gaps_are_diagnostics(self):
        for gap in ("es_digest_mismatch","candidate_image_mismatch","acp_image_mismatch","unverified_api_source",
                    "missing_peer_witnesses","launch_witness_missing","installation_evidence_changed","unknown"):
            result = dict(hold_reasons=[], trace_gaps=[], evidence_errors=[], operator_verified=True,
                          evidence_sha256={})
            with patch.dict(observer, inspect=lambda *a, **k: dict(launch="scope", attempts=0,
                            gaps=["api_including_memory_and_pre_vfs", gap])):
                boundary["_replay"](None,result,{},"operator")
            decision = boundary["_verdict"](result)
            self.assertEqual(decision["hold_reasons"], ["native_behavioral_proof_missing"],gap)
            self.assertIn("operator:"+gap,decision["evidence_errors"])

    def test_decision_is_derived_not_echoed(self):
        for access in (False,True):
            for gap in (False,True):
                wanted = ["sqlite_execution_dependency"] if access else []
                outcome = dict(hold_reasons=["sqlite_execution_dependency"] if access else [],
                               trace_gaps=["operator:es_sequence_gap"] if gap else [],
                               evidence_errors=[], operator_verified=True)
                decision = boundary["_verdict"](outcome)
                self.assertEqual(decision["hold_reasons"], wanted)
                self.assertEqual(decision["passed"],not wanted)
                self.assertEqual(decision["trace_complete"],not gap)
                self.assertEqual(decision["diagnostics"],["execution_trace_incomplete"] if gap else [])

    def test_no_credential_or_argument_in_normalized_output(self):
        p = {"audit_token":{"pid":10,"pidversion":2},"parent_audit_token":{"pid":9,"pidversion":1},
             "executable":{"path":"/private/path"},"cdhash":"a"*40}
        row = observer["normalize"]({"global_seq_num":1,"seq_num":0,"mach_time":4,"process":p,
            "event":{"exec":{"target":p,"args":["/private/path","secret"],"env":["secret"]}}},"/private/path")
        self.assertNotIn("secret",json.dumps(row))
        self.assertNotIn("private",json.dumps(row))


class Collection(unittest.TestCase):
    def test_no_es_records_direct_launch_without_claiming_coverage(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            target = root/"control-plane"
            target.write_bytes(b"fixture")
            receipt = dict(binary_sha256=rules["digest"](target),source_sha256="b"*64)
            env = observer["record"].__wrapped__.__globals__
            with patch.dict(env, es_available=lambda: False, cdhash=lambda path: "c"*40,
                            timebase=lambda: [1,1]):
                with observer["record"](root,"identity-initial",[target],target,"b"*64) as launch:
                    self.assertEqual(launch,[target])
                hashes = {}
                result = observer["inspect"](root,receipt,"identity-initial",hashes)
                self.assertIn("es_unavailable",result["gaps"])
                self.assertEqual(set(result["gaps"])-boundary["COVERAGE_GAPS"],set())
                self.assertIsNone(result["timing"]["last_event_ns"])
                self.assertEqual(result["records"],0)
                self.assertEqual(set(hashes),{"observation/identity-initial.json"})
                (root/"observation/identity-initial.es.gz").write_bytes(b"changed")
                with self.assertRaises(ValueError):
                    observer["inspect"](root,receipt,"identity-initial",{})

    def test_driver_can_finish_after_workload_but_verification_follows_last_delivery(self):
        binding = dict(schema=observer["SCHEMA"],timebase=[1,1],started_ns=1,
                       target_exits=[[42,12,200]],last_ticks=15,last_received_ns=400,
                       written_ns=415,driver_exit_ns=402,ended_ns=420,verified_ns=425)
        env = observer["timeline"].__globals__
        with patch.dict(env, timebase=lambda: [1,1]):
            actual = observer["timeline"](binding)
            self.assertEqual(actual["drain_ms"],385/1e6)
            self.assertEqual(actual["wall_ms"],424/1e6)
            for key, value in (("last_received_ns",10), ("written_ns",399), ("verified_ns",418),
                               ("target_exits",[[42,12,10]]), ("driver_exit_ns",424)):
                with self.assertRaises(ValueError):
                    observer["timeline"](dict(binding,**{key:value}))

    def test_reject_reused_marker_or_replacement_after_collection(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work).resolve()
            rules["seal"](folder/"window.json", {"launch":"trial-a"})
            finish = rules["PIPELINE"]["finish"]
            finish(folder,{"trial":"a"},HERE/"review-storage-load.py",rules)
            path = folder/"workload-done.json"
            stamp = dict(**rules["read"](path),workload_sha256=rules["digest"](path))
            verify = rules["PIPELINE"]["verify_marker"]
            verify(folder,stamp,rules)
            with self.assertRaises(ValueError):
                verify(folder,dict(stamp,trial="b"),rules)
            with self.assertRaises(FileExistsError):
                finish(folder,{"trial":"c"},HERE/"review-storage-load.py",rules)
            path.write_bytes(path.read_bytes()+b" ")
            with self.assertRaises(ValueError):
                verify(folder,stamp,rules)


class Shutdown(unittest.TestCase):
    def setUp(self):
        stage = "60e83436-6636-4385-b9e6-42c08701c54a"
        accepted = dict(receipt_id="accepted",stage_id="wave_0",agent_execution_id="published",work_item_id="w")
        before = dict(work=[],receipts=[accepted],published=[dict(agent_execution_id="published")],
                      attempts=[],rejected_rows=0)
        before["advances"] = [dict(id="prior",run_id="run",status="completed",attempt_count=1,receipt_id="base")]
        after = copy.deepcopy(before)
        self.events = []
        for role in ("alpha","beta"):
            old = dict(id=role,stage=stage,task="tail_"+role,run_id="run",attempt_count=1,
                       status="running",agent_status="running",current_state="tail",agent="a"+role)
            new = dict(old,agent="b"+role,attempt_count=2,agent_status="completed",status="completed",
                       run_status="completed",current_state="done")
            before["work"].append(old)
            after["work"].append(new)
            after["advances"].append(dict(id="advance-after-invoke:"+role,run_id="run",status="completed",
                                          receipt_id="resume-"+role,attempt_count=1))
            for item in (old,new):
                self.events.append(dict(stage="tail",type="begin",declared_names=[],file_outputs_declared=False,
                                        agent_execution_id=item["agent"],task=item["task"],run_id="run",
                                        stage_execution_id=stage))
                attempt = dict(id=item["agent"],stage=stage)
                if item is old:
                    before["attempts"].append(dict(attempt,status="running",completed_at=None))
                after["attempts"].append(dict(attempt,status="cancelled" if item is old else "completed",
                                              completed_at="time"))
            after["receipts"].append(dict(receipt_id=role,work_item_id=role,agent_execution_id=new["agent"],
                                          run_id="run",stage_id="tail",attempt_count=2))
            self.events.append(dict(stage="tail",type="finish",agent_execution_id=new["agent"]))
        self.proof = dict(schema_version="postgresql_inflight_shutdown_v1",before=before,
                          stopped=copy.deepcopy(before),resumed=after,before_pid=43,after_pid=77,
                          stop_code=0,restart_stop_code=0,recovery_ms=708,
                          rejected=dict(code=-32000,message="unauthorized",stage_id=stage,
                                        request_id="3ec3f4db-c703-4f4b-8b12-9ef02235d40f"))
        self.reconcile = runpy.run_path(str(HERE/"review-storage-shutdown.py"))["reconcile"]

    def test_resumption_requires_unique_attempts_and_no_effect_on_denial(self):
        def replay(x):
            return self.reconcile(x,self.events,{"run"},1)
        self.assertTrue(replay(self.proof)["passed"])
        for category, mutate in [
                ("duplicates",lambda r:r["receipts"].append(r["receipts"][-1])),
                ("lost_work",lambda r:r["receipts"].pop()),
                ("unresolved",lambda r:r.update(rejected_rows=1)),
                ("unresolved",lambda r:r["advances"][1].update(status="running",receipt_id=None)),
                ("lost_work",lambda r:r["advances"].pop()),
                ("unresolved",lambda r:r["attempts"][0].update(status="running")),
                ("missing_evidence",lambda r:r["attempts"].pop())]:
            changed = copy.deepcopy(self.proof)
            mutate(changed["resumed"])
            verdict = replay(changed)
            self.assertFalse(verdict["passed"])
            self.assertTrue(verdict["issues"][category])
        with self.assertRaises(ValueError):
            replay(dict(self.proof,stop_code=-9))


class Timing(unittest.TestCase):
    def test_independent_client_and_journal_ids_reconcile_exactly_once(self):
        lines, commands = [], []
        for i in range(40):
            request, journal = f"caller-{i}",f"journal-{i}"
            commands.append(dict(request_id=request,journal_id=journal,send_ms=0,latency_ms=1,
                                 ordinal=i//2,kind=("retry","approve")[i%2]))
            tag = lambda s: hashlib.sha256(s.encode()).hexdigest()[:16]
            writer = "write_id_hash="+tag(journal)+" "
            lines.extend([
                f"operator HTTP intervals operator_request_hash={tag(request)} ingress_us=1000001 handler_us=1000002 "
                "auth_start_us=1000003 auth_end_us=1000004 dispatch_us=1000005 reply_ready_us=1000040",
                writer+"operator command preparation engine_start_us=1000006 journal_ready_us=1000007",
                writer+"PostgreSQL command executing queued_mono_us=1000008 progress_ready_us=1000009 event_mono_us=1000010",
                writer+"PostgreSQL command locked ordering_started_us=1000011 event_mono_us=1000012",
                writer+"operator PostgreSQL COMMIT commit_start_us=1000013 commit_end_us=1000037",
                writer+"PostgreSQL command committed event_mono_us=1000038"])
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            window = dict(commands=commands,effect_clock_zero=1)
            (folder/"daemon.log").write_text("\n".join(lines))
            samples = rules["operator_intervals"](folder,window)
            self.assertEqual(samples[0]["durations_us"]["commit"],24)
            self.assertEqual(sum(samples[0]["durations_us"].values()),1000)
            for changed in (lines+[lines[0]],lines[1:], [l.replace("1000037","1000039") for l in lines]):
                (folder/"daemon.log").write_text("\n".join(changed))
                with self.assertRaises((KeyError,ValueError)):
                    rules["operator_intervals"](folder,window)


if __name__ == "__main__":
    unittest.main()
