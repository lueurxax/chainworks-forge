"""Probe exactly one existing file guard in four isolated roots, with no producer for its key."""
import argparse
import time
from pathlib import Path
from common import Lab, digest_file, frozen_mode, generic_catalog, outcome, resources, version, wait_for, write
from archive import read_latest


def run(binary,dest):
    lab=Lab(binary)
    results={}
    try:
        lab.start()
        for mode in ('files','api'):
            for stale in (False,True):
                label=mode+('-old-file' if stale else '-empty')
                workflow=frozen_mode({'schema_version':1,'workflow':{'id':'p117_exists','name':'Guard on unproduced data'},'initial_state':'probe',
                    'states':{'probe':{'label':'record a separate witness','owner':'alpha','run':{'sequence':[
                        {'agent':'alpha','task':'separate_witness','inputs':[],'outputs':['other']}]},
                        'transitions':[{'to':'done','when':"exists('ghost')"}]},
                        'done':{'type':'end','label':'Probe complete','owner':'alpha'}}},mode)
                catalog=generic_catalog({'ghost':'.md','other':'.md'},profiles={'alpha':'codex_writer_high'},matrix_path=lab.matrix)
                fixture={'mode':mode,'stages':{'probe':{'release_offset':0,'outputs':{'other':lab.put(b'published separate witness\n')}}}}
                started,ws=lab.spawn(label,workflow,catalog,fixture,'Probe existing file with no accepted ghost output')
                rid=started['id']
                ghost=ws/'.chainworks'/'runs'/rid/'outputs'/'ghost.md'
                if stale:
                    ghost.parent.mkdir(parents=True,exist_ok=True)
                    ghost.write_bytes(b'old file with no matching publication\n')
                results[label]={'id':rid,'frozen_transport':lab.check_transport(rid,mode),
                                'make_old_file':stale,'old_file_sha256':digest_file(ghost) if stale else None}
        (lab.root/'window-start').write_text(str(time.monotonic()))
        def settled():
            done=True
            for label,row in results.items():
                if 'final' in row: continue
                current=lab.client.call('runs.get',{'run_id':row['id']})
                if current['status'] in ('completed','blocked','failed'):
                    row['final']=outcome(lab,row['id'])
                    if label.startswith('api'):
                        row['public']=read_latest(lab,row['id'],['ghost','other'])
                    else:
                        row['registered_ghost']=sum(x.get('name')=='ghost' for x in resources(lab.client,f"chainworks://runs/{row['id']}/artifacts"))
                else: done=False
            return done
        wait_for(settled,timeout=140,interval=.5,description='observed positive/negative exists decisions')
        write(dest,{'binary_sha256':digest_file(binary),'probe':"exists('ghost')",'runs':results})
    finally: lab.stop()


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--binary',type=Path,required=True)
    p.add_argument('--out',type=Path,required=True)
    a=p.parse_args()
    if a.out.exists(): raise SystemExit('result exists')
    run(a.binary,a.out)
