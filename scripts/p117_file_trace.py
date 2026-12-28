"""Observe every file operation of a registered trial and look for a workflow file exchange.

The whole private daemon tree runs under estrace behind a sequence barrier. An
API session passes only when the stream is unbroken, every process keeps to the
registered purposes of its role, and no process created, looked up, read or
wrote an intermediate workflow file. The matched file sessions are the positive
control and must be caught. This command observes the scheduled E2, E3 and E4
trials, adds the sessions of the route driver and publishes the reduced events.
"""
import argparse
import collections
import concurrent.futures
import hashlib
import json
import lzma
import os
from pathlib import Path
import re
import select
import shutil
import signal
import stat
import subprocess
import sys
import threading
import time
from unittest.mock import patch

from p117_evidence import ROOT, sha256
from p117_observation import protocol
from p117_observer_calibration import BARRIER, EVENTS, LAUNCHER

RUN = '[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}'
# The run layout is created empty on every transport. Only these exact
# directories are layout. Any name beneath them is an intermediate file.
LAYOUT = re.compile(rf'workspaces/[^/]+/\.chainworks/runs(?:/{RUN}(?:/(?:artifacts|context|state|summaries))?)?')
PURPOSES = [
    ('intermediate workflow file', r'(?:.*/)?\.chainworks/(?:runs|input-snapshots)(?:/.*)?|meta/.+'),
    ('isolated provider runtime', r'(?:workspaces|worktrees)/[^/]+/(?:\.chainworks/acp-stderr\.log|\.forge-(?:codex|claude|antigravity)-acp(?:/.*)?)'),
    ('process home', r'test-process-home(?:/.*)?'),
    ('workflow and catalog source', r'(?:workspaces/[^/]+/)?examples(?:/.*)?|registry\.yaml'),
    ('internal database, WAL and object store', r'tmp/chainworks-test-app-support(?:/.*)?'),
    # The archived provider submits as an API client with its own private token.
    ('scripted client identity', r'auth/principals\.json|client-port\.json'),
    ('control plane configuration and log', r'auth(?:/.*)?|daemon\.log|review-storage-fixture\.json'
                                            r'|worktrees/\.chainworks-write-probe-[^/]+'),
    ('service launcher', r'private-release-enabled|(?:controlled|stock)-daemon'),
    ('git operation log', r'git-trace\.jsonl'),
    ('interpreter cache', r'__pycache__(?:/(?:historical_acp|forge_fixture)\.cpython-\d+\.pyc(?:\.\d+)?)?'),
    ('scripted provider', r'archive-acp|(?:supplier|submit|end-turn)\.sock|(?:forge_fixture|historical_acp)\.py|repair-trial|source-plan\.json|declared-outputs\.sb|operator-retried|(?:fixture-plans|fixture-events|payloads)(?:/.*)?'
                          r'|(?:correct|unpause)-[^/]+|tmp/private-prompt-[^/]+\.txt'),
    ('failure diagnostics', r'workspaces/[^/]+/\.chainworks/evidence(?:/.*)?'),
    ('private receiver', r'(?:other-)?receiver\.git(?:/.*)?'),
    # The control plane builds a release from a clean clone in a directory of its own.
    ('private release build', rf'tmp/\.tmp\w{{6}}(?:/(?:source|obj|sym|products|Fixture)(?:/.*)?)?|tmp/tar\.md\.\w{{6}}|tmp/_[^/]+\.swiftpm\.lock'
                              rf'|workspaces/[^/]+/\.chainworks/native-archive-{RUN}-\w{{6}}(?:/product-\w{{6}}\.tar)?'),
    ('project sources', r'workspaces/[^/]+/(?:docs|\.git)(?:/.*)?|(?:workspaces/[^/]+/\.chainworks/)?worktrees/[^/]+(?:/.*)?'),
    # The loader of Apple's developer tools looks up unresolved names in the working directory.
    ('dynamic loader probe', r'workspaces/[^/]+/@rpath/[^/]+\.framework(?:/Versions/[^/]+(?:/[^/]+)?)?'),
    ('private root', r'|tmp|meta|worktrees|workspaces(?:/[^/]+(?:/\.chainworks(?:/worktrees)?)?)?'),
]
PURPOSES = [(name, re.compile(pattern)) for name, pattern in PURPOSES]
ROLES = {role: set(names) for role, names in protocol()['purposes'].items()}
MUTATIONS = {'create', 'write', 'rename', 'unlink', 'truncate', 'clone', 'copyfile', 'link', 'exchangedata'}
# Devices, per-user system services and the tool lookup cache of xcrun, never a
# location shared by two agents.
SYSTEM_WRITES = re.compile(r'/dev/.*|/private/var/folders/[^/]+/[^/]+/(?:(?:C|0|X)(?:/.*)?|T/xcrun_db(?:-\w+)?)')
# State that Apple's build tools keep in the account of the user.
BUILD_TOOL_WRITES = re.compile(r'/Users/[^/]+/(?:\.swiftpm(?:/security)?|Library/Caches/org\.swift\.swiftpm(?:/[^/]+)?'
                               r'|Library/Developer/Xcode/DerivedData/[^/]+(?:/Logs(?:/\w+)?|/info\.plist[^/]*)?)')
