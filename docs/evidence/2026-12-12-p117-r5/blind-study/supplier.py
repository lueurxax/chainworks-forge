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
        desc=re.search(r"^Forge record binding: (.+)$",text,re.M)
        paths=dict(re.findall(r'^- `([^`]+)`(?: companion)? -> `([^`]+)`',text,re.M))
        binding=json.loads(desc[1]) if desc else {}
        requested=sorted(binding.get("outputs",paths))
        home=Path(__file__).resolve().parent
        with socket.socket(socket.AF_UNIX) as channel:
            channel.settimeout(20)
            channel.connect(str(home/"responses.sock"))
            channel.sendall((json.dumps(dict(mode="api" if desc else "files",names=requested,paths={} if desc else paths))+"\n").encode())
            payload=json.loads(channel.makefile("rb").readline(3*1024*1024))
        assert sorted(payload)==requested
        if desc:
            send({"method":"session/update","params":{"sessionId":session,"update":{
                "sessionUpdate":"agent_message_chunk","content":{"type":"text","text":json.dumps({"CHAINWORKS_OUTPUT":payload},ensure_ascii=False)}}}})
        else:
            for key,body in payload.items():
                dest=Path(paths[key])
                assert dest.is_absolute() and dest.resolve().is_relative_to((home/"workspaces").resolve())
                dest.parent.mkdir(parents=True,exist_ok=True)
                dest.write_bytes(body.encode())
        result={"sessionId":session,"stopReason":"end_turn"}
    else:
        result={}
    send({"id":msg["id"],"result":result})
    if method=="session/close":
        break
