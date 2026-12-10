"""Derive cross-run comparisons from public version reads, artifact receipts, inputs, and command rows."""
import argparse
from pathlib import Path
from common import read, write
from archive import INPUTS, OUTPUTS


def clean_rows(d):
    out=[]
    for case,src in d['source'].items():
        if case=='archives': continue
        matches=[(k,v) for k,v in d['runs'].items() if k.startswith(case+'-')]
        if len(matches)!=2: continue
        by_mode={k.split('-')[-2]:v for k,v in matches}
        fs=by_mode['files']; api=by_mode['api']
        f=fs['final']; a=api['final']; expected={**src['outputs'],'accepted_archive_receipt':api['expected_witness_sha256']}
        receipts={}
        for name,digest in expected.items():
            which='observe' if name=='accepted_archive_receipt' else 'author'
            registered=[i for i in f['file_artifacts'] if i['name']==name and i['stage_id']==which]
            completions=[e for e in f['peer'] if e['type']=='finish' and e['stage']==which and name in e['hashes']]
            if len(registered)==len(completions)==1:
                item, invocation=registered[0],completions[0]
                observed=invocation['written_file_readback'].get(name,{})
                bound=(observed.get('sha256')==digest and observed.get('path')==item['registered_file'] and
                       item['native_source_execution'] in (None,invocation['agent_execution_id']))
            else:
                bound=False
            receipts[name]={'sha256':digest,
              'file_matches':bound and (registered[0].get('checksum_sha256') or registered[0].get('current_file_readback_sha256'))==digest,
              'file_checkpoint_bound_to_native_record':bound,
              'api_matches':a['records'].get(name,{}).get('sha256')==digest and a['records'][name].get('exact_bytes') is True,
              'api_generation':a['records'].get(name,{}).get('generation')}
        inbound=[e for e in a['peer'] if e['type']=='begin' and e['stage']=='author']
        given={v['name']:v['sha256'] for e in inbound for v in e['versioned_inputs']}
        given_content={v['name']:v['received_content_sha256'] for e in inbound for v in e['versioned_inputs']}
        approved_input={v['name']:v['received_content_sha256'] for e in a['peer'] if e['type']=='begin' and e['stage']=='observe' for v in e['versioned_inputs']}
        file_writer={n:v for e in f['peer'] if e['type']=='begin' and e['stage']=='author' for n,v in e['file_input_readback'].items()}
        file_observer={n:v for e in f['peer'] if e['type']=='begin' and e['stage']=='observe' for n,v in e['file_input_readback'].items()}
        commands={}
        for mode,branch in by_mode.items():
            c=branch['commands'].get('approve',{})
            if c:
                request=c['request']['caller_request_id']
                commands[mode]= bool(c.get('reply',{}).get('result',{}).get('request_id')==request and
                    c.get('redelivery',{}).get('result',{}).get('request_id')==request and
                    len(c.get('journal_rows',[]))==1 and c['journal_rows'][0]['result_status']=='completed' and
                    len(c.get('decisions',[]))==1 and c['decisions'][0]['decision'] in ('approved','granted'))
        stage_order=lambda v:list(dict.fromkeys(s[0] for s in v['route']))
        out.append({'case':case,'file_id':fs['id'],'api_id':api['id'],'historical_run':src['historical_run_id'],
           'historical_review_pass':src['historical_review_pass_id'],'files_route':stage_order(fs),'api_route':stage_order(api),
           'completed':f['status']==a['status']=='completed','both_routes_match':stage_order(fs)==stage_order(api),'outputs':receipts,
           'all_accepted_bytes_match':all(v['file_matches'] and v['api_matches'] for v in receipts.values()),
           'one_generation_for_three_writer_outputs':len({receipts[n]['api_generation'] for n in OUTPUTS})==1,
           'writer_input_count':len(given),'all_six_archive_inputs_match':given==given_content==file_writer==src['inputs'],
           'observer_pinned_approved_bundle':approved_input==file_observer==src['outputs'],
           'approval_accepted_once_per_arm':commands,'api_files_under_run_root':a['run_files'],
           'api_declared_file_paths':sum(len(e.get('file_outputs_declared',[])) for e in a['peer'] if e['type']=='begin'),
           'external_effects':{'files':f['effects_count'],'api':a['effects_count']}})
    return out


if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('source',type=Path); p.add_argument('destination',type=Path)
    v=p.parse_args(); write(v.destination,clean_rows(read(v.source)))
