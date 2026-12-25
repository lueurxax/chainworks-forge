"""Audit only the owned two-process calibration. A missing sequence never proves E1."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import tempfile

CALIBRATOR = Path('docs/evidence/2026-12-22-p117-pg/calibrate.py')
PROBE = Path('docs/evidence/2026-12-12-p117-r5/observations-1/probe-1.c')
CONTROL = re.compile(r'(parent|child) (\d+) parent_pid=(\d+) missing_stat=ENOENT operations=6')


def assess(run):
    rows = run['ordered']
    roles = {}
    for control in run['controls']:
        match = CONTROL.fullmatch(control)
        if not match or match[1] in roles:
            raise ValueError('bad or duplicate process witness')
        roles[match[1]] = (int(match[2]), int(match[3]))
    if (set(roles) != {'parent', 'child'} or roles['child'][1] != roles['parent'][0]
            or roles['child'][0] == roles['parent'][0]):
        raise ValueError('unbound child')
    unknown = {row[4] for row in rows} - {p for p, _ in roles.values()}
    # Preserve both sequence counters, including events preceding either probe.
    global_gaps = int(not rows or rows[0][0] not in (0, 1))
    by_kind = {}
    type_gaps = 0
    for i, (seq, event_seq, _, kind, _, _, _) in enumerate(rows):
        if i and seq != rows[i-1][0] + 1:
            global_gaps += 1
        type_gaps += int(event_seq != by_kind.get(kind, -1) + 1)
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
                and sum(r[3] == 'fork' and r[4] == roles['parent'][0] for r in rows) == 1)
    return dict(processes=observed, controls_observed=complete, global_gaps=global_gaps,
                type_gaps=type_gaps, continuous=complete and not global_gaps and not type_gaps
                and not run['global_and_type_gaps'])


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
    observer = runpy.run_path(str(CALIBRATOR))
    if observer['SOURCE'] != PROBE:
        raise ValueError('unexpected calibration input')
    with tempfile.TemporaryDirectory() as name:
        directory = Path(name)
        binary = directory / 'probe'
        subprocess.run(['/usr/bin/cc', str(PROBE), '-o', str(binary)], check=True, timeout=60)
        runs = [observer['observe'](binary, directory / phase) for phase in ('initial','restart')]
        report = inspect(runs)
        report.update(runs=runs, inputs={str(path):hashlib.sha256(path.read_bytes()).hexdigest()
                     for path in (PROBE, CALIBRATOR, Path(__file__).relative_to(Path.cwd()))})
        with args.destination.open('x') as out:
            json.dump(report, out, sort_keys=True, indent=2)
            out.write('\n')
        print(json.dumps(report['phases']))
        return 0 if report['continuous'] else 2


if __name__ == '__main__':
    sys.exit(main())
