#!/usr/bin/python3 -B
"""The controlled peer has no intermediate file input or output."""
import hashlib, json, os, re, secrets, sys, uuid

def send(obj):
    print(json.dumps(dict(jsonrpc="2.0", **obj)), flush=True)

if len(sys.argv)>1 and sys.argv[1] in ("version","--version","-V"):
    print("0.0.1-tree-control")
    sys.exit(0)

scratch = os.path.join(os.environ.get("TMPDIR","/tmp"),"p117-peer-"+str(os.getpid()))
os.mkdir(scratch,0o700)
os.environ["TMPDIR"]=scratch
session = str(uuid.uuid4())
for line in sys.stdin:
    msg = json.loads(line)
    if "id" not in msg:
        continue
    method, params = msg["method"], msg.get("params", {})
    if method == "initialize":
        result = {"protocolVersion":1,"agentCapabilities":{"loadSession":True,"mcpCapabilities":{"http":True,"sse":True}}}
    elif method in ("session/new","session/load","session/resume"):
        session = params.get("sessionId",session)
        result = {"sessionId":session}
    elif method == "session/prompt":
        chunks = [c.get("text","") for c in params["prompt"]]
        text = "\n".join(chunks)
        desc = json.loads(re.search(r"^Forge record binding: (.+)$",text,re.M)[1])
        assert desc["expected_generation"] in (0,1)
        if desc["stage_id"] == "write":
            output = {"challenge":secrets.token_hex(24)}
        elif desc["stage_id"] == "read":
            inputs = [json.loads(c)["forge_workflow_input"] for c in chunks if c.lstrip().startswith("{") and "forge_workflow_input" in c]
            record, = [r for r in inputs if r["name"]=="challenge"]
            assert record["generation"]==1 and len(record["content"])==48
            digest=hashlib.sha256(record["content"].encode()).hexdigest()
            assert digest==record["sha256"]
            output={"proof":digest}
        else:
            raise RuntimeError("incorrect stage")
        assert set(output) == set(desc["outputs"])
        send({"method":"session/update","params":{"sessionId":session,"update":{
            "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":json.dumps({"CHAINWORKS_OUTPUT":output})}}}})
        result={"stopReason":"end_turn","sessionId":session}
    else:
        result={}
    send({"id":msg["id"],"result":result})
    if method=="session/close":
        break
