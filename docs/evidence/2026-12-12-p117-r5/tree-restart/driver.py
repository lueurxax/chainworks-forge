"""Synthetic Linux daemon restart and versioned publication control."""
import json, hashlib, os, sys, tempfile, time, uuid
from pathlib import Path
src = Path.home()/"p117/src-v2"
sys.path.insert(0,str(src/"docs/evidence/2026-12-08-p117/native-cutover"))
from common import Lab, generic_catalog, outcome, version
from archive import state_of, approvals

# Only the disposable lab prefix differs from the original macOS harness.
mk = tempfile.mkdtemp
def scratch(*args, **kw):
    if kw.get("dir")=="/private/tmp":
        kw["dir"]=str(Path.cwd())
    return mk(*args,**kw)
tempfile.mkdtemp=scratch
binary=Path(os.environ["CARGO_TARGET_DIR"])/"debug/control-plane"
lab=Lab(binary)
lab.provider.write_bytes(Path("peer.py").read_bytes())
lab.provider.chmod(0o700)
print("root",lab.root,flush=True)
def task(who,name,ins,outs,target):
    return {"label":name,"owner":who,"run":{"sequence":[{"agent":who,"task":name,"inputs":ins,"outputs":outs}]},
            "transitions":[{"to":target,"when":"exists('"+outs[0]+"')"}]}
wf={"schema_version":1,"workflow":{"id":"tree_control","name":"Tree control","execution":{"artifact_transport":"versioned_api"}},"initial_state":"write",
    "states":{"write":task("alpha","issue_challenge",[],["challenge"],"approve"),
    "approve":{"type":"manual_gate","label":"Accept","owner":"alpha","approval":"required",
               "transitions":[{"to":"read","when":"approval.granted == true"}]},
    "read":task("beta","answer_challenge",["challenge"],["proof"],"done"),"done":{"type":"end","label":"End","owner":"alpha"}}}
def reach(status):
    until=time.monotonic()+80
    last=None
    while time.monotonic()<until:
        row=state_of(lab,rid)
        if row!=last:
            print(row,flush=True)
            last=row
        if row[0]==status:
            return
        if row[0] in ("blocked","failed","cancelled"):
            print(str(outcome(lab,rid))[:840],flush=True)
            raise RuntimeError("unexpected stop")
        time.sleep(0.25)
    raise RuntimeError("state deadline")

try:
    lab.start()
    p1=lab.process.pid
    print("daemon",p1,flush=True)
    resp,_=lab.spawn("isolated",wf,generic_catalog({"challenge":".md","proof":".md"}),{"mode":"api"},"control")
    rid=resp["id"]
    reach("waiting_approval")
    first=version(lab.client,rid,1,"challenge")
    aid=approvals(lab,rid)[0]["subject_id"]
    lab.stop(crash=True)
    assert lab.process.returncode==-9
    lab.start()
    p2=lab.process.pid
    assert p1!=p2
    print("daemon",p2,flush=True)
    assert first==version(lab.client,rid,1,"challenge")
    assert approvals(lab,rid)[0]["subject_id"]==aid
    lab.client.call("approvals.resolve",{"approval_id":aid,"resolution":"approve","caller_request_id":str(uuid.uuid4())})
    reach("completed")
    answer=version(lab.client,rid,2,"proof")
    print("record keys",list(first),list(answer),flush=True)
    assert answer["content"]==first["sha256"]==hashlib.sha256(first["content"].encode()).hexdigest()
    result=outcome(lab,rid)
    assert [s["stage_id"] for s in result["stages"]]==["write","approve","read","done"]
    print(json.dumps(dict(status=result["status"],processes=[p1,p2],approval=aid,challenge_sha256=first["sha256"],proof_sha256=answer["sha256"],stages=result["stages"])),flush=True)
finally:
    lab.stop()
