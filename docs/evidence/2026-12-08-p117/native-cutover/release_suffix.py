"""Exercise the shipped state_11/state_12 after a synthetic release handoff using private Git."""
import argparse
import datetime as dt
import hashlib
import json
import os
import re
import shlex
import subprocess
import sys
import time
import uuid
from pathlib import Path

import yaml
from common import Lab, REPO, digest_file, outcome, resources, version, write

GATE = 'state_11_manual_release'
END = 'state_12_workflow_complete'
SEED = 'fixture_release_handoff'
SETUP_APPROVAL = 'fixture_proposal_approval'
FREEZE = 'fixture_freeze_preconditions'
HERE = Path(__file__).resolve()
SOURCE = REPO / 'examples/workflows/full-mvp-live.yaml'
PROPOSAL = json.dumps({'title':'Controlled release fixture','description':'Publish the isolated change in release.txt.',
    'rollout_contract_v1':{'schema_version':'rollout_contract_v1','applicability':'not_applicable',
        'not_applicable_justification':'This controlled fixture changes one text file in a disposable local repository.'}},
    separators=(',',':'),sort_keys=True)
SEEDS = {
    'proposal_current': PROPOSAL,
    'docs_report': {'status':'not_needed', 'changed_docs':[], 'missing_docs':[], 'followups':[]},
    'implementation_review_summary': {'status':'code_complete','open_blockers':[], 'must_fix':[], 'recommended_next_step':'release'},
    'prepush_review_report': {'status':'pass','major_concerns':[], 'cleanup_items':[], 'test_coverage_notes':[], 'release_note':'fixture'},
}
FINAL = {'run_report': {'summary':'Release suffix fixture completed.'}, 'run_state': {'status':'completed','next_stage':END}}
SETUP_TEST = {'tests_result':{'status':'not_run','summary':'Controlled release suffix fixture.'}}

def body(value):
    return value if isinstance(value, str) else json.dumps(value, separators=(',', ':'), sort_keys=True)

def digest(value):
    return hashlib.sha256(value.encode()).hexdigest()

def utc():
    return dt.datetime.now(dt.timezone.utc).isoformat()

def provider():
    if any(arg in ('--version', '-V', 'version') for arg in sys.argv[2:]):
        print('0.1.0-release-suffix')
        return
    root = Path(os.environ['P117_RELEASE_FIXTURE_ROOT']).resolve()
    session = str(uuid.uuid4())
    for raw in sys.stdin:
        req = json.loads(raw)
        if 'id' not in req:
            continue
        method = req.get('method')
        value = {}
        if method == 'initialize':
            value = {'protocolVersion':1, 'agentCapabilities':{'loadSession':True,'mcpCapabilities':{'http':True,'sse':True}}}
        elif method in ('session/new','session/load','session/resume'):
            value = {'sessionId': session}
        elif method == 'session/prompt':
            blocks = req['params']['prompt']
            prompt = blocks[0]['text']
            binding = re.search(r'^Forge record binding: (.+)$', prompt, re.M)
            grant = json.loads(binding[1]) if binding else {}
            files = dict(re.findall(r'^- `([^`]+)`(?: companion)? -> `([^`]+)`', prompt, re.M))
            task = grant.get('task_name') or re.search(r'^## Task: (.+)$', prompt, re.M)[1].strip()
            answers = {'supply_controlled_release_inputs':SEEDS, 'initial_implementation':SETUP_TEST,
                       'finalize_run_and_produce_receipts':FINAL}
            payload = {name:body(value) for name,value in answers[task].items()}
            if grant:
                assert set(payload)==set(grant['outputs']), (task, list(payload), grant['outputs'])
                inputs = [json.loads(b['text'])['forge_workflow_input'] for b in blocks[1:]]
                evidence = {d['name']:{'generation':d['generation'],'sha256':d['sha256']} for d in inputs}
            else:
                evidence = {}
                # The legacy collector requires a new file generation. Reformat the
                # native receipt without changing any field or external evidence.
                if 'delivery_receipt' in files:
                    dest = Path(files['delivery_receipt']).resolve()
                    assert dest.is_relative_to(root)
                    native = dest.read_text()
                    payload['delivery_receipt'] = json.dumps(json.loads(native),indent=2,sort_keys=True)+'\n'
                    assert payload['delivery_receipt'] != native
                assert set(payload).issubset(files), (task,list(payload),list(files))
                for name, data in payload.items():
                    dest = Path(files[name]).resolve()
                    assert dest.is_relative_to(root)
                    dest.parent.mkdir(parents=True,exist_ok=True)
                    dest.write_text(data)
            report = {'task':task,'mode':'api' if grant else 'files', 'declared_names':grant.get('outputs',sorted(files)),
                      'output_hashes':{n:digest(v) for n,v in payload.items()},'inputs':evidence}
            write(root/'fixture-events'/f'{time.monotonic_ns()}.json',report)
            value = {'stopReason':'end_turn','sessionId':session}
            if grant:
                value['content'] = [{'type':'text','text':json.dumps({'CHAINWORKS_OUTPUT':payload})}]
        print(json.dumps({'jsonrpc':'2.0','id':req['id'],'result':value}),flush=True)
        if method == 'session/close':
            return

