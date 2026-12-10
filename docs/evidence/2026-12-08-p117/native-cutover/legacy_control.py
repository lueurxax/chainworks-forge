"""The earlier native_window timing driver and heartbeat provider, with the candidate's available provider limits."""
import argparse
import sys
from pathlib import Path
from common import EVIDENCE, Lab, digest_file, generic_catalog, read, wait_for, write
from native_control import native_window
from measure import load_status, percentile


def stats(window):
    out={}
    for cmd in ('approve','retry'):
        rows=[r for r in window['operator'] if r['command']==cmd]
        ok=[r for r in rows if r['accepted'] and r['journal_unique'] and r['state_verified']]
        out[cmd]={'sent':len(rows),'verified':len(ok),**{f'p{p}_ms':percentile([r['latency_ms'] for r in ok],p) for p in (95,99)}}
    return out


def run(binary,dest):
    f=Lab(binary)
    print('private old-control workspace',f.root,flush=True)
    try:
        # The unmodified original worker emits a heartbeat while this run's test-only marker exists.
        original=EVIDENCE/'db/fixture_agent.py'
        f.provider.write_text('#!'+sys.executable+'\n'+original.read_text().split('\n',1)[1])
        f.start()
        runs=[]
        for i in range(10):
            cat=generic_catalog({},profiles={'alpha':'codex_writer_high','beta':'fixture_claude' if i<8 else 'fixture_gemini'},matrix_path=f.matrix)
            wf={'schema_version':1,'workflow':{'id':'load','name':'load'},'initial_state':'load','states':{
                'load':{'label':'load','owner':'alpha','run':{'parallel':[
                    {'agent':'alpha','task':'fixture_task','inputs':[],'outputs':[]},
                    {'agent':'beta','task':'fixture_task_two','inputs':[],'outputs':[]}]},'transitions':[{'to':'done','when':'always'}]},
                'done':{'type':'end','label':'done','owner':'alpha'}}}
            r,ws=f.spawn('background-'+str(i),wf,cat,{'old_load_control':True},'Isolated P117 fixture')
            runs.append((r['id'],ws))
        wait_for(lambda:load_status(f,runs)=={'agents':20,'runs':10,'live_acp_pids':20,'workspaces_with_two_live_agents':10},
                 timeout=210,interval=.25,description='20 original heartbeat peer processes')
        current=native_window(f,runs)
        earlier=next(w for w in read(EVIDENCE/'db/db-native-control.json')['windows'] if w['background_runs']==10)
        write(dest,{'candidate_sha256':digest_file(binary),'original_runner_sha256':digest_file(EVIDENCE/'db/native_control.py'),
            'old_heartbeat_sha256':digest_file(original),'current':current,'historical_latency':stats(earlier),
            'current_latency':stats(current),'frozen_transport':[f.check_transport(rid,'files') for rid,_ in runs],
            'provider_mix':{'codex':10,'claude':8,'gemini':2},
            'historical_provider_mix':{'auggie':20},'companion_writers':0,'operator_target':'original snapshotless P061 fixture'})
    finally: f.stop()


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__); p.add_argument('--binary',type=Path,required=True); p.add_argument('--out',type=Path,required=True)
    a=p.parse_args()
    if a.out.exists(): raise SystemExit('result exists')
    run(a.binary,a.out)
