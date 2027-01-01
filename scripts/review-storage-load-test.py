#!/usr/bin/env python3
"""Pure qualification regressions; no daemon, Cargo, or PostgreSQL required."""
import copy
import importlib.util
import hashlib
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location("review_storage_load", Path(__file__).with_name("review-storage-load.py"))
LOAD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(LOAD)


class HostMonitor(unittest.TestCase):
    def test_only_the_daemon_and_its_descendants_contribute_to_each_sample(self):
        rows = "8 1 77.0 66\n9 11 1.0 2\n10 1 2.0 3\n11 10 3.0 4\n"
        with patch.object(LOAD.subprocess, "check_output", return_value=rows) as probe:
            with LOAD.resource_monitor() as monitor:
                for _ in range(2):
                    self.assertEqual(LOAD.sample_resources(monitor, 10),
                                     {"process_count": 3, "cpu_percent": 6.0, "rss_bytes": 9*1024})
        self.assertEqual(probe.call_count, 2)
        self.assertFalse(Path(monitor).exists())

    def test_missing_daemon_and_mismatched_pid_fail_closed(self):
        with patch.object(LOAD.subprocess, "check_output", return_value="10 1 3.0 4\n"):
            with self.assertRaisesRegex(RuntimeError, "missing daemon"):
                with LOAD.resource_monitor() as monitor:
                    LOAD.sample_resources(monitor, 12)
            with self.assertRaisesRegex(ValueError, "daemon changed"):
                with LOAD.resource_monitor() as monitor:
                    LOAD.sample_resources(monitor, 10)
                    LOAD.sample_resources(monitor, 11)


def compare(rows):
    failures=LOAD.validate_windows(rows)
    return dict(passed=not failures,failures=failures)


def windows():
    result = []
    for tier in (10,1):
        for repeat in range(10):
            backend = LOAD.PG_BACKEND
            result.append({
                    "concurrency": tier, "backend": backend,
                    "fresh_publication_p95_ms":10,
                    "operator": {kind: {name: 10 for name in ("p95_ms", "p99_ms", "effect_p95_ms", "effect_p99_ms")}
                                 for kind in ("approve", "retry")},
                    "db2_visible_after_release_ms": 10,
                    "db2_continued_publication_after_visibility": True,
                    "db2_continued_visibility_after_release_ms": 20,
                    "db2_last_pending_response_after_release_ms": 10,
                    "writer_queue": {"p95_ms": 10}, "writer_lock": {"p95_ms": 0},
                    "run_list_p95_ms": 10,
                    "postgres_resource_errors": [], "postgres_resource_samples": [{"cpu_percent": 1}],
                    "errors": 0, "wal_peak_bytes": 1024,
                })
    return result


def seed_sources(count=15):
    return [{"run_id":"canonical-seed", "name":f"source-{i:02}", "producing_generation":i+1,
             "source_sha256":hashlib.sha256(str(i).encode()).hexdigest()} for i in range(count)]


