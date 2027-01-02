"""Calibrate private filesystem guards. A sandbox denial is never a lossless trace."""
import json
from pathlib import Path
import re
import signal
import subprocess
import sys
import tempfile
import uuid


def protocol():
    return {
        'scope': 'private negative probes, separate from the stock daemon',
        'purposes': {
            'control_plane': ['internal database, WAL and object store', 'workflow and catalog source', 'human publications',
                              'control plane configuration and log', 'service launcher', 'empty run layout', 'failure diagnostics',
                              'scripted client identity', 'interpreter cache', 'private receiver', 'private release build',
                              'isolated provider runtime', 'process home', 'scripted provider', 'project sources', 'private root'],
            'provider': ['project sources', 'build products', 'isolated provider runtime', 'process home', 'scripted provider',
                         'scripted client identity', 'interpreter cache', 'private root'],
            'tool': ['project sources', 'build products', 'private release build', 'private receiver', 'git operation log',
                     'service launcher', 'process home', 'dynamic loader probe', 'private root'],
        },
        'forbidden': ['legacy workflow path', 'renamed intermediate under executor scratch'],
        # Endpoint Security reports no read. Every read needs an open, which it does report.
        'operations_required': ['stat', 'open', 'create', 'write', 'rename', 'unlink'],
        'uncovered': ['unclassified paths', 'event losses', 'all descendants and restarts of the real daemon',
                      'writer-to-reader attribution across the entire run'],
        'qualified_for_e1': False,
    }


# A freshly launched parent repeats the test under the same policy with a
# different executor scratch directory. The guard must survive spawning a child.
_PARENT = """
import json, os, subprocess, sys
child = subprocess.Popen(sys.argv[1:], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
print(json.dumps(dict(parent=os.getpid(), child=child.pid, exit=child.wait(timeout=10))))
"""


def calibrate():
    result = protocol()
    sandbox = Path('/usr/bin/sandbox-exec')
    if not sandbox.is_file():
        return dict(result, status='not_run', reason='macOS sandbox unavailable')
    with tempfile.TemporaryDirectory(prefix='p117-observer-') as name:
        root = Path(name).resolve()
        old = root / 'context' / 'idea.md'
        old.parent.mkdir()
        old.write_text('negative control')
        scratch = root / 'executor-after-restart'
        scratch.mkdir()
        source = root / 'private-input'
        source.write_text('negative control')
        renamed = scratch / uuid.uuid4().hex
        absent = old.with_name('absent.md')
        profile = ('(version 1)(allow default)'
                   '(deny file-read* file-write* (subpath (param "LEGACY")) (subpath (param "SCRATCH"))'
                   ' (with send-signal SIGKILL))')
        guard = [str(sandbox), '-D', 'LEGACY='+str(old.parent), '-D', 'SCRATCH='+str(scratch), '-p', profile]

        def probe(command):
            run = subprocess.run([*guard, sys.executable, '-E', '-B', '-c', _PARENT, *map(str,command)],
                                 check=True, capture_output=True, timeout=15)
            return json.loads(run.stdout)

        old_read = probe(['/bin/cat',old])
        missing_stat = probe(['/usr/bin/stat','-f','%z',absent])
        transfer = probe([sys.executable,'-E','-B','-c','import os,sys; os.rename(*sys.argv[1:])',source,renamed])
        recreated = old_read['parent'] != transfer['parent'] and old_read['child'] != transfer['child']
        blocked = (recreated and old_read['exit'] == transfer['exit'] == -signal.SIGKILL
                   and source.is_file() and not renamed.exists())
        return dict(result, status='partial' if blocked else 'failed', old_read=old_read,
                    missing_stat=missing_stat, missing_stat_detected=missing_stat['exit']==-signal.SIGKILL,
                    fresh_parent=recreated, child_rename=transfer, old_read_and_rename_blocked=blocked)

def guard_repair(root):
    """Deny every access to the backlog names of the repair workspace, and prove the denial first."""
    workspace = root.resolve() / 'workspaces' / 'p070-r4-reject'
    suffixes = ['outputs/score_lift_backlog.json', 'reviews/proposal/score-lift-backlog.json']
    pattern = '^' + re.escape(str(workspace)) + '/(.*/)?(' + '|'.join(map(re.escape, suffixes)) + ')$'
    profile = ('(version 1)(allow default)'
               '(deny file-read* file-write* (regex (param "BACKLOG")) (with send-signal SIGKILL))')
    prefix = ['/usr/bin/sandbox-exec', '-D', 'BACKLOG=' + pattern, '-p', profile]
    exits = {}
    # Do not place a legacy file in a real run. Remove the private calibration
    # workspace before Lab creates it for the first time.
    with tempfile.TemporaryDirectory(dir=workspace.parent, prefix='p117-calibration-') as scratch:
        staging = Path(scratch) / 'probe'
        for suffix in suffixes:
            f = staging / '.chainworks/runs/canary' / suffix
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_bytes(b'negative control')
        staging.rename(workspace)
        try:
            for suffix in suffixes:
                path = workspace / '.chainworks/runs/canary' / suffix
                probe = subprocess.run([*prefix, '/bin/cat', str(path)], capture_output=True, timeout=10)
                exits[suffix] = probe.returncode
                if probe.returncode != -signal.SIGKILL:
                    raise RuntimeError('backlog read guard did not trigger for ' + suffix)
        finally:
            workspace.rename(staging)
    return prefix, {'scope': 'P070-R4 repair workspace and descendants, known backlog names only',
                    'negative_exits': exits, 'absent_stat_qualified': False}
