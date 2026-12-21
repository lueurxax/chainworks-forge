#!/usr/bin/env python3
"""PostgreSQL windows with real ACP processes and operator APIs."""
import argparse
import concurrent.futures
from contextlib import closing
import datetime
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import threading
import uuid
import runpy
from contextlib import contextmanager

ROOT = Path(__file__).resolve().parents[1]
PUBLICATION_WAVES = 20
REGISTERED_ACCEPTED_ITEMS = 12
REGISTERED_EXACT_SOURCES = 15
COLLECTION_TIMEOUT_SECONDS = 1800
TIERS = (10, 1)
# Let the original server deadline return its typed error over loopback. This
# margin never enlarges the accepted backup pause or any timed RPC deadline.
BACKUP_RPC_TRANSPORT_MARGIN_SECONDS = 1
sys.path.insert(0,str(ROOT / "scripts"))
from review_storage_fixture import (
    Lab, Client, generic_catalog, frozen_mode, read, write, version, wait_for,
    EFFECT_QUERY, EFFECT_POLL_SECONDS, command_request, percentile, verify,
)
from source_fixture import LIVE_SCOPES


PG = runpy.run_path(str(ROOT / "scripts/review-storage-pg-observer.py"))
PG_EFFECT_SCHEMA = "postgresql_committed_command_effect_v1"
PG_BACKEND = "postgresql_v1"