def complete_windows():
    result = windows()
    for row in result:
        count = row["concurrency"] * 40
        row["review_observations"] = {
            "schema_version": "review_storage_load_observations_v1",
            "mandatory_list": [{"run_id": "canonical-seed", "elapsed_ms": 1.5,
                                "observed_at_ms": 100, "item_count": 12,
                                "identity_sha256": "a" * 64}],
            "search": [{"run_id": "wave-run", "elapsed_ms": 2.5,
                        "observed_at_ms": 120, "hit_count": 2,
                        "coverage": "complete", "position": "2", "phase":"concurrent_publication"}],
            "projection_lag": [{"run_id": "wave-run", "name": "review",
                                "generation": generation + 1, "accepted_at_ms": 100,
                                "first_visible_at_ms": 120, "visibility_minus_receipt_ms": 20, "lag_ms": 20}
                               for generation in range(count)],
            "publication_count": count,
            "setup": {"origin": "completed_native_review_context_fixture_v1",
                      "run_id": "canonical-seed", "manifest_sha256": "b" * 64,
                      "accepted_identity_sha256": "a" * 64,
                      "accepted_item_count": 12, "included_in_timed_publications": False,
                      "store_instance":{"original_database_id":"1"*32,"database_id":"2"*32,
                                        "accepted_snapshot_sha256":"3"*64},
                      "accepted_source_refs":seed_sources(),
                      "public_source_verification":{"count":15,"expected_sha256":LOAD.item_identity(seed_sources()),
                                                    "observed_sha256":LOAD.item_identity(seed_sources())}},
            "mandatory_list_distribution": {"p50_ms":1.5, "p95_ms":1.5, "p99_ms":1.5},
            "search_distribution": {"p50_ms":2.5, "p95_ms":2.5, "p99_ms":2.5},
            "projection_lag_distribution": {"p50_ms":20, "p95_ms":20, "p99_ms":20},
        }
        row["accepted"] = [{"run_id":"wave-run", "name":"review", "generation":generation+1,
                            "accepted_at_ms":100} for generation in range(count)]
        row["disk_components"] = {
            "schema_version": "review_storage_load_disk_v1",
            "scope": "window_database_with_registered_native_setup",
            "unique_body_bytes": 8192,
            "body_store_file_bytes": 8192,
            "postgres_history_relation_bytes": 8192,
            "postgres_index_bytes": 4096,
            "postgres_body_payload_bytes": 8192,
            "backup_bytes": 16384,
            "backup": {"backup_id": "native-backup", "manifest_hash": "c" * 64,
                       "frontier": 5, "verified_at_ms": 200},
        }
        if row["backend"] == LOAD.PG_BACKEND:
            row["postgres_wal_delta_bytes"] = 2048
            row["disk_components"].update(execution_storage=LOAD.PG_BACKEND, postgres_search_relation_bytes=4096)
        row["effect_clock_zero"] = 100.0
        row["effect_poll_seconds"] = .025
        row["commands"],row["effects"] = [],[]
        for n in range(20):
            for kind in ("retry","approve"):
                key = f"{kind}-{n}"
                shared = {"request_id":"request-"+key,"run_id":"run-"+key,"journal_id":"journal-"+key,
                          "original_stage_execution_id":"stage-"+key}
                approval = "approval-"+key
                row["commands"].append({**shared,"ordinal":n,"kind":kind,"send_ms":10,"latency_ms":10,
                    "accepted":True,"writer_timing":{"queue_wait_ms":0},"target_approval_id":approval if kind=="approve" else None})
                row["effects"].append({**shared,"command":kind,"verified":True,
                    "schema_version":LOAD.PG_EFFECT_SCHEMA if row["backend"] == LOAD.PG_BACKEND else LOAD.EFFECT_SCHEMA,
                    "status":"completed" if kind=="approve" else "waiting_approval",
                    "current_state":"operator_done" if kind=="approve" else "retry",
                    "completed_at":"2000-01-01T00:00:00Z" if kind=="approve" else None,
                    "followthrough_utc":"2000-01-01T00:00:00Z","observed_monotonic_ns":100020000000,
                    "effect_stage_execution_id":"effect-"+key,"approval_id":approval})
        row["global_writer_health"] = global_health()
    return result


def global_health():
    health = {"schema_version":"review_storage_global_writer_health_v1",
            "max_observed_lock_p95_ms":20,"state":"healthy","warn_ms":100,"critical_ms":500,
            "samples":[{"phase":"concurrent_publication","started_monotonic_ns":100010000000,"started_at_ms":1767225600098,"observed_at_ms":1767225600100,"elapsed_ms":2,
                "payload":{"schemaVersion":"storage_health.v1","updatedAt":"2026-01-01T00:00:00Z",
                    "isStale":False,"staleAfterMs":5000,
                    "writer":{"alive":True,"writeLockWaitP50Ms":1,"writeLockWaitP95Ms":20,
                        "busyRetryRatePerMinute":0,"busyRetryExhaustedTotal":0,"totalQueued":4,
                        "lanes":[{"lane":"coalesced_projection","queuedDepth":4,"oldestQueuedAgeMs":50000}]},
                    "thresholds":[{"metric":"write_lock_wait_p95_ms","warn":100,"critical":500,"unit":"milliseconds"}]}}]}

    health["samples"].append({**copy.deepcopy(health["samples"][0]), "phase":"completion",
                              "started_monotonic_ns":100025000000})
    return health


