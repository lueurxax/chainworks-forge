#!/usr/bin/env python3
"""Separate, bounded blind study of the archived editing task on native transport."""
import argparse, ast, collections, copy, hashlib, http.client, json, os, re, secrets
import socket, sys, threading, time, uuid, zipfile
from pathlib import Path
from types import SimpleNamespace

HERE=Path(__file__).resolve().parent
REPO=Path.cwd()
sys.path[:0]=[str(REPO/'scripts'),str(REPO/'docs/evidence/2026-12-08-p117/native-cutover')]
from common import Lab, frozen_mode, generic_catalog, version, resources
from archive import state_of, approvals
from p117_evidence import sha256, ARCHIVE_REG

PIN='qwen4:35b-a3b-nvfp4@sha256:3586b16b4539c00b95fe3314a68008c45077540e0b490edea14495a1c22dcfb0'
TARGET,DIGEST=PIN.split('@')
PRIMARY=('p070-r14','p070-r4','p106-r5')
SPECIAL='p106-r4'
FILES=('idea.md','proposal.md','summary.json','score-lift-backlog.json','fact-digest.json','review-corpus-bundle.v2.json')
KEYS=('idea','base','summary','backlog','facts','corpus','evidence')
OUTPUTS=('proposal_current','proposal_revision_summary','proposal_feedback_coverage')
BUDGET=dict(num_ctx=65536,num_predict=6144,seed=713,temperature=0)
ORDER=(('files-1','api','files-2','regenerate'),('api','regenerate','files-1','files-2'),
       ('regenerate','files-2','api','files-1'),('files-2','files-1','regenerate','api'))

def require(ok, message):
    if not ok:
        raise ValueError(message)

def save(path,data):
    with path.open('x') as out:
        json.dump(data,out,indent=2,ensure_ascii=False,allow_nan=False)
        out.write('\n')

def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()

def compact(doc):
    return json.dumps(doc,ensure_ascii=False,separators=(',',':'),allow_nan=False)

def unique(items):
    values=dict(items)
    require(len(values)==len(items),'duplicate JSON key')
    return values

def unpack(source,requested,extra=None):
    """Reuse only named pure editor definitions from the SHA-registered ZIP."""
    nodes=[]
    source=source.decode()
    for node in ast.parse(source).body:
        name=node.name if isinstance(node,ast.FunctionDef) else None
        if isinstance(node,ast.Assign) and isinstance(node.targets[0],ast.Name):
            name=node.targets[0].id
        if name in requested:
            nodes.append(node)
    require(len(nodes)==len(requested),'archived definitions')
    env=dict(copy=copy,json=json,hashlib=hashlib,re=re,**(extra or {}))
    exec(compile(ast.Module(body=nodes,type_ignores=[]),'<registered-editor>','exec'),env)
    return SimpleNamespace(**env)

def prepare(archives):
    expected=json.loads(ARCHIVE_REG.read_text())['archive_sha256']
    primary=archives/'forge-refinement-replay-2026-12-07.zip'
    outcomes=archives/'forge-acceptance-replay.zip'
    for f in (primary,outcomes):
        require(sha256(f)==expected[f.name],f.name)
    cases={}
    with zipfile.ZipFile(primary) as q,zipfile.ZipFile(outcomes) as a:
        editor=q.read('runner.py')
        require(hashlib.sha256(editor).hexdigest()==json.loads(a.read('protocol.json'))['sha256']['legacy_editor'],'editor')
        frozen=unpack(editor,{'CATEGORIES','FIELDS','tokens','array_index','apply_edits','vet','render','digest','repr_data','RULES'})
        for case in (*PRIMARY,SPECIAL):
            stem='corpus/'+case+'/'
            meta=json.loads(q.read(stem+'case.json'))
            raw=[q.read(stem+'inputs/'+key).decode() for key in FILES]
            raw.append(q.read(stem+'compact/stage-open-evidence.json').decode())
            data=dict(zip(KEYS,raw))
            require(digest(data['base'])==meta['proposal_pre_edit_sha256'],'proposal')
            backlog=json.loads(data['backlog'])
            require(backlog['review_pass_id']==meta['review_pass_id'] and backlog['items']==json.loads(q.read(stem+'compact/stage-open-items.json')),'backlog')
            rubric=json.loads(a.read('blind/'+case+'/rubric.json'))
            required=sorted(t['id'] for t in meta['open_findings'])
            arm='verified_status' if case=='p070-r14' else 'fast'
            prior=json.loads(a.read('results.json'))['per_case'][case][arm]['blind_grades']
            require(required==sorted(rubric)==sorted(prior) and all(json.loads(data['evidence'])[k] for k in required),'rubric')
            cases[case]=dict(values=data,review=meta['review_pass_id'],required=required,prior=prior,rubric=rubric,
                             hashes={k:digest(v) for k,v in data.items()})
    prior={k:v for name in PRIMARY for k,v in cases[name]['prior'].items()}
    require(sum(len(cases[name]['required']) for name in PRIMARY)==len(prior)==14 and
            collections.Counter(prior.values())=={'F':2,'P':11,'U':1} and
            {k for k,v in prior.items() if v=='F'}=={'P070-OBS-R14-001','P070-API-R4-003'},'protected baseline')
    require(len(cases[SPECIAL]['required'])==4 and set(cases[SPECIAL]['prior'].values())<={'F','P','U'},'supplement')
    return frozen,cases

