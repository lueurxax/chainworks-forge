"""Checksummed archive inputs and paired native replay, isolated from the installed daemon."""
import argparse
import collections
import http.client
import json
import time
import uuid
import zipfile
from pathlib import Path

import yaml
from common import HERE, REPO, Lab, digest_file, frozen_mode, generic_catalog, outcome, resources, sha, version, wait_for, write
from p117_evidence import rollout_fixture

CASES = ('p070-r14', 'p070-r4', 'p106-r5', 'p106-r4')
INPUTS = {'idea_brief': 'idea.md', 'proposal_current': 'proposal.md', 'proposal_review_summary': 'summary.json',
          'score_lift_backlog': 'score-lift-backlog.json', 'proposal_fact_digest': 'fact-digest.json',
          'review_corpus_bundle_v2': 'review-corpus-bundle.v2.json'}
OUTPUTS = {'proposal_current': 'proposal_current', 'proposal_revision_summary': 'proposal_revision_summary.json',
           'proposal_feedback_coverage': 'proposal_feedback_coverage.json'}


def pack(lab, directory, retained=None):
    source = directory / 'forge-refinement-replay-2026-12-07.zip'
    acceptance = directory / 'forge-acceptance-replay.zip'
    info = {}
    with zipfile.ZipFile(source) as raw, zipfile.ZipFile(acceptance) as edits:
        info['archives'] = []
        for path, z in ((source, raw), (acceptance, edits)):
            entries = [line.split('  ',1) for line in z.read('SHA256SUMS').decode().splitlines()]
            for digest, member in entries:
                if sha(z.read(member)) != digest:
                    raise RuntimeError(f'archive mismatch: {member}')
            info['archives'].append({'file': path.name, 'sha256': digest_file(path), 'verified_entries': len(entries)})
        for case in CASES:
            node = f'corpus/{case}'
            meta = json.loads(raw.read(node + '/case.json'))
            orig = {name: lab.put(raw.read(f'{node}/inputs/{file}')) for name, file in INPUTS.items()}
            assert orig['proposal_current'] == meta['proposal_pre_edit_sha256']
            stem = f'inputs/previous/trials/{case}/repair'
            cand = {key: lab.put(edits.read(f'{stem}/{name}')) for key,name in OUTPUTS.items()}
            reviews = {'proposal_review_' + Path(n).stem.replace('-', '_'): lab.put(raw.read(n)) for n in raw.namelist()
                       if n.startswith(node + '/selected/') and n.endswith('.json')}
            info[case] = {'historical_run_id': meta['run_id'], 'historical_review_pass_id': meta['review_pass_id'],
                'historical_stage_execution_id': meta['stage_execution_id'], 'historical_agent_execution_id': meta['agent_execution_id'],
                'source_prefix': node, 'response_prefix': stem, 'inputs': orig, 'outputs': cand, 'reviews': reviews,
                'historical_run_state': lab.put(raw.read(f'{node}/inputs/run-state.json'))}
            if case=='p070-r14':
                info[case]['verified_outputs']={key:lab.put(edits.read(f'trials/p070-r14/verified_status/{name}'))
                                                for key,name in OUTPUTS.items()}
            if retained:
                # Previously captured, source-run-specific final scope plan, outside both ZIPs.
                prior=retained / case / 'retained-reviewer_scope_plan'
                if not prior.is_file():
                    prior=retained/(case.split('-')[0]+'.json')
                expected=('97b771fc893bbdfa9e5f69d1c43f823f36ac3b5270dfc0568ebf439538078b75' if case.startswith('p070')
                          else '85eb9f2180f25b54102137bf38aae73bcd5064e4354a73c8e1bcdd2060c65fc2')
                if sha(prior.read_bytes())!=expected: raise ValueError(f'retained scope plan does not match {case}')
                info[case]['retained_reviewer_scope_plan']=lab.put(prior.read_bytes())
    return info


def get_body(lab, digest):
    return (lab.root / 'payloads' / digest).read_bytes()

