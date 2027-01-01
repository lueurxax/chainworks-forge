"""Compare a replay with its archive: accepted bytes, inputs, route, approval and external effects."""
import argparse
from pathlib import Path
from common import read, write
from archive import INPUTS, OUTPUTS


def clean_rows(d):
    out=[]
    for case,src in d['source'].items():
        if case=='archives': continue
        matches=[v for k,v in d['runs'].items() if k.startswith(case+'-')]
        if len(matches)!=1: continue
        run,=matches
        final=run['final']; expected={**src['outputs'],'accepted_archive_receipt':run['expected_witness_sha256']}
        receipts={}
        for name,digest in expected.items():
            record=final['records'].get(name,{})
            receipts[name]={'sha256':digest,'matches':record.get('sha256')==digest and record.get('exact_bytes') is True,
                            'generation':record.get('generation')}
        inbound=[e for e in final['peer'] if e['type']=='begin' and e['stage']=='author']
        given={v['name']:v['sha256'] for e in inbound for v in e['versioned_inputs']}
        given_content={v['name']:v['received_content_sha256'] for e in inbound for v in e['versioned_inputs']}
        approved_input={v['name']:v['received_content_sha256'] for e in final['peer'] if e['type']=='begin' and e['stage']=='observe' for v in e['versioned_inputs']}
        approval=run['commands'].get('approve',{})
        request=approval.get('request',{}).get('caller_request_id')
        accepted=bool(request and approval.get('reply',{}).get('result',{}).get('request_id')==request and
            approval.get('redelivery',{}).get('result',{}).get('request_id')==request and
            len(approval.get('journal_rows',[]))==1 and approval['journal_rows'][0]['result_status']=='completed' and
            len(approval.get('decisions',[]))==1 and approval['decisions'][0]['decision'] in ('approved','granted'))
        out.append({'case':case,'id':run['id'],'historical_run':src['historical_run_id'],
           'historical_review_pass':src['historical_review_pass_id'],'route':list(dict.fromkeys(s[0] for s in run['route'])),
           'completed':final['status']=='completed','outputs':receipts,
           'all_accepted_bytes_match':all(v['matches'] for v in receipts.values()),
           'one_generation_for_three_writer_outputs':len({receipts[n]['generation'] for n in OUTPUTS})==1,
           'writer_input_count':len(given),
           'all_six_archive_inputs_match':set(given)==set(INPUTS) and given==given_content==src['inputs'],
           'observer_pinned_approved_bundle':approved_input==src['outputs'],
           'approval_accepted_once':accepted,'files_under_run_root':final['run_files'],
           'declared_file_paths':sum(len(e.get('file_outputs_declared',[])) for e in final['peer'] if e['type']=='begin'),
           'external_effects':final['effects_count']})
    return out


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('source',type=Path); p.add_argument('destination',type=Path)
    v=p.parse_args(); write(v.destination,clean_rows(read(v.source)))
