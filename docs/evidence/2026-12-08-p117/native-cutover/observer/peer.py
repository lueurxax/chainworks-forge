"""Small ACP fixture using the native-cutover peer's protocol and private MCP client."""
import errno
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path

import baseline_peer as acp

ROOT = Path(__file__).resolve().parent
PAYLOAD = '{"source":"bounded-e1-fixture"}\n'


def sha(body):
    return hashlib.sha256(body.encode()).hexdigest()


def probe(operation, guard):
    if operation == 'stat_old':
        (guard / 'e1_payload.json').stat()
    elif operation == 'read_old':
        assert (guard / 'e1_payload.json').read_text() == PAYLOAD
    elif operation == 'stat_missing':
        (guard / 'absent-name').stat()
    elif operation == 'create':
        (guard / 'child-created').write_text('created')
    elif operation == 'modify':
        (guard / 'child-modified').write_text('modified')
    elif operation == 'rename':
        source = ROOT / 'tmp' / 'e1-child-temporary'
        source.write_text(PAYLOAD)
        source.rename(guard / 'child-renamed')
    elif operation == 'read_renamed':
        assert (guard / 'child-renamed').read_text() == PAYLOAD
    elif operation == 'unlink':
        (guard / 'child-delete').unlink()
    else:
        raise ValueError(operation)


def prompt(req, session, cwd):
    settings = json.loads((ROOT / 'observer-settings.json').read_text())
    guard = Path(settings['guard'])
    parts = [part['text'] for part in req['params']['prompt'] if isinstance(part.get('text'), str)]
    full = '\n'.join(parts)
    match = re.search(r'^Forge record binding: (.+)$', full, re.M)
    binding = json.loads(match[1]) if match else None
    task = binding['task_name'] if binding else re.search(r'^## Task: ([^\r\n]+)', full, re.M)[1].strip()
    if task not in ('e1_produce', 'e1_consume'):
        raise ValueError(f'unexpected task {task}')
    if bool(binding) != (settings['mode'] == 'api'):
        raise ValueError('prompt transport mismatch')
    input_sha = None
    input_generation = None
    if task == 'e1_produce':
        output, body = 'e1_payload', PAYLOAD
    else:
        if binding:
            inputs = []
            for part in parts:
                try:
                    value = json.loads(part)
                except ValueError:
                    continue
                if isinstance(value, dict) and 'forge_workflow_input' in value:
                    inputs.append(value['forge_workflow_input'])
            source, = [v for v in inputs if v['name'] == 'e1_payload']
            input_sha, input_generation = sha(source['content']), source['generation']
            assert input_sha == source['sha256']
        else:
            mapping = dict(re.findall(r'^- `([^`]+)` → `([^`]+)`', full, re.M))
            path = Path(mapping['e1_payload'])
            assert path == guard / 'e1_payload.json'
            input_sha = sha(path.read_text())
        if settings['controls']:
            assert (ROOT / 'observer-restarted').is_file()
            for op in ('stat_old', 'read_old', 'stat_missing', 'create', 'modify', 'rename', 'read_renamed', 'unlink'):
                child = subprocess.Popen([sys.executable, '-B', str(Path(__file__)), '--probe', op],
                                         stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                rc = child.wait(timeout=8)
                acp.event('probe', {'op': op, 'parent_pid':os.getpid(), 'child_pid':child.pid, 'returncode':rc})
        output = 'e1_result'
        body = json.dumps({'input_sha256':input_sha}, sort_keys=True) + '\n'
    if binding:
        grant = {key:binding[key] for key in ('run_id','stage_execution_id','agent_execution_id','expected_generation')}
        grant.update(idempotency_key='e1-' + grant['agent_execution_id'], outputs={output:body})
        acp.client().call('workflow_outputs.submit', grant)
    else:
        destinations = dict(re.findall(r'^- `([^`]+)`(?: companion)? -> `([^`]+)`', full, re.M))
        target = Path(destinations[output])
        assert target == guard / (output + '.json')
        target.write_text(body)
    acp.event('witness', {'task':task, 'pid':os.getpid(), 'parent_pid':os.getppid(),
                          'input_generation':input_generation, 'input_sha256':input_sha,
                          'output':output, 'output_sha256':sha(body)})
    return {'stopReason':'end_turn', 'sessionId':session}


if __name__ == '__main__':
    if len(sys.argv) == 3 and sys.argv[1] == '--probe':
        try:
            probe(sys.argv[2], Path(json.loads((ROOT / 'observer-settings.json').read_text())['guard']))
        except OSError as error:
            sys.exit(72 if error.errno == errno.ENOENT else 73)
    else:
        acp.prompt_result = prompt
        acp.main()