def select_fast_p070_r4(lab, archive_dir, source):
    case=source['p070-r4']
    prefix='trials/p070-r4/fast'
    with zipfile.ZipFile(archive_dir/'forge-acceptance-replay.zip') as archive:
        fast={key:lab.put(archive.read(f'{prefix}/{member}')) for key,member in OUTPUTS.items()}
    needed={item['id'] for item in json.loads(get_body(lab,case['inputs']['score_lift_backlog']))['items']}
    def assessed(outputs):
        body=json.loads(get_body(lab,outputs['proposal_feedback_coverage']))
        categories={k:body[k] for k in ('backlog_items_addressed','backlog_items_unresolved','backlog_items_deferred','backlog_items_disputed')}
        ids={item for values in categories.values() for item in values}
        return {'required':sorted(needed),'missing':sorted(needed-ids),'unexpected':sorted(ids-needed),
                'structured':categories,'unique_covered':len(needed&ids)}
    original=assessed(case['outputs'])
    replacement=assessed(fast)
    if original['missing']!=['P070-OBSROLL-R4-003'] or replacement['missing'] or replacement['unexpected'] or replacement['unique_covered']!=9:
        raise ValueError('archived structured coverage differs from the selected 8/9 and 9/9 sources')
    case['original_repair_response']={'prefix':case['response_prefix'],'outputs':case['outputs'],'coverage':original}
    case.update(response_prefix=prefix,outputs=fast,coverage=replacement)


def args_for(lab, receipt, outputs):
    return {'run_id': receipt['run_id'], 'stage_execution_id': receipt['stage_execution_id'],
            'agent_execution_id': receipt['agent_execution_id'], 'expected_generation': receipt['expected_generation'],
            'idempotency_key': 'fixture-' + receipt['agent_execution_id'],
            'outputs': {k: get_body(lab, v).decode() for k,v in outputs.items()}}


def safe_call(client, method, args):
    try:
        return {'result': client.call(method, args)}
    except RuntimeError as err:
        return {'error': str(err)[:700]}


def discard_reply(client, name, args):
    conn=http.client.HTTPConnection('127.0.0.1',client.port,timeout=15)
    try:
        packet={'jsonrpc':'2.0','id':1,'method':'tools/call','params':{'name':name,'arguments':args}}
        conn.request('POST','/mcp',json.dumps(packet),{'Authorization':'Bearer '+client.token,
                     'Content-Type':'application/json','Accept':'application/json, text/event-stream','Mcp-Session-Id':client.session})
        res=conn.getresponse()
        return {'http_status':res.status,'reply_bytes_consumed':0}
    finally:
        conn.close()


def read_latest(lab, rid, names):
    results = {}
    for key in names:
        try:
            item = version(lab.client, rid, 'latest', key)
            results[key] = {k: item.get(k) for k in ('generation','name','sha256','agent_execution_id','stage_execution_id')}
            results[key]['exact_bytes'] = sha(item['content'].encode()) == item['sha256']
        except (RuntimeError, KeyError) as err:
            results[key] = {'error': str(err)[:300]}
    return results