class OperatorSetupTests(unittest.TestCase):
    def test_transport_uses_bound_postgres(self):
        run = "11111111-1111-4111-b111-111111111111"
        store = "22222222-2222-4222-b222-222222222222"
        raw = json.dumps({"workflow": {"execution": {"artifact_transport": "versioned_api"}}})
        sha = hashlib.sha256(raw.encode()).hexdigest()
        def binding(sql, args=()):
            if sql!=LOAD.PG["BINDING"]:
                raise AssertionError("local workflow consulted")
            return [{"store_id": store, "import_sha256": "a" * 64}]
        lab = SimpleNamespace(native=True, read=binding, postgres_port=45678)
        docker = "b" * 64 + " 127.0.0.1:45678->5432/tcp\n"
        def observe(rows, owners=docker):
            with patch.object(LOAD.subprocess, "check_output", side_effect=[owners, json.dumps(rows)]) as read:
                result = LOAD.StorageLab.check_transport(lab, run)
            query = read.call_args[0][0][-1]
            for value in (store, "a" * 64, run, "control_run_snapshots"):
                self.assertIn(value, query)
            return result
        self.assertEqual(observe([[raw, sha]]), {
            "run_id": run, "artifact_transport": "versioned_api", "workflow_snapshot_hash": sha})
        for rows in ([], [[raw, sha], [raw, sha]], [[raw, "0" * 64]]):
            with self.assertRaises(AssertionError):
                observe(rows)
        for execution in ({"artifact_transport": "other"}, {}):
            other = json.dumps({"workflow": {"execution": execution}})
            with self.assertRaisesRegex(AssertionError, "expected versioned_api"):
                observe([[other, hashlib.sha256(other.encode()).hexdigest()]])
        for owners in ("", docker * 2, docker.replace("127.0.0.1", "0.0.0.0")):
            with self.assertRaises(AssertionError):
                observe([[raw, sha]], owners=owners)

    def test_owner_must_be_live_before_drain(self):
        lab=SimpleNamespace(process=SimpleNamespace(poll=lambda:1))
        with self.assertRaisesRegex(RuntimeError,"live owner"):
            LOAD.PostgresLab.command_targets(lab,20,"operator")
    def test_missing_postgres_target_blocks_release(self):
        import uuid
        targets = [{"approve": {"run": str(uuid.uuid4()), "stage": "approve", "args": {"approval_id": "id"}},
                    "retry": {"run": str(uuid.uuid4()), "stage": "retry", "args": {}}} for _ in range(20)]
        with patch.object(LOAD.subprocess, "check_output", return_value="[]"),                 self.assertRaisesRegex(RuntimeError, "PostgreSQL operator setup differs"):
            LOAD.checked_operator_targets("fixture", str(uuid.uuid4()), targets)

    def test_changed_owner_blocks_operator_setup_before_first_release(self):
        for native in (True,):
            with self.subTest(native=native):
                lab = SimpleNamespace(native=native, command_targets=lambda count, label: [], _start_owner=lambda: None,
                                      read=unittest.mock.Mock(side_effect=[[{"store_id":"first"}], [{"store_id":"other"}]]))
                plans="postgres_operator_plans"
                with (patch.object(LOAD, "ready_fixture", return_value=("manual", None, {})),
                      patch.object(LOAD, plans, return_value=[]), patch.object(LOAD, "write"),
                      patch.object(LOAD, "release_fixture") as release,
                      self.assertRaisesRegex(RuntimeError, "store identity")):
                    LOAD.prepare_window(lab, 10, "backend", "fixture", Path("."))
                release.assert_not_called()
                binding=LOAD.PG["BINDING"]
                self.assertEqual(lab.read.call_args_list, [unittest.mock.call(binding)] * 2)


class CommittedEffectsTest(unittest.TestCase):
    def test_unique_committed_observations(self):
        window=complete_windows()[0]
        self.assertEqual(len(LOAD.committed_command_samples(window)["approve"]),20)
        for key in ("run_id","request_id","journal_id"):
            row=copy.deepcopy(window)
            row["effects"][1][key]=row["effects"][0][key]
            with self.assertRaises(ValueError):
                LOAD.committed_command_samples(row)
class NativeStartClock(unittest.TestCase):
    def test_published_start_is_always_a_parseable_clock(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            marker = root / "window-start"
            open_path = Path.open
            observed_at_open = []

            def observe_open(path, *args, **kwargs):
                stream = open_path(path, *args, **kwargs)
                mode = kwargs.get("mode", args[0] if args else "r")
                if "w" in mode and marker.exists():
                    with open_path(marker) as peer:
                        observed_at_open.append(peer.read())
                return stream

            with patch.object(Path, "open", observe_open):
                LOAD.publish_window_start(root, 123.5)
            self.assertEqual(observed_at_open, [], "peer saw an incomplete start clock")
            self.assertEqual(float(marker.read_text()), 123.5)


class NativeStartupFailures(unittest.TestCase):
    def test_denial_after_seed_restore_is_evidence_even_before_acp_starts(self):
        history = {"id": "prior", "last_error": "seed history"}
        denial = {"id": "new", "kind": "invoke_agent", "last_error": "input_context_review_source_access_denied"}
        lab = SimpleNamespace(native=True, read=lambda query: [history, denial])
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)
            with self.assertRaisesRegex(RuntimeError, "before ACP saturation"):
                LOAD.check_native_work_items(lab, {"prior"}, output, "before ACP saturation")
            observed = json.loads((output / "native-failure.json").read_text())
            self.assertEqual(observed["failed_work_items"], [denial])


