"""Audit only the owned two-process calibration. A missing sequence never proves E1.

The launcher settles the observer, publishes one barrier lookup and only then
creates the observed process. Numbering must be unbroken from that barrier to
the end of the stream, including the observed program's own launch.
"""
import argparse
import collections
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading

LAUNCHER = Path('scripts/p117_trace_launcher.c')
BARRIER = 'p117-barrier'
EVENTS = ('exec,fork,exit,lookup,open,create,write,close,access,stat,mmap,rename,'
          'unlink,truncate,clone,copyfile,link,readlink,readdir,getattrlist,exchangedata')
MARKER = re.compile(r'p117-(?:original|renamed|never-created)-(?:parent|child)|' + BARRIER)
PROBE = Path('docs/evidence/2026-12-12-p117-r5/observations-1/probe-1.c')
CONTROL = re.compile(r'(parent|child) (\d+) parent_pid=(\d+) missing_stat=ENOENT operations=6')


def observe(launcher, binary, root):
    """Trace one launch. Retain fixture names only, never raw frames or environment."""
    root.mkdir(mode=0o700)
    fifo = root / 'events'
    os.mkfifo(fifo, 0o600)
    # Hold the FIFO open across estrace's own opens until the trace has ended.
    sentinel = os.open(fifo, os.O_RDWR)
    lines = []

    def collect():
        with fifo.open('rb') as stream:
            lines.extend(stream)

    reader = threading.Thread(target=collect, daemon=True)
    reader.start()
    try:
        proc = subprocess.run(['/usr/bin/estrace', '-e', EVENTS, '-o', str(fifo), '--', str(launcher),
                               str(root), str(binary), str(root)], capture_output=True, timeout=30)
    finally:
        os.close(sentinel)
        reader.join(5)
        fifo.unlink()
    if reader.is_alive():
        raise TimeoutError('trace did not close')
    rows, controls, errors = [], [], 0
    for line in [x.strip() for x in lines] + proc.stdout.splitlines() + proc.stderr.splitlines():
        text = line.decode(errors='replace')
        if CONTROL.fullmatch(text):
            controls.append(text)
            continue
        try:
            event = json.loads(line)
            (kind, data), = event['event'].items()
            token = event['process']['audit_token']
            rows.append([event['global_seq_num'], event['seq_num'], event['mach_time'], kind,
                         token['pid'], token['pidversion'], sorted(set(MARKER.findall(json.dumps(data))))])
        except (ValueError, KeyError, TypeError):
            errors += 1
    return dict(exit=proc.returncode, unparsed=errors, controls=controls, events=EVENTS,
                stderr_bytes=len(proc.stderr), ordered=rows,
                counts=dict(collections.Counter(row[3] for row in rows)))


def from_barrier(rows, observed):
    """The stream from the launcher's barrier, which must precede every observed process."""
    # One stat can resolve its name twice, once through the /var symlink.
    marks = [i for i, row in enumerate(rows) if BARRIER in row[6]]
    first = next((i for i, row in enumerate(rows) if row[4] in observed), 0)
    if (not marks or marks[-1] >= first or len({rows[i][4] for i in marks}) != 1
            or any(rows[i][3] != 'lookup' for i in marks)):
        raise ValueError('missing, shared or late sequence barrier')
    return rows[marks[0]:]


def assess(run):
    roles = {}
    for control in run['controls']:
        match = CONTROL.fullmatch(control)
        if not match or match[1] in roles:
            raise ValueError('bad or duplicate process witness')
        roles[match[1]] = (int(match[2]), int(match[3]))
    if (set(roles) != {'parent', 'child'} or roles['child'][1] != roles['parent'][0]
            or roles['child'][0] == roles['parent'][0]):
        raise ValueError('unbound child')
    observed_pids = {p for p, _ in roles.values()}
    launcher = roles['parent'][1]
    rows = from_barrier(run['ordered'], observed_pids)
    unknown = {row[4] for row in rows} - observed_pids - {launcher}
    # Both counters must be unbroken. The settled prefix supplies the last number
    # of each kind. A kind first seen after the barrier starts at an unknown
    # number, but losing one of its events would still break the global counter.
    by_kind = {row[3]: row[1] for row in run['ordered'][:len(run['ordered']) - len(rows)]}
    global_gaps = type_gaps = 0
    for i, (seq, event_seq, _, kind, _, _, _) in enumerate(rows):
        if i and seq != rows[i-1][0] + 1:
            global_gaps += 1
        type_gaps += int(kind in by_kind and event_seq != by_kind[kind] + 1)
        by_kind[kind] = event_seq
    observed = {}
    for role, (pid, _) in roles.items():
        events = [(r[3], r[6]) for r in rows if r[4] == pid]
        old, new, absent = (f'p117-{name}-{role}' for name in ('original','renamed','never-created'))
        # A lookup alone cannot identify the originating syscall. Require ENOENT
        # from this exact fixture in addition to the event carrying its filename.
        expected = [('lookup', absent), ('create', old), ('write', old), ('close', old),
                    ('rename', (old, new)), ('open', new), ('close', new), ('unlink', new)]
        cursor = 0
        for kind, names in events:
            if cursor == len(expected):
                break
            operation, target = expected[cursor]
            targets = target if isinstance(target, tuple) else (target,)
            if kind == operation and all(t in names for t in targets):
                cursor += 1
        observed[role] = dict(pid=pid, matched=cursor, required=len(expected),
                              exit=sum(k == 'exit' for k,_ in events) == 1)
    complete = (not unknown and not run['exit'] and not run['unparsed']
                and all(v['matched'] == v['required'] and v['exit'] for v in observed.values())
                and sum(r[3] == 'fork' and r[4] == roles['parent'][0] for r in rows) == 1
                and sum(r[3] == 'fork' and r[4] == launcher for r in rows) == 1)
    return dict(processes=observed, controls_observed=complete, global_gaps=global_gaps,
                type_gaps=type_gaps, settled_events=len(run['ordered']) - len(rows),
                continuous=complete and not global_gaps and not type_gaps)


def inspect(runs):
    if len(runs) != 2:
        raise ValueError('initial and restart required')
    results = [assess(run) for run in runs]
    if len({item['pid'] for phase in results for item in phase['processes'].values()}) != 4:
        raise ValueError('independent process identities required')
    return {'scope':'controlled negative calibration only', 'phases':results,
            'continuous':all(item['continuous'] for item in results), 'qualified_for_e1':False}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('destination', type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    with tempfile.TemporaryDirectory() as name:
        directory = Path(name)
        binary, launcher = directory / 'probe', directory / 'launcher'
        for source, built in ((PROBE, binary), (LAUNCHER, launcher)):
            subprocess.run(['/usr/bin/cc', '-Wall', str(source), '-o', str(built)], check=True, timeout=60)
        runs = [observe(launcher, binary, directory / phase) for phase in ('initial','restart')]
        report = inspect(runs)
        report.update(runs=runs, inputs={str(path):hashlib.sha256(path.read_bytes()).hexdigest()
                     for path in (PROBE, LAUNCHER, Path(__file__).relative_to(Path.cwd()))})
        with args.destination.open('x') as out:
            json.dump(report, out, sort_keys=True, indent=2)
            out.write('\n')
        print(json.dumps(report['phases']))
        return 0 if report['continuous'] else 2


if __name__ == '__main__':
    sys.exit(main())