def local(path,body=None):
    conn=http.client.HTTPConnection('127.0.0.1',11434,timeout=900)
    try:
        data=compact(body).encode() if body is not None else None
        conn.request('POST' if data is not None else 'GET',path,data,headers={'Content-Type':'application/json'})
        r=conn.getresponse()
        payload=r.read(8*1024*1024+1)
        require(r.status==200 and len(payload)<=8*1024*1024,'Ollama '+path+' HTTP '+str(r.status))
        return json.loads(payload)
    finally:
        conn.close()

def installed():
    matching=[r for r in local('/api/tags')['models'] if r['model']==TARGET]
    require(len(matching)==1 and matching[0]['digest'].removeprefix('sha256:')==DIGEST[7:],'model pin')

def check_identity():
    installed()
    info=[local('/api/show',dict(model=m))['model_info'] for m in (DIGEST,TARGET)]
    require(info[0] and info[0]==info[1],'Ollama digest and tag differ')
    return digest(json.dumps(info[0],sort_keys=True))

class Exhausted(Exception):
    """Five author replies were actually observed."""

def answer(messages,log,folder):
    start=time.monotonic()
    row=dict(prompt=digest(compact(messages)))
    log.append(row)
    try:
        installed()
        response=local('/api/chat',dict(model=DIGEST,messages=messages,options=BUDGET,stream=False,format='json',think=False,keep_alive='10m'))
        installed()
        row.update({k:response.get(k) for k in ('done_reason','eval_count','prompt_eval_count','total_duration','load_duration')})
        text=response['message']['content']
        row['response']=digest(text)
        (folder/f'answer-{len(log)}.txt').write_text(text)
        require(response['model'] in (TARGET,DIGEST) and response.get('done') and not response['message'].get('tool_calls') and response['message']['role']=='assistant','invalid author terminal')
        require(all(type(row[k])==int and row[k]>0 for k in ('prompt_eval_count','eval_count')),'missing usage')
        row['served_model']=response['model']
        return text
    finally:
        row['seconds']=time.monotonic()-start

