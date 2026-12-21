#!/usr/bin/python3
import errno
import hashlib
import json
import os
import socket
import subprocess
import sys
import time
import uuid
from pathlib import Path

state = Path.cwd()
config_path = Path(os.environ["CHAINWORKS_SOURCE_CONFIG"])
config = json.loads(config_path.read_text())
for line in sys.stdin:
    call = json.loads(line)
    response = {}
    method = call.get("method")
    if method == "initialize":
        (state / "initialized").touch()
        response = {"protocolVersion": 1}
    elif method == "session/new":
        if config.get("idle_child"):
            # A normal idle child retains the pipe endpoint. It never reads stdin.
            child = os.fork()
            if child == 0:
                os.close(1)
                os.close(2)
                (state / "idle-child-ready").touch()
                time.sleep(8)
                os._exit(0)
            for _ in range(500):
                if (state / "idle-child-ready").exists():
                    break
                time.sleep(.002)
        response = {"sessionId": "python-owned-peer"}
    elif method == "session/prompt":
        if config.get("detach"):
            child = os.fork()
            if child == 0:
                os.setsid()
                for fd in [0, 1, 2]:
                    os.close(fd)
                (state / "detached").write_text(str(os.getpid()))
                time.sleep(20)
                os._exit(0)
            for _ in range(500):
                if (state / "detached").exists():
                    break
                time.sleep(.002)
        if "descriptor" in config:
            try:
                st = os.fstat(config["descriptor"])
                assert st.st_ino != config["inode"], "unexpected inherited file"
            except OSError as error:
                assert error.errno == errno.EBADF
        for name in ("HTTP_PROXY", "DATABASE_URL", "SSH_AUTH_SOCK", "CHAINWORKS_MCP_TOKEN", "PYTHONPATH"):
            assert name not in os.environ
        if config.get("keychain_probe"):
            # Only the owned, signed fixture's generated canary service is queried.
            service=config["keychain_probe"]
            assert service.startswith("com.chainworks.forge.owned-signing-fixture.")
            result=subprocess.run([str(Path(__file__).parent / "bridge"), "probe-store", config["keychain_store"], service],
                                  capture_output=True, timeout=10)
            assert result.returncode == 0
            (state / "keychain-result").write_bytes(result.stdout)
        if config.get("local_mode"):
            (state / "prompted").touch()
            print(json.dumps({"jsonrpc":"2.0", "id":call["id"], "result":{"stopReason":"end_turn"}}), flush=True)
            continue
        subprocess.run([str(Path(__file__).parent / "bridge"), "--socket-canary", config["socket"]],
                       check=True, timeout=8)
        sock = socket.socket(socket.AF_UNIX)
        sock.connect(config["socket"])
        sock.sendall(b"X")
        assert sock.recv(1) == b"Y"
        sock.close()
        (state / "prompted").touch()
        response = {"stopReason": "end_turn"}
    print(json.dumps({"jsonrpc":"2.0", "id":call["id"], "result":response}), flush=True)
    if method == "session/close":
        break
