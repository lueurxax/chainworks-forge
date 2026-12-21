"""Deterministic local ACP peer. The controller places the source archive outside every run."""
import hashlib
import json
import os
import re
import subprocess
import sys
import time
import uuid
from pathlib import Path

CONFINED = globals().get("EXPECT_SOURCE_SCOPE", False)
CONFIG = os.environ.get("CHAINWORKS_SOURCE_CONFIG")
ROOT = Path.cwd() if CONFINED else Path(__file__).resolve().parent
SCOPE = None
SEQUENCE = 0


def window_time_ns():
    # The harness host's native monotonic epoch is macOS uptime. Apple Python
    # 3.9's time.monotonic() starts at process launch and cannot consume that zero.
    return time.clock_gettime_ns(time.CLOCK_UPTIME_RAW) if CONFINED else time.monotonic_ns()


def await_ack(path, expected, timeout=15):
    deadline = time.monotonic() + timeout
    while True:
        try:
            actual = path.read_text()
        except FileNotFoundError:
            if time.monotonic() >= deadline:
                raise RuntimeError("private fixture ACK missing")
            time.sleep(.005)
            continue
        if actual != expected:
            raise RuntimeError("private fixture ACK content differs")
        return


class BridgeError(RuntimeError):
    def __init__(self,error):
        super().__init__(str(error))
        self.error = error


class Bridge:
    def __init__(self):
        config = Path(CONFIG)
        command = [str(config.parent.parent / 'seal' / 'bridge'),
                   'source-broker-stdio', '--config', str(config)]
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        close_fds=True)
        self.ordinal = 0
        try:
            self.rpc("initialize", {"protocolVersion":"2025-03-26","capabilities":{},
                                    "clientInfo":{"name":"native-fixture","version":"1"}})
            self.send({"method":"notifications/initialized"})
        except BaseException:
            self.close()
            raise

    def send(self, packet):
        self.process.stdin.write((json.dumps({"jsonrpc":"2.0", **packet},ensure_ascii=False)+"\n").encode())
        self.process.stdin.flush()

    def rpc(self, method, params):
        self.ordinal += 1
        self.send({"id":self.ordinal, "method":method, "params":params})
        raw = self.process.stdout.readline(2*1024*1024+1)
        if not raw.endswith(b"\n") or len(raw)>2*1024*1024:
            raise RuntimeError("private bridge response missing or oversized")
        packet = json.loads(raw)
        if packet.get("id") != self.ordinal or packet.get("jsonrpc") != "2.0":
            raise RuntimeError("private bridge response identity differs")
        if "error" in packet:
            raise BridgeError(packet["error"])
        return packet["result"]

    def call(self, name, args):
        result = self.rpc("tools/call", {"name":name, "arguments":args})
        if result.get("isError") or not isinstance(result.get("structuredContent"), dict):
            raise RuntimeError("private bridge did not return a structured receipt")
        return result["structuredContent"]

    def close(self):
        try:
            self.process.stdin.close()
        except BrokenPipeError:
            pass
        try:
            self.process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        finally:
            self.process.stdout.close()


def send(packet):
    print(json.dumps({'jsonrpc': '2.0', **packet}, ensure_ascii=False), flush=True)


def update(session, value):
    send({'method': 'session/update', 'params': {'sessionId': session, 'update': {
         'sessionUpdate': 'agent_message_chunk', 'content': {'type': 'text', 'text': value}}}})