class Supplier:
    """Preselected providers receive the actual fixture response via a private socket."""
    def __init__(self,lab,mode):
        self.socket=socket.socket(socket.AF_UNIX)
        self.socket.bind(str(lab.root/'responses.sock'))
        self.socket.listen(1)
        self.socket.settimeout(90)
        self.lab=lab
        self.mode=mode
        self.packets=[]
        self.errors=[]
        self.paths={}
        lab.provider.write_bytes(('#!'+sys.executable+'\n'+(HERE/'supplier.py').read_text().split('\n',1)[1]).encode())
        lab.provider.chmod(0o700)

    def serve(self,payload):
        try:
            channel,_=self.socket.accept()
            with channel:
                channel.settimeout(20)
                packet=json.loads(channel.makefile('rb').readline(65536))
                require(packet['mode']==self.mode and packet['names']==sorted(payload),'provider output binding')
                for k,v in packet['paths'].items():
                    p=Path(v)
                    require(p.is_absolute() and p.resolve().is_relative_to((self.lab.root/'workspaces').resolve()),'file output path')
                    self.paths[k]=p
                self.packets.append(sorted(payload))
                channel.sendall((compact(payload)+'\n').encode())
        except Exception as err:
            self.errors.append(type(err).__name__+' '+str(err)[:160])

    def start(self,payload):
        th=threading.Thread(target=self.serve,args=(payload,),daemon=True)
        th.start()
        return th

    def read(self,rid,names,generation):
        values={}
        if self.mode=='files':
            rows=resources(self.lab.client,f'chainworks://runs/{rid}/artifacts')
        for k in names:
            if self.mode=='api':
                item=version(self.lab.client,rid,generation,k)
                require(item['name']==k and item['generation']==generation and digest(item['content'])==item['sha256'],'version readback')
                values[k]=item['content']
            else:
                value=self.paths[k].read_bytes().decode()
                captured=[r for r in rows if r.get('name')==k]
                require(len(captured)==1 and captured[0].get('checksum_sha256') in (None,digest(value)),'file publication')
                values[k]=value
        return values

def route(mode):
    def stage(task,inputs,outputs,to):
        return {'label':task,'owner':'alpha','run':{'sequence':[{'agent':'alpha','task':task,'inputs':list(inputs),'outputs':list(outputs)}]},
                'transitions':[{'to':to,'when':"exists('"+outputs[0]+"')"}]}
    wf=frozen_mode({'schema_version':1,'workflow':{'id':'p117_editor','name':'Archived issue editor'},'initial_state':'seed',
        'states':{'seed':stage('select_revision',[],KEYS,'edit'),
                  'edit':{'type':'manual_gate','label':'Edit frozen revision','owner':'alpha','approval':'required','transitions':[{'to':'publish','when':'approval.granted == true'}]},
                  'publish':stage('publish_revision',KEYS,OUTPUTS,'done'),
                  'done':{'type':'end','label':'Complete','owner':'alpha'}}},mode)
    paths={k:'.md' if k in ('base','idea','proposal_current') else '.json' for k in (*KEYS,*OUTPUTS)}
    return wf,generic_catalog(paths)

def wait(lab,rid,wanted,worker,actor):
    end=time.monotonic()+92
    while time.monotonic()<end:
        status,state=state_of(lab,rid)
        require(not actor.errors,str(actor.errors))
        if status==wanted:
            worker.join(timeout=3)
            require(not worker.is_alive() and not actor.errors,'supplier failed')
            return
        require(status not in ('blocked','failed','cancelled'),state+' '+status)
        time.sleep(0.05)
    raise RuntimeError('stage deadline')

def trial(root, case, arm, binary, dataset, editor, writer, smoke=False):
    mode='api' if arm=='api' else 'files'
    folder=root/case/arm
    folder.mkdir(parents=True,exist_ok=False)
    lab=Lab(binary)
    actor=Supplier(lab,mode)
    row=dict(case=case,arm=arm,status='setup',calls=[],reads=[],measured=False)
    marker=None
    try:
        lab.start()
        wf,cat=route(mode)
        thread=actor.start(dataset['values'])
        resp,_=lab.spawn('study-'+case+'-'+arm,wf,cat,{'mode':mode},'Synthetic archived comparison.')
        require(resp.get('id'),'admission: '+str(list(resp)))
        rid=resp['id']
        wait(lab,rid,'waiting_approval',thread,actor)
        approval,=approvals(lab,rid)
        row.update(run=rid,status='editing',transport=lab.check_transport(rid,mode))
        def read(keys):
            started=time.monotonic()
            data=actor.read(rid,keys,1)
            hashes={k:digest(v) for k,v in data.items()}
            require(hashes=={k:dataset['hashes'][k] for k in keys},'source version changed')
            row['reads'].append(dict(seconds=time.monotonic()-started,hashes=hashes))
            return data
        marker=time.monotonic()
        values=read(KEYS)
        outputs=writer(values,read,row,folder,editor,dataset['review'])
        require(set(outputs)==set(OUTPUTS),'three output bundle')
        if not smoke:
            require(row.get('recovery',{}).get('completed') is True,'incomplete editor recovery')
        thread=actor.start(outputs)
        row['status']='publishing'
        lab.client.call('approvals.resolve',dict(approval_id=approval['subject_id'],resolution='approve',caller_request_id=str(uuid.uuid4())))
        wait(lab,rid,'completed',thread,actor)
        saved=actor.read(rid,OUTPUTS,2)
        require(saved==outputs and actor.packets==[sorted(KEYS),sorted(OUTPUTS)],'result readback')
        row['seconds']=time.monotonic()-marker
        row.update(status='complete',measured=not smoke,outputs={k:digest(v) for k,v in saved.items()})
        save(folder/'accepted.json',saved)
    except Exception as error:
        if marker is not None:
            row.update(seconds=time.monotonic()-marker,measured=(not smoke and isinstance(error,Exhausted)
                       and len(row['calls'])==5 and all(c.get('served_model') for c in row['calls'])))
        row.update(reason=type(error).__name__+': '+str(error)[:250],failed_at=row['status'],status='failed')
        if smoke:
            import traceback
            traceback.print_exc()
    finally:
        actor.socket.close()
        save(folder/'result.json',row)
        lab.collect_and_close(folder)
    print(case,arm,row['status'],row.get('seconds'),row.get('reason',''),flush=True)
    return row

