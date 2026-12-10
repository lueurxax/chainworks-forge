"""Reconcile stock, rejection and crash readbacks without consulting the writable run directory."""
import argparse
from pathlib import Path

from archive import OUTPUTS
from common import read, write


def command_checks(commands):
    observed={}
    for kind, command in commands.items():
        request=command['request']['caller_request_id']
        replay=command.get('redelivery',{}).get('result',{})
        journal=command.get('journal_rows',[])
        observed[kind]={'request_id':request,'redelivery_acknowledged':replay.get('request_id')==request,
                        'journal_unique_completed':len(journal)==1 and journal[0]['result_status']=='completed'}
        if kind=='approve':
            decisions=command.get('decisions',[])
            observed[kind]['domain_decision']=decisions[0]['decision'] if len(decisions)==1 else None
        if kind=='retry':
            observed[kind]['attempts']=command.get('attempts',[])
    return observed


def inspect_case(name,row,source,scenario):
    if 'final' not in row:
        return {'name':name, 'preflight':row}
    snap=row['final']
    case=next(k for k in source if k!='archives' and k in name)
    mode=snap['frozen_transport']['effective']
    result={'name':name,'case':case,'run_id':row['id'],'historical_run':source[case]['historical_run_id'],
            'mode':mode,'snapshot_sha256':snap['frozen_transport']['workflow_snapshot_hash'],'state':snap['state'],
            'status':snap['status'],'deadline_reached':row['observation_deadline_reached'],'route':row['route'],
            'external_effects':snap['effects_count'],'commands':command_checks(row['commands']),
            'file_checkpoints':{'final':len(snap['run_file_inventory']),**{
                k:len(v) for k,v in row.items() if k.startswith('files_')}}}
    if scenario=='full':
        stages=[]
        for stage in snap['stages']:
            peers=[e for e in snap['peer'] if e.get('stage_execution_id')==stage['id'] and e['type']=='finish']
            stages.append({'stage':stage['stage_id'],'attempt':stage['attempt_number'],'status':stage['status'],
                           'failure_reason':stage['failure_reason'],
                           'returned':[{k:e[k] for k in ('task','agent_execution_id','hashes')} for e in peers]})
        result['stage_evidence']=stages
        authored=[s for s in snap['stages'] if s['stage_id']=='state_5_proposal_refined']
        candidate=source[case].get('verified_outputs',source[case]['outputs']) if len(authored)>1 else source[case]['outputs']
        result['refinement_attempt_status']=authored[-1]['status'] if authored else None
        result['refinement_candidate_readback']={}
        for key,digest in candidate.items():
            if mode=='versioned_api':
                record=snap['records'].get(key,{})
                current=record.get('sha256') if record.get('exact_bytes') else None
                owner=record.get('stage_execution_id')
            else:
                slots=[i for i in snap['file_artifacts'] if i['name']==key and i['stage_id']=='state_5_proposal_refined' and i.get('current_file_readback_sha256')]
                current=slots[0]['current_file_readback_sha256'] if len(slots)==1 else None
                owner=slots[0]['native_source_execution'] if len(slots)==1 else None
            result['refinement_candidate_readback'][key]={'archive_sha256':digest,'current_registered_sha256':current,
                       'exact_candidate':current==digest,'source_identity':owner}
    elif scenario=='reject':
        result['initial_failure']=row.get('before_retry_stage')
        result['native_validation_failures']=snap.get('validation_failures',[])
        result['native_per_output_validation']=snap.get('failed_attempt_outputs',[])
        result['native_per_output_discovery']=snap.get('failed_attempt_discovery',[])
        result['previous_bundle']=row.get('seeded_previous_bundle')
        result['prior_visible_unmodified']=row.get('complete_prior_bundle_visible')
        result['new_bundle_exact']=None
        if mode=='files':
            observed={Path(f['path']).stem:f['sha256'] for f in row.get('files_before_retry',[])
                      if Path(f['path']).stem in OUTPUTS}
            result['file_bytes_visible_before_retry']=observed
            result['prior_visible_unmodified']=observed==row['seeded_previous_bundle']['hashes']
            first=next((e for e in snap['peer'] if e['type']=='finish' and e['stage']=='author'),{})
            result['unchanged_files_on_retry']=[n for n,digest in source[case]['outputs'].items() if observed.get(n)==digest]
            result['all_first_attempt_bytes_remained_at_canonical_paths']=observed==first.get('hashes')
        if mode=='versioned_api':
            rec=snap['records']
            result['new_bundle_exact']=all(rec.get(n,{}).get('exact_bytes') and
                                           rec[n].get('sha256')==v for n,v in source[case]['outputs'].items())
            result['current_generations']={n:rec.get(n,{}).get('generation') for n in OUTPUTS}
    elif scenario in ('crash','approval-crash'):
        result['writer_recovery']=row.get('durable_recovery_checks',row.get('file_recovery_checks'))
        result['private_daemon_kills']=[(
            checkpoint,row[checkpoint].get('old_pid'),row[checkpoint].get('new_pid'),row[checkpoint].get('exit'))
            for checkpoint in ('crash','after_commit_restart') if checkpoint in row]
        if mode=='versioned_api' and 'crash' in row:
            result['staged_unpublished_after_restart']=all(
                row['crash'][when].get(n,{}).get('sha256')!=digest
                for n,digest in source[case]['outputs'].items() for when in ('before_public','after_public'))
        result['lost_approval_reply']=row['commands'].get('approve',{}).get('lost_reply')
    return result


def main(args):
    result=[]
    for path in args.inputs:
        data=read(path)
        result.append({'file':path.name,'binary_sha256':data['binary_sha256'],'scenario':data['scenario'],
                      'runs':[inspect_case(k,v,data['source'],data['scenario']) for k,v in data['runs'].items()]})
    write(args.output,result)


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output',type=Path,required=True)
    parser.add_argument('inputs',type=Path,nargs='+')
    main(parser.parse_args())
