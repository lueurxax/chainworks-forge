"""Import the three frozen archives in the supervisor, outside the measured worker."""

import ast
import contextlib
import json
from pathlib import Path
from zipfile import ZipFile

from transport import compact, sha


CASES = ('p070-r14', 'p070-r4', 'p106-r5', 'p106-r4')
OUTPUTS = ('proposal_current', 'proposal_revision_summary.json', 'proposal_feedback_coverage.json')
ARCHIVES = ('forge-refinement-replay-2026-12-07.zip', 'forge-presentation-replay.zip', 'forge-acceptance-replay.zip')


def definitions(source, names):
    text = source.decode()
    body = []
    for node in ast.parse(text).body:
        name = None
        if isinstance(node, ast.Assign) and len(node.targets) == 1 and isinstance(node.targets[0], ast.Name):
            name = node.targets[0].id
        elif isinstance(node, ast.FunctionDef):
            name = node.name
        if name in names:
            body.append(ast.get_source_segment(text, node))
    assert len(body) == len(names)
    return '\n\n'.join(body)


def load(directory, registry):
    known = json.loads(registry.read_bytes())['archives']
    evidence = {'archives': {}, 'cases': {}}
    prepared = {}
    with contextlib.ExitStack() as stack:
        sources = []
        for name in ARCHIVES:
            path = directory / name
            digest = sha(path.read_bytes())
            assert known[name]['sha256'] == digest, name
            evidence['archives'][name] = digest
            sources.append(stack.enter_context(ZipFile(path)))
        original, presentation, acceptance = sources
        reader = original.read('runner.py')
        retained = presentation.read('repair.py')
        model_protocol = json.loads(acceptance.read('protocol.json'))
        assert sha(reader) == model_protocol['sha256']['legacy_editor']
        editor = definitions(reader, {'CATEGORIES','FIELDS','tokens','array_index','apply_edits','vet','render','digest','repr_data'})
        repair = definitions(retained, {'reserved','form','plan','finish'})
        evidence['editor_and_repair'] = {'runner.py': sha(reader), 'repair.py': sha(retained),
                                         'extracted_editor_sha256': sha(editor.encode()), 'extracted_repair_sha256': sha(repair.encode())}
        comparator = json.loads(acceptance.read('results.json'))
        for case in CASES:
            refs = []
            def read(z, member):
                raw = z.read(member)
                refs.append({'archive': Path(z.filename).name, 'member': member, 'bytes': len(raw), 'sha256': sha(raw)})
                return raw
            root = f'corpus/{case}'
            case_meta = json.loads(read(original, f'{root}/case.json'))
            scope = '/'.join([case_meta['run_id'], case_meta['review_pass_id']])
            rubric = json.loads(read(acceptance, f'blind/{case}/rubric.json'))
            mandatory = sorted(x['id'] for x in case_meta['open_findings'])
            assert mandatory == sorted(rubric)
            frozen_inputs = {}
            for name,binding in case_meta['input_metadata'].items():
                frozen_inputs[name] = read(original, f"{root}/{binding['path']}")
                assert sha(frozen_inputs[name]) == binding['sha256']
            assert sha(frozen_inputs['proposal_current']) == case_meta['proposal_pre_edit_sha256']
            backlog_path = case_meta['input_metadata']['score_lift_backlog']['original_artifact_path']
            old_path = '.chainworks/' + backlog_path.split('/.chainworks/', 1)[1]
            assert old_path == f".chainworks/runs/{case_meta['run_id']}/reviews/proposal/score-lift-backlog.json"
            for name in ('stage-open-items.json', 'stage-open-evidence.json'):
                frozen_inputs[name] = read(original, f'{root}/compact/{name}')
            frozen_inputs['binding.json'] = compact({'review_pass':case_meta['review_pass_id'],'mandatory':mandatory,
                                                      'run_id':case_meta['run_id'],'source_revision':case_meta['proposal_revision_id']})
            source_hashes = {k:sha(v) for k,v in frozen_inputs.items()}
            rows = json.loads(frozen_inputs['stage-open-items.json'])
            backlog = json.loads(frozen_inputs['score_lift_backlog'])
            assert backlog['review_pass_id'] == case_meta['review_pass_id'] and backlog['items'] == rows
            ids = sorted(r['id'] for r in rows)
            holds = sorted(r['id'] for r in rows if r.get('status') == 'external_hold')
            current = f'trials/{case}/repair'
            previous = {k:read(presentation,f'trials/{case}/cards/{k}') for k in OUTPUTS}
            rejected = read(presentation, f'{current}/turn-2.txt')
            correction = read(presentation, f'{current}/turn-3.txt')
            diagnostics = json.loads(read(presentation, f'{current}/metrics.json'))['calls']
            expected_error = next(c['validation_error'] for c in diagnostics if c['turn'] == 2)
            repaired = {name:sha(read(presentation, f'{current}/{name}')) for name in OUTPUTS}
            effective = read(presentation, f'{current}/effective-submit.json')
            arm = 'verified_status' if case == 'p070-r14' else 'fast'
            accepted = {k:read(acceptance, f'trials/{case}/{arm}/{k}') for k in OUTPUTS}
            summary = json.loads(read(acceptance, f'trials/{case}/{arm}/result.json'))
            assert sha(accepted['proposal_current']) == summary['proposal_sha']
            archived_grades = comparator['per_case'][case][arm]['blind_grades']
            assert sorted(archived_grades) == mandatory
            old_control = json.loads(read(presentation, f'trials/{case}/stage/metrics.json'))
            contract = {'case':case,'scope':scope,'run_id':case_meta['run_id'],'review_pass':case_meta['review_pass_id'],
                        'source_revision':case_meta['proposal_revision_id'], 'source_hashes':source_hashes,
                        'required':mandatory, 'all_ids':ids, 'held':holds, 'diagnostic':expected_error,
                        'rejected_sha256':sha(rejected), 'correction_sha256':sha(correction),
                        'effective_sha256':sha(compact(json.loads(effective))), 'repaired_hashes':repaired,
                        'previous_hashes':{k:sha(v) for k,v in previous.items()}, 'accepted_hashes':{k:sha(v) for k,v in accepted.items()},
                        'old_backlog_relative_path':old_path,
                        'archived_grade_by_mandatory_id':archived_grades, 'archive_final_arm':arm,
                        'archived_rollout_validator_errors':summary['rollout_after'],
                        'old_file_regeneration':{'accepted':old_control['valid'],'seconds':old_control['seconds']}}
            evidence['cases'][case] = {**contract, 'members':refs}
            prepared[case] = {'frozen':frozen_inputs, 'previous':previous, 'plan':contract,
                              'script':{'editor':editor,'repair':repair}, 'rejected':rejected, 'correction':correction,
                              'accepted':accepted}
    assert len(set(e['run_id'] for e in evidence['cases'].values())) == 2
    return evidence, prepared
