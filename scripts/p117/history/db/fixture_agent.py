#!/usr/bin/env python3
"""Local ACP test double. The host runs the real Forge daemon and adapters."""

import json
import os
from pathlib import Path
import sys
import time
import uuid


def emit(value):
    print(json.dumps({"jsonrpc": "2.0", **value}), flush=True)


def reply(request_id, value):
    emit({"id": request_id, "result": value})


def serve():
    session = str(uuid.uuid4())
    workspace = None
    for line in sys.stdin:
        req = json.loads(line)
        method, request_id = req.get("method"), req.get("id")
        if method == "initialize":
            reply(request_id, {"protocolVersion": 1})
        elif method == "session/new":
            workspace = Path(req["params"]["cwd"])
            reply(request_id, {"sessionId": session})
        elif method == "session/prompt":
            if workspace is None:
                raise RuntimeError("session/new required")
            # Only the synthetic load workspaces carry this marker. Each live ACP
            # process emits ongoing work while the operator receives commands.
            if (workspace / "load.enabled").exists():
                active = workspace / ("active-" + str(os.getpid()))
                active.write_text(session)
                try:
                    while (workspace / "load.enabled").exists():
                        emit({"method": "session/update", "params": {"sessionId": session,
                              "update": {"sessionUpdate": "agent_message_chunk",
                                         "content": {"type": "text", "text": "fixture heartbeat\n"}}}})
                        time.sleep(.5)
                finally:
                    active.unlink(missing_ok=True)
            reply(request_id, {"stopReason": "end_turn"})
        elif request_id is not None:
            reply(request_id, {})


if __name__ == "__main__":
    serve()