class BackupClientTimeouts(unittest.TestCase):
    def test_backup_timeout_override_does_not_change_default_rpc_or_other_client(self):
        observed = []

        class Connection:
            def __init__(self, host, port, *, timeout):
                self.timeout = timeout

            def request(self, method, path, body, headers):
                self.packet = json.loads(body)

            def getresponse(self):
                packet = self.packet
                observed.append((packet["method"], self.timeout))
                if packet["method"] == "tools/list":
                    result = {"tools":[{"name":"timed"}, {"name":"review_storage.backup.v1"}]}
                elif packet["method"] == "tools/call":
                    if packet["params"]["name"] == "review_storage.backup.v1" and self.timeout < 12:
                        raise TimeoutError("backup still running after default client deadline")
                    result = {"content":[{"type":"text", "text":'{"ack":true}'}]}
                else:
                    result = {}
                return SimpleNamespace(status=200, getheader=lambda name:None,
                                       read=lambda:json.dumps({"result":result}).encode())

            def close(self):
                pass

        with patch("http.client.HTTPConnection", Connection):
            client = LOAD.Client(1234, "fixture-token")
            client.call("timed", {})
            self.assertEqual(client.call("review_storage.backup.v1", {}, timeout=61), {"ack":True})
            client.call("timed", {})
            LOAD.Client(1234, "other-fixture-token").call("timed", {})
        self.assertEqual(observed, [("initialize",10), ("tools/list",10), ("tools/call",10),
                                    ("tools/call",61), ("tools/call",10), ("initialize",10),
                                    ("tools/list",10), ("tools/call",10)])

    def test_default_call_remains_compatible_with_two_argument_rpc_override(self):
        class ExistingClient(LOAD.Client):
            def rpc(self, method, params):
                if method == "tools/list":
                    return {"tools":[{"name":"timed"}]}
                return {"content":[{"type":"text", "text":'{"unchanged":true}'}]}

        self.assertEqual(ExistingClient(1,"fixture").call("timed", {}), {"unchanged":True})