class StorageLab(Lab):
    def __init__(self, binary, postgres_port):
        super().__init__(binary, source_confined=True)
        self.postgres_port = postgres_port

    def check_transport(self, run_id, mode):
        """Read the frozen plan from its execution owner before releasing this fixture."""
        import uuid
        run = str(uuid.UUID(run_id))
        binding, = self.read(PG["BINDING"])
        store = str(uuid.UUID(binding["store_id"]))
        digest = binding["import_sha256"]
        if not re.fullmatch("[0-9a-f]{64}", digest):
            raise AssertionError("invalid fixture binding")
        # Placement, normalization and interruption each launch their own
        # loopback container. A restart can change the port and container.
        mapping = f"127.0.0.1:{int(self.postgres_port)}->5432/tcp"
        active = subprocess.check_output(
            ["docker", "ps", "--no-trunc", "--format", "{{.ID}} {{.Ports}}"], text=True)
        owners = [line[:64] for line in active.splitlines()
                  if re.fullmatch("[a-f0-9]{64} " + re.escape(mapping), line)]
        if len(owners) != 1:
            raise AssertionError("ambiguous or missing isolated PostgreSQL fixture")
        query = f"""SELECT COALESCE(json_agg(json_build_array(
                  p.facts->>'workflow_snapshot_json', p.facts->>'workflow_snapshot_hash')), '[]')
            FROM public.session_stores s
            JOIN public.publication_guards p USING (store_id)
            JOIN public.publication_guards r USING (store_id)
            JOIN public.publication_guards c USING (store_id)
            WHERE s.store_id='{store}' AND s.import_sha256='{digest}'
              AND p.relation='control_run_snapshots' AND p.identity='{run}'
              AND r.relation='runs' AND r.identity=p.identity
              AND c.relation='control_runs' AND c.identity=p.identity
              AND p.facts->>'id'=p.identity AND r.facts->>'id'=p.identity AND c.facts->>'id'=p.identity
              AND p.facts->>'workflow_snapshot_hash'=r.facts->>'workflow_snapshot_hash'
              AND p.facts->>'workflow_snapshot_hash'=c.facts->>'workflow_snapshot_hash'"""
        stored = json.loads(subprocess.check_output(
            ["docker", "exec", owners[0], "psql", "-XqAtw", "-v", "ON_ERROR_STOP=1",
             "-U", "postgres", "-d", "review_storage", "-c", query], text=True))
        if len(stored) != 1 or not stored[0][0]:
            raise AssertionError(f"no unique frozen workflow for {run}")
        body, sha = stored[0]
        if hashlib.sha256(body.encode()).hexdigest() != sha:
            raise AssertionError(f"invalid frozen workflow hash for {run}")
        execution = json.loads(body)["workflow"].get("execution") or {}
        transport = execution.get("artifact_transport")
        effective = transport or "files"
        expected = {"api": "versioned_api", "files": "files"}[mode]
        if effective != expected:
            raise AssertionError(f"{run} froze {effective}, expected {expected}")
        return {"run_id": run, "expected": expected, "stored_value": transport,
                "effective": effective, "workflow_snapshot_hash": sha}

    def start(self):
        self._start_owner()

    def _environment(self):
        with socket.socket() as reservation:
            reservation.bind(("127.0.0.1", 0))
            self.port = reservation.getsockname()[1]
        configuration = self.root / "review-storage-fixture.json"
        config = {
            "contract_version":"review_storage_v1", "fixture":True,
            "host":"127.0.0.1", "port":self.postgres_port,
            "database":"review_storage", "username":"postgres",
        }
        config["fixture_owner"] = self.store_id
        if self.recovery_point is not None:
            config["fixture_receipt"] = self.recovery_point
        write(configuration, config)
        configuration.chmod(0o600)
        env = {
            "PATH":"/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin",
            "HOME":str(self.root / "test-process-home"), "TMPDIR":str(self.root / "tmp"),
            "LANG":"en_US.UTF-8", "MODE":"test",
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
        if (hasattr(self, "registered_peer_sha256")
                and hashlib.sha256(self.provider.read_bytes()).hexdigest() != self.registered_peer_sha256):
            raise RuntimeError("installed workload peer changed before startup")
        env.update(self.source_environment())
        return env

    def _start_owner(self):
        env = self._environment()
        write(self.root / "client-port.json", self.port)
        with (self.root / "daemon.log").open("ab") as log:
            self.process = self.start_session_process(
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
        self.start_relay()



class PostgresLab(StorageLab):
    def __init__(self, binary, postgres_port):
        super().__init__(binary,postgres_port)
        self.store_id = str(uuid.uuid4())
        self.recovery_point = None
        self.observer = None
        self.launched = []

    def start_session_process(self, args, **kwargs):
        child = super().start_session_process(args, **kwargs)
        if args == [str(self.binary)]:
            self.launched.append(("daemon", child))
        return child

    def launch_witnesses(self):
        # Popen remains authoritative even after a crash. Never substitute the tracer PID.
        return [[role, process.pid, process.returncode] for role, process in self.launched]

    @property
    def support(self):
        return self.root / "tmp/chainworks-test-app-support/execution" / self.store_id

    def connection(self, *, read_only=True):
        return PG["Observer"](self.postgres_port,self.store_id,read_only=read_only)

    def read(self, sql, args=()):
        if self.observer is None:
            self.observer = self.connection()
        if sql == LIVE_SCOPES:
            sql = PG["LIVE"]
        return self.observer.execute(sql,args).dictionaries()

    def collect_and_close(self, output):
        try:
            super().collect_and_close(output)
        finally:
            if self.observer is not None:
                self.observer.close()

    def admin(self, operation, path=None):
        # The credential exists only in this fresh, private test installation.
        args = [str(self.binary), "execution-admin", operation]
        if path is not None:
            args.append(str(path))
        env = self._environment()
        env["CHAINWORKS_MCP_TOKEN"] = self.token
        with (self.root / "daemon.log").open("ab") as log:
            with subprocess.Popen(args, cwd=self.root, env=env, stdin=subprocess.DEVNULL,
                                  stdout=subprocess.PIPE, stderr=log) as process:
                self.launched.append((operation, process))
                try:
                    stdout, _ = process.communicate(timeout=121)
                except BaseException:
                    process.kill()
                    process.wait()
                    raise
                if process.returncode:
                    raise RuntimeError(f"execution admin {operation} failed with {process.returncode}")
        result = json.loads(stdout)
        if result["owner"] != self.store_id:
            raise RuntimeError("execution admin returned another owner")
        return result

    @contextmanager
    def offline(self):
        if self.process is None or self.process.returncode != 0:
            raise RuntimeError("operator setup requires clean shutdown")
        with closing(self.connection(read_only=False)) as writer, writer:
            if writer.execute("SELECT pg_try_advisory_xact_lock(hashtextextended(?,115))",
                              [self.store_id]).fetchone() != (True,):
                raise RuntimeError("operator fixture raced a live owner")
            yield writer
            revision = writer.execute("""UPDATE public.execution_frontiers SET applied_seq=applied_seq+1,token=?
                WHERE store_id=? AND current_setting('chainworks.control_dirty',true)='1'
                RETURNING applied_seq""", [uuid.uuid4().hex,self.store_id])
            if len(revision)!=1:
                raise RuntimeError("fixture did not commit its exact frontier")

    def command_targets(self, count, label):
        if self.process.poll() is not None:
            raise RuntimeError("operator setup requires live owner")
        self.stop()
        now = datetime.datetime.now(datetime.timezone.utc).isoformat()
        pairs = []
        with self.offline() as db:
            for index in range(count):
                pair = {}
                for command in ("approve", "retry"):
                    idea_id, run_id, stage, approval = [str(uuid.uuid4()) for _ in range(4)]
                    name = f"{label}-{command}-{index}"
                    workspace = self.root / "workspaces" / name
                    workspace.mkdir()
                    db.execute("INSERT INTO ideas(id,title,body,workspace_root_path,status,created_at) VALUES(?,?,?,?,?,?)",
                               (idea_id,name,"P061 operator fixture",str(workspace),"active",now))
                    db.execute("""INSERT INTO runs(id,idea_id,status,workflow_id,workflow_title,
                               workspace_root,artifact_root,started_at,current_state)
                               VALUES(?,?,?,?,?,?,?,?,?)""",
                               (run_id,idea_id,"waiting_approval" if command=="approve" else "blocked",
                                "operator-fixture",name,str(workspace),str(workspace/"artifacts"),now,command))
                    db.execute("""INSERT INTO stage_executions(id,run_id,stage_id,label,status,
                               started_at,completed_at) VALUES(?,?,?,?,?,?,?)""",
                               (stage,run_id,command,name,"waiting_approval" if command=="approve" else "failed",
                                now,None if command=="approve" else now))
                    if command == "approve":
                        db.execute("INSERT INTO approvals(id,run_id,stage_id,decision,requested_at) VALUES(?,?,?,?,?)",
                                   (approval,run_id,command,"requested",now))
                    args = {"caller_request_id": str(uuid.uuid4())}
                    args.update({"approval_id":approval,"resolution":"approve"} if command=="approve"
                                else {"stage_execution_id":stage})
                    pair[command] = {"run":run_id, "stage":stage, "args":args,
                                     "tool":"approvals.resolve" if command=="approve" else "stages.retry"}
                pairs.append(pair)
        return pairs

    def restore(self, seed, manifest):
        point = manifest["recovery_point"]
        self.store_id = str(uuid.UUID(point["owner"]))
        self.recovery_point = point
        instance = str(uuid.UUID(os.environ["REVIEW_STORAGE_TEST_INSTANCE"]))
        if manifest["source_instance"] == instance:
            raise RuntimeError("restore requires a fresh physical PostgreSQL instance")
        with closing(self.connection()) as check:
            if check.execute("SELECT count(*) FROM public.session_stores").fetchone() != (0,):
                raise RuntimeError("cold recovery requires an empty target")
        result = self.admin("recover",seed/"execution-archive")
        if result.get("operation") != "recover" or result.get("verified") is not True:
            raise RuntimeError("cold recovery not verified")
        receipt, = self.read("""SELECT r.status,rt.backend,rt.state,
            (SELECT COUNT(*) FROM review_storage_accepted_items WHERE run_id=r.id) AS accepted,
            (SELECT COUNT(*) FROM workflow_output_generations WHERE run_id=r.id) AS publications
            FROM runs r JOIN review_storage_routes rt ON rt.run_id=r.id WHERE r.id=?""",[manifest["run_id"]])
        if receipt != {"status":"completed","backend":PG_BACKEND,"state":"active",
                        "accepted":len(manifest["accepted_items"]),"publications":manifest["accepted_publications"]}:
            raise RuntimeError("restored PostgreSQL seed differs")
        return {"original_database_id":manifest["source_instance"],"database_id":instance,
                "accepted_snapshot_sha256":point["seal"]["sha256"],
                "policy":"same independently sealed PostgreSQL owner on a new isolated server"}

    def retained_wal(self):
        row, = self.read("""SELECT pg_wal_lsn_diff(pg_current_wal_insert_lsn(),redo_lsn)::bigint AS bytes
                               FROM pg_control_checkpoint()""")
        if type(row["bytes"]) is not int or row["bytes"]<0:
            raise RuntimeError("invalid physical WAL frontier")
        return row["bytes"]


def postgres_operator_plans(lab, source_run, targets):
    """Keep the original P061 ready rows and attach a real frozen plan so follow-up execution is valid."""
    names=('workflow_id','workflow_family','workflow_snapshot_json','workflow_snapshot_hash',
           'catalog_snapshot_json','catalog_snapshot_hash','project_key','risk_class','stack')
    source=lab.read('SELECT workspace_root,'+','.join(names)+' FROM runs WHERE id=?',(source_run,))[0]
    original=Path(source['workspace_root'])/'examples'
    versioned = (json.loads(source['workflow_snapshot_json'])['workflow'].get('execution') or {}).get('artifact_transport') == 'versioned_api'
    links = []
    with lab.offline() as conn:
        for pair in targets:
            for kind,entry in pair.items():
                rid=entry['run']
                workspace=Path(conn.execute('SELECT workspace_root FROM runs WHERE id=?',(rid,)).fetchone()[0])
                (workspace/'examples/workflows').mkdir(parents=True)
                (workspace/'examples/agents').mkdir(parents=True)
                for name in ('workflows/trial.yaml','agents/agents.yaml','agents/codex-model-variant-matrix.v1.json'):
                    shutil.copyfile(original/name,workspace/'examples'/name)
                meta=workspace/'.chainworks'/'runs'/rid
                meta.mkdir(parents=True)
                conn.execute('UPDATE runs SET '+','.join(n+'=?' for n in names)+
                    ',workflow_yaml_path=?,agent_catalog_yaml_path=?,artifact_root=?,chainworks_meta_root=? WHERE id=?',
                    [*(source[n] for n in names),str(workspace/'examples/workflows/trial.yaml'),
                     str(workspace/'examples/agents/agents.yaml'),str(workspace/'.chainworks'),str(meta),rid])
                conn.execute("UPDATE stage_executions SET stage_type='manual_gate',owner_agent='alpha',provider='codex' WHERE id=?",
                             (entry['stage'],))
                if not versioned:
                    continue
                stage = entry['stage']
                # command_targets created these rows before the frozen workflow
                # was installed. Validate their original, untouched initial state.
                initial = conn.execute("""SELECT r.status,r.current_state,r.completed_at,s.status,s.completed_at
                    FROM runs r JOIN stage_executions s ON s.run_id=r.id
                    WHERE r.id=? AND s.id=? AND s.stage_id=? AND s.stage_type='manual_gate' AND s.attempt_number=1
                    AND NOT EXISTS(SELECT 1 FROM stage_executions other WHERE other.run_id=r.id AND other.id<>s.id)""",
                    (rid,stage,kind)).fetchone()
                expected = ('waiting_approval','approve',None,'waiting_approval') if kind=='approve' else ('blocked','retry',None,'failed')
                if initial is None or initial[:4]!=expected or (initial[4] is None)!=(kind=='approve'):
                    raise ValueError('operator fixture already has terminal or mismatched domain state')
                if kind=='approve':
                    approval = entry['args']['approval_id']
                    pending = conn.execute("""SELECT a.requested_at,g.stage_execution_id FROM approvals a
                        LEFT JOIN workflow_gate_approval_attempts g ON g.approval_id=a.id
                        WHERE a.id=? AND a.run_id=? AND a.stage_id='approve' AND a.decision='requested'
                        AND a.decided_at IS NULL AND (SELECT COUNT(*) FROM approvals WHERE run_id=?)=1""",
                        (approval,rid,rid)).fetchone()
                    if pending is None or pending[1] not in (None,stage):
                        raise ValueError('original operator fixture approval or stage binding differs')
                    if pending[1] is None:
                        conn.execute("INSERT INTO workflow_gate_approval_attempts(approval_id,stage_execution_id) VALUES(?,?)",
                                     (approval,stage))
                    after = conn.execute("SELECT stage_execution_id FROM workflow_gate_approval_attempts WHERE approval_id=?",
                                         (approval,)).fetchone()
                    if after != (stage,):
                        raise ValueError('original operator fixture approval binding missing')
                    links.append({'run_id':rid,'approval_id':approval,'requested_at':pending[0],
                                  'stage_before':pending[1],'stage_after':after[0],'initial_run_completed_at':initial[2]})
    return links


@contextmanager
def postgres_effects(lab, targets):
    """Observe all requested effects concurrently with the unchanged command traffic."""
    cases = [(kind,t['run'],t['args']['caller_request_id'],t['stage'],t['args'].get('approval_id'))
             for pair in targets for kind,t in pair.items()]
    if not cases or len({c[2] for c in cases}) != len(cases):
        raise ValueError('missing or duplicate command effect target')
    sql = PG['effect_query'](EFFECT_QUERY).format(values=','.join(['(?,?,?,?,?)']*len(cases)))
    args = [v for case in cases for v in case]
    stopped = threading.Event()

    def observe():
        observed = {}
        with closing(lab.connection()) as db:
            while not stopped.is_set():
                rows = db.execute(sql,args).dictionaries()
                stamp = time.monotonic_ns()
                if len({r['request_id'] for r in rows}) != len(rows):
                    raise ValueError('ambiguous committed operator effect')
                for r in rows:
                    observed.setdefault(r['request_id'], {**dict(r),'verified':True,
                        'schema_version':PG_EFFECT_SCHEMA,'observed_monotonic_ns':stamp})
                if len(observed)==len(cases):
                    return list(observed.values())
                stopped.wait(EFFECT_POLL_SECONDS)
        raise RuntimeError('committed operator effect observation interrupted')

    with concurrent.futures.ThreadPoolExecutor(max_workers=1,thread_name_prefix='pg-effect') as worker:
        result = worker.submit(observe)
        try:
            yield result
        finally:
            stopped.set()


def fixture(lab, ordinal, backend, waves=PUBLICATION_WAVES):
    return release_fixture(lab, ready_fixture(lab, ordinal, backend, waves))


def ready_fixture(lab, ordinal, backend, waves=PUBLICATION_WAVES):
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
    if lab.read("SELECT backend,epoch,state FROM review_storage_routes WHERE run_id=?", (run,)) != [
            {"backend":PG_BACKEND,"epoch":1,"state":"active"}]:
        raise RuntimeError("native execution has no active PostgreSQL placement")
    return run, workspace, hashes


def release_fixture(lab, ready):
    run, workspace, hashes = ready
    approval = lab.read("SELECT id FROM approvals WHERE run_id=? AND decision='requested'", (run,))[0]["id"]
    lab.client.call("approvals.resolve", {
        "approval_id":approval, "resolution":"approve", "caller_request_id":str(__import__("uuid").uuid4()),
    })
    return run, workspace, hashes



def checked_operator_targets(container, store, targets):
    """Match the prepared targets to the exact PostgreSQL owner before releasing the first agent."""
    import uuid
    owner = str(uuid.UUID(store))
    expected = {}
    for pair in targets:
        for kind in ("approve", "retry"):
            entry = pair[kind]
            pending = kind == "approve"
            rid = str(uuid.UUID(entry["run"]))
            expected[rid] = [kind, entry["stage"], "waiting_approval" if pending else "failed",
                             entry["args"].get("approval_id"), "requested" if pending else None,
                             "waiting_approval" if pending else "blocked"]
    if len(targets) != 20 or len(expected) != 40:
        raise RuntimeError("incomplete or repeated operator targets")
    ids = ",".join(f"'{rid}'" for rid in expected)
    query = f"""SELECT json_agg(json_build_array(r.identity,r.facts->>'current_state',s.identity,
        s.facts->>'status',a.identity,a.facts->>'decision',r.facts->>'status') ORDER BY r.identity)
        FROM public.publication_guards r
        JOIN public.publication_guards s ON s.store_id=r.store_id AND s.relation='control_stage_executions'
          AND s.facts->>'run_id'=r.identity AND s.facts->>'stage_id'=r.facts->>'current_state'
          AND s.facts->>'stage_type'='manual_gate'
        LEFT JOIN public.publication_guards a ON a.store_id=r.store_id AND a.relation='control_approvals'
          AND a.facts->>'run_id'=r.identity
        WHERE r.store_id='{owner}' AND r.relation='runs' AND r.identity IN ({ids})"""
    rows = json.loads(subprocess.check_output(
        ["docker", "exec", container, "psql", "-XqAt", "-v", "ON_ERROR_STOP=1",
         "-U", "postgres", "-d", "review_storage", "-c", query], text=True, timeout=10))
    if rows != [[rid, *expected[rid]] for rid in sorted(expected)]:
        raise RuntimeError("PostgreSQL operator setup differs")
    return {"store_id": owner, "verified_targets": len(rows),
            "sha256": hashlib.sha256(json.dumps(rows, separators=(",", ":")).encode()).hexdigest()}


def prepare_window(lab, tier, backend, container, output):
    # The first manual gate provides the same frozen plan as the other runs.
    # No ACP is dispatched until startup verifies the whole historical prefix.
    first = ready_fixture(lab, 0, backend)
    binding = PG["BINDING"]
    original, = lab.read(binding)
    targets = lab.command_targets(20, "review-storage-operator")
    initial_links = postgres_operator_plans(lab, first[0], targets)
    write(output / "operator-fixture-bindings.json", initial_links)
    lab._start_owner()
    if lab.read(binding) != [original]:
        raise RuntimeError("operator setup changed store identity")
    proof = checked_operator_targets(container, original["store_id"], targets)
    write(output / "operator-setup.json", proof)
    runs = [release_fixture(lab, first)]
    runs.extend(fixture(lab, index, backend) for index in range(1, tier))
    return runs, targets


def postgres_statistics(container):
    if not container:
        return {"measured": False}
    query = """SELECT json_build_object('measured',true,
      'system_identifier',(SELECT system_identifier::text FROM pg_control_system()),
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
    if not any(int(row[0]) == pid for row in values):
        raise RuntimeError("resource sample missing daemon")
    return {"cpu_percent":sum(float(row[2]) for row in values),
            "rss_bytes":sum(int(row[3])*1024 for row in values),"process_count":len(values)}


@contextmanager
def resource_monitor():
    """Keep the host's fixed ps probe in the parent, outside the traced workload.

    macOS kills the setuid ps helper in an estrace child. Only the aggregate
    for this window's daemon tree crosses the private per-window socket.
    """
    with tempfile.TemporaryDirectory(prefix="forge-ps-", dir="/tmp") as scratch, \
            socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as server:
        address = str(Path(scratch) / "sample")
        server.bind(address)
        server.listen(1)
        server.settimeout(0.1)
        done = threading.Event()
        def serve():
            target = None
            while not done.is_set():
                try:
                    client, _ = server.accept()
                except TimeoutError:
                    continue
                with client:
                    client.settimeout(3)
                    with client.makefile("rb") as stream:
                        raw = stream.read(16)
                    if not re.fullmatch(rb"[1-9][0-9]{0,9}", raw):
                        raise ValueError("invalid daemon sample request")
                    pid = int(raw)
                    if target is not None and pid != target:
                        raise ValueError("daemon changed during resource sampling")
                    target = pid
                    client.sendall(json.dumps(process_resources(pid), allow_nan=False).encode())
        with concurrent.futures.ThreadPoolExecutor(max_workers=1) as pool:
            worker = pool.submit(serve)
            try:
                yield address
            finally:
                done.set()
                worker.result()


def sample_resources(address, pid):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(3)
        client.connect(address)
        client.sendall(str(pid).encode("ascii"))
        client.shutdown(socket.SHUT_WR)
        with client.makefile("rb") as stream:
            sample = json.loads(stream.read(256))
    if (set(sample) != {"cpu_percent", "rss_bytes", "process_count"}
            or not math.isfinite(sample["cpu_percent"]) or sample["cpu_percent"] < 0
            or sample["rss_bytes"] <= 0 or sample["process_count"] < 1):
        raise ValueError("incomplete host resource sample")
    return sample


def tree_bytes(path):
    return sum(entry.stat().st_size for entry in path.rglob("*") if entry.is_file()) if path.exists() else 0


def item_identity(items):
    return hashlib.sha256(json.dumps(items, sort_keys=True, ensure_ascii=False,
                                    separators=(",", ":")).encode()).hexdigest()


def registered_source_refs(sources):
    """Deduplicate repeated references across passes while preserving exact source identity."""
    hashes = {}
    for source in sources:
        key = (source["run_id"], source["name"], source["producing_generation"])
        sha = source["source_sha256"]
        if (not all(isinstance(part, str) and part.strip() for part in key[:2])
                or type(key[2]) is not int or key[2] < 1
                or not isinstance(sha, str) or not re.fullmatch(r"[a-f0-9]{64}", sha)):
            raise ValueError("invalid registered exact source")
        if hashes.setdefault(key, sha) != sha:
            raise ValueError("registered source version has conflicting hashes")
    if len(hashes) != REGISTERED_EXACT_SOURCES:
        raise ValueError(f"registered seed requires {REGISTERED_EXACT_SOURCES} distinct exact sources")
    return [{"run_id":run, "name":name, "producing_generation":generation, "source_sha256":sha}
            for (run,name,generation),sha in sorted(hashes.items())]


def restore_accepted_seed(seed, lab):
    """Untouched accepted snapshot, with a distinct cloned store instance."""
    seed = seed.resolve()
    manifest = read(seed / "manifest.json")
    if (manifest.get("schema_version") != "review_storage_load_seed_v1"
            or manifest.get("origin") != "completed_native_review_context_fixture_v1"
            or manifest.get("run_status") != "completed" or not manifest.get("accepted_items")):
        raise RuntimeError("canonical native accepted-list seed missing")
    items = manifest["accepted_items"]
    if not isinstance(items, list) or len(items) != REGISTERED_ACCEPTED_ITEMS:
        raise RuntimeError(f"registered seed requires {REGISTERED_ACCEPTED_ITEMS} accepted occurrences")
    try:
        sources = registered_source_refs(source for item in items for source in item["sources"])
    except (KeyError, TypeError, ValueError) as error:
        raise RuntimeError("registered seed exact sources differ") from error
    return {"origin":manifest["origin"],"run_id":manifest["run_id"],
            "manifest_sha256":hashlib.sha256((seed/"manifest.json").read_bytes()).hexdigest(),
            "accepted_item_count":len(items),"accepted_identity_sha256":item_identity(items),
            "accepted_source_refs":sources,"accepted_publications":manifest["accepted_publications"],
            "store_instance":lab.restore(seed,manifest),"included_in_timed_publications":False,
            "exported_build":manifest["tested_build"]}


def verify_seed_sources(lab, setup):
    expected = setup["accepted_source_refs"]
    if expected != registered_source_refs(expected):
        raise RuntimeError("registered source list changed before public verification")
    observed = []
    for source in expected:
        value = version(lab.client, source["run_id"], source["producing_generation"], source["name"])
        digest = hashlib.sha256(value["content"].encode()).hexdigest()
        if (value["generation"] != source["producing_generation"]
                or value["sha256"] != source["source_sha256"] or digest != source["source_sha256"]):
            raise RuntimeError("public accepted seed source bytes differ after native transfer")
        observed.append({**source,"source_sha256":digest})
    return {"count":len(observed),"expected_sha256":item_identity(expected),
            "observed_sha256":item_identity(observed)}


def observe_mandatory_list(lab, setup, samples):
    began = time.monotonic()
    page = lab.client.call("review_history.list.v1", {"run_id": setup["run_id"], "limit": 100})
    elapsed = (time.monotonic() - began) * 1000
    identity = item_identity(page["items"])
    if (len(page["items"]) != REGISTERED_ACCEPTED_ITEMS or page.get("next_after") is not None
            or identity != setup["accepted_identity_sha256"]):
        raise RuntimeError("public mandatory accepted list differs from canonical native seed")
    sample = {"run_id": setup["run_id"], "elapsed_ms": elapsed,
              "observed_at_ms": int(time.time() * 1000), "item_count": len(page["items"]),
              "identity_sha256": identity}
    samples.append(sample)
    return sample


def observe_search(lab, run, samples, first_visible, phase="concurrent_publication"):
    began = time.monotonic()
    page = lab.client.call("review_history.search.v1", {
        "run_id": run, "query": "проверка", "language": "ru", "limit": 100})
    elapsed = (time.monotonic() - began) * 1000
    observed_at = int(time.time() * 1000)
    if page.get("next_cursor") is not None:
        raise RuntimeError("registered wave corpus exceeds a complete search observation page")
    samples.append({"run_id": run, "elapsed_ms": elapsed, "observed_at_ms": observed_at, "phase":phase,
                    "hit_count": len(page["hits"]), "coverage": page["coverage"], "position": page["position"]})
    for hit in page["hits"]:
        for source in hit["sources"]:
            if source["name"] in ("proposal_review_alpha", "proposal_review_beta"):
                first_visible.setdefault((run, source["producing_generation"], source["name"]), observed_at)
    return page


def accepted_body_bytes(db):
    # Accepted manifests cover local inline and external outputs as well as
    # remote locations. Counting only locations would omit cheap local
    # inline bodies and compare different logical corpora across windows.
    bodies = {}
    for (encoded,) in db.execute("SELECT c.manifest_json FROM review_storage_candidates c JOIN review_storage_acceptances a USING(candidate_id)"):
        manifest = json.loads(encoded)
        references = [*manifest["outputs"].values(), *[decision["body"] for decision in manifest["decisions"].values()]]
        for body in references:
            key = (body["access_scope_id"], body["sha256"])
            size = body["size_bytes"]
            if type(size) is not int or size < 0 or (key in bodies and bodies[key] != size):
                raise RuntimeError("accepted manifest body sizes differ")
            bodies[key] = size
    unique = sum(bodies.values())
    return unique


def disk_components(lab):
    with closing(lab.connection()) as db:
        return {"unique_body_bytes":accepted_body_bytes(db),
                "body_store_file_bytes":sum(tree_bytes(lab.support / suffix)
                                             for suffix in ("objects","review-bodies")),
                "execution_storage":"postgresql_v1"}


def postgres_disk_components(container, run_ids):
    # Only UUIDs from this owned SQLite fixture are interpolated as SQL literals.
    import uuid
    ids = ",".join("'" + str(uuid.UUID(run)) + "'" for run in run_ids)
    query = f"""SELECT json_build_object(
      'postgres_history_relation_bytes',(SELECT COALESCE(sum(pg_table_size(relid)),0) FROM pg_stat_user_tables WHERE relname IN ('review_storage_candidates','review_storage_outputs','review_storage_decisions','review_storage_projection_events_v1','review_storage_projection_cursors_v1')),
      'postgres_index_bytes',(SELECT COALESCE(sum(pg_indexes_size(relid)),0) FROM pg_stat_user_tables),
      'postgres_search_relation_bytes',(SELECT COALESCE(sum(pg_table_size(relid)),0) FROM pg_stat_user_tables WHERE relname IN ('review_storage_search_segments','review_storage_search_applied')),
      'postgres_body_payload_bytes',(SELECT COALESCE(sum(octet_length(body)),0) FROM (
        SELECT o.body FROM review_storage_outputs o JOIN review_storage_candidates c USING(candidate_id) WHERE c.run_id IN ({ids}) UNION ALL
        SELECT d.body FROM review_storage_decisions d JOIN review_storage_candidates c USING(candidate_id) WHERE c.run_id IN ({ids})) bodies));"""
    result = subprocess.check_output(["docker", "exec", container, "psql", "-U", "postgres",
                                      "-d", "review_storage", "-Atc", query], text=True, timeout=10)
    return json.loads(result)


def observe_global_writer_health(lab, samples, phase="concurrent_publication"):
    began = time.monotonic_ns()
    start = {"phase":phase, "started_monotonic_ns":began, "started_at_ms":int(time.time()*1000)}
    try:
        payload = lab.client.call("storage.health", {})
    except Exception as error:
        samples.append({**start, "observed_at_ms":int(time.time()*1000),
            "elapsed_ms":(time.monotonic_ns()-began)/1e6,"payload":None,
            "error_type":type(error).__name__,"error":str(error)})
        raise
    samples.append({**start, "observed_at_ms":int(time.time()*1000),
                    "elapsed_ms":(time.monotonic_ns()-began)/1e6,"payload":payload})


def summarize_global_writer_health(samples):
    """Maximum of actual process-wide rolling p95s, never their average/p95."""
    def require(condition):
        if not condition:
            raise ValueError("invalid public storage health observation")
    def number(value, positive=False):
        return type(value) in (int,float) and math.isfinite(value) and (value>0 if positive else value>=0)
    values, invalid = [], []
    for ordinal, sample in enumerate(samples):
        try:
            require(number(sample["observed_at_ms"], True) and number(sample["elapsed_ms"]))
            payload = sample["payload"]
            require(isinstance(payload,dict) and payload.get("error",False) is False)
            require(payload["schemaVersion"] == "storage_health.v1" and payload["isStale"] is False)
            require(number(payload["staleAfterMs"], True))
            updated = datetime.datetime.fromisoformat(payload["updatedAt"].replace("Z","+00:00"))
            require(updated.tzinfo is not None)
            age = sample["observed_at_ms"] - updated.timestamp()*1000
            require(-50 <= age <= payload["staleAfterMs"])
            writer = payload["writer"]
            require(writer["alive"] is True)
            p50, p95 = writer["writeLockWaitP50Ms"], writer["writeLockWaitP95Ms"]
            require(number(p50) and number(p95) and p50 <= p95)
            require(number(writer["busyRetryRatePerMinute"]))
            for name in ("busyRetryExhaustedTotal","totalQueued"):
                require(type(writer[name]) is int and writer[name]>=0)
            require(isinstance(writer["lanes"],list))
            for lane in writer["lanes"]:
                require(isinstance(lane["lane"],str) and bool(lane["lane"]))
                require(type(lane["queuedDepth"]) is int and lane["queuedDepth"]>=0)
                # Queue age is observational: Class B intentionally coalesces.
                require(lane["oldestQueuedAgeMs"] is None or number(lane["oldestQueuedAgeMs"]))
            thresholds = [entry for entry in payload["thresholds"] if entry["metric"]=="write_lock_wait_p95_ms"]
            require(len(thresholds)==1 and thresholds[0]["warn"]==100 and thresholds[0]["critical"]==500
                    and thresholds[0]["unit"]=="milliseconds")
            values.append(p95)
        except (KeyError,TypeError,ValueError,AttributeError,OverflowError) as error:
            invalid.append({"sample":ordinal,"error_type":type(error).__name__,"error":str(error)})
    maximum = max(values) if values else None
    state = ("invalid" if invalid or not values else "critical" if maximum>=500 else "warning" if maximum>=100 else "healthy")
    return {"schema_version":"review_storage_global_writer_health_v1","samples":samples,
            "max_observed_lock_p95_ms":maximum,"state":state,"warn_ms":100,"critical_ms":500,
            "invalid_observations":invalid,
            "scope":"public storage.health writer lock p95; rolling last1024 lock acquisitions in this daemon process; maximum observed during timed publication window; not whole-host health; lane depths/ages observational"}


def native_work_item_failures(lab, initial_failed):
    return [row for row in lab.read(
        "SELECT id,kind,run_id,stage_id,last_error FROM work_items WHERE status='failed' ORDER BY id"
    ) if row["id"] not in initial_failed]

def check_native_work_items(lab, initial_failed, output, phase):
    failed = native_work_item_failures(lab, initial_failed)
    if failed:
        write(output / "native-failure.json", {"phase":phase, "failed_work_items":failed})
        raise RuntimeError(f"{len(failed)} native work items failed {phase}")


def publish_window_start(root, zero):
    # Every ACP peer reads the clock as soon as the marker is visible.
    write(root / "window-start", zero)


def saturation_evidence(run_ids, begins):
    """Match observed first-wave executions to the two registered roles in every run."""
    tier = len(run_ids)
    if tier not in TIERS or len(set(run_ids)) != tier or len(begins) != 2*tier:
        raise ValueError("incomplete native saturation population")
    expected = {(run,"wave_0_"+role):provider for ordinal,run in enumerate(run_ids)
                for role,provider in (("alpha","codex"),("beta","claude" if ordinal<8 else "gemini"))}
    peers = []
    counts = {}
    for event in begins:
        provider = event["provider"]
        if expected.pop((event["run_id"],event["task"]),None) != provider:
            raise ValueError("observed native saturation role or provider differs")
        if type(event["pid"]) is not int or event["pid"]<2:
            raise ValueError("missing native peer PID")
        peers.append({k:event[k] for k in ("run_id","task","provider","pid","scope_id","agent_execution_id")})
        counts[provider] = counts.get(provider,0)+1
    for field in ("pid","scope_id","agent_execution_id"):
        if len({peer[field] for peer in peers})!=2*tier:
            raise ValueError("duplicate native saturation identity")
    return {"provider_counts":counts,"peers":peers}


def verify_live_saturation(evidence, live):
    expected = {p["scope_id"]:(p["run_id"],p["agent_execution_id"],p["provider"],p["pid"])
                for p in evidence["peers"]}
    if live != expected:
        raise ValueError("native saturation differs from currently observed execution claims")


def observe_saturation(lab, run_ids):
    events = [event for event in lab.log_events() if event["type"]=="begin" and event["stage"]=="wave_0"]
    if len(events)<len(run_ids)*2:
        return False
    evidence = saturation_evidence(run_ids,events)
    live = {}
    for row in lab.read(LIVE_SCOPES,(lab.process.pid,)):
        observation = json.loads(row["observation_json"])
        live[row["scope_id"]] = (row["run_id"],row["agent_execution_id"],
                                 observation["provider"],observation["identity"]["pid"])
    verify_live_saturation(evidence,live)
    for peer in evidence["peers"]:
        pid = peer["pid"]
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            return False
    return evidence


def finish_post_timing_window(lab, output, result, budgets, container, runs):
    """Keep verified timing evidence even if separate lifecycle measurements fail."""
    write(output / "timed-window.json", {
        "schema_version":"review_storage_timed_window_diagnostic_v1",
        "diagnostic_only":True, "complete":False, "qualified":False, "window":result,
    })
    # Everything below follows all primary timings and cannot qualify a partial
    # window. The caller publishes window.json only after these checks and teardown.
    checkpoint_started = time.monotonic()
    # Same read-only pressure during the window. An actual service
    # checkpoint runs only after every timed observation has finished.
    with closing(lab.connection(read_only=False)) as connection:
        connection.execute("CHECKPOINT")
        redo, = connection.execute("SELECT redo_lsn::text FROM pg_control_checkpoint()")
    result["checkpoint"]={"backend":PG_BACKEND,"redo_lsn":redo[0],
                          "elapsed_ms":(time.monotonic()-checkpoint_started)*1000}
    postgres_after = postgres_statistics(container)
    result["postgres_after"] = postgres_after
    result["postgres_wal_delta_bytes"] = postgres_after.get("wal_bytes",0)-result["postgres_before"].get("wal_bytes",0)
    result["disk"] = {
                      "local_files_total_bytes":tree_bytes(lab.root),
                      "postgres_database_bytes":postgres_after.get("database_bytes"),
                      "postgres_history_bytes":postgres_after.get("table_bytes"),
                      "postgres_index_bytes":postgres_after.get("index_bytes")}
    disk = {"schema_version":"review_storage_load_disk_v1",
            "scope":"window_database_with_registered_native_setup", **disk_components(lab),
            **postgres_disk_components(container, runs),
            "accounting":"unique_body_bytes is accepted-manifest scoped logical bytes for all outputs/decision fragments, including local inline/external data; local body files exclude logs/payload fixtures; PG relation and index sizes cover one disposable cluster, PG BYTEA payload is scoped to this window and registered setup; physical relation bytes include payload and are not additive with logical body bytes"}
    result["disk_components"] = disk
    budget = budgets["backup_pause_seconds"]
    if type(budget) not in (int,float) or not math.isfinite(budget) or budget <= 0:
        raise ValueError("invalid registered backup pause budget")
    query = """SELECT w.backup_id,w.state,w.started_at_ms,w.deadline_ms,w.frontier,w.error_code,
                      v.manifest_hash AS verified_manifest_hash,v.verified_at_ms
               FROM review_storage_backup_windows w
               LEFT JOIN review_storage_last_verified_backup v ON v.singleton=1 AND v.backup_id=w.backup_id"""
    existing = {row["backup_id"] for row in lab.read(query)}
    observation = {"schema_version":"review_storage_load_backup_observation_v1", "passed":False,
                   "budget_seconds":budget, "client_timeout_seconds":budget+BACKUP_RPC_TRANSPORT_MARGIN_SECONDS}
    started = None
    try:
        # A dedicated client's initialize/tools.list retain their default 10s.
        # Only this single post-timing backup request gets the registered bound.
        client = Client(lab.port, lab.token)
        started = time.monotonic()
        backup = client.call("review_storage.backup.v1", {}, timeout=observation["client_timeout_seconds"])
        elapsed = (time.monotonic()-started)*1000
        observation.update(elapsed_ms=elapsed, receipt=backup)
        if not math.isfinite(elapsed) or not 0 <= elapsed <= budget*1000:
            raise RuntimeError("operating_budget_exceeded: backup pause")
        windows = [row for row in lab.read(query) if row["backup_id"] not in existing]
        observation["server_windows"] = windows
        matching = [row for row in windows if row["backup_id"] == backup["backup_id"]]
        if len(matching) != 1:
            raise RuntimeError("backup window is missing or reused")
        saved = matching[0]
        if not (saved["state"] == "verified" and saved["error_code"] is None
                and saved["frontier"] == backup["frontier"]
                and saved["deadline_ms"]-saved["started_at_ms"] == budget*1000
                and saved["started_at_ms"] <= backup["verified_at_ms"] <= saved["deadline_ms"]
                and saved["verified_at_ms"] == backup["verified_at_ms"]
                and saved["verified_manifest_hash"] == backup["manifest_hash"]):
            raise RuntimeError("backup window differs from registered deadline or verified receipt")
        destination = Path(backup["destination"])
        if destination.parent != lab.support/"backups":
            raise RuntimeError("native backup destination is not owned by this window daemon")
        disk.update(backup_bytes=tree_bytes(destination), backup=backup, backup_elapsed_ms=elapsed,
                    backup_window=saved, backup_pause_budget_seconds=budget)
        observation["passed"] = True
    except BaseException as error:
        if started is not None and "elapsed_ms" not in observation:
            observation["elapsed_ms"] = (time.monotonic()-started)*1000
        observation.update(error_type=type(error).__name__, error=str(error))
        try:
            observation["server_windows"] = [row for row in lab.read(query) if row["backup_id"] not in existing]
        except Exception as capture_error:
            observation["capture_error_type"] = type(capture_error).__name__
        write(output / "backup-observation.json", observation)
        raise
    write(output / "backup-observation.json", observation)


def _operator_timings(lab, epoch_zero):
    """Only records from the PostgreSQL command owner can establish a timing."""
    rows = {}
    pending = {}
    ansi = re.compile(r"\x1b\[[0-9;]*m")
    event = re.compile(r"\bPostgreSQL command (executing|locked|committed)\b")
    with (lab.root / "daemon.log").open("rb") as stream:
        for raw in stream:
            if b"PostgreSQL command " not in raw:
                continue
            line = ansi.sub("", raw.decode(errors="replace"))
            kind = event.search(line)
            if not kind:
                continue
            operation = re.search(r'\bdb_operation="(command\.(?:ResolveApproval|RetryStage))"', line)
            fingerprint = re.search(r'\bwrite_id_hash=([0-9a-f]{16})\b', line)
            if not operation or not fingerprint:
                raise RuntimeError("unidentified PostgreSQL operator event")
            name, key = operation[1], fingerprint[1]
            at = datetime.datetime.fromisoformat(line.split(" ", 1)[0].replace("Z", "+00:00"))
            ms = (at.timestamp() - epoch_zero) * 1000
            if key in rows:
                raise RuntimeError("ambiguous operator command trace")
            if kind[1] == "executing":
                queue = re.search(r'\bqueue_wait_ms=(\d+)(?:\s|$)', line)
                if key in pending or not queue:
                    raise RuntimeError("ambiguous PostgreSQL command admission")
                pending[key] = (name, ms, {"storage":"postgresql", "queue_wait_ms":int(queue[1]),
                                           "writer_execution_start_ms":round(ms, 3)})
                continue
            entry = pending.get(key)
            if not entry or entry[0] != name or ms < entry[1]:
                raise RuntimeError("unordered PostgreSQL command event")
            row = entry[2]
            if kind[1] == "locked":
                lock = re.search(r'\bwrite_lock_wait_ms=(\d+) busy_retries=(\d+)(?:\s|$)', line)
                if not lock or "lock_wait_ms" in row:
                    raise RuntimeError("ambiguous PostgreSQL command lock")
                row.update(lock_wait_ms=int(lock[1]), busy_retries=int(lock[2]))
                pending[key] = (name, ms, row)
            else:
                if "lock_wait_ms" not in row:
                    raise RuntimeError("missing PostgreSQL command lock")
                row["writer_commit_ms"] = round(ms, 3)
                rows[key] = row
                pending.pop(key)
    if pending:
        raise RuntimeError("unconfirmed PostgreSQL command in measurement")
    return rows


def _checked_writer_timing(timing):
    fields = ("queue_wait_ms", "lock_wait_ms", "busy_retries",
              "writer_execution_start_ms", "writer_commit_ms")
    if not isinstance(timing, dict):
        raise RuntimeError("native DbWriter trace missing for command")
    for field in fields:
        value = timing.get(field)
        if (type(value) not in (int, float) or value < 0
                or (type(value) is float and not math.isfinite(value))):
            raise RuntimeError(f"native DbWriter trace incomplete or invalid: {field}")
    if (type(timing["busy_retries"]) is not int
            or timing["writer_commit_ms"] < timing["writer_execution_start_ms"]):
        raise RuntimeError("native DbWriter trace has invalid completion ordering or retry count")
    return timing


def window(binary, port, backend, tier, output, container=None, accepted_seed=None, *, budgets=None,
           sample=process_resources):
    if budgets is None:
        budgets = read(Path(os.environ.get("CHAINWORKS_REVIEW_STORAGE_BUDGETS",
                                          ROOT / "docs/evidence/review-storage/trial-budgets.json")))
    if backend != PG_BACKEND:
        raise ValueError("unregistered backend")
    lab = PostgresLab(binary,port)
    output.mkdir(parents=True)
    write(output / "fixture.json",{"root":str(lab.root),"publication_waves":PUBLICATION_WAVES})
    start_clock = time.monotonic()
    start_wall = time.time()
    postgres_before = postgres_statistics(container)
    resource_samples = []
    global_health_samples = []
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
    list_latencies, list_requests = [], []
    exact_latencies = []
    mandatory_list_samples, search_samples, first_visible = [], [], {}
    last_sample = 0
    reader = None
    initial_failed = set()
    try:
        if accepted_seed is None:
            raise RuntimeError("canonical native accepted-list seed required")
        # All 20 windows use the same compiled test provider. Its real ACP
        # connection, confinement, relay, broker and signed daemon stay in use.
        rules = runpy.run_path(str(ROOT / "scripts/review-storage-v6.py"))
        gate_dir = output.resolve().parent.parent
        registration = rules["read"](gate_dir / "trial.json")
        peer = rules["registered_peer"](gate_dir, registration)
        shutil.copyfile(peer, lab.provider)
        lab.provider.chmod(0o700)
        lab.registered_peer_sha256 = registration["peer_sha256"]
        setup = restore_accepted_seed(accepted_seed, lab)
        lab.start()
        observe_mandatory_list(lab, setup, [])  # setup proof is outside measured samples
        setup["public_source_verification"] = verify_seed_sources(lab, setup)
        setup["disk_before"] = disk_components(lab)
        setup["postgres_before"] = postgres_disk_components(container, [setup["run_id"]])
        # Snapshot only historical failures. A provider can be denied as soon
        # as its run starts, before the driver begins waiting for saturation.
        initial_failed = {row["id"] for row in lab.read("SELECT id FROM work_items WHERE status='failed'")}
        runs, targets = prepare_window(lab, tier, backend, container, output)
        def saturated():
            check_native_work_items(lab, initial_failed, output, "before ACP saturation")
            return observe_saturation(lab,[run for run,_,_ in runs])
        observed_peers = wait_for(saturated, timeout=120, description="live native ACP saturation")
        write(output / "native-saturation.json", observed_peers)
        clients = [Client(lab.port, lab.token) for _ in range(40)]
        reader = lab.connection()
        reader.execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        reader.execute("SELECT COUNT(*) FROM command_journal").fetchone()
        zero = time.monotonic() + .3
        publish_window_start(lab.root, zero)
        wall_at_zero = time.time() + zero - time.monotonic()
        wal_bytes = lab.retained_wal
        initial_wal_bytes = wal_bytes()
        peak = initial_wal_bytes
        release = None
        marked = []
        accepted_at_release = None
        visible_at = None
        continued_visibility_at = None
        last_visibility_check = 0
        effects_reader = postgres_effects(lab,targets)
        with effects_reader as effect_job, concurrent.futures.ThreadPoolExecutor(max_workers=40) as workers:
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
                peak = max(peak, wal_bytes())
                if time.monotonic()-last_sample >= .5:
                    last_sample = time.monotonic()
                    check_native_work_items(lab, initial_failed, output, "during timed publication")
                    resource_samples.append(sample(lab.process.pid))
                    began = time.monotonic_ns()
                    projected = lab.client.call("runs.list",{})
                    received = time.monotonic_ns()
                    list_latencies.append((received-began)/1e6)
                    list_requests.append(dict(rpc=lab.client.request_id, start_ns=began,
                        end_ns=received, rows=len(projected),
                        ordered_ids_sha256=item_identity([v["id"] for v in projected])))
                    if time.monotonic() >= zero:
                        observe_global_writer_health(lab, global_health_samples)
                        observe_mandatory_list(lab, setup, mandatory_list_samples)
                        # Round robin keeps public read traffic identical at
                        # each tier; all generations must be observed below.
                        search_run = runs[(len(mandatory_list_samples)-1) % len(runs)][0]
                        observe_search(lab, search_run, search_samples, first_visible)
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
                        page=observe_search(lab,mark["run_id"],search_samples,first_visible)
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
            effects = effect_job.result(timeout=240)
        traces = _operator_timings(lab, wall_at_zero)
        for entry in commands:
            case=targets[entry["ordinal"]][entry["kind"]]
            journal_ok,domain_ok,journal=verify(lab,case,entry["kind"])
            if not journal_ok or not domain_ok:
                raise RuntimeError("operator command lacks one verified native journal/result")
            entry["request_id"]=case["args"]["caller_request_id"]
            entry["run_id"]=case["run"]
            entry["original_stage_execution_id"]=case["stage"]
            entry["target_approval_id"]=case["args"].get("approval_id")
            entry["journal_id"]=journal
            entry["writer_timing"]=_checked_writer_timing(
                traces.get(hashlib.sha256(journal.encode()).hexdigest()[:16]))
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
            record["accepted_at_ms"] = stamp
            if record["fresh_publication_ms"] < 0:
                raise RuntimeError("native timing clock moved backwards")
        # Collect projection visibility for the whole accepted timed cohort,
        # separately from DB2's stricter continued-publication condition.
        projection_deadline = time.monotonic() + 30
        while any((row["run_id"], row["generation"], row["name"]) not in first_visible for row in accepted):
            if time.monotonic() >= projection_deadline:
                raise RuntimeError("accepted timed cohort lacks complete native search projection observations")
            for run, _, _ in runs:
                observe_search(lab, run, search_samples, first_visible, "projection_tail")
            time.sleep(.1)
        observe_global_writer_health(lab, global_health_samples, phase="completion")
        projection_lag = []
        for row in accepted:
            observed = first_visible[(row["run_id"], row["generation"], row["name"])]
            # Search may win the tiny interval between SQLite commit and the
            # original receipt-ready log marker. It is then already visible at
            # that endpoint; preserve the signed observation as well as lag0.
            delta = observed - row["accepted_at_ms"]
            lag = max(0, delta)
            projection_lag.append({"run_id":row["run_id"], "generation":row["generation"], "name":row["name"],
                "accepted_at_ms":row["accepted_at_ms"], "first_visible_at_ms":observed,
                "visibility_minus_receipt_ms":delta, "lag_ms":lag})
        visible_wall_ms=(wall_at_zero + (continued_visibility_at or time.monotonic())-zero)*1000
        continued_verified=continued_visibility_at is not None and any(commit_times[row["agent_execution_id"]]>visible_wall_ms for row in accepted)
        if abs((time.time()-start_wall) - (time.monotonic()-start_clock)) > .05:
            raise RuntimeError("measurement clock drift exceeds 50ms")
        review_observations = {"schema_version":"review_storage_load_observations_v1", "setup":setup,
            "mandatory_list":mandatory_list_samples, "search":search_samples, "projection_lag":projection_lag,
            "publication_count":len(accepted),
            "projection_lag_scope":"native post-commit receipt to first public search visibility; includes polling interval; signed visibility_minus_receipt_ms is preserved, already-visible at receipt has lag0; no replacement for DB2 continued publication"}
        for key, samples, field in (("mandatory_list", mandatory_list_samples, "elapsed_ms"),
                                   ("search", [sample for sample in search_samples if sample["phase"]=="concurrent_publication"], "elapsed_ms"),
                                   ("projection_lag", projection_lag, "lag_ms")):
            review_observations[key + "_distribution"] = {
                f"p{n}_ms":percentile([sample[field] for sample in samples], n) for n in (50,95,99)}
        result = {
            "global_writer_health":summarize_global_writer_health(global_health_samples),
            "review_observations":review_observations,
            "postgres_before":postgres_before,
            "postgres_resource_samples":postgres_resource_samples,"postgres_resource_errors":postgres_resource_errors,
            "resource_samples":resource_samples,
            "cpu_peak_percent":max(row["cpu_percent"] for row in resource_samples),
            "memory_peak_bytes":max(row["rss_bytes"] for row in resource_samples),
            "run_list_p95_ms":percentile(list_latencies,95),
            "run_list_requests":list_requests,
            "exact_read_p95_ms":percentile(exact_latencies,95),
            "run_list_latencies_ms":list_latencies, "exact_read_latencies_ms":exact_latencies,
            "peer_sha256":rules["digest"](lab.provider),
            "backend":backend,"concurrency":tier,"active_acp":len(observed_peers["peers"]),
            "native_saturation":observed_peers,
            "effect_clock_zero":zero,"effect_poll_seconds":EFFECT_POLL_SECONDS,
            "effect_endpoint":"First successful committed owner read on host monotonic clock including polling and query time",
            "wal_measurement":"bytes from checkpoint redo LSN through insertion LSN",
            "accepted":accepted,"commands":commands,"effects":effects,"wal_peak_bytes":peak,
            "wal_at_start_bytes":initial_wal_bytes,"wal_peak_growth_bytes":peak-initial_wal_bytes,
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
        writer_locks=[row["writer_timing"]["lock_wait_ms"] for row in commands]
        result["writer_queue"]={f"p{n}_ms":percentile(writer_queues,n) for n in (50,95,99)}
        result["writer_lock"]={f"p{n}_ms":percentile(writer_locks,n) for n in (50,95,99)}
        result["writer_health"]="critical" if result["writer_queue"]["p95_ms"]>=500 else "warning" if result["writer_queue"]["p95_ms"]>=100 else "healthy"
        result["writer_health_scope"]="40 operator-command-correlated queue traces; canonical global lock state is global_writer_health.state"
        result["writer_queue_scope"]="40 operator-command-correlated DbWriter queue waits"
        result["writer_lock_scope"]="40 operator-command-correlated lock waits"
        raw_samples = committed_command_samples(result)
        for kind in ("approve", "retry"):
            values = [entry for entry in commands if entry["kind"]==kind]
            durations = [entry.get("elapsed_ms",entry.get("latency_ms",entry.get("duration_ms"))) for entry in values]
            if any(value is None for value in durations):
                raise RuntimeError(f"command timing result shape unsupported {list(values[0])}")
            result["operator"][kind] = {"p50_ms":percentile(durations,50),"p95_ms":percentile(durations,95),"p99_ms":percentile(durations,99)}
            outcomes = [sample["effect_latency_ms"] for sample in raw_samples[kind]]
            result["operator"][kind]["effect_p95_ms"] = percentile(outcomes,95)
            result["operator"][kind]["effect_p99_ms"] = percentile(outcomes,99)
        finish_post_timing_window(lab, output, result, budgets, container,
                                  [setup["run_id"], *[run for run,_,_ in runs]])
        shutdown = runpy.run_path(str(ROOT / "scripts/review-storage-shutdown.py"))
        shutdown["exercise"](lab,output,{r for r,_,_ in runs},len(result["accepted"]),wait_for,write)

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
        diagnosis["global_writer_health"] = summarize_global_writer_health(global_health_samples)
        diagnosis["mandatory_list_samples"] = mandatory_list_samples
        diagnosis["search_samples"] = search_samples
        try:
            diagnosis["failed_work_items"] = native_work_item_failures(lab, initial_failed)
        except Exception as capture_error:
            diagnosis["capture_error_type"] = type(capture_error).__name__
        write(output / "collection-failure.json", diagnosis)
        raise
    finally:
        if reader is not None:
            try:
                reader.rollback()
            except RuntimeError:
                pass
            reader.close()
        stop_sampler.set()
        sampler.join(timeout=12)
        lab.collect_and_close(output)
    result["launches"] = lab.launch_witnesses()
    result["postgresql_owner"] = lab.store_id
    result["physical_postgresql_instance"] = os.environ["REVIEW_STORAGE_TEST_INSTANCE"]
    ticket = output.with_suffix(".server.json")
    if read(ticket)["container_sha256"] != hashlib.sha256(container.encode()).hexdigest():
        raise ValueError("changed measurement server")
    result["server_sha256"] = rules["digest"](ticket)
    result["runtime_events"] = rules["PIPELINE"]["runtime_events"](output/"daemon.log")
    write(output / "window.json", result)
    return result


def committed_command_samples(window):
    """Reconstruct every effect bound from the recorded native identities and host clock."""
    def require(ok):
        if not ok:
            raise ValueError("invalid or unbound committed command effect")
    def numeric(v):
        return type(v) in (float,int) and math.isfinite(v) and v >= 0
    zero = window["effect_clock_zero"]
    require(numeric(zero) and zero>0 and window["effect_poll_seconds"]==EFFECT_POLL_SECONDS)
    commands, effects = window["commands"], window["effects"]
    by_request = {e["request_id"]:e for e in effects}
    require(len(commands)==len(effects)==len(by_request)==40)
    for field in ("request_id","journal_id","run_id","original_stage_execution_id"):
        require(len({c[field] for c in commands if isinstance(c[field],str) and c[field]})==40)
    for field in ("effect_stage_execution_id","approval_id"):
        require(len({e[field] for e in effects if isinstance(e[field],str) and e[field]})==40)
    result = {"approve":[],"retry":[]}
    for cmd in commands:
        kind = cmd["kind"]
        e = by_request[cmd["request_id"]]
        require(kind in result and e["command"]==kind and e["verified"] is True and e["schema_version"]==PG_EFFECT_SCHEMA and window["backend"] == PG_BACKEND)
        require(cmd["accepted"] is True and e["followthrough_utc"] and not any(cmd.get(k) for k in ("error","timeout","busy")))
        require(all(e[field]==cmd[field] for field in ("run_id","journal_id","original_stage_execution_id")))
        require(e["original_stage_execution_id"] != e["effect_stage_execution_id"])
        if kind=="approve":
            require(cmd["target_approval_id"]==e["approval_id"] and e["status"]=="completed"
                    and e["current_state"]=="operator_done" and e["followthrough_utc"]==e["completed_at"])
        else:
            require(cmd["target_approval_id"] is None and e["status"]=="waiting_approval" and e["current_state"]=="retry" and e["completed_at"] is None)
        stamp = e["observed_monotonic_ns"]
        require(type(stamp) is int and stamp>0 and numeric(cmd["send_ms"]) and numeric(cmd["latency_ms"]))
        duration = (stamp/1e9-zero)*1000-cmd["send_ms"]
        require(numeric(duration))
        result[kind].append({"request_id":cmd["request_id"], "journal_id":cmd["journal_id"],"run_id":cmd["run_id"],
            "ordinal":cmd["ordinal"],"response_latency_ms":cmd["latency_ms"], "effect_latency_ms":duration,
            "observed_monotonic_ns":stamp,"followthrough_utc":e["followthrough_utc"],
            "original_stage_execution_id":e["original_stage_execution_id"],
            "effect_stage_execution_id":e["effect_stage_execution_id"],"approval_id":e["approval_id"]})
    for samples in result.values():
        require(len(samples)==20 and {s["ordinal"] for s in samples}==set(range(20)))
    return result


def validate_windows(windows):
    failures = []
    # Completeness is part of qualification: a fast unobserved operation is not
    # evidence. Keep this pure so saved raw windows can be rechecked offline.
    def require(condition):
        if not condition:
            raise ValueError("required measurement missing or invalid")
    def number(value, *, positive=False):
        return type(value) in (int, float) and math.isfinite(value) and (value > 0 if positive else value >= 0)
    def digest(value):
        return isinstance(value, str) and re.fullmatch(r"[0-9a-f]{64}", value) is not None
    for ordinal, row in enumerate(windows):
        try:
            for kind,samples in committed_command_samples(row).items():
                for n in (95,99):
                    for metric,prefix in (("effect_latency_ms","effect_"),("response_latency_ms","")):
                        require(math.isclose(percentile([s[metric] for s in samples], n),
                                             row["operator"][kind][f"{prefix}p{n}_ms"],rel_tol=0,abs_tol=.000001))
        except (KeyError,TypeError,ValueError,OverflowError):
            failures.append(f"{ordinal}:committed_command_effects_missing_or_invalid")
        try:
            health = row["global_writer_health"]
            observed_health = summarize_global_writer_health(health["samples"])
            require(health["schema_version"]=="review_storage_global_writer_health_v1")
            require(health["samples"] and not observed_health["invalid_observations"])
            samples = health["samples"]
            require(len(samples) >= 2 and all(s["phase"] == "concurrent_publication" for s in samples[:-1]))
            final = samples[-1]
            require(final["phase"] == "completion" and type(final["started_monotonic_ns"]) is int)
            require(all(type(s["started_monotonic_ns"]) is int and 0 < s["started_monotonic_ns"] <= final["started_monotonic_ns"]
                        for s in samples[:-1]))
            require(number(final["started_at_ms"], positive=True) and final["started_at_ms"] <= final["observed_at_ms"])
            final_ms = (final["started_monotonic_ns"]/1e9 - row["effect_clock_zero"])*1000
            require(all(final_ms >= c["send_ms"] + c["latency_ms"] for c in row["commands"]))
            require(all(final["started_monotonic_ns"] >= e["observed_monotonic_ns"] for e in row["effects"]))
            require(all(final["started_at_ms"] >= a["accepted_at_ms"] for a in row["accepted"]))
            if (any(s["payload"]["writer"]["busyRetryExhaustedTotal"] > 0 for s in samples)
                    and "writer_busy_retry_exhausted" not in failures):
                failures.append("writer_busy_retry_exhausted")
            require(health["warn_ms"]==100 and health["critical_ms"]==500)
            require(health["state"]==observed_health["state"]
                    and health["max_observed_lock_p95_ms"]==observed_health["max_observed_lock_p95_ms"])
            if observed_health["max_observed_lock_p95_ms"]>=500:
                failure = "global_writer_lock_wait_exceeds_storage_health_500ms"
                if failure not in failures:
                    failures.append(failure)
        except (KeyError,TypeError,ValueError,AssertionError):
            failures.append(f"{ordinal}:required_global_writer_health_missing_or_invalid")
        try:
            observed = row["review_observations"]
            setup = observed["setup"]
            require(observed["schema_version"] == "review_storage_load_observations_v1")
            require(setup["origin"] == "completed_native_review_context_fixture_v1")
            require(setup["run_id"] and digest(setup["manifest_sha256"]))
            require(digest(setup["accepted_identity_sha256"]))
            require(type(setup["accepted_item_count"]) is int and setup["accepted_item_count"] == REGISTERED_ACCEPTED_ITEMS)
            require(setup["included_in_timed_publications"] is False)
            instance = setup["store_instance"]
            require(instance["original_database_id"] and instance["database_id"]
                    and instance["original_database_id"] != instance["database_id"])
            require(digest(instance["accepted_snapshot_sha256"]))
            source_proof = setup["public_source_verification"]
            require(type(source_proof["count"]) is int and source_proof["count"] == REGISTERED_EXACT_SOURCES)
            refs = setup["accepted_source_refs"]
            require(refs == registered_source_refs(refs))
            require(item_identity(refs) == source_proof["expected_sha256"] == source_proof["observed_sha256"])
            listing, searches, lag = (observed[key] for key in ("mandatory_list", "search", "projection_lag"))
            require(listing and searches and lag)
            for sample in listing:
                require(sample["run_id"] == setup["run_id"] and number(sample["elapsed_ms"]))
                require(number(sample["observed_at_ms"], positive=True))
                require(type(sample["item_count"]) is int and sample["item_count"] == setup["accepted_item_count"])
                require(sample["identity_sha256"] == setup["accepted_identity_sha256"])
            for sample in searches:
                require(sample["run_id"] and number(sample["elapsed_ms"]))
                require(number(sample["observed_at_ms"], positive=True))
                require(type(sample["hit_count"]) is int and sample["hit_count"] >= 0)
                require(sample["coverage"] in ("complete", "lagging", "unavailable"))
                require(isinstance(sample["position"], str))
                require(sample["phase"] in ("concurrent_publication", "projection_tail"))
            concurrent_searches = [sample for sample in searches if sample["phase"] == "concurrent_publication"]
            require(any(sample["hit_count"] > 0 for sample in concurrent_searches))
            expected = row["concurrency"] * PUBLICATION_WAVES * 2
            require(type(observed["publication_count"]) is int and observed["publication_count"] == expected)
            require(len(lag) == expected)
            accepted = {(sample["run_id"], sample["generation"], sample["name"]): sample["accepted_at_ms"]
                        for sample in row["accepted"]}
            require(len(accepted) == expected)
            keys = set()
            for sample in lag:
                key = (sample["run_id"], sample["generation"], sample["name"])
                require(sample["run_id"] and sample["name"] and key not in keys)
                keys.add(key)
                require(type(sample["generation"]) is int and sample["generation"] > 0)
                require(number(sample["accepted_at_ms"], positive=True) and number(sample["first_visible_at_ms"], positive=True))
                require(accepted.get(key) == sample["accepted_at_ms"])
                delta = sample["first_visible_at_ms"] - sample["accepted_at_ms"]
                require(sample["visibility_minus_receipt_ms"] == delta)
                require(number(sample["lag_ms"]) and sample["lag_ms"] == max(0, delta))
            require(keys == set(accepted))
            for name, samples, field in (("mandatory_list", listing, "elapsed_ms"),
                                         ("search", concurrent_searches, "elapsed_ms"), ("projection_lag", lag, "lag_ms")):
                distribution = observed[name + "_distribution"]
                for percentile_number in (50, 95, 99):
                    value = distribution[f"p{percentile_number}_ms"]
                    require(number(value) and math.isclose(value, percentile([sample[field] for sample in samples], percentile_number), abs_tol=0.000001))
        except (KeyError, TypeError, ValueError, AssertionError):
            failures.append(f"{ordinal}:required_review_observations_missing_or_invalid")
        try:
            disk = row["disk_components"]
            require(disk["schema_version"] == "review_storage_load_disk_v1")
            require(disk["scope"] == "window_database_with_registered_native_setup")
            physical = ("postgres_history_relation_bytes", "postgres_index_bytes", "postgres_body_payload_bytes")
            for name in ("unique_body_bytes","body_store_file_bytes","backup_bytes",*physical):
                require(type(disk[name]) is int and disk[name] >= 0)
            require(disk["unique_body_bytes"] > 0 and disk["backup_bytes"] > 0)
            require(row["backend"] == PG_BACKEND)
            require(disk["execution_storage"] == PG_BACKEND)
            require(all(disk[key] > 0 for key in physical))
            require(type(disk["postgres_search_relation_bytes"]) is int and disk["postgres_search_relation_bytes"]>0)
            require(type(row["postgres_wal_delta_bytes"]) is int and row["postgres_wal_delta_bytes"]>0)
            backup = disk["backup"]
            require(backup["backup_id"] and digest(backup["manifest_hash"]))
            require(type(backup["frontier"]) is int and backup["frontier"] > 0)
            require(number(backup["verified_at_ms"], positive=True))
        except (KeyError, TypeError, ValueError, AssertionError):
            failures.append(f"{ordinal}:required_disk_components_missing_or_invalid")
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
        failures.append("postgresql_wal_warning")
    return failures


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("--binary",required=True,type=Path)
    parser.add_argument("--out",required=True,type=Path)
    parser.add_argument("--budgets",required=True,type=Path)
    parser.add_argument("--accepted-seed",required=True,type=Path,
                        help="portable snapshot exported after the real complete native P113 aggregate fixture")
    parser.add_argument("--phase",default="load",choices=("load",))
    parser.add_argument("--collect")
    parser.add_argument("--isolated-port", type=int)
    parser.add_argument("--isolated-id")
    parser.add_argument("--resource-monitor")
    args=parser.parse_args()
    v6 = runpy.run_path(str(ROOT / "scripts/review-storage-v6.py"))
    pipeline = runpy.run_path(str(ROOT / "scripts/review-storage-window.py"))
    root = args.out.parent
    trial = v6["read"](root/"trial.json")
    if args.phase != args.out.name or trial["host"] != v6["host"]():
        raise RuntimeError("unregistered trial environment")
    registration = v6["registration"](root,args.phase)
    if args.collect:
        if (not args.resource_monitor or registration != read(args.out/"registration.json")
                or args.collect not in registration["schedule"]
                or root != args.binary.parent):
            raise RuntimeError("unregistered measurement window")
        tier, _, arm = args.collect.split("-")
        binary, seed = args.binary, args.accepted_seed
        if (arm != "P" or v6["digest"](binary) != trial["binary_sha256"]
                or v6["digest"](seed/"manifest.json") != trial["seeds"]["P"]
                or read(args.budgets) != trial["budgets"]):
            raise RuntimeError("changed measurement input")
        output = args.out/args.collect
        sample = window(binary, args.isolated_port, PG_BACKEND,
                        int(tier), output, args.isolated_id, seed, budgets=trial["budgets"],
                        sample=lambda pid: sample_resources(args.resource_monitor, pid))
        write(output/"operator-intervals.json", v6["operator_intervals"](output,sample))
        write(output/"list-intervals.json", v6["list_intervals"](output,sample))
        pipeline["finish"](output,trial,binary,v6)
        return 0
    args.out.mkdir(parents=True,exist_ok=False)
    budgets=read(args.budgets)
    readback = runpy.run_path(str(ROOT / "scripts/review-storage-execution-readback.py"))
    gate = runpy.run_path(str(ROOT / "scripts/review-storage-gate.py"))
    if (v6["digest"](args.binary) != trial["binary_sha256"]
            or trial["budgets"] != budgets or trial["source_sha256"] != gate["fingerprint"]()
            or TIERS != (10,1) or PUBLICATION_WAVES != 20 or EFFECT_POLL_SECONDS != 0.025):
        raise RuntimeError("unregistered workload or build")
    registration_sha = v6["seal"](args.out/"registration.json",registration)
    with pipeline["drains"]() as record:
        for name in registration["schedule"]:
            if shutil.disk_usage(ROOT).free < budgets["minimum_free_disk_bytes"]:
                raise RuntimeError("operating_budget_exceeded: free disk")
            binary = args.binary
            output = args.out/name
            print(f"Native {args.phase} window={name}",flush=True)
            with gate["measurement_cluster"](root, output=output) as (cid, port), resource_monitor() as monitor:
                tag = name.lower()
                before = v6["digest"](binary)
                start = record([sys.executable, str(Path(__file__).resolve()), *sys.argv[1:],
                             "--collect",name,"--isolated-id",cid,"--isolated-port",str(port),
                             "--resource-monitor",monitor],
                            args.out/(name+".log"),
                            observe=(root,tag,binary,trial["source_sha256"]))
                marker = output/"workload-done.json"
                end = v6["read"](marker)["end_ns"]
                readback["capture_window"](cid,output)
                if before != v6["digest"](binary) or registration_sha != v6["digest"](args.out/"registration.json"):
                    raise RuntimeError("build or registration changed during collection")
                stamp = {"workload_sha256":v6["digest"](marker),"start_ns":start, "end_ns":end,
                            "host":v6["host"](), "name":name, "trial":trial["trial"],
                            "registration_sha256":registration_sha, "binary_sha256":before,
                            "window_sha256":v6["digest"](output/"window.json")}
                pipeline["verify_marker"](output,stamp,v6)
                v6["seal"](output/"collection.json",stamp)
    comparison = v6["evaluate"](root,args.phase,globals())
    v6["seal"](args.out/"comparison.json",comparison)
    # The parent checks every threshold after reconciling all ownership evidence.
    return 0


if __name__=="__main__":
    raise SystemExit(main())
