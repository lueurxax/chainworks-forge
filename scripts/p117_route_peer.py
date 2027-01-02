"""Scripted ACP supplier for one private route trial.

It holds no answer of its own. Every prompt goes to the trial driver over a
private socket, and the driver decides what this invocation returns. No plan,
answer or observation is written to a file.
"""
import json
import os
from pathlib import Path
import socket
import sys
import time
import uuid

ROOT = Path(os.environ['P117_ROUTE_ROOT'])


def send(packet):
    print(json.dumps({'jsonrpc': '2.0', **packet}), flush=True)


def ask(packet):
    with socket.socket(socket.AF_UNIX) as channel:
        channel.connect(str(ROOT / 'supplier.sock'))
        channel.sendall(json.dumps(packet).encode() + b'\n')
        with channel.makefile('rb') as reply:
            return json.loads(reply.readline())


def main():
    if any(a in ('--version', '-V', 'version') for a in sys.argv[1:]):
        print('1.0-p117-route')
        return
    session = {'argv': sys.argv[1:], 'configs': [], 'pid': os.getpid()}
    for line in sys.stdin:
        request = json.loads(line)
        if 'id' not in request:
            continue
        method, params = request.get('method'), request.get('params', {})
        try:
            value = {}
            if method == 'initialize':
                value = {'protocolVersion': 1, 'agentCapabilities': {
                    'loadSession': True, 'mcpCapabilities': {'http': True, 'sse': True}}}
            elif method in ('session/new', 'session/load', 'session/resume'):
                session['new'] = params
                session['id'] = params.get('sessionId') or str(uuid.uuid4())
                answer = ask({'session': session, 'opening': True})
                if 'error' in answer:
                    send({'id': request['id'], 'error': answer['error']})
                    continue
                value = {'sessionId': session['id']}
            elif method == 'session/set_config_option':
                session['configs'].append([params['configId'], params['value']])
            elif method == 'session/prompt':
                answer = ask({'session': session, 'prompt': params['prompt']})
                if 'hang' in answer:
                    time.sleep(answer['hang'])
                if 'exit' in answer:
                    os._exit(answer['exit'])
                if 'error' in answer:
                    send({'id': request['id'], 'error': answer['error']})
                    continue
                if 'text' in answer:
                    send({'method': 'session/update', 'params': {'sessionId': session['id'], 'update': {
                        'sessionUpdate': 'agent_message_chunk', 'content': {'type': 'text', 'text': answer['text']}}}})
                value = {'stopReason': 'end_turn', 'sessionId': session['id']}
            send({'id': request['id'], 'result': value})
        except Exception as error:
            send({'id': request['id'], 'error': {'code': -32603, 'message': f'{type(error).__name__}: {error}'}})
        if method == 'session/close':
            return


if __name__ == '__main__':
    main()