class PostTimingBackupEvidence(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.output = Path(self.folder.name)
        self.rows=[]
        self.db=SimpleNamespace(execute=lambda _:[["0/100"]],close=lambda:None)
        self.lab=SimpleNamespace(support=self.output,root=self.output,port=1234,token="fixture",
            read=lambda query,params=():list(self.rows),connection=lambda **kw:self.db)
        self.result = complete_windows()[6]
        self.result.pop("disk_components")
        self.result["postgres_before"] = {}
        self.clock = 100.0
        self.budgets = {"backup_pause_seconds":60}
        self.calls = []

    def backup(self, elapsed=12, error=None, deadline_delta_ms=60000, reused=False):
        clock,calls=self,self.calls
        backup_id = "owned-backup"
        if reused:
            self.rows.append(dict(backup_id=backup_id))

        class Client:
            def __init__(self, port, token):
                calls.append(("initialize",port,token))
                clock.clock += 5

            def call(self, name, args, **kwargs):
                calls.append((name,args,kwargs))
                self.output = clock.output
                clock.clock += elapsed
                clock.rows[:]=[dict(backup_id=backup_id,state="failed" if error else "verified",
                    started_at_ms=1000000,deadline_ms=1000000+deadline_delta_ms,frontier=5,
                    error_code="operating_budget_exceeded" if error else None,
                    verified_manifest_hash="c"*64,verified_at_ms=1000000+int(elapsed*1000))]
                if error:
                    raise error
                return {"backup_id":backup_id,"frontier":5,"manifest_hash":"c"*64,
                        "verified_at_ms":1000000+int(elapsed*1000),
                        "destination":str(clock.output/"backups"/backup_id)}
        return Client

    def finish(self, client):
        with patch.object(LOAD,"Client",client), patch.object(LOAD.time,"monotonic",side_effect=lambda:self.clock), \
             patch.object(LOAD,"postgres_statistics",return_value={}), \
             patch.object(LOAD,"disk_components",return_value={}), \
             patch.object(LOAD,"postgres_disk_components",return_value={}), \
             patch.object(LOAD,"tree_bytes",return_value=12345):
            return LOAD.finish_post_timing_window(self.lab,self.output,self.result,self.budgets,None,["wave-run"])

    def retained(self):
        partial = json.loads((self.output/"timed-window.json").read_text())
        self.assertFalse(partial["complete"])
        self.assertTrue(partial["diagnostic_only"])
        self.assertFalse(partial["qualified"])
        self.assertEqual(partial["window"]["accepted"],self.result["accepted"])
        self.assertEqual(partial["window"]["commands"],self.result["commands"])
        self.assertEqual(partial["window"]["effects"],self.result["effects"])
        self.assertEqual(partial["window"]["operator"],self.result["operator"])
        self.assertEqual(len(partial["window"]["accepted"]),400)
        self.assertEqual(len(partial["window"]["commands"]),40)
        self.assertEqual(len(partial["window"]["effects"]),40)
        self.assertFalse((self.output/"window.json").exists())
        self.assertFalse("disk_components" in partial["window"],"post-timing disk fields leaked into the early snapshot")
        self.assertFalse(compare([partial["window"]])["passed"])

    def test_backup_waits_registered_budget_without_including_handshake_or_relaxing_success(self):
        self.finish(self.backup(elapsed=12))
        self.retained()
        self.assertEqual(self.calls,[('initialize',1234,'fixture'),
                                    ('review_storage.backup.v1',{}, {'timeout':61})])
        disk = self.result["disk_components"]
        self.assertEqual(disk["backup_elapsed_ms"],12000)
        self.assertEqual(disk["backup_bytes"],12345)
        self.assertEqual(disk["backup_window"]["deadline_ms"]-disk["backup_window"]["started_at_ms"],60000)
        self.assertEqual(disk["backup_window"]["verified_manifest_hash"],disk["backup"]["manifest_hash"])

    def test_success_one_microsecond_after_budget_is_rejected_without_rounding(self):
        with self.assertRaisesRegex(RuntimeError,"operating_budget_exceeded"):
            self.finish(self.backup(elapsed=60.000001))
        self.retained()
        observation = json.loads((self.output/"backup-observation.json").read_text())
        self.assertGreater(observation["elapsed_ms"],60000)
        self.assertFalse(observation["passed"])
        self.assertNotIn("backup",self.result["disk_components"])

    def test_receipt_must_match_the_actual_durable_verified_pointer(self):
        original_read = self.lab.read

        def conflicting_pointer(query, params=()):
            rows = original_read(query, params)
            return [{**row,"verified_manifest_hash":"d"*64} for row in rows]

        self.lab.read = conflicting_pointer
        with self.assertRaisesRegex(RuntimeError,"verified receipt"):
            self.finish(self.backup(elapsed=1))
        self.retained()
        self.assertFalse(json.loads((self.output/"backup-observation.json").read_text())["passed"])

    def test_reset_server_deadline_cannot_turn_into_success(self):
        with self.assertRaisesRegex(RuntimeError,"backup window"):
            self.finish(self.backup(elapsed=1,deadline_delta_ms=60001))
        self.retained()

    def test_preexisting_backup_receipt_cannot_turn_into_success(self):
        with self.assertRaisesRegex(RuntimeError,"backup window"):
            self.finish(self.backup(elapsed=1,reused=True))
        self.retained()

    def test_typed_server_budget_error_keeps_all_timed_vectors_and_original_deadline(self):
        with self.assertRaisesRegex(RuntimeError,"operating_budget_exceeded"):
            self.finish(self.backup(elapsed=60,error=RuntimeError("operating_budget_exceeded")))
        self.retained()
        observation = json.loads((self.output/"backup-observation.json").read_text())
        self.assertFalse(observation["passed"])
        self.assertEqual(observation["elapsed_ms"],60000)
        self.assertEqual(observation["server_windows"][0]["error_code"],"operating_budget_exceeded")
        self.assertEqual(observation["server_windows"][0]["deadline_ms"],1060000)

    def test_transport_timeout_keeps_full_timed_vectors_without_completing_window(self):
        with self.assertRaisesRegex(TimeoutError,"transport"):
            self.finish(self.backup(error=TimeoutError("transport timed out")))
        self.retained()
        self.assertEqual(json.loads((self.output/"backup-observation.json").read_text())["error_type"],"TimeoutError")

    def test_timed_vectors_exist_before_even_checkpoint_can_fail(self):
        with patch.object(self.db,"execute",side_effect=RuntimeError("checkpoint failed")):
            with self.assertRaisesRegex(RuntimeError,"checkpoint failed"):
                self.finish(self.backup())
        self.retained()
        self.assertEqual(self.calls,[])


class NativeFixtureEvidence(unittest.TestCase):
    def test_isolated_catalog_uses_only_registered_confinement_providers(self):
        catalog = json.loads(LOAD.generic_catalog({"review": ".json"}))
        backends = catalog["backend_profiles"]
        self.assertEqual({profile["provider"] for profile in backends.values()},
                         {"codex_acp", "claude", "antigravity"})
        self.assertEqual([backends[role["backend_profile"]]["provider"] for role in catalog["agents"]],
                         ["codex_acp", "claude"])

    def test_saturation_requires_each_registered_run_and_observed_role_provider(self):
        self.assertTrue(hasattr(LOAD,"saturation_evidence"),"observed native saturation proof missing")
        for tier,counts in [(1,{"codex":1,"claude":1}),(10,{"codex":10,"claude":8,"antigravity":2})]:
            runs = [f"run-{i}" for i in range(tier)]
            events = [{"run_id":run,"task":"wave_0_"+role,"pid":100+2*i+lane,
                       "provider":"codex" if role=="alpha" else ("claude" if i<8 else "antigravity"),
                       "scope_id":f"scope-{i}-{lane}","agent_execution_id":f"aid-{i}-{lane}"}
                      for i,run in enumerate(runs) for lane,role in enumerate(("alpha","beta"))]
            live = {e["scope_id"]:(e["run_id"],e["agent_execution_id"],e["provider"],e["pid"]) for e in events}
            self.assertTrue(hasattr(LOAD,"verify_live_saturation"),"live saturation receipts missing")
            evidence = LOAD.saturation_evidence(runs,events)
            LOAD.verify_live_saturation(evidence,live)
            with self.assertRaises(ValueError):
                LOAD.verify_live_saturation(evidence,{})
            with self.assertRaises(ValueError):
                LOAD.verify_live_saturation(evidence,{**live,events[0]["scope_id"]:live[events[1]["scope_id"]]})
            self.assertEqual(evidence["provider_counts"],counts)
            self.assertEqual(len(evidence["peers"]),tier*2)
            for change in ({"provider":"claude"},{"pid":events[1]["pid"]},
                           {"task":"wave_0_beta"},{"scope_id":events[1]["scope_id"]}):
                with self.assertRaises(ValueError):
                    LOAD.saturation_evidence(runs,[{**events[0],**change},*events[1:]])

    def test_primary_failure_survives_relay_stop_and_owned_evidence_is_captured(self):
        import shutil
        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary)/"window"
            lab = LOAD.StorageLab("/unused-native-bin",1)
            self.addCleanup(shutil.rmtree,lab.root,True)
            (lab.root/"daemon.log").write_bytes(b"owned native log\n")
            (lab.events/"observed.json").write_bytes(b'{"original":"evidence"}')
            with patch.object(LOAD,"PostgresLab",return_value=lab), patch.object(LOAD,"postgres_statistics",return_value={}), patch.object(lab,"stop",side_effect=RuntimeError("relay shutdown failed")):
                with self.assertRaisesRegex(RuntimeError,"canonical native accepted-list seed required"):
                    LOAD.window(Path("/unused-native-bin"),1,LOAD.PG_BACKEND,1,output)
            self.assertFalse(lab.root.exists())
            self.assertEqual((output/"daemon.log").read_bytes(),b"owned native log\n")
            self.assertEqual((output/"peer-events/observed.json").read_bytes(),b'{"original":"evidence"}')
            self.assertIn("relay shutdown failed",(output/"teardown-failure.json").read_text())


