#!/usr/bin/env python3
"""Offline negative and positive controls. No model or daemon is started."""
from pathlib import Path
from unittest.mock import patch, MagicMock
from contextlib import ExitStack
import json
import sys
import tempfile
import study


def probe(archives):
    editor, cases = study.prepare(archives)
    results = {}
    dataset = cases['p070-r4']
    items = json.loads(dataset['values']['backlog'])['items']
    ref = dict(proposal_revision_id='test-only', source_review_pass_id=dataset['review'])
    coverage = dict(ref, **{c: [] for c in editor.CATEGORIES},
                    sections_changed=[], factual_claims_added_or_corrected=[], notes=[])
    coverage['backlog_items_deferred'] = [item['id'] for item in items]
    action = dict(action='submit', proposal_revision_summary=ref, proposal_feedback_coverage=coverage,
                  proposal_edits=[dict(op='replace',path='/proposal_revision_id',value='test-only')])

    def reply(messages, calls, folder):
        calls.append(dict(prompt_eval_count=120, done_reason='stop', served_model='stub'))
        return study.compact(action)

    def rejected_read(keys):
        raise ValueError('synthetic read failure')

    for arm in study.ORDER[0]:
        for valid in (True,False):
            row=dict(arm=arm,calls=[])
            with patch.object(study, 'answer', reply):
                try:
                    study.author(dataset['values'], (lambda keys: dataset['values']) if valid else rejected_read,
                                 row, None, editor, dataset['review'])
                except ValueError as exc:
                    results[arm+'-read-failure'] = (not valid and str(exc)=='synthetic read failure' and
                                                  len(row['calls'])==1)
                else:
                    results[arm+('-recovery' if valid else '-read-failure')] = (valid and
                        row['recovery'].get('completed') is True and len(row['calls'])==(2 if arm=='regenerate' else 1))
    with tempfile.TemporaryDirectory() as folder, ExitStack() as stack:
        lab=MagicMock()
        lab.spawn.return_value=({'id':'synthetic'},None)
        lab.check_transport.return_value='synthetic'
        supplied=MagicMock()
        supplied.read.side_effect=ValueError('pre-inference read failure')
        for k,v in dict(Lab=lambda _:lab, Supplier=lambda *_:supplied, wait=lambda *_:None,
                        approvals=lambda *_:[{}]).items():
            stack.enter_context(patch.object(study,k,v))
        result=study.trial(Path(folder),study.SPECIAL,'api',None,cases[study.SPECIAL],editor,study.author)
        results['failure-before-inference']=(result['status']=='failed' and result['failed_at']=='editing'
            and not result['measured'] and result['calls']==[])
    caseset=[]
    for case in cases:
        for arm in study.ORDER[0]:
            caseset.append(dict(arm=arm,case=case,measured=True,status='complete',calls=[],grades=cases[case]['prior'].copy(),
                initial_prompt_sha256='x',seconds=3 if arm=='regenerate' else 2,recovery={'completed':True},
                coverage_count=len(json.loads(cases[case]['values']['backlog'])['items'])))
    def qualified():
        return study.summarize(caseset,cases)['qualified']
    results['positive']=qualified()
    api=next(r for r in caseset if r['case']=='p070-r14' and r['arm']=='api')
    api['grades']['P070-OBS-R14-001']='P'
    results['lost-full']=not qualified()
    api['grades']['P070-OBS-R14-001']='F'
    api['seconds']=2.01
    results['timing']=not qualified()
    api['seconds']=2
    api['recovery']['completed']=False
    results['incomplete-recovery']=not qualified()
    print(json.dumps(results,sort_keys=True))
    if len(results)!=13 or not all(results.values()):
        raise SystemExit(1)


if __name__=='__main__':
    probe(Path(sys.argv[1]))