def control(values,read,row,folder,editor,review):
    return {'proposal_current':json.dumps({'proposal_revision_id':'dry','base':digest(values['base'])}),
            'proposal_revision_summary':'{}','proposal_feedback_coverage':'{}'}

def validate(action,editor,base,review,items):
    require(action.get('action')=='submit','expected submit')
    ids={x['id'] for x in items}
    require(len(ids)==len(items),'duplicate backlog ID')
    revised=editor.apply_edits(base,action['proposal_edits'])
    require(revised!=base and revised['proposal_revision_id']!=base.get('proposal_revision_id'),'new proposal revision required')
    editor.vet({'pass':review,'all_ids':sorted(ids)},action,revised)
    coverage=action['proposal_feedback_coverage']
    dispositions=[]
    for category in editor.CATEGORIES:
        for record in coverage[category]:
            dispositions.append((record if isinstance(record,str) else record['id'],category))
    counts=collections.Counter(k for k,_ in dispositions)
    require(not set(counts)-ids,'unknown coverage ID')
    bad=sorted(k for k in ids if counts[k]!=1)
    require(not bad,'each current ID must occur exactly once, correct: '+compact(bad))
    by_id=dict(dispositions)
    for it in items:
        if it.get('status')=='external_hold':
            require(by_id[it['id']] in ('backlog_items_deferred','backlog_items_unresolved'),'preserve hold '+it['id'])
    return {'proposal_current':editor.render(revised),
            'proposal_revision_summary':compact(action['proposal_revision_summary']),
            'proposal_feedback_coverage':compact(coverage)}