class QualificationCompleteness(unittest.TestCase):
    def test_old_sufficient_records_without_required_measurements_cannot_qualify(self):
        """Removing the new measurement contract must make qualification fail."""
        self.assertFalse(compare(windows())["passed"])

    def test_complete_valid_observations_qualify(self):
        self.assertTrue(compare(complete_windows())["passed"])

    def test_registered_counts_and_source_hashes_are_required(self):
        for items,sources in ((3,15),(13,15),(12,14),(12,16)):
            with self.subTest(items=items,sources=sources):
                rows = complete_windows()
                observed = rows[-1]["review_observations"]
                setup = observed["setup"]
                observed["mandatory_list"][0]["item_count"] = setup["accepted_item_count"] = items
                setup["accepted_source_refs"] = seed_sources(sources)
                digest = LOAD.item_identity(setup["accepted_source_refs"])
                setup["public_source_verification"] = {"count":sources,"expected_sha256":digest,"observed_sha256":digest}
                self.assertFalse(compare(rows)["passed"])
        rows = complete_windows()
        rows[-1]["review_observations"]["setup"]["accepted_source_refs"][0]["source_sha256"] = "0"*64
        self.assertFalse(compare(rows)["passed"])

    def test_historical_semantic_timestamps_cannot_qualify_as_durable_effects(self):
        rows = complete_windows()
        for row in rows:
            row.pop("effect_clock_zero",None)
        self.assertIn("0:committed_command_effects_missing_or_invalid",compare(rows)["failures"])

    def test_omitting_any_required_observation_prevents_qualification(self):
        complete = complete_windows()
        for field in ("mandatory_list", "search", "projection_lag", "publication_count", "setup",
                      "mandatory_list_distribution", "search_distribution", "projection_lag_distribution"):
            with self.subTest(field=field):
                rows = copy.deepcopy(complete)
                del rows[0]["review_observations"][field]
                self.assertFalse(compare(rows)["passed"])

    def test_omitting_any_disk_component_prevents_qualification(self):
        complete = complete_windows()
        for field in complete[0]["disk_components"]:
            with self.subTest(field=field):
                rows = copy.deepcopy(complete)
                del rows[0]["disk_components"][field]
                self.assertFalse(compare(rows)["passed"])

    def test_empty_list_search_or_incomplete_projection_never_qualifies(self):
        for field in ("mandatory_list", "search", "projection_lag"):
            with self.subTest(field=field):
                rows = complete_windows()
                rows[0]["review_observations"][field] = []
                self.assertFalse(compare(rows)["passed"])
        rows = complete_windows()
        rows[0]["review_observations"]["mandatory_list"][0]["item_count"] = 0
        self.assertFalse(compare(rows)["passed"])
        rows = complete_windows()
        rows[0]["review_observations"]["search"][0]["hit_count"] = 0
        self.assertFalse(compare(rows)["passed"])
        rows = complete_windows()
        rows[0]["review_observations"]["projection_lag"].pop()
        self.assertFalse(compare(rows)["passed"])
        rows = complete_windows()
        rows[0]["review_observations"]["search"][0]["phase"] = "projection_tail"
        self.assertFalse(compare(rows)["passed"])

    def test_nonfinite_negative_or_inconsistent_measurements_never_qualify(self):
        for value in (float("nan"), float("inf"), -1, None, "1", True):
            with self.subTest(value=value):
                rows = complete_windows()
                rows[0]["review_observations"]["search"][0]["elapsed_ms"] = value
                self.assertFalse(compare(rows)["passed"])
                rows = complete_windows()
                rows[0]["disk_components"]["backup_bytes"] = value
                self.assertFalse(compare(rows)["passed"])
        rows = complete_windows()
        rows[0]["review_observations"]["projection_lag"][0]["lag_ms"] = 1
        self.assertFalse(compare(rows)["passed"])
        rows = complete_windows()
        rows[0]["review_observations"]["projection_lag"][0]["generation"] = 1000
        self.assertFalse(compare(rows)["passed"])

    def test_continued_publication_remain_required(self):
        rows = complete_windows()
        rows[1]["db2_continued_publication_after_visibility"] = False
        self.assertIn("search_or_pending_commands_exceed_30s_after_release", compare(rows)["failures"])