def run_git(cwd,*args):
    return subprocess.check_output(['git',*args],cwd=cwd,text=True,stderr=subprocess.STDOUT).strip()

def run_arm(binary, mode, row, keep, release_fault=None):
    lab = Lab(binary)
    row['fixture_root'] = str(lab.root)
    wrapper = lab.root/'controlled-daemon'
    wrapper.write_text('#!/bin/sh\nexport CHAINWORKS_RELEASE_SIDE_EFFECTS_ENABLED=true\n'
                       +'export GIT_AUTHOR_DATE=2026-01-03T00:00:00Z GIT_COMMITTER_DATE=2026-01-03T00:00:00Z\n'
                       +'export GIT_TRACE2_EVENT='+shlex.quote(str(lab.root/'git-trace.jsonl'))+'\n'
                       +'export P117_RELEASE_FIXTURE_ROOT='+shlex.quote(str(lab.root))+'\nexec '+shlex.quote(str(binary))+' "$@"\n')
    wrapper.chmod(0o700)
    lab.binary=wrapper
    lab.provider.write_text('#!/bin/sh\nexec '+shlex.join([sys.executable,'-B',str(HERE),'--peer'])+' "$@"\n')
    try:
        lab.start()
        wf=yaml.safe_load(SOURCE.read_text())
        wf['workflow']['execution']['artifact_transport']='versioned_api' if mode=='api' else 'files'
        states=wf['states']
        wf['initial_state']=SEED
        wf['states']={**states, SEED:{'owner':'code_writer','label':'Controlled fixture preconditions','run':{'sequence':[
            {'agent':'lead_orchestrator','task':'supply_controlled_release_inputs','inputs':[],'outputs':list(SEEDS)}]},
            'transitions':[{'to':SETUP_APPROVAL,'when':'true'}]},
            SETUP_APPROVAL:{'type':'manual_gate','label':'Approve fixture inputs','owner':'lead_orchestrator','approval':'required',
                'transitions':[{'to':FREEZE,'when':'approval.granted == true'}]},
            FREEZE:{'label':'Freeze approved fixture inputs','owner':'code_writer','run':{'sequence':[
                {'agent':'code_writer','task':'initial_implementation','inputs':['approved_proposal'],'outputs':list(SETUP_TEST)}]},
                'transitions':[{'to':GATE,'when':'true'}]},
            GATE:states[GATE], END:states[END]}
        # Lab.spawn initializes the same empty main baseline in each independent workspace.
        os.environ['GIT_AUTHOR_DATE']=os.environ['GIT_COMMITTER_DATE']='2026-01-02T00:00:00Z'
        catalog=yaml.safe_load((REPO/'examples/agents/agents.yaml').read_text())
        # The synthetic precondition executes a one-line test report without an Xcode host.
        # The shipped Git, Connect and finalizer profiles are preserved in both arms.
        catalog['backend_profiles']['claude_builder_high']['mcp']=[]
        setup_writer=next(agent for agent in catalog['agents'] if agent['id']=='code_writer')
        setup_writer.update(requires_xcode_host_execution=False, required_tools=[], permission_profile='ORCH',
                            output_contract='tests_result')
        result, ws=lab.spawn('controlled-release',wf,json.dumps(catalog),
                            {'mode':mode},PROPOSAL,delivery=True)
        if not result.get('id'):
            raise RuntimeError(f"release fixture preflight: {result}")
        rid=result['id']
        row.update(run_id=rid, started=utc())
        with (ws/'.git/info/exclude').open('a') as ignored:
            ignored.write('\n/.chainworks/\n')
        frozen=lab.read('SELECT workflow_snapshot_json,workflow_snapshot_hash FROM runs WHERE id=?',(rid,))[0]
        snapshot=json.loads(frozen['workflow_snapshot_json'])
        row['frozen_transport']=snapshot['workflow']['execution']['artifact_transport']
        row['frozen_snapshot_sha256']=frozen['workflow_snapshot_hash']
        assert row['frozen_transport']==wf['workflow']['execution']['artifact_transport']
        assert digest(frozen['workflow_snapshot_json'])==row['frozen_snapshot_sha256']
        remote=lab.root/'receiver.git'
        run_git(lab.root,'init','--bare','--quiet',str(remote))
        run_git(ws,'remote','add','origin',str(remote))
        log=remote/'accepted-ref-updates'
        hook=remote/'hooks/post-receive'
        hook.write_text('#!/bin/sh\ncat >> '+shlex.quote(str(log))+'\n')
        hook.chmod(0o700)
        deadline=time.monotonic()+120
        while time.monotonic()<deadline:
            run=lab.client.call('runs.get',{'run_id':rid})
            if run['status'] in ('completed','failed','blocked','cancelled'):
                break
            if lab.read("SELECT id FROM work_items WHERE run_id=? AND status='failed' LIMIT 1",(rid,)):
                break
            if run['status']=='waiting_approval' and 'approval' not in row:
                pending=[a for a in lab.client.call('approvals.list',{}) if a['run_id']==rid]
                if pending:
                    req={'approval_id':pending[0]['subject_id'],'resolution':'approve','caller_request_id':str(uuid.uuid4())}
                    if run['current_state']==SETUP_APPROVAL:
                        if 'setup_approval' not in row:
                            row['setup_approval']={'request':req,'reply':lab.client.call('approvals.resolve',req)}
                        time.sleep(.15)
                        continue
                    assert run['current_state']==GATE
                    fields=lab.read('SELECT worktree_root,base_revision,target_branch FROM runs WHERE id=?',(rid,))[0]
                    wt=Path(fields['worktree_root']).resolve()
                    assert wt.is_relative_to(lab.root)
                    (wt/'release.txt').write_text('same isolated project change\n')
                    row.update(base=fields['base_revision'], branch=fields['target_branch'], worktree=str(wt))
                    if release_fault:
                        release_fault(lab,remote,row,req)
                        return
                    row['approval']={'request':req,'time':utc(),'reply':lab.client.call('approvals.resolve',req)}
            time.sleep(.15)
        row['outcome']=outcome(lab,rid)
        row['finished']=utc()
        row['agents']=lab.read('SELECT a.agent_id,a.status,s.stage_id FROM agent_executions a JOIN stage_executions s ON s.id=a.stage_execution_id WHERE s.run_id=? ORDER BY a.rowid',(rid,))
        row['effects']=lab.read('SELECT effect_kind,status FROM side_effects WHERE run_id=? ORDER BY created_at',(rid,))
        row['decisions']=lab.read('SELECT id,stage_id,decision FROM approvals WHERE run_id=?',(rid,))
        row['peer']=lab.log_events()
        row['receiver_updates']=log.read_text().splitlines() if log.exists() else []
        row['queue_errors']=lab.read('SELECT kind,last_error FROM work_items WHERE run_id=? AND last_error IS NOT NULL',(rid,))
        assert row['outcome']['status']=='completed' and row['outcome']['state']==END, row['outcome']
        names=['approved_proposal','git_push_receipt','delivery_receipt','run_report','run_state']
        finalizer=next(e for e in row['peer'] if e['task']=='finalize_run_and_produce_receipts')
        row['provider_final_outputs']={name:finalizer['output_hashes'][name] for name in FINAL}
        if mode=='api':
            issued={n:version(lab.client,rid,'latest',n) for n in names}
            records={n:d['content'] for n,d in issued.items()}
            before=finalizer['inputs']['delivery_receipt']
            after={'generation':issued['delivery_receipt']['generation'],'sha256':issued['delivery_receipt']['sha256']}
            row['receipt_at_finalizer']=before
            row['receipt_at_completion']=after
            assert before==after
            row['finalizer_approved_sha256']=finalizer['inputs']['approved_proposal']['sha256']
            assert row['finalizer_approved_sha256']==digest(PROPOSAL)
        else:
            records={}
            for name in names:
                paths=lab.read('SELECT file_path FROM artifacts WHERE run_id=? AND name=? ORDER BY rowid DESC',(rid,name))
                path=(ws/paths[0]['file_path']).resolve()
                assert path.is_relative_to(lab.root)
                records[name]=path.read_text()
            projection=json.loads(records['run_state'])
            row['file_run_state_projection']={k:projection.get(k) for k in ('schema_version','run_id','current_state','status')}
        receipt=json.loads(records['delivery_receipt'])
        push=json.loads(records['git_push_receipt'])
        received=run_git(remote,'rev-parse','refs/heads/'+row['branch'])
        if mode=='api':
            eff=lab.read("SELECT id FROM side_effects WHERE run_id=? AND effect_kind='git_push' AND status='settled'",(rid,))
            assert len(eff)==1
            reports_before=list(lab.root.rglob('reconciliation-report.json'))
            recon=lab.client.call('effects.reconcile',{'effect_id':eff[0]['id']})
            rc=recon['report_details']['receipt']
            resolved=resources(lab.client,rc['resource'])
            row['git_push_reconciliation']={'effect_id':eff[0]['id'],'source':recon['readback_source'],'receipt':rc,
                'resource_sha256':resolved['sha256'],'resource_commit':json.loads(resolved['content'])['commit_sha'],
                'report_path':recon['report_path'],'reconciliation_report_count':len(list(lab.root.rglob('reconciliation-report.json')))}
            assert recon['readback_source']=='verified_workflow_receipt' and rc['effect_id']==eff[0]['id']
            assert rc['generation']==resolved['generation']==issued['git_push_receipt']['generation']
            assert resolved['sha256']==rc['sha256']==digest(resolved['content'])==issued['git_push_receipt']['sha256']
            assert row['git_push_reconciliation']['resource_commit']==received
            assert not reports_before and not row['git_push_reconciliation']['reconciliation_report_count'] and recon['report_path'] is None
        raw_commit=subprocess.check_output(['git','-C',str(remote),'cat-file','commit',received])
        received_hash=hashlib.sha1(f'commit {len(raw_commit)}\0'.encode()+raw_commit).hexdigest()
        row.update(receiver_commit=received,receiver_parent=run_git(remote,'rev-parse',received+'^'),
                   raw_receiver_commit=raw_commit.decode(),tree=run_git(remote,'rev-parse',received+'^{tree}'),
                   receipt={k:receipt[k] for k in ('run_id','base_revision','worktree_root','release_result','timestamp')},
                   output_hashes={n:digest(v) for n,v in records.items()})
        row['checks']={'one_received_ref_update':len(row['receiver_updates'])==1 and row['receiver_updates'][0].split()[1]==received,
            'raw_commit_rehash_and_parent':received_hash==received and row['receiver_parent']==row['base'],
            'exact_receiver_sha':received==receipt['release_result']['commit_sha']==push['commit_sha'],
            'release_succeeded':receipt['release_result']['succeeded'] is True,
            'base_and_worktree_match':receipt['base_revision']==row['base'] and receipt['worktree_root']==row['worktree'],
            'one_granted_release_decision':[d['id'] for d in row['decisions'] if d['stage_id']==GATE and d['decision']=='granted']
                ==[row['approval']['request']['approval_id']],
            'approved_proposal_bytes':records['approved_proposal']==PROPOSAL,
            'receipt_timestamp_in_release':dt.datetime.fromisoformat(row['approval']['time'])
                <= dt.datetime.fromisoformat(receipt['timestamp']) <= dt.datetime.fromisoformat(row['finished']),
            'run_id_matches':receipt['run_id']==rid,
            'complete_stage':any(s['stage_id']==END and s['status']=='completed' for s in row['outcome']['stages']),
            'fixture_provider_final_outputs':all(row['provider_final_outputs'][n]==digest(body(v)) for n,v in FINAL.items()),
            'final_report_matches_provider':row['output_hashes']['run_report']==row['provider_final_outputs']['run_report'],
            'state_readback':row['output_hashes']['run_state']==row['provider_final_outputs']['run_state'] if mode=='api'
                else projection['run_id']==rid and projection['current_state']==END}
        assert all(row['checks'].values()),row['checks']
    finally:
        lab.stop()
        if not keep:
            lab.close()
            row.pop('fixture_root',None)

