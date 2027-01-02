"""DB3 control, deliberately unread acknowledgments, in-flight kill and replay."""

import argparse
from concurrent.futures import ThreadPoolExecutor
import http.client
import json
from pathlib import Path
import sqlite3
import time

from forge_fixture import Client, Fixture, HERE, DEFAULT_BINARY, wait_for
from measure import verify, save


def send_unread(client, case):
    """Deliver the complete request over TCP; defer reading any response bytes."""
    conn = http.client.HTTPConnection("127.0.0.1", client.port, timeout=12)
    name = case["tool"]
    if name not in client.known:
        name = name.replace(".","_")
    packet = {"jsonrpc":"2.0","id":9,"method":"tools/call",
              "params":{"name":name,"arguments":case["args"]}}
    headers = {"Authorization":f"Bearer {client.token}", "Mcp-Session-Id":client.session,
               "Content-Type":"application/json","Accept":"application/json, text/event-stream"}
    conn.request("POST","/mcp",json.dumps(packet),headers)
    return conn


def execute(fixture,items):
    clients = [Client(fixture.port,fixture.token) for _ in items]
    def one(name,case,client):
        try:
            response = client.call(case["tool"],case["args"])
            return {"status":response.get("status"), "same_request_id":response.get("request_id")==case["args"]["caller_request_id"]}
        except Exception as exc:
            return {"status":"error","message":str(exc)[:390]}
    with ThreadPoolExecutor(max_workers=len(items)) as pool:
        jobs = [pool.submit(one,name,case,client) for (name,case),client in zip(items,clients)]
        return [job.result() for job in jobs]


def facts(fixture,items):
    result=[]
    for i,(name,case) in enumerate(items):
        uniq,domain_ok,_=verify(fixture,case,name)
        rows=fixture.read("SELECT result_status,command_type FROM command_journal WHERE request_id=? ORDER BY command_type",
                          (case["args"]["caller_request_id"],))
        value = (fixture.read("SELECT decision FROM approvals WHERE id=?", (case["args"]["approval_id"],))[0]["decision"]
                 if name=="approve" else [row["attempt_number"] for row in fixture.read(
                     "SELECT attempt_number FROM stage_executions WHERE run_id=? ORDER BY attempt_number",(case["run"],))])
        result.append({"index":i,"operation":name,"journals":rows,"unique_completed":uniq,"state_verified":domain_ok,"outcome":value})
    return result


def experiment(binary):
    control=Fixture(binary)
    crash=Fixture(binary)
    sockets=[]
    try:
        control.start()
        ctl=[pair for values in control.command_targets(4,"control") for pair in values.items()]
        control_responses=execute(control,ctl)
        control_facts=facts(control,ctl)
        control.stop()
        crash.start()
        items=[pair for values in crash.command_targets(4,"restart") for pair in values.items()]
        before_clients=[Client(crash.port,crash.token) for _ in items]
        # First four commands commit. The client's application never reads their responses.
        for (_,case),client in zip(items[:4],before_clients[:4]):
            sockets.append(send_unread(client,case))
        wait_for(lambda: all(f["unique_completed"] and f["state_verified"] for f in facts(crash,items[:4])),
                 timeout=25,description="unacknowledged committed commands")
        # Hold a different write transaction while the next requests reach the real listener.
        hold=sqlite3.connect(crash.database,timeout=10,isolation_level=None)
        try:
            hold.execute("BEGIN IMMEDIATE")
            for (_,case),client in zip(items[4:],before_clients[4:]):
                sockets.append(send_unread(client,case))
            time.sleep(.15)
            pre=facts(crash,items)
            assert all(x["unique_completed"] for x in pre[:4]) and all(not x["journals"] for x in pre[4:])
            crash.stop(crash=True)
            assert crash.process.returncode == -9
        finally:
            hold.rollback()
            hold.close()
        for conn in sockets:
            conn.close()
        crash.start()
        post_recovery=facts(crash,items)
        replay=execute(crash,items)
        post=facts(crash,items)
        return {"source":"installed Forge daemon /mcp","control_responses":control_responses,"control":control_facts,
                "fault":{"sent_unread":len(items),"durable_before_kill":4,"blocked_by_write_interlock":4,
                         "delivered_tcp_requests":len(sockets),"daemon_exit_code":-9},
                "last_pre_crash":pre,"after_restart_before_replay":post_recovery,
                "redeliveries":replay,"after_replay":post,"normalized_control_matches":post==control_facts,
                "native_version_history_and_delivery_receipts":None}
    finally:
        for conn in sockets:
            conn.close()
        control.close()
        crash.close()


if __name__=="__main__":
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,default=DEFAULT_BINARY)
    parser.add_argument("--out",type=Path,default=HERE/"db-restart.json")
    opts=parser.parse_args()
    result=experiment(opts.binary)
    save(opts.out,result)
    print("control matches",result["normalized_control_matches"],"redeliveries",result["redeliveries"])
