#!/usr/bin/python3
"""Apple MCP fixture installed in a temporary developer directory by transport tests."""
import json
import os
from pathlib import Path

from protocol import recv_strict, reply, require

directory = Path(__file__).resolve().parent
assert os.environ["MCP_XCODE_PID"] == "17"
assert Path(os.environ["DEVELOPER_DIR"]) / "usr/bin" == directory
assert Path(os.environ["HOME"]) == Path(os.environ["TMPDIR"]) == directory.parent.parent
assert os.environ["USER"] == os.environ["LOGNAME"] == "fixture"
assert not {"CHAINWORKS_MCP_TOKEN", "MCP_XCODE_SESSION_ID", "CARGO_MANIFEST_DIR"} & os.environ.keys()

reply(require("initialize"), {"protocolVersion": "2025-06-18", "capabilities": {"tools": {}},
                             "serverInfo": {"name": "xcode-tools", "version": "25317"}})
require("notifications/initialized")
reply(require("tools/list"), {"tools": json.loads((directory / "tools.json").read_text())["tools"]})
while (request := recv_strict()) is not None:
    assert request["method"] == "tools/call"
    name, args = request["params"]["name"], request["params"]["arguments"]
    with (directory / "calls").open("a") as log:
        print(name, file=log)
    if name == "XcodeOpenWorkspace":
        result = {"workspaceIdentifier": Path(args["path"]).stem, "workspacePath": args["path"]}
    else:
        assert name == "XcodeRead"
        project = args["workspaceIdentifier"]
        assert args == {"workspaceIdentifier": project, "filePath": "Sentinel.txt", "offset": 1, "limit": 8}
        result = {"content": "1\t" + project, "filePath": args["filePath"], "fileSize": 3,
                  "totalLines": 1, "linesRead": 1, "startLine": 1}
    reply(request, {"structuredContent": result})
