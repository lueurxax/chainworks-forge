#!/usr/bin/env python3
"""Validate and unblind supplemental packet-only audits, separately from v5 model grading."""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path


def load(path):
    return json.loads(path.read_bytes())


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--work',type=Path,required=True)
    parser.add_argument('--audit',type=Path,required=True)
    parser.add_argument('--validator',type=Path,required=True)
    parser.add_argument('--out',type=Path,required=True)
    args=parser.parse_args()
    spec=importlib.util.spec_from_file_location('p114_frozen_validator',args.validator)
    validator=importlib.util.module_from_spec(spec);spec.loader.exec_module(validator)
    manifest=load(args.audit/'manifest.private.json');protocol=load(args.work/'protocol.json')
    labels=load(args.work/'blind-map.private.json')
    assert validator.sha(validator.compact(labels))==protocol['blind_label_map_sha256']
    registrations={row['case']:row for row in [*protocol['cases'],*protocol['historical_cases']]}
    rows=[]
    for packet_hash,entry in manifest.items():
        packet=load(args.audit/(packet_hash+'.json'))
        assert validator.sha(validator.compact(packet))==packet_hash
        results=list(args.audit.glob('audit-*/'+packet_hash+'.json'));assert len(results)==1
        assessment=load(results[0]);issues=validator.grade_issues(packet,assessment);assert not issues,(packet_hash,issues)
        for relative in entry['labels']:
            path=args.work/relative;source=load(path)
            assert validator.grader_view(source)==packet,'blind packet differs from audited source'
            case=path.parts[-3];label=path.parts[-2]
            matches=[mode for mode,value in labels[case].items() if value==label];assert len(matches)==1
            mode=matches[0];trial=load(args.work/'trials'/case/mode/'result.json')
            assert source['candidate']=={key:json.loads(value) for key,value in trial['outputs'].items()}
            rows.append({'case':case,'source_case':registrations[case]['source_case'],'cohort':registrations[case]['cohort'],
                         'mode':mode,'group':registrations[case]['group'],'label':label,'packet_sha256':packet_hash,
                         'audit_sha256':hashlib.sha256(results[0].read_bytes()).hexdigest(),'assessment':assessment,
                         'writer_accepted':trial['accepted'],'writer_charged_seconds':trial['total_charged_s']})
    assert len(rows)==protocol['expected_blind_packets']==31
    trials=[load(path) for path in args.work.glob('trials/*/*/result.json')]
    groups={}
    cohorts={'format':['full_regeneration','amendment'],'substantive':['substantive_targeted'],
             'historical':['links_control','retained_without_semantic_retry','new_reviewer_ordinary_retry','same_reviewer_text_criterion']}
    primary=set(protocol['primary'])
    for cohort,modes in cohorts.items():
        for group,cases in [('primary_three',primary),('all_four',primary|{protocol['supplement']})]:
            selected=[row for row in rows if row['cohort']==cohort and row['source_case'] in cases and row['group']!='heldout']
            groups[cohort+'_'+group]={}
            for mode in modes:
                items=[row for row in selected if row['mode']==mode]
                all_trials=[trial for trial in trials if trial.get('cohort')==cohort and trial.get('source_case') in cases and trial['mode']==mode and trial.get('group')!='heldout']
                groups[cohort+'_'+group][mode]={'assessed_candidates':len(items),'expected_candidates':len(all_trials),'nondelivered_candidates':sum(bool(trial.get('nondelivered')) for trial in all_trials),
                    'grades':{grade:sum(item['grade']==grade for row in items for item in row['assessment']['grades']) for grade in ['full','partial','unresolved']},
                    'fidelity_preserved':sum(row['assessment']['fidelity']['verdict']=='preserved' for row in items),
                    'external_wait_preserved':sum(row['assessment']['external_wait_preservation']['verdict'] in ['preserved','not_applicable'] for row in items),
                    'writer_charged_seconds':sum(trial['total_charged_s'] for trial in all_trials),
                    'time_scope':'Original historical end-to-end' if cohort=='historical' else 'Fresh writer work plus separately charged historical prefix; audit work excluded'}
    def full_ids(case,cohort,mode):
        matches=[row for row in rows if row['source_case']==case and row['cohort']==cohort and row['mode']==mode and row['group']!='heldout']
        assert len(matches)==1,(case,cohort,mode)
        return {item['id'] for item in matches[0]['assessment']['grades'] if item['grade']=='full'}
    additional={};regressions={}
    for case in sorted(primary):
        base=full_ids(case,'historical','retained_without_semantic_retry')
        after=full_ids(case,'substantive','substantive_targeted')
        additional[case]=sorted(after-base);regressions[case]=sorted(base-after)
    result={'schema_version':1,'scope':'Supplementary independent blinded agent audit; separately reported, never substituted for registered v5 local-model grades/timings.',
            'protocol_deviation':'The local model grader failed evidence validation after permitted retries. Its incomplete/invalid measurement stays in the primary summary; this audit covers all31 labels via23 unique neutral packets.',
            'unique_packets':len(manifest),'assessed_candidate_labels':len(rows),'all_exact_ids_quotes_and_three_outputs_validated':True,
            'groups':groups,'additional_full_fixes_vs_retained_baseline':additional,'lost_full_fixes_vs_retained_baseline':regressions,
            'total_additional_full_fixes':sum(map(len,additional.values())),'decision':'hold',
            'promotion_reason':'No extra automatic semantic full correction demonstrated; native permission/readback admission and registered grader reliability are separate unresolved gates.',
            'rows':rows}
    args.out.parent.mkdir(parents=True,exist_ok=True);args.out.write_text(json.dumps(result,ensure_ascii=False,indent=2)+'\n')
    print(json.dumps({key:result[key] for key in ['unique_packets','assessed_candidate_labels','total_additional_full_fixes','decision']},indent=2))
    print(json.dumps(groups,indent=2))


if __name__=='__main__':
    main()
