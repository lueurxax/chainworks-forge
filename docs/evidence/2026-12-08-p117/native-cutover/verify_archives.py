"""Reconcile completed historical, restart and native command controls after the experiment."""
import argparse
from pathlib import Path

from common import digest_file, read, write


def verify(directory):
    registration=read(directory/'registration.json')
    raw_clean=read(directory/'clean.json')
    primary=read(directory/'archive-comparison.json')
    supplemental=read(directory/'p070-r4-fast-comparison.json')
    audit=read(directory/'archive-audit.json')
    checked={'registration.json','archive-comparison.json','p070-r4-fast-comparison.json','archive-audit.json',
             'clean.json','p070-r4-fast.json','db3.json','race.json','stale.json'}
    result={'binary_sha256':registration['binary_sha256'],'source_manifest':registration['control_plane_source_manifest'],
            'archives':raw_clean['source']['archives'],'clean':{},'stock':{},'rejections':{},'restarts':{},'lost_approval':{}}
    for row in [*primary,*supplemental]:
        name=row['case']+('-fast' if row in supplemental else '')
        keys=('completed','both_routes_match','all_six_archive_inputs_match','all_accepted_bytes_match',
              'one_generation_for_three_writer_outputs','observer_pinned_approved_bundle')
        assert all(row[k] for k in keys) and all(row['approval_accepted_once_per_arm'].values())
        assert row['writer_input_count']==6 and not row['api_files_under_run_root'] and not any(row['external_effects'].values())
        result['clean'][name]={k:row[k] for k in (*keys,'writer_input_count','approval_accepted_once_per_arm','api_files_under_run_root','external_effects')}
    original=read(directory/'p070-r4-fast.json')['source']['p070-r4']
    result['p070_r4_coverage']={'repair':original['original_repair_response']['coverage'],'fast':original['coverage']}
    assert len(result['clean'])==5 and result['p070_r4_coverage']['repair']['unique_covered']==8 and original['coverage']['unique_covered']==9
    for group in audit:
        filename=group['file']
        checked.add(filename)
        raw=read(directory/filename)
        assert raw['binary_sha256']==result['binary_sha256'] and not raw['errors']
        for obs in group['runs']:
            case,mode=obs['case'],obs['mode']
            row=raw['runs'][obs['name']]
            final=row['final']
            assert not obs['deadline_reached'] and final['frozen_transport']['effective']==mode
            if group['scenario']=='full':
                reviewers=[e for e in final['peer'] if e['type']=='finish' and e['stage']=='state_4_proposal_reviewed' and e['task'].startswith('dynamic_review')]
                same=len(reviewers)==5 and all(e['hashes'] and all(sha==raw['source'][case]['reviews'].get(n) for n,sha in e['hashes'].items()) for e in reviewers)
                assert same and not final['effects_count']
                result['stock'].setdefault(filename,{})[mode]={'final_current_state':obs['state'],'refinement':obs['refinement_attempt_status'],
                    'five_same_role_archive_responses':same,'matching_current_output_bytes':sum(x['exact_candidate'] for x in obs['refinement_candidate_readback'].values()),
                    'workflow_root_files':len(final['run_files']),'registered_external_effects':final['effects_count']}
            if group['scenario']=='reject':
                fields=('status','prior_visible_unmodified','new_bundle_exact','file_checkpoints','unchanged_files_on_retry','all_first_attempt_bytes_remained_at_canonical_paths')
                values={k:obs.get(k) for k in fields}
                values['native_classes']=[v['failure_class'] for v in obs['native_validation_failures']]
                if mode=='files':
                    assert values['native_classes'][-1]=='no_output_produced'
                    assert {v['name'] for v in obs['native_per_output_discovery'] if v['attempt_number']==2 and v['reason']=='stale_expected_output'}=={'proposal_current','proposal_revision_summary'}
                else:
                    assert values['prior_visible_unmodified'] and values['new_bundle_exact'] and max(values['file_checkpoints'].values())==0
                result['rejections'].setdefault(case,{})[mode]=values
            if group['scenario']=='crash':
                checkpoint=row['crash']; idx=result['restarts'].setdefault(case,{})
                assert checkpoint['exit']==-9 and checkpoint['old_pid']!=checkpoint['new_pid']
                if mode=='versioned_api':
                    s=row['durable_recovery_checks']
                    assert all(s[k] for k in ('one_provider_invocation','restore_key_binds_original_and_settling_execution','all_three_bytes_match','one_author_generation','unchanged_after_redelivery'))
                    assert obs['staged_unpublished_after_restart'] and max(obs['file_checkpoints'].values())==0
                    idx[mode]={'point':checkpoint['point'],'writer_calls':len(s['writer_acp_invocations']),'checks':s,
                               'precommit_bundle_invisible':True,'workflow_root_at_checkpoints':obs['file_checkpoints']}
                else:
                    s=row['file_recovery_checks']
                    assert s['all_three_visible_before_settlement'] and s['unregistered_at_pre_return_cut'] and s['provider_invoked_again']
                    idx[mode]={'point':checkpoint['point'],'writer_calls':len(s['writer_acp_invocations']),
                               'before_operator_retry_calls':len(row.get('author_invocations_before_operator_retry',[])),
                               'producers_registered_before_settlement':len(checkpoint['before_public']['author_registrations']),
                               'author_registrations_immediately_after_restart':len(checkpoint['after_public']['author_registrations']),
                               'three_exact_new_files_before_return':s['all_three_visible_before_settlement'],'final_status':obs['status']}
            cmd=row['commands'].get('approve',{})
            if cmd.get('lost_reply'):
                evidence=obs['commands']['approve']
                assert cmd['lost_reply']=={'http_status':200,'reply_bytes_consumed':0} and cmd['exit']==-9
                assert evidence['redelivery_acknowledged'] and evidence['journal_unique_completed'] and evidence['domain_decision']=='granted'
                result['lost_approval'].setdefault(case,{})[mode]={'scenario':group['scenario'],'body_bytes_consumed':0,
                    'durable_before_kill':len(cmd['journal_before_kill']),'unique_journal_completed':True,
                    'redelivery_same_request':True,'decision':'granted','stage_followthrough':final['status']}
    result['db3']=read(directory/'db3.json')['checks']
    result['cas']=read(directory/'race.json')['checks']
    result['exists']={k:x['final']['status'] for k,x in read(directory/'stale.json')['runs'].items()}
    assert all(result['db3'].values()) and len(result['cas'])==7 and all(result['cas'].values())
    assert result['exists']=={'files-empty':'blocked','files-old-file':'completed','api-empty':'blocked','api-old-file':'blocked'}
    assert all(len(result[k])==2 and all(len(modes)==2 for modes in result[k].values()) for k in ('restarts','lost_approval','rejections'))
    result['rechecked_json_sha256']={name:digest_file(directory/name) for name in sorted(checked)}
    result['posthoc_verifier_sha256']=digest_file(Path(__file__))
    return result


if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('directory',type=Path)
    args=parser.parse_args()
    write(args.directory/'archive-verification.json',verify(args.directory))