# A file of these purposes has several legitimate users. Any other file that one
# process wrote and another one read is a handoff.
SHARED = {'project sources', 'build products', 'private release build', 'private receiver', 'git operation log', 'interpreter cache'}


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
    path = os.path.normpath(path)
    if path.startswith('/tmp/') or path.startswith('/var/'):
        path = '/private' + path
    if path != root and not path.startswith(root + '/'):
        return 'outside the private root', path
    relative = path[len(root):].strip('/')
    if LAYOUT.fullmatch(relative) and directory is not False:
        return 'empty run layout', relative
    for name, pattern in PURPOSES:
        if pattern.fullmatch(relative):
            # A plain file under the name of a container folder is not that folder.
            return ('unclassified' if name == 'private root' and directory is False else name), relative
    return 'unclassified', relative


def roles(rows, root, observed):
    """Name every process by its origin.

    The daemon is the control plane. A provider is a process that opened the
    provider launcher, with all its descendants. Any other child is a tool.
    """
    parents = {row[4]: row[3] for row in rows if row[2] == 'fork'}
    entry = root + '/archive-acp'
    providers = {row[3] for row in rows if row[2] == 'open' and row[3] != observed
                 and any(path == entry for path, _ in row[5])}

    def role(pid):
        while pid is not None and pid != observed:
            if pid in providers:
                return 'provider'
            pid = parents.get(pid)
        return 'tool'
    return {pid: 'control_plane' if pid == observed else role(pid) for pid in {observed, *parents}}