def event(kind, fields):
    global SEQUENCE
    stamp = window_time_ns()
    if CONFINED:
        if SCOPE is None:
            raise RuntimeError("private fixture bootstrap missing")
        SEQUENCE += 1
        binding = SCOPE['binding']
        context = {'mode':'api','label':SCOPE['label'],'scope_id':SCOPE['scope_id'],
            'stage':binding['stage_id'],'task':binding['task_name'],'provider':SCOPE['provider'],
            **{k:binding[k] for k in ('run_id','stage_execution_id','agent_execution_id')}}
        raw = json.dumps({**fields, **context, 'type':kind, 'mono':stamp/1e9,
                          'sequence':SEQUENCE,'pid':os.getpid()},ensure_ascii=False).encode()
        tmp = ROOT / ('event-%d.partial' % SEQUENCE)
        tmp.write_bytes(raw)
        tmp.replace(ROOT / ('event-%d.json' % SEQUENCE))
        await_ack(ROOT / ('ack-%d' % SEQUENCE), hashlib.sha256(raw).hexdigest())
        return
    name = f'{stamp}-{os.getpid()}-{kind}'
    tmp = ROOT / 'fixture-events' / (name + '.partial')
    tmp.write_text(json.dumps({'type': kind, 'mono': stamp / 1e9, 'pid': os.getpid(), **fields}))
    tmp.rename(tmp.with_suffix('.json'))


def wait_while(session, condition, timeout=160):
    start = time.monotonic()
    last_beat = start
    while condition():
        now = time.monotonic()
        if now - start > timeout or os.getppid() == 1:
            raise RuntimeError('private fixture interlock expired')
        if now - last_beat >= .5:
            update(session, 'fixture heartbeat\n')
            last_beat = now
        time.sleep(.04)


def client():
    if CONFINED:
        return Bridge()
    from forge_fixture import Client
    port = json.loads((ROOT / 'client-port.json').read_text())
    token = json.loads((ROOT / 'auth' / 'principals.json').read_text())['principals'][0]['token']
    return Client(port, token)


