"""One deterministic historical worker for both transports. Input via stdin only."""

import copy
import hashlib
import json
import os
import re
import sys
import time
from types import SimpleNamespace

from transport import ApiClient, FileClient, Conflict, Missing, compact, decode, sha
from validation import DISPOSITIONS, InvalidBundle, OUTPUTS, validate
from observer import event, install_observer, probes, restrict_named_io


def measured(name, fn):
    start = time.perf_counter_ns()
    event('begin', op=name, start_ns=start)
    try:
        value = fn()
    except BaseException as ex:
        event('end',op=name,ns=time.perf_counter_ns()-start,outcome=type(ex).__name__)
        raise
    event('end',op=name,ns=time.perf_counter_ns()-start,outcome='ok')
    return value


def hashes(members):
    return {k:sha(v) for k,v in members.items()}


def pretty(doc):
    return (json.dumps(doc,ensure_ascii=False,indent=2,allow_nan=False)+'\n').encode()


def read_bound_inputs(client, scope):
    receipt, parts = client.get_bundle(scope,'inputs',1)
    if 'score_lift_backlog' not in parts:
        raise Missing('score_lift_backlog')
    return receipt, parts


def editors(code):
    env = {'copy':copy,'re':re,'json':json,'hashlib':hashlib}
    exec(compile(code['editor'],'<signed ZIP editor>','exec'),env)
    editor = SimpleNamespace(**env)
    env = {'copy':copy,'r':editor}
    exec(compile(code['repair'],'<signed ZIP repair>','exec'),env)
    return editor, SimpleNamespace(**env)


def record_failure(source, original_receipt, base_version, plan, author_reply, editor, repair):
    raw = json.loads(author_reply)
    candidate = None
    try:
        candidate = editor.apply_edits(source,raw['proposal_edits'])
        editor.vet({'pass':plan['review_pass'],'all_ids':plan['all_ids']},raw,candidate)
    except (ValueError,TypeError,KeyError,IndexError) as err:
        diagnostic = str(err)
    else:
        raise AssertionError('The archived submission unexpectedly passed')
    assert diagnostic == plan['diagnostic']
    pending = repair.plan(source,raw)
    parts = {'rejected-submit.json':author_reply}
    origin = 'raw_edits_on_pinned_source'
    if candidate is not None:
        parts['proposal_draft.json'] = editor.render(candidate).encode()
        origin = 'applicable_before_receipt_validation'
    elif pending is not None:
        parts['proposal_draft.json'] = editor.render(editor.apply_edits(source,pending[0]['proposal_edits'])).encode()
        origin = 'archived_editor_normalization_pending_author_confirmation'
    for key in ('proposal_revision_summary','proposal_feedback_coverage'):
        if key in raw:
            parts[key+'.json'] = pretty(raw[key])
    parts['recovery.json'] = compact({'source_id':original_receipt['id'],'source_version':original_receipt['version'],
                                     'base_version':base_version,'source_revision':plan['source_revision'],
                                     'review_pass':plan['review_pass'],'rejected_sha256':sha(author_reply),
                                     'diagnostic':diagnostic,'draft_form':origin,'next':'apply_recorded_author_correction'})
    return parts


def continue_author(inputs, draft, corrected_submit, historical_final, plan, editor, repair):
    recovery = json.loads(draft['recovery.json'])
    assert recovery['rejected_sha256'] == sha(draft['rejected-submit.json']) == plan['rejected_sha256']
    assert recovery['diagnostic'] == plan['diagnostic'] and recovery['next'] == 'apply_recorded_author_correction'
    assert sha(corrected_submit) == plan['correction_sha256']
    correction = json.loads(corrected_submit)
    source = json.loads(inputs['proposal_current'])
    if correction['action'] == 'repair':
        prior = json.loads(draft['rejected-submit.json'])
        corrected = repair.finish(correction,repair.plan(source,prior))
    else:
        assert correction['action'] == 'submit'
        corrected = correction
    assert sha(compact(corrected)) == plan['effective_sha256']
    proposal = editor.apply_edits(source,corrected['proposal_edits'])
    editor.vet({'pass':plan['review_pass'],'all_ids':plan['all_ids']},corrected,proposal)
    rebuilt = {'proposal_current': editor.render(proposal).encode()}
    for key in ('proposal_revision_summary','proposal_feedback_coverage'):
        rebuilt[key+'.json'] = pretty(corrected[key])
    assert hashes(rebuilt) == plan['repaired_hashes']
    # The next archived acceptance follow-up supplied all three final parts in P070-R14,
    # only the hold receipt in P070-R4, and no content changes for either P106 pass.
    if plan['case']=='p070-r14':
        submitted = historical_final
    elif plan['case']=='p070-r4':
        submitted = {**rebuilt, OUTPUTS[2]: historical_final[OUTPUTS[2]]}
    else:
        submitted = rebuilt
    assert hashes(submitted) == plan['accepted_hashes']
    return rebuilt, submitted