if __name__=='__main__':
    if '--peer' in sys.argv:
        provider()
    else:
        p=argparse.ArgumentParser(description=__doc__)
        p.add_argument('--binary',type=Path,required=True); p.add_argument('--out',type=Path,required=True)
        p.add_argument('--arm',choices=['files','api'],action='append'); p.add_argument('--keep-private',action='store_true')
        a=p.parse_args(); binary=a.binary.resolve()
        report={'scope':'Shipped manual release and finalizer with synthetic release inputs; independent of P070/P106 archive replay.',
                'binary_sha256':digest_file(binary),'workflow_sha256':digest_file(SOURCE),'scenario_sha256':digest_file(HERE),
                'receiver':'local bare Git post-receive; Connect is the existing local sandbox adapter','arms':{}}
        for mode in a.arm or ['files','api']:
            row=report['arms'][mode]={}
            try:
                run_arm(binary,mode,row,a.keep_private)
            except Exception as e:
                row['error']=f'{type(e).__name__}: {e}'
            write(a.out,report)
        if len(report['arms'])==2 and all('checks' in r for r in report['arms'].values()):
            f,n=report['arms']['files'],report['arms']['api']
            report['comparison']={'equal_base':f['base']==n['base'],'equal_receiver_parent':f['receiver_parent']==n['receiver_parent'],
                'equal_raw_commit_header':f['raw_receiver_commit'].split('\n\n',1)[0]==n['raw_receiver_commit'].split('\n\n',1)[0],
                'equal_target_tree':f['tree']==n['tree'],
                'equal_reports':f['output_hashes']['run_report']==n['output_hashes']['run_report'],
                'equal_provider_final_outputs':f['provider_final_outputs']==n['provider_final_outputs'],
                'equal_target_sha':f['receiver_commit']==n['receiver_commit'],
                'target_sha_basis':'Each native git commit includes its unique run ID in the commit message.'}
            failures=[k for k,v in report['comparison'].items() if k.startswith('equal_') and k!='equal_target_sha' and not v]
            if failures:
                report['comparison_error']=failures
            write(a.out,report)
        sys.exit('comparison_error' in report or any('error' in r for r in report['arms'].values()))
