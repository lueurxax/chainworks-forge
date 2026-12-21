"""Small real-daemon proof of provider staging against an untouched Completed P113 seed."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import time

from common import REPO, digest_file, frozen_mode, generic_catalog, version, wait_for, write


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(binary, seed, output):
    spec = importlib.util.spec_from_file_location('storage_load',REPO/'scripts/review-storage-load.py')
    load = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(load)
    output.mkdir(parents=True,exist_ok=False)
    lab = load.StorageLab(binary,1)  # SQLite arm; all peer execution is private and model-free.
    run_id = None
    try:
        setup = load.restore_accepted_seed(seed,lab)
        lab.start()
        lab.client.call("review_storage.transfer.v1",{"run_id":setup["run_id"],"backend":"sqlite_indexed_v1",
                       "idempotency_key":"small-native-source-seed-transfer"})
        before = load.observe_mandatory_list(lab,setup,[])
        before_sources = load.verify_seed_sources(lab,setup)
        require(before["item_count"] == 12 and before_sources["count"] == 15,"fixture requires the genuine 12-item,15-source seed")
        names = {role:"proposal_review_"+role for role in ("alpha","beta")}
        catalog = generic_catalog({name:".json" for name in names.values()},
                                  profiles={"alpha":"codex_writer_high","beta":"fixture_claude"})
        tasks = [{"agent":role,"task":role,"inputs":[],"outputs":[name]} for role,name in names.items()]
        wf = frozen_mode({"schema_version":1,"workflow":{"id":"source-seed-proof","name":"Source seed proof"},
            "initial_state":"publish","states":{"publish":{"label":"publish","owner":"alpha",
            "run":{"parallel":tasks},"transitions":[{"to":"done","when":"true"}]},
            "done":{"type":"end","label":"Done","owner":"alpha"}}},"api")
        specs = {}
        for role,name in names.items():
            body = json.dumps({"review_pass_id":"proof","score":8.0,
                    "items":[{"id":"item-"+role,"item_revision":1,"summary":"Private synthetic "+role}]},
                    ensure_ascii=False).encode()
            specs[role] = {"outputs":{name:lab.put(body)},"submit":True,"repeat":True,
                           "changed_body":True,"release_offset":0}
        started,_ = lab.spawn("two-source-peers",wf,catalog,{"mode":"api","stages":{"publish":{"tasks":specs}}},
                              "Native protected seed and two independent synthetic outputs")
        run_id = started["id"]
        def events_of(kind):
            failed = lab.read("SELECT last_error FROM work_items WHERE run_id=? AND status='failed'",(run_id,))
            require(not failed,"native work item failed: "+str(failed))
            return [e for e in lab.log_events() if e["run_id"] == run_id and e["type"] == kind]
        wait_for(lambda:len(events_of("begin"))==2,timeout=90,description="two observed native provider starts")
        load.publish_window_start(lab.root,time.monotonic())
        wait_for(lambda:len(events_of("finish"))==2,timeout=90,description="two real staged/replayed provider finishes")
        wait_for(lambda:lab.client.call("runs.get",{"run_id":run_id})["status"]=="completed",
                 timeout=60,description="native run completion")
        scope_rows = lab.read("SELECT agent_execution_id,state,json_extract(observation_json,'$.provider') provider,"
                  "json_extract(observation_json,'$.identity.pid') pid FROM execution_source_scopes WHERE run_id=?",
                  (run_id,))
        require(len(scope_rows)==2 and len({row["pid"] for row in scope_rows})==2
                and {row["provider"] for row in scope_rows}=={"codex","claude"}
                and all(row["state"]=="revoked" for row in scope_rows),"actual provider identity/lifecycle differs")
        submissions = events_of("submit")
        require(len(submissions)==2 and all(e["duplicate_equal"] is True for e in submissions)
                and len(events_of("altered_replay"))==2
                and all(e.get("error")=={"code":-32009,"message":"workflow_output_idempotency_conflict"}
                        for e in events_of("altered_replay")),"two staged, repeated and altered submissions required")
        accepted = []
        for event in submissions:
            role = event["task"]
            name = names[role]
            aid = event["agent_execution_id"]
            rows = lab.read("SELECT generation FROM workflow_output_generations WHERE run_id=? AND agent_execution_id=?",
                            (run_id,aid))
            require(len(rows)==1 and any(s["pid"]==event["pid"] and s["agent_execution_id"]==aid for s in scope_rows),
                    "accepted generation or peer PID differs")
            value = version(lab.client,run_id,rows[0]["generation"],name)
            digest = hashlib.sha256(value["content"].encode()).hexdigest()
            require(digest==specs[role]["outputs"][name]==value["sha256"]
                    and value["agent_execution_id"]==aid,"accepted output bytes or producer differs")
            accepted.append({"name":name,"agent_execution_id":aid,"generation":rows[0]["generation"],"sha256":digest})
        first_pid = lab.process.pid
        lab.stop(crash=True)
        require(lab.process.poll() is not None, "first daemon still live after crash")
        lab.start()
        require(lab.process.pid != first_pid, "private daemon did not restart")
        after = load.observe_mandatory_list(lab,setup,[])
        after_sources = load.verify_seed_sources(lab,setup)
        require(before["identity_sha256"]==after["identity_sha256"] and before_sources==after_sources,
                "protected seed changed after native publication")
        write(output/"proof.json",{"binary_sha256":digest_file(binary),"peer_sha256":digest_file(lab.provider),
              "manifest_sha256":setup["manifest_sha256"],"run_id":run_id,"native_observations":scope_rows,
              "restart_daemon_pids":[first_pid,lab.process.pid],"accepted":accepted,"seed_before":before,"seed_after":after,"sources":after_sources})
    except BaseException as error:
        write(output/"failure.json",{"error":str(error),"run_id":run_id})
        raise
    finally:
        lab.collect_and_close(output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("binary","seed","out"):
        parser.add_argument("--"+flag,type=Path,required=True)
    args = parser.parse_args()
    run(args.binary,args.seed,args.out)