def scoped(lab, data, case, mode, scenario, previous=None):
    orig, cand = data['inputs'], data['outputs']
    if previous:
        # Preserve the selected case's actual reviewed text under a separate input.
        # The older archived triplet is a controlled complete prior publication.
        orig={**orig,'archived_input_proposal':orig['proposal_current'],**previous}
    ids = list(orig)
    witness = 'accepted_archive_receipt'
    paths = {k: ('.md' if k in ('proposal_current','idea_brief',witness) else '.json') for k in {witness,*ids,*cand}}
    cat = json.loads(generic_catalog(paths, profiles={'alpha':'fixture','writer':'codex_writer_high'}, matrix_path=lab.matrix))
    own = yaml.safe_load((REPO/'examples/agents/agents.yaml').read_text())
    cat['contracts']['proposal_feedback_coverage_v1'] = own['contracts']['proposal_feedback_coverage_v1']
    def step(agent, task, inputs, outputs, to, when):
        return {'label': task, 'owner': agent, 'run': {'sequence': [{'agent': agent,'task':task,'inputs':inputs,'outputs':outputs}]},
                'transitions': [{'to':to,'when':when}]}
    states = {'seed': step('alpha','load_frozen_archive', [], ids, 'author', "exists('proposal_current')"),
              'author': step('writer','refine_archived_proposal',ids,list(cand),'approve',"exists('proposal_feedback_coverage')"),
              'approve': {'type':'manual_gate','label':'Accept archive candidate','owner':'alpha','approval':'required',
                          'transitions':[{'to':'observe','when':'approval.granted == true'}]},
              'observe': step('alpha','consume_approved_archive',list(cand),[witness],'done',f"exists('{witness}')"),
              'done': {'type':'end','label':'Archive observation complete','owner':'alpha'}}
    wf = frozen_mode({'schema_version':1,'workflow':{'id':'p117_archive_continuation','name':'Archive continuation'},
                      'initial_state':'seed','states':states}, mode)
    author = {'outputs':cand,'submit':True,'repeat':True}
    if scenario == 'reject':
        author['first_outputs'] = {**cand,'proposal_feedback_coverage':lab.put(b'{"source_review_pass_id":"wrong-pass","items":[]}\n')}
    if scenario == 'crash':
        author['crash_after_stage'] = True
    witness_sha = lab.put(('Approved candidate '+cand['proposal_current']+'\n').encode())
    spec = {'mode':mode,'stages':{'seed':{'outputs':orig},'author':author,'observe':{'outputs':{witness:witness_sha}}}}
    label = '-'.join([case,mode,scenario])
    response, ws = lab.spawn(label, wf, json.dumps(cat), spec,get_body(lab,orig['idea_brief']).decode())
    return label, response, ws, witness_sha


def canonical(lab, data, case, mode):
    workflow = frozen_mode(yaml.safe_load((REPO/'examples/workflows/full-mvp-live.yaml').read_text()),mode)
    orig, cand = data['inputs'], data['outputs']
    brief = lab.put(b'Archived idea submitted to the isolated replay.\n')
    draft_receipt = lab.put(('Initial archived draft SHA-256 '+orig['proposal_current']+'\n').encode())
    spec = {'mode':mode, 'stages': {
        'state_1_idea_received': {'declared_only':True,'outputs': {'idea_brief':orig['idea_brief'],'orchestrator_summary':brief,
                                   'run_state':data['historical_run_state']}},
        'state_2_proposal_drafted': {'declared_only':True,'submit':True,'outputs': {'proposal_current':orig['proposal_current'],
                                      'proposal_revision_summary':draft_receipt}},
        'state_4_proposal_reviewed': {'first_review_only':True,'declared_only':True,'submit':True,'outputs': {**orig,**data['reviews'],
                                      **({'reviewer_scope_plan':data['retained_reviewer_scope_plan']} if data.get('retained_reviewer_scope_plan') else {}),
                                      'orchestrator_summary':orig['proposal_review_summary'], 'run_state':data['historical_run_state']}},
        'state_5_proposal_refined': {'declared_only':True,'submit':True,'first_outputs':cand,'outputs':data.get('verified_outputs',cand)}}}
    label = 'full-'+case+'-'+mode
    if data.get('workspace_evidence'):
        spec['workspace_evidence']=data['workspace_evidence']
    result, ws = lab.spawn(label,workflow,(REPO/'examples/agents/agents.yaml').read_text(),spec,
                           get_body(lab,orig['idea_brief']).decode(),delivery=True)
    return label, result, ws, None


def state_of(lab, rid):
    current = lab.client.call('runs.get',{'run_id':rid})
    return (current['status'], current['current_state'])


def approvals(lab, rid):
    rows = lab.client.call('approvals.list', {})
    return [r for r in rows if r.get('run_id')==rid]