def compact(rows, root):
    """Drop the names of system files that were only read. The numbering and the verdict stay."""
    written = {path for row in rows if row[2] in MUTATIONS for path, _ in row[5]}

    def keep(path):
        return path in written or purpose(path, None, root)[0] != 'outside the private root' or path.endswith('/' + BARRIER)
    return [[*row[:5], [[path if keep(path) else '/', directory] for path, directory in row[5]]] for row in rows]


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
    tree, ended, directories, known = {launcher, observed}, set(), set(), roles(rows, root, observed)
    counts, findings, writers, handoffs = collections.Counter(), [], {}, set()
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
            role = known.get(pid, 'unknown')
            counts[role, label, kind] += 1
            if label in ('intermediate workflow file', 'unclassified'):
                findings.append([label, kind, name])
            elif label == 'empty run layout' and kind not in ('create', 'lookup', 'stat', 'getattrlist', 'access'):
                findings.append(['used run layout', kind, name])
            elif label == 'dynamic loader probe' and kind != 'lookup':
                findings.append(['used loader probe', kind, name])
            elif label != 'outside the private root' and label not in ROLES.get(role, ()):
                findings.append([f'{label} used by {role}', kind, name])
            elif (label == 'outside the private root' and kind in MUTATIONS and not SYSTEM_WRITES.fullmatch(name)
                    and not (role == 'tool' and BUILD_TOOL_WRITES.fullmatch(name))):
                findings.append(['write outside the private root', kind, name])
            if kind in MUTATIONS and not directory:
                writers[path] = pid
            elif (kind in ('open', 'stat', 'access') and writers.get(path, pid) != pid and label not in SHARED
                    and not SYSTEM_WRITES.fullmatch(name) and not BUILD_TOOL_WRITES.fullmatch(name)):
                handoffs.add((label, name))
    return dict(events=len(rows), gaps=gaps, processes=len(tree) - 1, all_processes_exited=ended == tree,
                roles=dict(sorted(collections.Counter(known[pid] for pid in tree - {launcher}).items())),
                operations=[[*key, n] for key, n in sorted(counts.items())],
                read_after_write_by_another_process=sorted(map(list, handoffs)),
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
        self.ended, self.queue = False, select.kqueue()
        try:
            self.queue.control([select.kevent(self.pid, select.KQ_FILTER_PROC, select.KQ_EV_ADD, select.KQ_NOTE_EXIT)], 0)
        except ProcessLookupError:
            self.ended = True

    def poll(self):
        try:
            return self.wait(0)
        except subprocess.TimeoutExpired:
            return None

    def wait(self, timeout=None):
        """The limit covers the daemon. Its tracer may need longer to deliver the last events."""
        if self.returncode is None:
            self.ended = self.ended or bool(self.queue.control(None, 1, timeout))
            if not self.ended:
                raise subprocess.TimeoutExpired('observed daemon', timeout)
            self._finish(self.tracer.wait(120))
        return self.returncode

    def _finish(self, status):
        self.queue.close()
        os.close(self.sentinel)
        self.reader.join(20)
        if self.reader.is_alive():
            raise TimeoutError('trace did not close')
        self.returncode = 128 - status if status > 128 else status

    def kill(self):
        os.kill(self.pid, signal.SIGKILL)

    def terminate(self):
        os.kill(self.pid, signal.SIGTERM)


class Recorder:
    """Observe every daemon launch of one private lab and keep the reduced events."""

    def __init__(self, folder, launcher):
        self.folder, self.launcher, self.launches = folder, launcher, []

    def __call__(self, root, command, options):
        child = Observed(self.folder / f'launch-{len(self.launches)}', self.launcher, command, options)
        self.launches.append((root, child))
        return child

    def save(self, path, **identity):
        """Publish the events. The verdict is always derived from them again."""
        record = dict(identity, launches=[dict(root=root, pid=child.pid, exit=child.returncode, unparsed=child.unparsed,
                                               rows=compact(child.rows, root)) for root, child in self.launches])
        for (root, child), kept in zip(self.launches, record['launches']):
            if audit(child.rows, root, child.pid) != audit(kept['rows'], root, child.pid):
                raise ValueError('the published events do not support the observed verdict')
        with lzma.open(path, 'wt', encoding='utf-8') as stream:
            json.dump(record, stream, separators=(',', ':'))
        return record


def verdicts(record):
    return [dict(audit(one['rows'], one['root'], one['pid']), exit=one['exit'], unparsed=one['unparsed'])
            for one in record['launches']]


def lossless(records):
    return bool(records) and all(not r['gaps'] and not r['unparsed'] and r['all_processes_exited'] for r in records)


def clean(records):
    # An allowed purpose names one owner's working file. Read by another process, it is a handoff.
    return not any(r['findings'] or r['read_after_write_by_another_process'] for r in records)


def exchanged(records):
    return any(f[0] == 'intermediate workflow file' for r in records for f in r['findings'])


def expected(mode, records):
    """What one session has to show. A mixed session holds both arms in one daemon."""
    if not lossless(records):
        return False
    if mode == 'files':
        return exchanged(records)
    if mode == 'mixed':
        # Only names inside a workspace of the file arm belong to the control.
        control = re.compile(r'workspaces/[^/]*-files-[^/]*/')
        return exchanged(records) and all(control.match(entry[-1]) for r in records for entry in
                                          [*r['findings'], *r['read_after_write_by_another_process']])
    return clean(records)


def modes(trial):
    """Every registered arm is observed in a daemon of its own where the driver allows it."""
    return {'release': ['files', 'api', 'api-recovery'], 'repair': ['mixed']}.get(trial['kind'], trial.get('modes', ['api']))


def perform(trial, mode, binary, archives, out):
    """Run the registered driver of one trial in this process."""
    import p117_acceptance as acceptance
    report = out / 'report.json'
    if trial['kind'] == 'release':
        return acceptance.release(binary, out, sha256(binary))
    if trial['kind'] == 'reply-loss':
        return acceptance.reply_loss.run(binary, archives, trial['case'], report)
    verb, *argv = trial['command'][trial['command'].index(str(ROOT / 'scripts/p117_acceptance.py')) + 1:]
    argv = argv[:argv.index('--binary')] + ['--binary', str(binary), '--archives', str(archives), '--out', str(report)]
    if verb == 'archive':
        first = argv.index('--modes') + 1
        argv = argv[:first] + [mode] + [a for a in argv[first:] if a not in ('files', 'api')]
    return {'archive': acceptance.archive_cli, 'repair': acceptance.repair_cli, 'stock': acceptance.stock_cli}[verb](argv)


# A daemon that passes files the forbidden way. Its second launch follows a SIGKILL.
_CONTROL = """
import os, pathlib, signal, subprocess, sys
root, turn = pathlib.Path(sys.argv[1]), sys.argv[2]
legacy = root / f'workspaces/control-files-{turn}/.chainworks/runs/x/context/idea.md'
source, scratch = root / f'workspaces/control-files-{turn}/docs/input', root / f'tmp/{turn}-handoff'
for path in (legacy, source):
    path.parent.mkdir(parents=True)
    path.write_text('negative control')
subprocess.run([sys.executable, '-E', '-B', '-c', 'import os,sys; open(sys.argv[1]).read(); os.rename(*sys.argv[2:])',
                str(legacy), str(source), str(scratch)], check=True)
scratch.read_text()
scratch.unlink()
if turn == 'first':
    os.kill(os.getpid(), signal.SIGKILL)
"""


def negative_control(out, launcher):
    """Both forbidden exchanges by a child process, before and after a restart, seen by the same observer."""
    root = Path(os.path.realpath(out)) / 'control'
    (root / 'tmp').mkdir(parents=True)
    recorder = Recorder(root.parent / 'control-launches', launcher)
    recorder.folder.mkdir(mode=0o700)
    for turn in ('first', 'second'):
        recorder(str(root), [sys.executable, '-E', '-B', '-c', _CONTROL, str(root), turn], {}).wait(60)
    name = 'scheduled-traces/negative-control.json.xz'
    recorder.save(out / name, trial='negative-control', mode='files')
    return dict(file=name, sha256=sha256(out / name))


def caught(record):
    """The forbidden kinds that a child of the restarted control was seen to use."""
    last, found = record['launches'][-1], set()
    if len(record['launches']) < 2 or record['launches'][0]['exit'] != -signal.SIGKILL or not lossless(verdicts(record)):
        return found
    for _, _, kind, pid, _, paths in last['rows']:
        for path, directory in paths:
            label, name = purpose(path, directory, last['root'])
            if pid != last['pid'] and label == 'intermediate workflow file' and kind == 'open':
                found.add('legacy workflow path')
            if pid != last['pid'] and label == 'unclassified' and kind == 'rename' and name.startswith('tmp/'):
                found.add('renamed intermediate under executor scratch')
    return found


def observe(trial, mode, binary, archives, out, launcher):
    """Observe one arm of one scheduled trial and publish its sessions."""
    from p117_load_trace import storage_driver
    folder = out / f"{trial['name']}-{mode}"
    folder.mkdir(mode=0o700)
    lab = storage_driver().TrialLab
    original, recorders = lab.start_session_process, {}

    def start(self, command, **options):
        if not command or command[-1] != str(self.binary):
            return original(self, command, **options)
        root = os.path.realpath(self.root)
        if root not in recorders:
            place = folder / f'lab-{len(recorders)}'
            place.mkdir(mode=0o700)
            recorders[root] = Recorder(place, launcher)
        child = recorders[root](root, command, options)
        self.launched.append(('daemon', child))
        return child

    failure = None
    with patch.object(lab, 'start_session_process', start):
        try:
            perform(trial, mode, binary, archives, folder)
        except Exception as error:
            failure = f'{type(error).__name__}: {str(error)[:400]}'
    # A release report holds its arms in their registered order, one lab each.
    arms = modes(trial) if trial['kind'] == 'release' else [mode] * len(recorders)
    sessions = []
    for arm, recorder in zip(arms, recorders.values()):
        name = f"scheduled-traces/{trial['name']}-{arm}.json.xz"
        records = verdicts(recorder.save(out / name, trial=trial['name'], mode=arm))
        sessions.append(dict(trial=trial['name'], mode='files' if arm == 'files' else 'mixed' if arm == 'mixed' else 'api',
                             arm=arm, file=name, sha256=sha256(out / name), launches=records))
    return sessions, failure or (None if len(sessions) == len(arms) else 'an arm started no daemon')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('binary', 'archives', 'registration', 'out'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--routes', type=Path, help='output of the route driver for the same registration')
    parser.add_argument('--only', default='', help='expression for a partial, never qualifying, collection')
    parser.add_argument('--jobs', type=int, default=4)
    parser.add_argument('--arm', nargs=2, metavar=('TRIAL', 'MODE'), help=argparse.SUPPRESS)
    args = parser.parse_args()
    if Path.cwd() != ROOT:
        raise ValueError('run from the repository root')
    os.umask(0o077)
    out, launcher = args.out.resolve(), args.out.resolve() / 'launcher'
    registration = json.loads((args.registration / 'registration.json').read_text())
    schedule = {t['name']: t for t in registration['schedule'] if set(t['obligations']) & {'E2', 'E3', 'E4'}}
    if args.arm:
        name, mode = args.arm
        sessions, failure = observe(schedule[name], mode, args.binary.resolve(), args.archives.resolve(), out, launcher)
        (out / f'{name}-{mode}.json').write_text(json.dumps(dict(sessions=sessions, failure=failure)) + '\n')
        return 0
    from p117_evidence import manifest_digest, source_manifest
    identity = dict(source_sha256=manifest_digest(source_manifest()), binary_sha256=sha256(args.binary),
                    registration_sha256=sha256(args.registration / 'registration.json'))
    if not args.only and any(registration[k] != identity[k] for k in ('source_sha256', 'binary_sha256')):
        raise SystemExit('the registration names another source or binary')
    routes = json.loads((args.routes / 'route-sessions.json').read_text()) if args.routes else identity
    if any(routes[k] != identity[k] for k in identity):
        raise SystemExit('the route sessions belong to another candidate')
    out.mkdir(mode=0o700)
    (out / 'scheduled-traces').mkdir(mode=0o700)
    subprocess.run(['/usr/bin/cc', '-Wall', str(LAUNCHER), '-o', str(launcher)], check=True, timeout=60)
    arms = [(name, mode) for name, trial in schedule.items() if re.search(args.only, name)
            for mode in (['all'] if trial['kind'] == 'release' else modes(trial))]

    def collect(arm):
        with (out / ('-'.join(arm) + '.log')).open('wb') as log:
            subprocess.run([sys.executable, '-E', '-B', __file__, '--binary', str(args.binary), '--archives', str(args.archives),
                            '--registration', str(args.registration), '--out', str(out), '--arm', *arm],
                           stdout=log, stderr=subprocess.STDOUT)
        path = out / ('-'.join(arm) + '.json')
        return json.loads(path.read_text()) if path.is_file() else dict(sessions=[], failure='the observer process failed')

    # Each arm owns its PostgreSQL, daemon and observer, so the arms can overlap.
    sessions, failures = [], []
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        for (name, mode), result in zip(arms, pool.map(collect, arms)):
            sessions += result['sessions']
            if result['failure']:
                failures.append(dict(trial=name, mode=mode, reason=result['failure']))
    if args.routes:
        shutil.copytree(args.routes / 'route-traces', out / 'route-traces')
        sessions += routes['sessions']
    report = dict(identity, sessions=sessions, failures=failures, control=negative_control(out, launcher),
                  unexpected=[[r['trial'], r['mode']] for r in sessions if not expected(r['mode'], r['launches'])])
    (out / 'traces.json').write_text(json.dumps(report, indent=1) + '\n')
    for row in sessions:
        if 'arm' in row:
            print(row['trial'], row['arm'], 'expected' if expected(row['mode'], row['launches']) else 'UNEXPECTED',
                  [(r['events'], r['gaps'], r['finding_count']) for r in row['launches']])
    for row in failures:
        print('failed', row['trial'], row['mode'], row['reason'])
    return 0 if not failures and not report['unexpected'] else 2


if __name__ == '__main__':
    sys.exit(main())