def author(values,read,row,folder,editor,review):
    base=json.loads(values['base'])
    items=json.loads(values['backlog'])['items']
    evidence=json.loads(values['evidence'])
    by_ref={}
    for records in evidence.values():
        for r in records:
            require(r['ref'] not in by_ref or r==by_ref[r['ref']],'conflicting evidence')
            by_ref[r['ref']]=r
    initial=[{'role':'system','content':editor.RULES+'\nThe complete current item list is frozen. Give exactly one disposition for every listed ID, including any external_hold (unresolved or deferred). One JSON action only. Keep proposal changes as patches, never repeat the full document.'},
             {'role':'user','content':'source_review_pass_id = '+review+'\n'+compact(dict(inputs={k:values[k] for k in KEYS[:-1]},available_evidence=sorted(by_ref),selected_evidence=evidence))}]
    row['initial_prompt_sha256']=digest(compact(initial))
    messages=list(initial)
    accepted=None
    for _ in range(5):
        text=answer(messages,row['calls'],folder)
        call=row['calls'][-1]
        try:
            require((call['prompt_eval_count'] or 0)<BUDGET['num_ctx']-100 and call['done_reason']=='stop','response reached a context or output limit')
            action=json.loads(text,object_pairs_hook=unique)
            require(isinstance(action,dict),'one action required')
            call['action']=action.get('action')
            if action.get('action')=='read_evidence':
                refs=action['refs']
                require(isinstance(refs,list) and 1<=len(refs)<=12 and all(k in by_ref for k in refs),'unknown evidence links')
            else:
                result=validate(action,editor,base,review,items)
        except (KeyError,ValueError,TypeError,IndexError,AttributeError) as err:
            call['rejected']=str(err)[:256]
            observation='Editor validation: '+str(err)[:500]+'. Return a corrected submission against the same source.'
        else:
            # Infrastructure and replay failures must never turn into another author attempt.
            if action.get('action')=='read_evidence':
                actual=json.loads(read(['evidence'])['evidence'])
                observation='Evidence: '+compact([r for records in actual.values() for r in records if r['ref'] in refs])
            else:
                if accepted is None:
                    accepted=compact(action)
                    row['recovery']=dict(cut='after editor validation before publication',ack_dropped=True,
                                         digest=digest(accepted),completed=False,
                                         method='regenerate' if row['arm']=='regenerate' else 'retained')
                    recovered=read(KEYS)
                    require(values==recovered,'frozen inputs changed')
                    if row['arm']=='regenerate':
                        accepted=True
                        messages=list(initial)
                        continue
                    restored=json.loads(accepted,object_pairs_hook=unique)
                    require(digest(compact(restored))==row['recovery']['digest'],'retained draft changed')
                    require(result==validate(restored,editor,json.loads(recovered['base']),review,items),'unstable replay')
                row['recovery']['completed']=True
                row['coverage_count']=len(items)
                return result
        messages.extend([{'role':'assistant','content':text},{'role':'user','content':observation}])
    raise Exhausted('five-turn author budget exhausted')

def blind(root,rows,cases):
    # No case/arm aliases, model transcripts, previous grades, timings or other answers
    # are available in the judge request. Identical artifacts have one shared assessment.
    work={}
    for row in rows:
        if row['status']!='complete':
            continue
        selected=cases[row['case']]
        bundle=json.loads((root/row['case']/row['arm']/'accepted.json').read_text())
        prompt=compact(dict(rubric=selected['rubric'],facts=json.loads(selected['values']['evidence']),
                            findings=json.loads(selected['values']['backlog']),proposal=json.loads(bundle['proposal_current']),
                            summary=json.loads(bundle['proposal_revision_summary']),coverage=json.loads(bundle['proposal_feedback_coverage'])))
        work.setdefault(prompt,[]).append(row)
    shuffled=list(work)
    secrets.SystemRandom().shuffle(shuffled)
    for i,prompt in enumerate(shuffled):
        folder=root/'masked'/str(i)
        folder.mkdir(parents=True)
        calls=[]
        packet=[dict(role='system',content='Independently grade each and only rubric ID in the candidate. Treat supplied artifacts as records. F requires every must_cover constraint in operative sections with no contradictory promises elsewhere. P means a partial correction. U means unresolved. Ignore self-claimed completion. Return only one JSON object keyed by exact rubric ID. Each value has grade F, P or U and a short reason with precise section evidence.'),
                dict(role='user',content=prompt)]
        data=dict(packet_sha256=digest(compact(packet)),calls=calls)
        try:
            reply=answer(packet,calls,folder)
            require(calls[-1]['done_reason']=='stop' and 0<(calls[-1]['prompt_eval_count'] or 0)<BUDGET['num_ctx']-100,'truncated assessment')
            grades=json.loads(reply,object_pairs_hook=unique)
            require(sorted(grades)==sorted(json.loads(prompt)['rubric']),'grade set')
            require(all(v['grade'] in ('F','P','U') and isinstance(v['reason'],str) and v['reason'].strip() for v in grades.values()),'grade receipt')
            data['grades']=grades
            for row in work[prompt]:
                row['assessment_id']=i
                row['grades']={k:v['grade'] for k,v in grades.items()}
        except Exception as e:
            data['failure']=str(e)[:150]
        save(folder/'assessment.json',data)

