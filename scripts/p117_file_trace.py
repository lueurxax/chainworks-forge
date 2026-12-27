"""Observe every file operation of one archive route and look for a workflow file exchange.

The whole private daemon tree runs under estrace behind a sequence barrier. An
API arm passes only when the stream is unbroken, every path inside the private
root has a registered purpose, and no process created, looked up, read or wrote
an intermediate workflow file. The matched file arm is the positive control and
must be caught. These routes use the archive's scripted providers. They do not
replace the complete stock route population that E1 requires.
"""
import argparse
import collections
import hashlib
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
import threading
import time
from unittest.mock import patch

from p117_evidence import ROOT, sha256
from p117_observer_calibration import BARRIER, EVENTS, LAUNCHER

ARMS = (('p070-r14', 'clean', 'api'), ('p106-r5', 'clean', 'api'),
        ('p070-r14', 'crash', 'api'), ('p106-r5', 'crash', 'api'), ('p070-r14', 'clean', 'files'))
RUN = '[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}'
# The run layout is created empty on every transport. Only these exact
# directories are layout. Any name beneath them is an intermediate file.
LAYOUT = re.compile(rf'workspaces/[^/]+/\.chainworks(?:/runs(?:/{RUN}(?:/(?:artifacts|context|state|summaries))?)?)?')
PURPOSES = [
    ('intermediate workflow file', r'workspaces/[^/]+/\.chainworks/(?:runs|input-snapshots)(?:/.*)?|meta/.+'),
    ('isolated provider runtime', r'workspaces/[^/]+/(?:\.chainworks/acp-stderr\.log|\.forge-(?:codex|claude|antigravity)-acp(?:/.*)?)'
                                  r'|test-process-home(?:/.*)?'),
    ('workflow and catalog source', r'(?:workspaces/[^/]+/)?examples(?:/.*)?|registry\.yaml'),
    ('internal database, WAL and object store', r'tmp/chainworks-test-app-support(?:/.*)?'),
    ('control plane configuration and log', r'auth(?:/.*)?|daemon\.log|review-storage-fixture\.json|client-port\.json'),
    ('scripted provider', r'archive-acp|forge_fixture\.py|__pycache__(?:/.*)?|(?:fixture-plans|fixture-events|payloads)(?:/.*)?'
                          r'|(?:correct|unpause)-[^/]+|tmp/private-prompt-[^/]+\.txt'),
    ('failure diagnostics', r'workspaces/[^/]+/\.chainworks/evidence(?:/.*)?'),
    ('project sources', r'workspaces/[^/]+/(?:docs|\.git)(?:/.*)?'),
    ('private root', r'|tmp|meta|workspaces(?:/[^/]+)?'),
]
PURPOSES = [(name, re.compile(pattern)) for name, pattern in PURPOSES]
MUTATIONS = {'create', 'write', 'rename', 'unlink', 'truncate', 'clone', 'copyfile', 'link', 'exchangedata'}
# Devices and per-user system services, never a location shared by two agents.
SYSTEM_WRITES = re.compile(r'/dev/.*|/private/var/folders/[^/]+/[^/]+/(?:C|0|X)(?:/.*)?')


def reduce(event):
    """Keep identities and paths. Drop process environments, arguments and file contents."""
    (kind, data), = event['event'].items()
    paths = []

    def join(folder, name):
        return folder['path'].rstrip('/') + '/' + name

    def visit(value):
        if isinstance(value, list):
            for item in value:
                visit(item)
        elif isinstance(value, dict):
            if isinstance(value.get('path'), str) and 'stat' in value:
                paths.append([value['path'], stat.S_ISDIR(value['stat']['st_mode'])])
                return
            if isinstance(value.get('dir'), dict) and isinstance(value.get('filename'), str):
                paths.append([join(value['dir'], value['filename']), stat.S_ISDIR(value.get('mode', 0))])
                return
            for item in value.values():
                visit(item)

    if kind == 'lookup':
        paths.append([join(data['source_dir'], data['relative_target']), None])
    elif kind in ('clone', 'copyfile', 'link'):
        folder = data.get('target_dir')
        name = data.get('target_name', data.get('target_filename'))
        visit([data.get('source'), data.get('target_file')])
        paths.append([join(folder, name), False])
    elif kind == 'exec':
        visit(data['target']['executable'])
    elif kind == 'fork':
        paths = []
    else:
        visit(data)
    token = event['process']['audit_token']
    child = data['child']['audit_token']['pid'] if kind == 'fork' else None
    return [event['global_seq_num'], event['seq_num'], kind, token['pid'], child, paths]


