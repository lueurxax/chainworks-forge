"""Post-timing supplement using the original 8/9 repair and the archived 9/9 fast response."""
import argparse
from collections import Counter
import datetime
import json
from pathlib import Path
import uuid

from archive import OUTPUTS, approvals, file_reader, pack, read_latest, safe_call, scoped, select_fast_p070_r4, state_of, summary
from common import HERE, Lab, digest_file, sha, version, wait_for, write

CASE='p070-r4'


def coverage(content,required):
    data=json.loads(content)
    names=('backlog_items_addressed','backlog_items_unresolved','backlog_items_deferred','backlog_items_disputed')
    counts=Counter(item for category in names for item in data[category])
    return {'counts':dict(sorted(counts.items())),'all_required_exactly_once':counts==Counter(required),
            'deferred':data['backlog_items_deferred'],'covered':len(set(required)&set(counts))}


def generations(lab,rid):
    sql="""SELECT g.generation,g.agent_execution_id,g.idempotency_key,s.stage_id,s.attempt_number,
        v.name,v.sha256 FROM workflow_output_generations g JOIN workflow_output_versions v
        ON v.run_id=g.run_id AND v.generation=g.generation JOIN stage_executions s ON s.id=g.stage_execution_id
        WHERE g.run_id=? ORDER BY g.generation,v.name"""
    return lab.read(sql,(rid,))


def drafts(lab,rid):
    rows=lab.read("""SELECT sub.agent_execution_id,s.attempt_number,sub.expected_generation,sub.idempotency_key,
        sub.output_hashes_json FROM workflow_output_submissions sub JOIN stage_executions s ON s.id=sub.stage_execution_id
        WHERE sub.run_id=? AND s.stage_id='author' ORDER BY sub.created_at""",(rid,))
    for row in rows:
        row['hashes']=json.loads(row.pop('output_hashes_json'))
    return rows


def command(lab,name,args):
    first=safe_call(lab.client,name,args)
    second=safe_call(lab.client,name,args)
    journal=lab.read('SELECT id,result_status,command_type FROM command_journal WHERE request_id=?',(args['caller_request_id'],))
    return {'request_id':args['caller_request_id'],'first':first,'redelivery':second,'journal':journal}