def run_files(lab, rid, label):
    workspace = lab.root/'workspaces'/label
    root = workspace/'.chainworks'/'runs'/rid
    return [{'path': str(p.relative_to(workspace)), 'size_bytes': p.stat().st_size, 'sha256': digest_file(p)}
            for p in sorted(root.rglob('*')) if p.is_file()]

def file_reader(lab,rid,checkpoint):
    bodies={}
    for name,file in checkpoint['written_file_readback'].items():
        path=lab.root/file['path']
        bodies[name]={'path':file['path'],'sha256':digest_file(path) if path.is_file() else None}
    artifacts=resources(lab.client,f'chainworks://runs/{rid}/artifacts')
    return {'canonical_files':bodies,
            'public_registrations':[{k:item.get(k) for k in ('id','name','stage_id','source_agent_execution_id','checksum_sha256')}
                                    for item in artifacts if item.get('name') in OUTPUTS],
            'author_registrations':lab.read("""SELECT id,name,agent_execution_id FROM artifacts
                    WHERE run_id=? AND stage_id='author' ORDER BY name,id""",(rid,))}

def summary(lab, rid, label, mode):
    public = outcome(lab,rid)
    public['frozen_transport'] = lab.check_transport(rid, mode)
    public['validation_failures']=lab.read('''SELECT v.agent_execution_id,v.stage_execution_id,s.attempt_number,
        v.failure_class,v.failure_summary FROM validation_failure_records v JOIN stage_executions s ON s.id=v.stage_execution_id
        WHERE v.run_id=? ORDER BY v.timestamp''',(rid,))
    if public['validation_failures']:
        public['failed_attempt_outputs']=lab.read('''SELECT v.agent_execution_id,s.attempt_number,
            j.value->>'$.output_name' AS name,j.value->>'$.status' AS validation,j.value->>'$.validation_error' AS reason
            FROM validation_failure_records v JOIN stage_executions s ON s.id=v.stage_execution_id
            JOIN json_each(v.record_json,'$.output_results') j WHERE v.run_id=? ORDER BY v.timestamp,name''',(rid,))
        public['failed_attempt_discovery']=lab.read('''SELECT v.agent_execution_id,s.attempt_number,
            j.value->>'$.output_name' AS name,j.value->>'$.status' AS status,j.value->>'$.reason' AS reason
            FROM validation_failure_records v JOIN stage_executions s ON s.id=v.stage_execution_id
            JOIN agent_execution_discovery_diagnostics d ON d.agent_execution_id=v.agent_execution_id
            JOIN json_each(d.discovery_diagnostics_json,'$.decisions') j WHERE v.run_id=? ORDER BY v.timestamp,name''',(rid,))
    reports = lab.client.call('reports.get',{'run_id':rid})
    public['agents'] = []
    for r in reports.get('reports',[]):
        if r.get('failed_stage_evidence'):
            public.setdefault('failures', []).append(r['failed_stage_evidence'].get('failure_summary'))
        for a in r.get('agent_executions') or []:
            public['agents'].append({k:a.get(k) for k in ('agent_id','backend_profile_id','provider','status','stage_execution_id')})
    public['peer'] = [{k:v for k,v in e.items() if k not in ('stage_receipt','mono','pid','prompt_sha256','label')}
                      for e in lab.log_events() if e.get('label')==label]
    public['effects_count'] = len(lab.client.call('effects.list',{'run_id':rid}).get('effects',[]))
    names = [*INPUTS,*OUTPUTS,'accepted_archive_receipt']
    if mode=='api':
        public['records'] = read_latest(lab,rid,dict.fromkeys(names))
    else:
        items = resources(lab.client, f'chainworks://runs/{rid}/artifacts')
        paths=[i for i in lab.read('SELECT id,name,file_path,agent_execution_id FROM artifacts WHERE run_id=? ORDER BY created_at,id',(rid,)) if i['name'] in names]
        by_id={i['id']:i for i in paths}
        latest_paths={i['file_path']:i['id'] for i in paths}
        current_hash={}
        for i in paths:
            path=Path(i['file_path'])
            if latest_paths[i['file_path']]==i['id'] and path.is_relative_to(lab.root) and path.is_file():
                current_hash[i['id']]=digest_file(path)
        public['file_artifacts']=[{**{k:a.get(k) for k in ('id','name','checksum_sha256','source_agent_execution_id','stage_id')},
                                   'current_file_readback_sha256':current_hash.get(a['id']),
                                   'registered_file':str(Path(by_id[a['id']]['file_path']).relative_to(lab.root)),
                                   'native_source_execution':by_id[a['id']]['agent_execution_id']}
                                  for a in items if a.get('name') in names]
    public['run_file_inventory'] = run_files(lab,rid,label)
    public['run_files'] = [item['path'] for item in public['run_file_inventory']]
    return public