def prompt_result(req, session, cwd):
    prompt = '\n'.join(part.get('text', '') for part in req['params']['prompt'] if isinstance(part, dict))
    def field(name):
        match = re.search(rf'- {name}: `([^`]+)`', prompt, re.I)
        return match[1] if match else ''
    global SCOPE
    if CONFINED:
        boot = ROOT / 'fixture-bootstrap.json'
        wait_while(session, lambda: not boot.exists(), timeout=12)
        SCOPE = json.loads(boot.read_bytes())
        label = SCOPE['label']
        plan = {'mode':'api'}
    else:
        explicit = next((p for p in (ROOT / 'fixture-plans').glob('*.json') if '/' + p.stem + '/' in prompt), None)
        plan_path = (ROOT / 'fixture-plans' / (cwd.name + '.json')) if cwd else None
        if not plan_path or not plan_path.is_file():
            plan_path = explicit
        plan = json.loads(plan_path.read_text())
        label = plan_path.stem
    files = dict(re.findall(r'^- `([^`]+)`(?: companion)? -> `([^`]+)`', prompt, re.M))
    task_match = re.search(r'^## Task: ([^\r\n]+)', prompt, re.M)
    task = task_match[1].strip() if task_match else ''
    state = field('Stage id')
    binding_line = re.search(r'^Forge record binding: (.+)$', prompt, re.M)
    binding = json.loads(binding_line[1]) if binding_line else {}
    if CONFINED:
        expected = SCOPE['binding']
        if (not binding or any(type(binding.get(k)) is not type(v) or binding[k] != v
                for k,v in expected.items() if k != 'outputs')
                or not isinstance(binding.get('outputs'),list)
                or sorted(binding['outputs']) != expected['outputs']):
            raise RuntimeError("private fixture prompt binding differs")
    task = binding.get('task_name', task)
    state = binding.get('stage_id', state)
    if not state:
        state = next((key for key in plan['stages'] if key in prompt), '')
    rid = binding.get('run_id', field('Run id'))
    stage_exec = binding.get('stage_execution_id', field('Stage execution id'))
    aid = binding.get('agent_execution_id', field('Agent execution id'))
    spec = SCOPE['spec'] if CONFINED else plan['stages'].get(state, {})
    if 'tasks' in spec:
        spec = spec['tasks'].get(task, {})
    # Files outside the disposable workspaces are the private source pack and harness observations only.
    paths = {k: v for k, v in files.items() if not v.startswith('chainworks:')}
    common = {'label': label, 'stage': state, 'task': task, 'run_id': rid,
              'stage_execution_id': stage_exec, 'agent_execution_id': aid, 'mode': plan['mode']}
    if CONFINED and spec.get('skip_archived_review'):
        event('archive_boundary',{**common,'reason':'No historical review for this new candidate'})
        return {'stopReason':'end_turn','sessionId':session}
    if not CONFINED and spec.get('first_review_only'):
        marker=ROOT / (label+'-first-archived-review')
        # mkdir chooses the first stage even when multiple reviewer peers start together.
        marker.mkdir(exist_ok=True)
        first=marker/'stage'
        try:
            os.symlink(stage_exec,first)
        except FileExistsError:
            pass
        if os.readlink(first)!=stage_exec:
            event('archive_boundary',{**common,'reason':'No historical review for this new candidate'})
            return {'stopReason':'end_turn','sessionId':session}
    input_binding = []
    file_inputs={}
    if plan['mode']=='files' and '### Input Artifacts\n' in prompt:
        section=prompt.split('### Input Artifacts\n',1)[1].split('\n\n',1)[0]
        for name,location in re.findall(r'^- `([^`]+)` → `([^`]+)`',section,re.M):
            source=Path(location)
            if source.is_absolute() and source.resolve().is_relative_to((ROOT/'workspaces').resolve()):
                file_inputs[name]=hashlib.sha256(source.read_bytes()).hexdigest() if source.is_file() else None
    for part in req['params']['prompt']:
        try:
            given = json.loads(part.get('text', '')).get('forge_workflow_input')
        except (ValueError, AttributeError):
            continue
        if given:
            evidence={key: given.get(key) for key in ('name', 'generation', 'sha256')}
            evidence['received_content_sha256']=hashlib.sha256(given['content'].encode('utf-8')).hexdigest()
            input_binding.append(evidence)
    event('begin', {**common, 'file_outputs_declared': sorted(paths), 'versioned_inputs': input_binding,
                    'file_input_readback':file_inputs,
                    'base': binding.get('expected_generation'), 'declared_names': binding.get('outputs', sorted(paths)),
                    'prompt_sha256': hashlib.sha256(prompt.encode()).hexdigest()})
    if not CONFINED:
        (ROOT / 'tmp' / f'private-prompt-{aid or uuid.uuid4()}.txt').write_text(prompt)
    if 'release_offset' in spec:
        start = ROOT / 'window-start'
        wait_while(session, lambda: not start.exists())
        deadline = float(start.read_text()) + spec['release_offset']
        wait_while(session, lambda: window_time_ns() / 1e9 < deadline)
    if spec.get('hold'):
        wait_while(session, lambda: not (ROOT / 'release-tail').is_file(), timeout=1900)
    out = dict(spec.get('outputs', {}))
    retry = ROOT / ('correct-' + label)
    if not retry.is_file() and spec.get('first_outputs') is not None:
        out = spec['first_outputs']
    if spec.get('declared_only'):
        accepted = binding.get('outputs', paths)
        out = {k:v for k,v in out.items() if k in accepted}
    if spec.get('pause_first') and not retry.is_file():
        wait_while(session, lambda: not (ROOT / ('unpause-' + label)).exists())
    if CONFINED:
        payload = {name:SCOPE['payloads'][digest].encode('utf-8') for name,digest in out.items()}
        if any(hashlib.sha256(data).hexdigest() != out[name] for name,data in payload.items()):
            raise RuntimeError('private fixture output checksum differs')
    else:
        payload = {name: (ROOT / 'payloads' / digest).read_bytes() for name, digest in out.items()}
    written = {}
    stage_args = None
    if plan['mode'] == 'api' and spec.get('submit') and payload:
        # The base is the generation supplied by the executor at invocation assignment.
        expected = binding.get('expected_generation')
        if expected is None:
            raise RuntimeError('native versioned prompt omitted its base generation')
        stage_args = {'run_id': rid, 'stage_execution_id': stage_exec, 'agent_execution_id': aid,
                      'expected_generation': expected, 'idempotency_key': 'fixture-' + aid,
                      'outputs': {k: v.decode() for k, v in payload.items()}}
        connection = client()
        try:
            receipt = connection.call('workflow_outputs.submit', stage_args)
            if spec.get('repeat'):
                duplicate = connection.call('workflow_outputs.submit', stage_args)
                equal = receipt == duplicate
            else:
                equal = None
            event('submit', {**common, 'expected_generation': expected, 'stage_receipt': receipt,
                             'duplicate_equal': equal, 'hashes': out})
            if spec.get('changed_body'):
                other = dict(stage_args['outputs'])
                key = next(iter(other))
                other[key] += '\nchanged'
                try:
                    changed = {'result': connection.call('workflow_outputs.submit', {**stage_args, 'outputs': other})}
                except BridgeError as err:
                    changed = {'error': err.error}
                except RuntimeError as err:
                    changed = {'error': str(err)[:450]}
                event('altered_replay', {**common, **changed})
        except Exception as exc:
            event('submit_error', {**common, 'reason': str(exc)[:700], 'hashes': out})
            if CONFINED:
                raise
        finally:
            if CONFINED:
                connection.close()
        if spec.get('crash_after_stage') and not retry.is_file():
            wait_while(session, lambda: not (ROOT / ('unpause-' + label)).exists())
        if spec.get('wait_after_submit'):
            wait_while(session, lambda: not (ROOT / ('return-' + task)).exists())
    elif plan['mode'] == 'api':
        if payload:
            update(session, json.dumps({'CHAINWORKS_OUTPUT': {k: v.decode() for k, v in payload.items()}}, ensure_ascii=False))
    else:
        for key, data in payload.items():
            if key not in paths:
                continue
            dest = Path(paths[key])
            if not dest.is_absolute() or not dest.resolve().is_relative_to((ROOT / 'workspaces').resolve()):
                raise RuntimeError('target outside disposable workspace')
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
            written[key] = {'path': str(dest.relative_to(ROOT)), 'sha256': hashlib.sha256(dest.read_bytes()).hexdigest()}
        if spec.get('crash_after_stage') and not retry.is_file():
            event('file_checkpoint',{**common,'hashes':out,'written_file_readback':written})
            wait_while(session, lambda: not (ROOT / ('unpause-' + label)).exists())
    event('finish', {**common, 'hashes': out, 'written_files': sorted(written), 'written_file_readback': written})
    return {'stopReason': 'end_turn', 'sessionId': session}