def purpose(path, directory, root):
    if path.startswith('/tmp/') or path.startswith('/var/'):
        path = '/private' + path
    if path != root and not path.startswith(root + '/'):
        return 'outside the private root', path
    relative = path[len(root):].strip('/')
    if LAYOUT.fullmatch(relative) and directory is not False:
        return 'empty run layout', relative
    for name, pattern in PURPOSES:
        if pattern.fullmatch(relative):
            return name, relative
    return 'unclassified', relative


def audit(rows, root, observed):
    """Judge one launch from its barrier. A gap or an unknown path is a failure, not an exemption."""
    marks = [i for i, row in enumerate(rows) if row[2] == 'lookup' and row[5][0][0].endswith('/' + BARRIER)]
    first = next((i for i, row in enumerate(rows) if row[3] == observed), 0)
    if not marks or marks[-1] >= first:
        raise ValueError('missing or late sequence barrier')
    launcher = rows[marks[0]][3]
    last = {row[2]: row[1] for row in rows[:marks[0]]}
    rows = rows[marks[0]:]
    gaps = sum(b[0] != a[0] + 1 for a, b in zip(rows, rows[1:]))
    tree, ended, directories = {launcher, observed}, set(), set()
    counts, findings, writers, shared = collections.Counter(), [], {}, collections.Counter()
    for number, sequence, kind, pid, child, paths in rows:
        # A kind first seen here starts at an unknown number. Losing one of its
        # events after the barrier would still break the global numbering.
        gaps += kind in last and sequence != last[kind] + 1
        last[kind] = sequence
        if pid not in tree:
            findings.append(['process outside the tree', kind, str(pid)])
        if kind == 'fork':
            tree.add(child)
        if kind == 'exit':
            ended.add(pid)
        if pid == launcher:
            continue
        for path, directory in paths:
            directories.update([path] if directory else [])
            # A lookup reports a name only. It is layout when that exact name
            # is one of the directories this tree created or opened.
            label, name = purpose(path, directory, root)
            counts[label, kind] += 1
            if label in ('intermediate workflow file', 'unclassified'):
                findings.append([label, kind, name])
            elif label == 'empty run layout' and kind not in ('create', 'lookup', 'stat', 'getattrlist', 'access'):
                findings.append(['used run layout', kind, name])
            elif label == 'outside the private root' and kind in MUTATIONS and not SYSTEM_WRITES.fullmatch(name):
                findings.append(['write outside the private root', kind, name])
            if kind in MUTATIONS and not directory:
                writers[path] = pid
            elif kind in ('open', 'stat', 'access') and writers.get(path, pid) != pid:
                shared[label] += 1
    return dict(events=len(rows), gaps=gaps, processes=len(tree) - 1, all_processes_exited=ended == tree,
                operations=[[*key, n] for key, n in sorted(counts.items())],
                read_after_write_by_another_process=dict(sorted(shared.items())),
                findings=sorted(map(list, {tuple(f) for f in findings})), finding_count=len(findings))


class Observed:
    """A Popen stand-in whose identity is the observed daemon, not its tracer."""

    def __init__(self, folder, launcher, command, options):
        folder.mkdir(mode=0o700)
        settle, fifo = folder / 'settle', folder / 'events'
        settle.mkdir(mode=0o700)
        os.mkfifo(fifo, 0o600)
        self.sentinel = os.open(fifo, os.O_RDWR)
        self.rows, self.unparsed, self.returncode = [], 0, None

        def collect():
            with fifo.open('rb') as stream:
                for line in stream:
                    try:
                        self.rows.append(reduce(json.loads(line)))
                    except (ValueError, KeyError, TypeError, IndexError):
                        self.unparsed += 1

        self.reader = threading.Thread(target=collect, daemon=True)
        self.reader.start()
        self.tracer = subprocess.Popen(['/usr/bin/estrace', '-e', EVENTS, '-o', str(fifo), '--',
                                        str(launcher), str(settle), *command], **options)
        identity, deadline = settle / 'p117-observed-pid', time.monotonic() + 20
        while not identity.exists():
            if self.tracer.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError('observer did not start the daemon')
            time.sleep(.01)
        self.pid = int(identity.read_text())

    def poll(self):
        if self.returncode is None:
            self._finish(self.tracer.poll())
        return self.returncode

    def wait(self, timeout=None):
        if self.returncode is None:
            self._finish(self.tracer.wait(timeout))
        return self.returncode

    def _finish(self, status):
        if status is None:
            return
        os.close(self.sentinel)
        self.reader.join(20)
        if self.reader.is_alive():
            raise TimeoutError('trace did not close')
        self.returncode = 128 - status if status > 128 else status

    def kill(self):
        os.kill(self.pid, signal.SIGKILL)

    def terminate(self):
        os.kill(self.pid, signal.SIGTERM)


