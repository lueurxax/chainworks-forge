"""Two genuinely active native writers publish competing revisions from one pinned base."""
import argparse
import json
from pathlib import Path
from common import Lab, frozen_mode, generic_catalog, digest_file, resources, version, wait_for, write
from archive import safe_call, args_for, read_latest


def run(binary, destination):
    lab = Lab(binary)
    print('private race',lab.root,flush=True)
    try:
        lab.start()
        cat=generic_catalog({'witness':'.md'},profiles={'alpha':'codex_writer_high','beta':'fixture_claude'},matrix_path=lab.matrix)
        roles=('alpha','beta')
        tasks=[{'agent':r,'task':r,'inputs':[],'outputs':['witness']} for r in roles]
        wf=frozen_mode({'schema_version':1,'workflow':{'id':'race','name':'race'},'initial_state':'race',
                        'states':{'race':{'label':'paired race','owner':'alpha','run':{'parallel':tasks},
                                  'transitions':[{'to':'done','when':"exists('witness')"}]},
                                  'done':{'type':'end','label':'completed','owner':'alpha'}}}, 'api')
        specs={r:{'outputs':{'witness':lab.put(('isolated writer '+r+'\n').encode())},'submit':True,
                  'repeat':True,'wait_after_submit':True,'changed_body':True} for r in roles}
        started,_=lab.spawn('race',wf,cat,{'mode':'api','stages':{'race':{'tasks':specs}}},'Test native compare-and-set')
        rid=started['id']
        def staged():
            results=[e for e in lab.log_events() if e['type']=='submit']
            return results if len(results)==2 else None
        drafts=wait_for(staged,timeout=90,description='two simultaneous public native drafts')
        prior=read_latest(lab,rid,['witness'])
        (lab.root/'return-alpha').touch()
        def latest():
            obj=read_latest(lab,rid,['witness'])['witness']
            return obj if obj.get('generation') else None
        first=wait_for(latest,timeout=45,description='first published version')
        (lab.root/'return-beta').touch()
        def resolved():
            return lab.read('SELECT status FROM agent_executions WHERE id=?',(next(e['agent_execution_id'] for e in drafts if e['task']=='beta'),))[0]['status'] in ('completed','failed','blocked')
        wait_for(resolved,timeout=60,description='second candidate classified')
        after=read_latest(lab,rid,['witness'])['witness']
        again={d['task']:safe_call(lab.client,'workflow_outputs.submit',args_for(lab,d,d['hashes'])) for d in drafts}
        fixture_events=lab.log_events()
        run=lab.client.call('runs.get',{'run_id':rid})
        checks={'both_bound_to_zero':all(d['expected_generation']==0 for d in drafts),
                'same_key_unchanged_response':all(d['duplicate_equal'] for d in drafts),
                'changed_body_conflicts':len([e for e in fixture_events if e['type']=='altered_replay' and e.get('error')])==2,
                'prior_invisible':'error' in prior['witness'],
                'winner_hash':first.get('sha256')==specs['alpha']['outputs']['witness'],
                'winner_unchanged':first==after,
                'one_publication':len(lab.read('SELECT generation FROM workflow_output_generations WHERE run_id=?',(rid,)))==1}
        result={'binary_sha256':digest_file(binary),'run_id':rid,'frozen_transport':lab.check_transport(rid,'api'),'drafts':drafts,'before_first_commit':prior,
                'first_accepted':first,'after_second_writer':after,'redelivery_after_settlement':again,
                'changed_body':[{k:v for k,v in e.items() if k in ('task','error','result')} for e in fixture_events if e['type']=='altered_replay'],
                'agent_rows':lab.read('SELECT agent_id,status FROM agent_executions ORDER BY agent_id'),
                'work':lab.read("SELECT kind,status,last_error FROM work_items WHERE run_id=? AND kind='invoke_agent'",(rid,)),
                'run_status':run['status'],'checks':checks}
        write(destination,result)
        return result
    finally:
        lab.stop()


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--binary',type=Path,required=True)
    p.add_argument('--out',type=Path,required=True)
    a=p.parse_args()
    if a.out.exists(): raise SystemExit('result exists')
    run(a.binary,a.out)
