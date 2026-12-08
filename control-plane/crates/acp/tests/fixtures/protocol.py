#!/usr/bin/env python3
import json
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + '\n')
    sys.stdout.flush()


def recv_strict():
    line = sys.stdin.readline().strip()
    return json.loads(line) if line else None


def recv():
    try:
        return recv_strict()
    except json.JSONDecodeError:
        return None


def require(method=None):
    message = recv()
    if message is None or (method is not None and message.get("method") != method):
        sys.exit(1)
    return message


def reply(message, result):
    send({"jsonrpc": "2.0", "id": message["id"], "result": result})


def initialize(**fields):
    reply(require(), {"protocolVersion": 1, **fields})


def open_session(session_id, method=None):
    message = require(method)
    reply(message, {"sessionId": session_id})


def finish_prompt(message, session_id):
    reply(message, {"stopReason": "end_turn", "sessionId": session_id})


def read_trailing_message():
    try:
        recv()
    except Exception:
        pass