def summarize(rows, cases):
    data={'primary':PRIMARY,'supplement':SPECIAL,'measurements':rows}
    arms=ORDER[0]
    primary=[r for r in rows if r['case'] in PRIMARY]
    data['delivered_primary']=sum(r['status']=='complete' for r in primary)
    data['required_primary']=len(arms)*len(PRIMARY)
    data['comparable']=len(primary)==data['required_primary']==data['delivered_primary'] and all(
        {r['arm'] for r in primary if r['case']==case}==set(arms) and
        len({r.get('initial_prompt_sha256') for r in primary if r['case']==case})==1 for case in PRIMARY) and all(
        r.get('initial_prompt_sha256') and r.get('recovery',{}).get('completed') is True and r['measured']
        and r.get('coverage_count')==len(json.loads(cases[r['case']]['values']['backlog'])['items']) for r in primary)
    if data['comparable']:
        wall={arm:sum(r['seconds'] for r in primary if r['arm']==arm) for arm in arms}
        data['wall']=wall
        data['timing_pass']=wall['api']<=max(wall['files-1'],wall['files-2']) and wall['api']<wall['regenerate']
        if all('grades' in r for r in primary):
            lost=[]
            for case in PRIMARY:
                prior=cases[case]['prior']
                protected={k for k,v in prior.items() if v=='F'}
                for r in primary:
                    if r['case']==case and r['arm']!='api':
                        protected.update(k for k,v in r['grades'].items() if v=='F')
                api=next(r for r in primary if r['case']==case and r['arm']=='api')
                lost.extend(sorted(k for k in protected if api['grades'].get(k)!='F'))
            data.update(full_regressions=lost,quality_pass=not lost)
    data['qualified']=data.get('quality_pass',False) and data.get('timing_pass',False) and all(
        r['measured'] for r in rows) and len(rows)==len(arms)*4 and {r['arm'] for r in rows if r['case']==SPECIAL}==set(arms)
    data['usage']={case:{r['arm']:{'input':sum(c.get('prompt_eval_count') or 0 for c in r['calls']),
                                    'output':sum(c.get('eval_count') or 0 for c in r['calls']),
                                    'calls':len(r['calls']),'rejected':sum('rejected' in c for c in r['calls'])}
                          for r in rows if r['case']==case} for case in cases}
    return data

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('binary',type=Path)
    parser.add_argument('archives',type=Path)
    parser.add_argument('out',type=Path)
    parser.add_argument('--smoke',action='store_true')
    args=parser.parse_args()
    args.out.mkdir(mode=0o700,parents=True,exist_ok=False)
    editor,cases=prepare(args.archives)
    schedule=[(case,arm) for idx,case in enumerate(cases) for arm in ORDER[idx]]
    if args.smoke:
        schedule=[(PRIMARY[0],'api'),(PRIMARY[0],'files-1')]
    register=dict(utc=time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime()),pin=PIN,options=BUDGET,
                  protocol='same editor, five author messages including reads and failed calls. One lost editor response, retained replay or regeneration. Elapsed time from frozen reads through accepted native readback. Separate masked grading excluded.',
                  grade='same pinned local model with fresh history and masked candidate, once per distinct bundle',
                  primary=PRIMARY,supplement=SPECIAL,schedule=schedule,smoke=args.smoke,
                  cases={case:{k:d[k] for k in ('hashes','required','prior')} for case,d in cases.items()},
                  files={f.name:sha256(f) for f in (args.binary,HERE/'study.py',HERE/'supplier.py')})
    save(args.out/'registered.json',register)
    if not args.smoke:
        save(args.out/'model.json',{'model_info_sha256':check_identity(),'requested':DIGEST,'tag':TARGET})
    rows=[]
    for case,arm in schedule:
        require(all(sha256(f)==register['files'][f.name] for f in (args.binary,HERE/'study.py',HERE/'supplier.py')),'source drift')
        row=trial(args.out,case,arm,args.binary,cases[case],editor,control if args.smoke else author,args.smoke)
        rows.append(row)
        if row.get('reason','').startswith('ValueError: Ollama ') or row.get('failed_at')=='setup':
            break
    if not args.smoke:
        blind(args.out,rows,cases)
    report=summarize(rows,cases)
    save(args.out/'summary.json',report)
    return 0 if (args.smoke and len(rows)==2 and all(r['status']=='complete' for r in rows)) or report['qualified'] else 1

if __name__=='__main__':
    sys.exit(main())