class GlobalWriterHealth(unittest.TestCase):
    def test_exhausted_lock_retries_never_qualify_in_either_placement(self):
        for backend in (LOAD.PG_BACKEND,):
            for phase in ("concurrent_publication","completion"):
                with self.subTest(backend=backend,phase=phase):
                    rows = complete_windows()
                    row = next(r for r in rows if r["concurrency"]==10 and r["backend"]==backend)
                    sample = next(s for s in row["global_writer_health"]["samples"] if s["phase"]==phase)
                    sample["payload"]["writer"]["busyRetryExhaustedTotal"] = 1
                    self.assertIn("writer_busy_retry_exhausted",compare(rows)["failures"])

    def test_final_health_sample_must_follow_all_command_effects_and_regular_sampling(self):
        for case in ("missing","premature","before_response","before_publication","missing_concurrent"):
            with self.subTest(case=case):
                rows = complete_windows()
                samples = rows[-1]["global_writer_health"]["samples"]
                if case=="missing": samples.pop()
                elif case=="premature": samples[-1]["started_monotonic_ns"] = 100015000000
                elif case=="before_response": rows[-1]["commands"][0]["latency_ms"] = 17
                elif case=="before_publication": samples[-1]["started_at_ms"] = 99
                else: samples.pop(0)
                self.assertFalse(compare(rows)["passed"])

    def test_fast_operator_traces_cannot_hide_critical_global_lock_wait(self):
        rows = complete_windows()
        health = rows[0]["global_writer_health"]
        health["samples"][0]["payload"]["writer"]["writeLockWaitP95Ms"] = 500
        health["max_observed_lock_p95_ms"], health["state"] = 500, "critical"
        self.assertIn("global_writer_lock_wait_exceeds_storage_health_500ms", compare(rows)["failures"])

    def test_missing_empty_null_stale_error_or_invalid_global_samples_fail(self):
        for mutation in ("missing", "empty", "null", "stale", "old", "error", "dead", "nonfinite", "thresholds"):
            with self.subTest(mutation=mutation):
                rows = complete_windows()
                health = rows[0]["global_writer_health"]
                payload = health["samples"][0]["payload"]
                if mutation == "missing": del rows[0]["global_writer_health"]
                elif mutation == "empty": health["samples"] = []
                elif mutation == "null": payload["writer"]["writeLockWaitP95Ms"] = None
                elif mutation == "stale": payload["isStale"] = True
                elif mutation == "old": payload["updatedAt"] = "2025-01-01T00:00:00Z"
                elif mutation == "error": payload.update(error=True,errorCode="stale")
                elif mutation == "dead": payload["writer"]["alive"] = False
                elif mutation == "nonfinite": payload["writer"]["writeLockWaitP95Ms"] = float("nan")
                elif mutation == "thresholds": del payload["thresholds"]
                self.assertFalse(compare(rows)["passed"])

    def test_maximum_is_used_and_coalesced_lane_age_is_only_observed(self):
        rows = complete_windows()
        health = rows[0]["global_writer_health"]
        low = copy.deepcopy(health["samples"][0])
        health["samples"][0]["payload"]["writer"]["writeLockWaitP95Ms"] = 100
        health["samples"][0:0] = [low, copy.deepcopy(low)]
        health["samples"][0]["payload"]["writer"]["busyRetryRatePerMinute"] = 4
        health["max_observed_lock_p95_ms"], health["state"] = 100, "warning"
        self.assertTrue(compare(rows)["passed"])
        # A summary computed by averaging the rolling p95s must be rejected.
        health["max_observed_lock_p95_ms"] = 46.666666666666664
        self.assertFalse(compare(rows)["passed"])