def run(opt):
    lab = Lab(opt.binary.resolve(), opt.matrix)
    print('private replay',lab.root,flush=True)
    arch = pack(lab,opt.archives,opt.retained)
    if opt.fast_p070_r4:
        select_fast_p070_r4(lab,opt.archives,arch)
    if opt.p106_workspace_at_start:
        prior=json.loads((HERE.parent/'native/native-results.json').read_text())
        expected={name:value for name,value in prior['full_control_verified_retry']['attached_fixture_sha256'].items()
                  if not name.endswith('missing-operator-decision-fields.json')}
        if len(expected)!=2 or any(lab.put(rollout_fixture(name).read_bytes())!=value for name,value in expected.items()):
            raise ValueError('P106 workspace fixture digests differ')
        arch['p106-r5']['workspace_evidence']=expected
    res = {'binary_sha256':digest_file(lab.binary),'source':arch,'scenario':opt.scenario,'runs':{},'errors':[]}
    if opt.fast_p070_r4:
        res['response_variant']='additional corrected archive pair, trials/p070-r4/fast; original repair preserved'
    if opt.p106_workspace_retry:
        res['retry_variant']='P106 unchanged archived answer after attaching two referenced repository rollout fixtures'
    if opt.p106_workspace_at_start:
        res['workspace_at_start_variant']='P106 stock pair with both referenced authentic project fixtures in place before runs.start'
    labels = {}
    try:
        lab.start()
        for case in opt.cases:
            for mode in opt.modes:
                label = '-'.join([case,mode,opt.scenario]) if opt.scenario!='full' else 'full-'+case+'-'+mode
                try:
                    prior_case='p070-r4' if case.startswith('p070') else 'p106-r4'
                    prior=arch[prior_case]['outputs'] if opt.scenario=='reject' else None
                    label, response, ws, witness = (canonical(lab,arch[case],case,mode) if opt.scenario=='full' else
                                                    scoped(lab,arch[case],case,mode,opt.scenario,prior))
                    if not response.get('id'):
                        res['runs'][label] = {'preflight':{k:v for k,v in response.items() if k not in ('workflow_snapshot','agent_catalog_snapshot')}}
                        continue
                    rid = response['id']
                    labels[label] = (rid,mode,case)
                    res['runs'][label] = {'id':rid, 'expected_witness_sha256':witness,'route':[],'commands':{}}
                    if prior:
                        res['runs'][label]['seeded_previous_bundle']={'source_case':prior_case,'hashes':prior}
                except RuntimeError as err:
                    res['runs'][label] = {'preflight_error':str(err)}
                    for raw in (lab.root/'daemon.log').read_text(errors='replace').splitlines()[-12:]:
                        if 'internal dispatch error' in raw:
                            import re
                            msg=re.sub(r'\x1b\[[0-9;]*m','',raw).split('error=',1)[-1].split('request_id=',1)[0]
                            res['runs'][label]['daemon_error']=msg[:1200].replace(str(lab.root),'$PRIVATE')
        until = time.monotonic()+opt.timeout
        done = set()
        while time.monotonic()<until and len(done)<len(labels):
            for label,(rid,mode,case) in labels.items():
                if label in done:
                    continue
                row = res['runs'][label]
                status,state=state_of(lab,rid)
                if not row['route'] or row['route'][-1]!=[state,status]:
                    row['route'].append([state,status]); print(label,state,status,flush=True)
                if opt.scenario=='full' and (state in ('state_5a_proposal_decomposition_reviewed','state_6_implementation_approval')
                    or (state=='state_4_proposal_reviewed' and any(s[0]=='state_5_proposal_refined' for s in row['route']))):
                    done.add(label); continue
                if opt.scenario=='crash' and 'crash' not in row:
                    kind='submit' if mode=='api' else 'file_checkpoint'
                    receipt=next((e for e in lab.log_events() if e.get('label')==label and e['type']==kind and e['stage']=='author'),None)
                    if receipt:
                        prior = read_latest(lab,rid,OUTPUTS) if mode=='api' else file_reader(lab,rid,receipt)
                        oldpid=lab.process.pid
                        row['files_before_staging_kill']=run_files(lab,rid,label)
                        lab.stop(crash=True)
                        waitstatus=lab.process.returncode
                        (lab.root/('correct-'+label)).touch()
                        lab.start()
                        row['files_after_staging_restart']=run_files(lab,rid,label)
                        row['crash']={'old_pid':oldpid,'new_pid':lab.process.pid,'exit':waitstatus,'point':kind,
                                     'original_author_execution':receipt['agent_execution_id'],'before_public':prior}
                        if mode=='api':
                            req=args_for(lab,receipt,arch[case]['outputs'])
                            row['crash'].update(staged_receipt=receipt['stage_receipt'],after_public=read_latest(lab,rid,OUTPUTS),
                                                redelivery=safe_call(lab.client,'workflow_outputs.submit',req))
                        else:
                            row['crash']['after_public']=file_reader(lab,rid,receipt)
                if status=='blocked':
                    full_retry= (opt.scenario=='full' and state=='state_5_proposal_refined' and
                                 (case=='p070-r14' or (opt.p106_workspace_retry and case=='p106-r5')))
                    if ((state=='author' and opt.scenario in ('reject','crash')) or full_retry) and 'retry' not in row['commands']:
                        snap=outcome(lab,rid)
                        stage=next(s for s in reversed(snap['stages']) if s['stage_id']==state)
                        row['files_before_retry']=run_files(lab,rid,label)
                        if mode=='api':
                            row['before_retry_public']=read_latest(lab,rid,OUTPUTS)
                            if row.get('seeded_previous_bundle'):
                                old=row['before_retry_public']
                                row['complete_prior_bundle_visible']=all(old[n].get('sha256')==v and old[n]['exact_bytes']
                                      for n,v in row['seeded_previous_bundle']['hashes'].items()) and len({old[n].get('generation') for n in OUTPUTS})==1
                        row['before_retry_stage']=stage
                        row['author_invocations_before_operator_retry']=[e['agent_execution_id'] for e in lab.log_events()
                                if e.get('label')==label and e['type']=='begin' and e['stage']=='author']
                        if full_retry:
                            prev=json.loads((HERE.parent/'native/native-results.json').read_text())
                            expected=prev['full_control_verified_retry']['attached_fixture_sha256']
                            if case=='p106-r5':
                                expected={name:value for name,value in expected.items() if not name.endswith('missing-operator-decision-fields.json')}
                                assert len(expected)==2
                            for path, digest in expected.items():
                                canonical_data=rollout_fixture(path).read_bytes()
                                if sha(canonical_data)!=digest: raise ValueError(f'rollout source changed: {path}')
                                target=lab.root/'workspaces'/label/path
                                target.parent.mkdir(parents=True,exist_ok=True)
                                target.write_bytes(canonical_data)
                            row['retry_repository_evidence_sha256']=expected
                        (lab.root/('correct-'+label)).touch()
                        req={'stage_execution_id':stage['id'],'caller_request_id':str(uuid.uuid4())}
                        ans=safe_call(lab.client,'stages.retry',req)
                        row['commands']['retry']={'request':req,'reply':ans,'redelivery':safe_call(lab.client,'stages.retry',req)}
                        if ans.get('error'):
                            done.add(label)
                    elif 'retry' in row['commands'] and row['route'][-1]==[state,'blocked']:
                        if any(s['stage_id']==state and s['attempt_number']>=2 and s['status'] in ('failed','blocked') for s in outcome(lab,rid)['stages']):
                            done.add(label)
                    else:
                        done.add(label)
                elif status in ('completed','failed','cancelled'):
                    done.add(label)
                elif status=='waiting_approval' and 'approve' not in row['commands']:
                    waiting=approvals(lab,rid)
                    if not waiting:
                        continue
                    req={'approval_id':waiting[0]['subject_id'],'resolution':'approve','caller_request_id':str(uuid.uuid4())}
                    if opt.scenario in ('crash','approval-crash'):
                        lost=discard_reply(lab.client,'approvals.resolve',req)
                        journal=lab.read('SELECT id,result_status FROM command_journal WHERE request_id=?',(req['caller_request_id'],))
                        old=lab.process.pid
                        row['files_before_lost_reply_kill']=run_files(lab,rid,label)
                        lab.stop(crash=True)
                        code=lab.process.returncode
                        lab.start()
                        row['files_after_lost_reply_restart']=run_files(lab,rid,label)
                        row['commands']['approve']={'request':req,'lost_reply':lost,'journal_before_kill':journal,
                                'old_pid':old,'new_pid':lab.process.pid,'exit':code,
                                'redelivery':safe_call(lab.client,'approvals.resolve',req)}
                    else:
                        row['commands']['approve']={'request':req,'reply':safe_call(lab.client,'approvals.resolve',req),
                                                    'redelivery':safe_call(lab.client,'approvals.resolve',req)}
                write(opt.out,res)
            if len(done)<len(labels): time.sleep(.5)
        for label,(rid,mode,case) in labels.items():
            row=res['runs'][label]
            row['final']=summary(lab,rid,label,mode)
            for name,cmd in row['commands'].items():
                request=cmd['request']
                cmd['journal_rows']=lab.read('SELECT id,command_type,result_status,run_id FROM command_journal WHERE request_id=?',
                                             (request['caller_request_id'],))
                if name=='approve':
                    cmd['decisions']=lab.read('SELECT decision,run_id,stage_id FROM approvals WHERE id=?',(request['approval_id'],))
                if name=='retry':
                    cmd['attempts']=lab.read('SELECT stage_id,attempt_number,status FROM stage_executions WHERE run_id=? AND stage_id=(SELECT stage_id FROM stage_executions WHERE id=?) ORDER BY attempt_number',
                                             (rid,request['stage_execution_id']))
            row['observation_deadline_reached']=label not in done
            if opt.scenario=='crash' and mode=='files' and 'crash' in row:
                marker=next(e for e in lab.log_events() if e.get('label')==label and e['type']=='file_checkpoint')
                starts=[e['agent_execution_id'] for e in lab.log_events() if e.get('label')==label and e['type']=='begin' and e['stage']=='author']
                row['file_recovery_checks']={'writer_acp_invocations':starts,'after_recovery':file_reader(lab,rid,marker),
                    'provider_invoked_again':len(starts)>1,'all_three_visible_before_settlement':all(
                        row['crash']['before_public']['canonical_files'][n]['sha256']==v for n,v in arch[case]['outputs'].items()),
                    'unregistered_at_pre_return_cut':not row['crash']['before_public']['author_registrations']}
            if opt.scenario=='crash' and mode=='api' and 'crash' in row and not row['observation_deadline_reached']:
                rec=next((e for e in reversed(lab.log_events()) if e['type']=='submit' and e.get('label')==label and e['stage']=='author'),None)
                if rec:
                    req=args_for(lab,rec,arch[case]['outputs'])
                    before=read_latest(lab,rid,OUTPUTS)
                    old=lab.process.pid
                    row['files_before_accepted_kill']=run_files(lab,rid,label)
                    lab.stop(crash=True)
                    rc=lab.process.returncode
                    lab.start()
                    row['files_after_accepted_restart']=run_files(lab,rid,label)
                    row['after_commit_restart']={'old_pid':old,'new_pid':lab.process.pid,'exit':rc,'before':before,
                       'redelivery':safe_call(lab.client,'workflow_outputs.submit',req),'after':read_latest(lab,rid,OUTPUTS),
                       'run_status':state_of(lab,rid),'generations':lab.read('SELECT generation,agent_execution_id,idempotency_key FROM workflow_output_generations WHERE run_id=? ORDER BY generation',(rid,))}
                    initial=row['crash']['staged_receipt']['agent_execution_id']
                    public=row['after_commit_restart']['after']
                    writer_starts=[e['agent_execution_id'] for e in lab.log_events() if e.get('label')==label and e['type']=='begin' and e['stage']=='author']
                    owners={public[n].get('agent_execution_id') for n in OUTPUTS}
                    restored_owner=next(iter(owners)) if len(owners)==1 else None
                    restore_rows=[g for g in row['after_commit_restart']['generations'] if g.get('agent_execution_id')==restored_owner]
                    row['durable_recovery_checks']={'pre_crash_execution':initial,'writer_acp_invocations':writer_starts,
                       'one_provider_invocation':writer_starts==[initial],
                       'settling_execution':restored_owner,'durable_restore_key':restore_rows[0]['idempotency_key'] if len(restore_rows)==1 else None,
                       'restore_key_binds_original_and_settling_execution':len(restore_rows)==1 and
                             restore_rows[0]['idempotency_key']==f'restore:{initial}:{restored_owner}',
                       'all_three_bytes_match':all(public.get(name,{}).get('sha256')==digest and public[name]['exact_bytes'] for name,digest in arch[case]['outputs'].items()),
                       'one_author_generation':len({public[n].get('generation') for n in OUTPUTS})==1,
                       'unchanged_after_redelivery':before==public}
        write(opt.out,res)
    finally:
        lab.stop()
    return res


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--binary',type=Path,required=True)
    p.add_argument('--archives',type=Path,required=True)
    p.add_argument('--out',type=Path,required=True)
    p.add_argument('--cases',nargs='+',default=list(CASES),choices=CASES)
    p.add_argument('--modes',nargs='+',default=['files','api'],choices=['files','api'])
    p.add_argument('--scenario',choices=['full','clean','reject','crash','approval-crash'],default='clean')
    p.add_argument('--matrix',type=Path)
    p.add_argument('--retained',type=Path,default=HERE/'retained-scopes',help='Directory holding the two source-run-specific scope plans verified by SHA-256')
    p.add_argument('--fast-p070-r4',action='store_true',help='Use the separately identified corrected historical 9/9 output')
    p.add_argument('--p106-workspace-retry',action='store_true',help='After P106 state 5 rejects missing project evidence, attach the two authentic fixtures and repeat the same output through stages.retry')
    p.add_argument('--p106-workspace-at-start',action='store_true',help='Seed the two authentic P106 project fixtures before the first run command')
    p.add_argument('--timeout',type=int,default=200)
    args=p.parse_args()
    if args.fast_p070_r4 and (args.scenario!='clean' or args.cases!=['p070-r4']): raise SystemExit('the fast supplement is a separate P070-R4 continuation')
    if args.p106_workspace_retry and (args.scenario!='full' or args.cases!=['p106-r5']): raise SystemExit('workspace retry is a separate P106-R5 stock pair')
    if args.p106_workspace_at_start and (args.scenario!='full' or args.cases!=['p106-r5'] or args.p106_workspace_retry): raise SystemExit('workspace-at-start is a separate P106-R5 stock pair')
    if args.out.exists(): raise SystemExit('result exists')
    if args.scenario in ('crash','approval-crash') and (len(args.modes)!=1 or len(args.cases)!=1): raise SystemExit('one run per private crash process')
    run(args)