def run(opt):
    lab=Lab(opt.binary.resolve())
    print('post-timing P070-R4 supplement',lab.root,flush=True)
    try:
        source=pack(lab,opt.archives,HERE/'retained-scopes')
        select_fast_p070_r4(lab,opt.archives,source)
        case=source[CASE]
        old=case['original_repair_response']['outputs']
        new=case['outputs']
        required=case['coverage']['required']
        bad={**new,'proposal_feedback_coverage':lab.put(b'{"source_review_pass_id":"wrong-pass","items":[]}\n')}
        raw={'binary_sha256':digest_file(lab.binary),'runner_sha256':digest_file(Path(__file__)),
             'started_utc':datetime.datetime.now(datetime.timezone.utc).isoformat(),
             'historical_run_id':case['historical_run_id'],'historical_review_pass_id':case['historical_review_pass_id'],
             'archives':source['archives'],'accepted_prior':{'prefix':case['original_repair_response']['prefix'],'hashes':old,
                    'coverage':coverage((lab.root/'payloads'/old['proposal_feedback_coverage']).read_bytes(),required)},
             'invalid_attempt':bad,'corrected':{'prefix':case['response_prefix'],'hashes':new,
                    'coverage':coverage((lab.root/'payloads'/new['proposal_feedback_coverage']).read_bytes(),required)},'arms':{}}
        assert raw['accepted_prior']['coverage']['covered']==8 and raw['corrected']['coverage']['all_required_exactly_once']
        lab.start()
        runs={}
        for mode in ('files','api'):
            label,response,_,_=scoped(lab,case,CASE,mode,'reject',old)
            runs[mode]=(label,response['id'])
        for mode,(label,rid) in runs.items():
            wait_for(lambda:state_of(lab,rid)==('blocked','author'),timeout=300,interval=.25,description='invalid author attempt')
            first=next(e for e in lab.log_events() if e.get('label')==label and e['type']=='finish' and e['stage']=='author')
            assert first['hashes']==bad
            row=raw['arms'][mode]={'run_id':rid,'frozen_transport':lab.check_transport(rid,mode)}
            row['before_retry']=read_latest(lab,rid,OUTPUTS) if mode=='api' else file_reader(lab,rid,first)
            row['drafts_before_retry']=drafts(lab,rid)
            row['generations_before_retry']=generations(lab,rid)
            if mode=='api':
                assert len(row['drafts_before_retry'])==1 and row['drafts_before_retry'][0]['hashes']==bad
                assert all(row['before_retry'][n]['sha256']==v and row['before_retry'][n]['exact_bytes'] for n,v in old.items())
            blocked=lab.read("SELECT id FROM stage_executions WHERE run_id=? AND stage_id='author' AND attempt_number=1",(rid,))[0]
            (lab.root/('correct-'+label)).touch()
            row['retry']=command(lab,'stages.retry',{'stage_execution_id':blocked['id'],'caller_request_id':str(uuid.uuid4())})
        for mode,(label,rid) in runs.items():
            row=raw['arms'][mode]
            def at_gate_or_failed():
                status,state=state_of(lab,rid)
                if status=='waiting_approval' and state=='approve': return 'gate'
                failed=lab.read("SELECT status FROM stage_executions WHERE run_id=? AND stage_id='author' AND attempt_number=2",(rid,))
                return 'blocked' if status=='blocked' and failed and failed[0]['status']=='failed' else None
            observed=wait_for(at_gate_or_failed,timeout=300,interval=.25,description='settled corrective response')
            if observed=='gate':
                waiting=wait_for(lambda:approvals(lab,rid),timeout=30,description='approval inbox')
                row['approval']=command(lab,'approvals.resolve',{'approval_id':waiting[0]['subject_id'],'resolution':'approve','caller_request_id':str(uuid.uuid4())})
                wait_for(lambda:state_of(lab,rid)==('completed','done'),timeout=180,interval=.25,description='terminal observer')
            final=summary(lab,rid,label,mode)
            row.update(final_status=final['status'],final_state=final['state'],effects_count=final['effects_count'],
                       validation_failures=final['validation_failures'],per_output_discovery=final.get('failed_attempt_discovery'),
                       run_file_inventory=final['run_file_inventory'],drafts_after_retry=drafts(lab,rid),
                       generations_after_retry=generations(lab,rid))
            if mode=='api':
                current=read_latest(lab,rid,OUTPUTS)
                seed_g={row['before_retry'][n]['generation'] for n in OUTPUTS}
                author_rows=[r for r in row['generations_after_retry'] if r['stage_id']=='author']
                assert len(seed_g)==1 and len(author_rows)==3 and {r['attempt_number'] for r in author_rows}=={2}
                old_gen=seed_g.pop()
                old_view={n:version(lab.client,rid,old_gen,n) for n in OUTPUTS}
                row['old_public_after_retry']={n:{'generation':v['generation'],'sha256':v['sha256'],'exact_bytes':sha(v['content'].encode())==old[n]} for n,v in old_view.items()}
                row['new_public']=current
                row['published_coverage']=coverage(version(lab.client,rid,'latest','proposal_feedback_coverage')['content'],required)
                assert all(r['exact_bytes'] for r in row['old_public_after_retry'].values())
                assert all(current[n]['sha256']==v and current[n]['exact_bytes'] for n,v in new.items())
                assert len({r['generation'] for r in author_rows})==1 and {r['name']:r['sha256'] for r in author_rows}==new
                assert row['published_coverage']['all_required_exactly_once'] and row['published_coverage']['deferred']==['P070-OBSROLL-R4-003']
                assert [draft['hashes'] for draft in row['drafts_after_retry']]==[bad,new]
            else:
                latest=next(e for e in reversed(lab.log_events()) if e.get('label')==label and e['type']=='finish' and e['stage']=='author')
                row['after_retry']=file_reader(lab,rid,latest)
            for entry in (row['retry'],row.get('approval')):
                if entry:
                    assert len(entry['journal'])==1 and entry['journal'][0]['result_status']=='completed'
                    assert all(entry[step]['result']['request_id']==entry['request_id'] for step in ('first','redelivery'))
            assert final['effects_count']==0
        raw['finished_utc']=datetime.datetime.now(datetime.timezone.utc).isoformat()
        write(opt.out,raw)
    except Exception as error:
        if 'raw' in locals():
            raw['incomplete_error']=repr(error)
            raw['stopped_utc']=datetime.datetime.now(datetime.timezone.utc).isoformat()
            write(opt.out.with_name(opt.out.stem+'-error.json'),raw)
        raise
    finally:
        lab.stop()


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',type=Path,required=True)
    parser.add_argument('--archives',type=Path,required=True)
    parser.add_argument('--out',type=Path,required=True)
    args=parser.parse_args()
    if args.out.exists(): raise SystemExit('result exists')
    run(args)