def reject_one_output(client,scope,plan,rebuilt,accepted):
    if plan['case'] == 'p070-r4':
        bad = rebuilt  # Unaltered historical 8-of-9 receipt without its external hold.
    else:
        bad = dict(accepted)
        cov = json.loads(bad[OUTPUTS[2]])
        target = plan['required'][0]
        for field in DISPOSITIONS:
            cov[field] = [row for row in cov[field] if (row if isinstance(row,str) else row['id']) != target]
        bad[OUTPUTS[2]] = pretty(cov)
    try:
        client.publish(scope,1,'bad-coverage',bad)
    except InvalidBundle as err:
        assert str(err).startswith(('coverage_mismatch:','external_hold_claimed_complete'))
        event('authority_rejection',diagnostic=str(err),source='archived_unfixed_hold' if plan['case']=='p070-r4' else 'removed_one_historical_id')
    else:
        raise AssertionError('Incorrect coverage was published')


def require_conflict(call,expected):
    try:
        call()
    except Conflict as err:
        assert str(err) == expected, str(err)
        return str(err)
    raise AssertionError('Expected conflict '+expected)


def run(config):
    backend = config['backend']
    phase = config['phase']
    plan = config['plan']
    scope = plan['scope']
    editor, repair = editors(config['editor'])
    fixture = decode(config['fixture'])
    client = FileClient(config['location']) if backend=='file' else ApiClient.attach(*config['api_fds'])
    # Ready the isolated server before applying the client-only process sandbox.
    if backend=='api':
        client.list_keys('readiness')
    enforcement = 'file_control'
    if backend=='api' and config.get('sandbox',True):
        enforcement = restrict_named_io()
    if backend=='api':
        install_observer()
    event('worker_ready',phase=phase,backend=backend,enforcement=enforcement,
          authority_pid=client.pid if backend=='api' else os.getpid())
    with client:
        source_receipt, inputs = measured('read_frozen_inputs',lambda:read_bound_inputs(client,scope))
        assert hashes(inputs) == plan['source_hashes']
        proposal = json.loads(inputs['proposal_current'])
        assert proposal['proposal_revision_id'] == plan['source_revision']
        if phase=='fresh':
            previous, old_parts = measured('read_previous',lambda:client.get_bundle(scope,'published'))
            assert previous['version'] == 1 and hashes(old_parts) == plan['previous_hashes']
            retained = measured('run_original_rejection',lambda:record_failure(proposal,source_receipt,1,plan,fixture['reject'],editor,repair))
            written = measured('save_draft',lambda:client.put_bundle(scope,'draft',0,'save-rejected-draft',retained))
            assert written['version']==1
            seen, unchanged = measured('read_previous_after_rejection',lambda:client.get_bundle(scope,'published'))
            assert (seen,unchanged)==(previous,old_parts)
            if config['cut']=='before':
                measured('cut_after_draft',client.crash_before_accept)
                raise AssertionError('Expected SIGKILL')
        draft_receipt, retained = measured('recover_draft',lambda:client.get_bundle(scope,'draft',1))
        recovery = json.loads(retained['recovery.json'])
        assert recovery['source_id']==source_receipt['id'] and recovery['base_version']==1
        assert draft_receipt['version']==1 and recovery['review_pass']==plan['review_pass']
        if phase=='probe':
            try:
                read_bound_inputs(client,scope+'/missing-accepted-review')
            except Missing:
                event('transition_held',reason='required_version_absent',required_member='score_lift_backlog',
                      required_binding='inputs@1',old_file_planted=True)
            else:
                raise AssertionError('Missing record allowed transition')
            probes(config['probe_paths'],config['allow_probes'])
            return {'state':'held','draft_id':draft_receipt['id']}
        if phase=='stale_review':
            new_inputs=decode(config['replacement_inputs'])
            new_binding=json.loads(new_inputs['binding.json'])
            assert new_binding['run_id']==plan['run_id'] and new_binding['review_pass']!=plan['review_pass']
            client.put_bundle(scope,'inputs',1,'new-real-review-pass',new_inputs)
            accepted={k:fixture[k] for k in OUTPUTS}
            reason=require_conflict(lambda:client.publish(scope,1,'attempt-stale-review',accepted),'stale_input_or_draft_version')
            assert client.stats(scope,'published')=={'versions':1,'commands':1}
            assert client.handoffs(scope,'published')==[]
            return {'old_pass':plan['review_pass'],'new_pass':new_binding['review_pass'],'reason':reason}
        if phase=='verify':
            receipt,parts=measured('downstream_read',lambda:client.get_bundle(scope,'published'))
            assert receipt['version']==2 and hashes(parts)==plan['accepted_hashes']
            checkpoint=measured('verify_coverage',lambda:validate(inputs,retained,source_receipt,1,parts))
            assert sorted(checkpoint['dispositions'])==plan['all_ids'] and sorted(checkpoint['holds'])==plan['held']
            handoffs=measured('read_durable_handoff',lambda:client.handoffs(scope,'published'))
            assert len(handoffs)==1 and handoffs[0]=={'version':2,'publication_id':receipt['id'],'review_pass':plan['review_pass'],
                'revision':checkpoint['revision'],'holds':checkpoint['holds'],'next':'ready_for_next_review'}
            replay=measured('duplicate_after_accept',lambda:client.publish(scope,1,'publish-2',parts))
            assert replay==receipt
            changed=dict(parts); changed[OUTPUTS[0]]+=b'\n'
            reused=measured('changed_bytes_same_key',lambda:require_conflict(lambda:client.publish(scope,1,'publish-2',changed),'idempotency_key_reused'))
            stale=measured('stale_competitor',lambda:require_conflict(lambda:client.publish(scope,1,'competitor',parts),'stale_version'))
            original,old=measured('read_pinned_previous',lambda:client.get_bundle(scope,'published',1))
            assert hashes(old)==plan['previous_hashes'] and original['version']==1
            versions=measured('count_publications',lambda:client.stats(scope,'published'))
            assert versions=={'versions':2,'commands':2}
            assert client.stats(scope,'draft')=={'versions':1,'commands':1}
            assert client.handoffs(scope,'published')==handoffs
            return {'publication':receipt,'draft_id':draft_receipt['id'],'draft_form':recovery['draft_form'],
                    'rejection':recovery['diagnostic'],'route':handoffs[0]['next'],'durable_handoffs':handoffs,
                    'versions_and_commands_including_seed':versions,
                    'replayed_receipt_identical':True,'competitor':stale,'different_payload':reused,**checkpoint}
        assert phase in ('fresh','resume_draft','replay_commit')
        if phase=='resume_draft':
            _,old=measured('read_previous_after_restart',lambda:client.get_bundle(scope,'published'))
            assert hashes(old)==plan['previous_hashes'] and client.stats(scope,'published')=={'versions':1,'commands':1}
        historical_final = {k:fixture[k] for k in OUTPUTS}
        rebuilt,final = measured('apply_recorded_correction',lambda:continue_author(inputs,retained,fixture['correction'],historical_final,plan,editor,repair))
        if phase!='replay_commit':
            measured('reject_one_output',lambda:reject_one_output(client,scope,plan,rebuilt,final))
            prior,unchanged=measured('read_after_bad_coverage',lambda:client.get_bundle(scope,'published'))
            assert prior['version']==1 and hashes(unchanged)==plan['previous_hashes']
        published=measured('publish_or_redeliver',lambda:client.publish(scope,1,'publish-2',final,cut=phase=='fresh' and config['cut']=='after'))
        assert published['version']==2 and published['members']==plan['accepted_hashes']
        return {'receipt':published,'resumed':phase,'draft_id':draft_receipt['id']}


if __name__=='__main__':
    try:
        result=run(json.load(sys.stdin))
    except EOFError as ex:
        event('lost_api_response',reason=str(ex))
        sys.exit(73)
    print(json.dumps(result,sort_keys=True,ensure_ascii=False))