def main():
    if len(sys.argv) > 1 and sys.argv[1] in ('version', '--version', '-V'):
        print('0.0.2-archive-fixture')
        return
    if CONFINED and not CONFIG:
        raise RuntimeError('missing confined broker configuration')
    session = str(uuid.uuid4())
    cwd = None
    for line in sys.stdin:
        req = json.loads(line)
        if 'id' not in req:
            continue
        method = req.get('method')
        if method == 'initialize':
            value = {'protocolVersion': 1, 'agentCapabilities': {'loadSession': True, 'mcpCapabilities': {'http': True, 'sse': True}},
                     'agentInfo': {'name': 'p117-private-archive-replay', 'version': '2'}}
        elif method in ('session/new', 'session/load', 'session/resume'):
            session = req.get('params', {}).get('sessionId', session)
            if req.get('params', {}).get('cwd'):
                cwd = Path(req['params']['cwd'])
            value = {'sessionId': session}
        elif method == 'session/prompt':
            try:
                value = prompt_result(req, session, cwd)
            except Exception as exc:
                if not CONFINED or SCOPE is not None:
                    event('fixture_error', {'error': repr(exc), 'cwd': cwd.name if cwd else None})
                raise
        else:
            value = {}
        send({'id': req['id'], 'result': value})
        if method == 'session/close':
            return


if __name__ == '__main__':
    main()