class DiskAndSeedIntegrity(unittest.TestCase):
    def native_seed(self,root):
        seed=root/"seed"
        seed.mkdir()
        body=seed/"object"
        body.write_bytes(b"accepted body")
        manifest = {"schema_version":"review_storage_load_seed_v1", "origin":"completed_native_review_context_fixture_v1",
                    "run_id":"native-run", "run_status":"completed", "accepted_items":[{"item":i,"sources":seed_sources()[i::12]} for i in range(12)],
                    "accepted_publications": 1, "tested_build":{"source":"test"},
                    "files":{path.relative_to(seed).as_posix():hashlib.sha256(path.read_bytes()).hexdigest()
                             for path in seed.rglob("*") if path.is_file()}}
        (seed / "manifest.json").write_text(json.dumps(manifest))
        return seed, body

    def test_source_bytes_and_their_declared_digest_must_match_each_exact_reference(self):
        lab = SimpleNamespace(native=True, client=object())
        setup = {"accepted_source_refs":seed_sources()}
        for corruption in ("none","body","hash","generation"):
            def exact_version(client, run, generation, name):
                source = setup["accepted_source_refs"][generation-1]
                self.assertEqual((run,name),(source["run_id"],source["name"]))
                return {"generation":generation + (corruption=="generation"),
                        "sha256":"0"*64 if corruption=="hash" else source["source_sha256"],
                        "content":"other" if corruption=="body" else str(generation-1)}
            with self.subTest(corruption=corruption), patch.object(LOAD,"version",exact_version):
                if corruption=="none":
                    receipt = LOAD.verify_seed_sources(lab,setup)
                    self.assertEqual(receipt["count"],15)
                    self.assertEqual(receipt["expected_sha256"],receipt["observed_sha256"])
                else:
                    with self.assertRaisesRegex(RuntimeError, "source bytes differ"):
                        LOAD.verify_seed_sources(lab,setup)

    def test_unregistered_cohort_is_rejected_before_clone(self):
        for case in ("short_list","extra_list","short_sources","extra_sources"):
            with self.subTest(case=case), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                seed, _ = self.native_seed(root)
                path = seed/"manifest.json"
                manifest = json.loads(path.read_text())
                items = manifest["accepted_items"]
                if case=="short_list": items.pop()
                elif case=="extra_list": items.append(items[0])
                elif case=="short_sources": items[0]["sources"].pop()
                else: items[0]["sources"].append(seed_sources(16)[-1])
                path.write_text(json.dumps(manifest))
                lab=SimpleNamespace(restore=unittest.mock.Mock())
                with self.assertRaisesRegex(RuntimeError, "registered"):
                    LOAD.restore_accepted_seed(seed,lab)
                lab.restore.assert_not_called()

    def test_seed_restore_binds_the_supplied_postgres_owner(self):
        with tempfile.TemporaryDirectory() as work:
            seed,body=self.native_seed(Path(work))
            restore=unittest.mock.Mock(return_value="new-owner")
            original=body.read_bytes()
            proof=LOAD.restore_accepted_seed(seed,SimpleNamespace(restore=restore))
            self.assertEqual(proof["store_instance"],"new-owner")
            self.assertEqual(body.read_bytes(),original)
            restore.assert_called_once_with(seed.resolve(),json.loads((seed/"manifest.json").read_bytes()))


if __name__ == "__main__":
    unittest.main()
