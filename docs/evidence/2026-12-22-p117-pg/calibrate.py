"""Run from the checkout root on macOS. Calibration only, never full E1."""
import collections
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading

SOURCE = Path('docs/evidence/2026-12-12-p117-r5/observations-1/probe-1.c')
EVENTS = ('exec,fork,exit,lookup,open,create,write,close,access,stat,mmap,rename,'
          'unlink,truncate,clone,copyfile,link,readlink,readdir,getattrlist,exchangedata')
MARKER = re.compile(r'p117-(?:original|renamed|never-created)-(?:parent|child)')
CONTROL = re.compile(rb'(parent|child) [0-9]+ parent_pid=[0-9]+ missing_stat=ENOENT operations=6')


def observe(binary, root):
    root.mkdir(mode=0o700)
    fifo = root / 'events'
    os.mkfifo(fifo, 0o600)
    sentinel = os.open(fifo, os.O_RDWR)
    lines = []

    def collect():
        with fifo.open('rb') as stream:
            lines.extend(stream)

    reader = threading.Thread(target=collect, daemon=True)
    reader.start()
    try:
        proc = subprocess.run(['/usr/bin/estrace', '-e', EVENTS, '-o', str(fifo),
                               '--', str(binary), str(root)], capture_output=True, timeout=20)
    finally:
        os.close(sentinel)
        reader.join(5)
        fifo.unlink()
    if reader.is_alive():
        raise TimeoutError('trace did not close')
    rows, hits, controls = [], [], []
    errors = 0
    # Retain fixture names only. Do not write raw ES frames or environment to disk.
    for line in [x.strip() for x in lines] + proc.stdout.splitlines() + proc.stderr.splitlines():
        if CONTROL.fullmatch(line):
            controls.append(line.decode())
            continue
        try:
            event = json.loads(line)
            (kind, data), = event['event'].items()
            token = event['process']['audit_token']
            pid = token['pid']
            names = sorted(set(MARKER.findall(json.dumps(data))))
            rows.append([event['global_seq_num'], event['seq_num'], event['mach_time'],
                         kind, pid, token['pidversion'], names])
            if names:
                hits.append([kind, pid, names])
        except (ValueError, KeyError, TypeError):
            errors += 1
    gaps = int(not rows or rows[0][0] not in (0, 1))
    gaps += sum(b[0] != a[0] + 1 for a, b in zip(rows, rows[1:]))
    last = {}
    for _, number, _, kind, *_ in rows:
        gaps += int(number != last.get(kind, -1) + 1)
        last[kind] = number
    return dict(exit=proc.returncode, unparsed=errors, controls=controls, events=EVENTS,
                global_and_type_gaps=gaps, stderr_bytes=len(proc.stderr), hits=hits,
                counts=dict(collections.Counter(row[3] for row in rows)), ordered=rows)


def main():
    os.umask(0o077)
    directory = Path(sys.argv[1]).resolve()
    directory.mkdir()
    target = directory / 'test'
    source = directory / 'test.c'
    source.write_bytes(SOURCE.read_bytes())
    subprocess.run(['/usr/bin/cc', str(source), '-o', str(target)], check=True, timeout=45)
    results = [observe(target, directory / phase) for phase in ('initial', 'restart')]
    report = dict(source_sha256=hashlib.sha256(source.read_bytes()).hexdigest(),
                  runs=results, qualified=False)
    (directory / 'report.json').write_text(json.dumps(report, indent=2) + '\n')
    print('Sequence discontinuities', [r['global_and_type_gaps'] for r in results])


if __name__ == '__main__':
    main()