def observe(binary, archives, out, launcher, case, scenario, mode):
    import p117_acceptance as acceptance
    from p117_load_trace import storage_driver
    folder = out / f'{case}-{scenario}-{mode}'
    folder.mkdir(mode=0o700)
    lab = storage_driver().TrialLab
    original, launches = lab.start_session_process, []

    def start(self, command, **options):
        if command != [str(self.binary)]:
            return original(self, command, **options)
        child = Observed(folder / f'launch-{len(launches)}', launcher, command, options)
        launches.append((os.path.realpath(self.root), child))
        self.launched.append(('daemon', child))
        return child

    with patch.object(lab, 'start_session_process', start):
        acceptance.archive_cli(['--binary', str(binary), '--archives', str(archives), '--out', str(folder / 'route.json'),
                                '--scenario', scenario, '--cases', case, '--modes', mode, '--timeout', '240'])
    records = []
    for index, (root, child) in enumerate(launches):
        raw = json.dumps(child.rows, separators=(',', ':')).encode()
        (folder / f'launch-{index}.json').write_bytes(raw)
        records.append(dict(audit(child.rows, root, child.pid), exit=child.returncode, unparsed=child.unparsed,
                            events_sha256=hashlib.sha256(raw).hexdigest()))
    return dict(case=case, scenario=scenario, mode=mode, launches=records,
                route_sha256=sha256(folder / 'route.json'), **judge(scenario, mode, records))


def judge(scenario, mode, records):
    lossless = bool(records) and all(not r['gaps'] and not r['unparsed'] and r['all_processes_exited'] for r in records)
    restarted = len(records) > 1 and any(r['exit'] == -signal.SIGKILL for r in records)
    exchanged = any(f[0] == 'intermediate workflow file' for r in records for f in r['findings'])
    # An allowed purpose names one owner's working file. Read by another process, it is a handoff.
    clean = not any(r['findings'] or r['read_after_write_by_another_process'] for r in records)
    return dict(lossless=lossless, restarted=restarted, file_exchange_observed=exchanged,
                expected=lossless and restarted == (scenario == 'crash') and (clean if mode == 'api' else exchanged))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('binary', 'archives', 'out'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--arm', choices=['-'.join(arm) for arm in ARMS])
    args = parser.parse_args()
    if Path.cwd() != ROOT:
        raise ValueError('run from the repository root')
    os.umask(0o077)
    out = args.out.resolve()
    out.mkdir(mode=0o700)
    launcher = out / 'launcher'
    subprocess.run(['/usr/bin/cc', '-Wall', str(LAUNCHER), '-o', str(launcher)], check=True, timeout=60)
    if args.arm:
        result = observe(args.binary.resolve(), args.archives.resolve(), out, launcher,
                         *next(arm for arm in ARMS if '-'.join(arm) == args.arm))
        (out / 'arm.json').write_text(json.dumps(result, indent=2) + '\n')
        return 0 if result['expected'] else 2
    # Each arm owns its PostgreSQL, daemon and observer, so the arms can overlap.
    runs = {arm: subprocess.Popen([sys.executable, '-E', '-B', __file__, '--binary', str(args.binary), '--archives',
                                   str(args.archives), '--out', str(out / '-'.join(arm)), '--arm', '-'.join(arm)],
                                  stdout=(out / ('-'.join(arm) + '.log')).open('wb'), stderr=subprocess.STDOUT)
            for arm in ARMS}
    codes = {arm: child.wait() for arm, child in runs.items()}
    arms = [json.loads(path.read_text()) for path in (out / '-'.join(arm) / 'arm.json' for arm in ARMS) if path.is_file()]
    report = dict(scope='archive routes with scripted providers, not the stock route population',
                  binary_sha256=sha256(args.binary), qualified_for_e1=False, arms=arms,
                  inputs={str(p): sha256(ROOT / p) for p in (LAUNCHER, Path(__file__).resolve().relative_to(ROOT))},
                  expected=len(arms) == len(ARMS) and not any(codes.values()))
    (out / 'summary.json').write_text(json.dumps(report, indent=2) + '\n')
    for row in arms:
        print(row['case'], row['scenario'], row['mode'], 'expected' if row['expected'] else 'UNEXPECTED',
              [(r['events'], r['gaps'], r['finding_count']) for r in row['launches']])
    return 0 if report['expected'] else 2


if __name__ == '__main__':
    sys.exit(main())
