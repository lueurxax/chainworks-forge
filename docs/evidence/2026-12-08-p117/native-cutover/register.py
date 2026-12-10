"""Freeze provenance before the measured candidate windows."""
import argparse
import datetime
import hashlib
import platform
import subprocess
import sys
from pathlib import Path
from common import EVIDENCE, HERE, REPO, digest_file, write

def source_manifest():
    root=REPO/'control-plane'
    files=sorted(p for p in root.rglob('*') if (p.suffix in ('.rs','.sql') or p.name in ('Cargo.toml','Cargo.lock')) and p.is_file())
    digest=hashlib.sha256()
    for path in files:
        digest.update(path.relative_to(REPO).as_posix().encode('utf-8')+b'\0'+digest_file(path).encode('ascii')+b'\n')
    return {'sha256':digest.hexdigest(),'files':len(files),'encoding':'sorted repository-relative UTF-8 POSIX path + NUL + lowercase ASCII SHA-256 + LF, for every .rs, .sql, Cargo.toml and Cargo.lock under control-plane including untracked files'}

def register(binary,archives,dest,hardware=None):
    if dest.exists(): raise ValueError(f'registration already exists: {dest}')
    names=[*sorted(HERE.glob('*.py')),*sorted((HERE/'retained-scopes').glob('*.json')),HERE/'protocol.md',EVIDENCE/'db/measure.py',EVIDENCE/'db/forge_fixture.py',EVIDENCE/'db/restart.py',
           EVIDENCE/'db/native_control.py',EVIDENCE/'db/fixture_agent.py',
           REPO/'examples/workflows/full-mvp-live.yaml',REPO/'examples/agents/agents.yaml',REPO/'examples/agents/codex-model-variant-matrix.v1.json']
    args=['git','-C',str(REPO)]
    payload={'utc':datetime.datetime.now(datetime.timezone.utc).isoformat(),'binary_sha256':digest_file(binary),
        'binary_bytes':binary.stat().st_size,'workspace_head':subprocess.check_output([*args,'rev-parse','HEAD'],text=True).strip(),
        'control_plane_worktree_diff_sha256':hashlib.sha256(subprocess.check_output([*args,'diff','HEAD','--','control-plane'])).hexdigest(),
        'control_plane_source_manifest':source_manifest(),
        'platform':platform.platform(),'hardware':hardware or subprocess.check_output(['sysctl','-n','hw.model'],text=True).strip(),
        'machine':platform.machine(),'python':sys.version.split()[0], 'archive_sha256':{p.name:digest_file(p) for p in
        (archives/'forge-refinement-replay-2026-12-07.zip',archives/'forge-acceptance-replay.zip')},
        'source_sha256':{str(p.relative_to(REPO)):digest_file(p) for p in names},
        'pairs':['AF','FA','AF'],'runs_per_window':10,'initial_acp_pids':20,'bundles_per_arm':80,'per_command_per_window':20,
        'supplemental_profiles':{'one_run_two_agents':'FA','old_no_writer_ten_runs':'one window','DB3':'eight-command interlock'},
        'offered_operator_interval_ms':120,'held_reader_s':4,'thresholds':{'p95_ms':2000,'main_wal_bytes':128*1024*1024},
        'percentile':'nearest rank separately per command/window; max matching file percentile over three file windows'}
    write(dest,payload)


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--binary',type=Path,required=True); p.add_argument('--archives',type=Path,required=True); p.add_argument('--out',type=Path,required=True)
    p.add_argument('--hardware',help='Model previously read using sysctl -n hw.model on this host')
    a=p.parse_args();register(a.binary,a.archives,a.out,a.hardware)
