#!/usr/bin/env python3
"""Provider side of the paired study: synthetic supplier, no model tools."""
import json, re, socket, sys, uuid
from pathlib import Path

def send(obj):
    print(json.dumps(dict(jsonrpc="2.0", **obj)), flush=True)

if len(sys.argv)>1 and sys.argv[1] in ("version","--version","-V"):
    print("0.0.1-study")
    sys.exit(0)

session = str(uuid.uuid4())
for line in sys.stdin:
    msg=json.loads(line)
    if "id" not in msg:
        continue
    method, params = msg["method"],msg.get("params",{})
    if method=="initialize":
        result={"protocolVersion":1,"agentCapabilities":{"loadSession":True,"mcpCapabilities":{"http":True,"sse":True}}}
    elif method in ("session/new","session/load","session/resume"):
        session=params.get("sessionId",session)
        result={"sessionId":session}
    elif method=="session/prompt":
        chunks=[c.get("text","") for c in params["prompt"]]
        text="\n".join(chunks)
        binding=json.loads(re.search(r"^Forge record binding: (.+)$",text,re.M)[1])
        requested=sorted(binding["outputs"])
        home=Path(__file__).resolve().parent
        with socket.socket(socket.AF_UNIX) as channel:
            channel.settimeout(20)
            channel.connect(str(home/"responses.sock"))
            channel.sendall((json.dumps(dict(names=requested))+"\n").encode())
            payload=json.loads(channel.makefile("rb").readline(3*1024*1024))
        assert sorted(payload)==requested
        send({"method":"session/update","params":{"sessionId":session,"update":{
            "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":json.dumps({"CHAINWORKS_OUTPUT":payload},ensure_ascii=False)}}}})
        result={"sessionId":session,"stopReason":"end_turn"}
    else:
        result={}
    send({"id":msg["id"],"result":result})
    if method=="session/close":
        break
