#!/usr/bin/env python3
"""Read back historical P114 comparison arms without repeating model requests."""
import argparse
import hashlib
import json
from pathlib import Path

CASES = ('p070-r14', 'p070-r4', 'p106-r5', 'p106-r4')
FILES = ('proposal_current', 'proposal_revision_summary.json', 'proposal_feedback_coverage.json')


def load(path):
    return json.loads(path.read_bytes())


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--presentation', type=Path, required=True)
    parser.add_argument('--acceptance', type=Path, required=True)
    parser.add_argument('--out', type=Path, required=True)
    args = parser.parse_args()
    sources, rows = {}, []

    def read(path):
        sources[str(path)] = sha(path)
        return load(path)

    original = read(args.acceptance / 'results.json')
    manifest = read(args.acceptance / 'blind-manifest.json')
    integrity = read(args.presentation / 'integrity.json')
    provenance = read(args.acceptance / 'verified-sources.json')
    # Verify original presentation members against independently recorded archive hashes.
    for member, expected in provenance['forge-presentation-replay.zip']['checked_members'].items():
        path = args.presentation / member
        assert sha(path) == expected, str(path)
        sources[str(path)] = expected
    for case in CASES:
        control_dir = args.presentation / 'trials' / case / 'stage'
        control = read(control_dir / 'metrics.json')
        row = {'case': case, 'arm': 'links_control', 'historical': True,
               'seconds': control['seconds'], 'model_calls': len(control['calls']),
               'accepted': control['valid'], 'original_failure': control.get('validation_error'),
               'three_output_hashes': {name: sha(control_dir / name) for name in FILES if (control_dir / name).is_file()},
               'semantic_grades': None}
        if case == 'p106-r4':
            assert not row['accepted'], 'original failed fourth control must stay failed'
        if row['accepted']:
            tag = integrity[case]['stage']['tag']
            judgment = read(args.presentation / 'grading' / case / tag / 'judgment.json')
            row['semantic_grades'] = {item['id']:item['grade'] for item in judgment['primary']}
            row['grade_scope'] = 'Original historical blinded proposal assessment; current P114 all-three-output assessments are separate.'
        rows.append(row)
        for mode, directory in [('base', args.presentation / 'trials' / case / 'repair'),
                                ('ordinary', args.acceptance / 'trials' / case / 'ordinary'),
                                ('criterion', args.acceptance / 'trials' / case / 'criterion')]:
            values = {name: read(directory / name) for name in FILES}
            output_hashes = {name: sha(directory / name) for name in FILES}
            if mode == 'base':
                metrics = read(directory / 'metrics.json')
                seconds, calls = metrics['seconds'], len(metrics['calls'])
                if case == 'p070-r4':
                    probe = args.presentation / 'coverage-probe/p070-r4-repair'
                    correction = read(probe / 'result.json')
                    assert output_hashes['proposal_current'] == correction['proposal_sha256_unchanged']
                    values[FILES[2]] = read(probe / 'feedback-coverage.json')
                    output_hashes[FILES[2]] = sha(probe / 'feedback-coverage.json')
                    seconds += correction['seconds']
                    calls += correction.get('new_calls', 1)
            else:
                metrics = read(directory / 'result.json')
                assert output_hashes['proposal_current'] == metrics['proposal_sha']
                prefix_metrics = read(args.presentation / 'trials' / case / 'repair/metrics.json')
                reviewer = read(args.acceptance / 'trials' / case / 'review/result.json')
                prefix_calls = len(prefix_metrics['calls']) + (1 if case == 'p070-r4' else 0)
                seconds, calls = metrics['total_s'], prefix_calls + reviewer['calls'] + metrics['new_calls']
            expected = original['per_case'][case][mode]
            assert abs(seconds - expected['total_s']) < 1e-8
            label = manifest[case][mode]
            masked = read(args.acceptance / 'blind' / case / 'candidates' / label / 'proposal.json')
            proposal = dict(values[FILES[0]], proposal_revision_id='masked-revision')
            assert proposal == masked, (case, mode, 'blind candidate changed')
            rubric = read(args.acceptance / 'blind' / case / 'rubric.json')
            judgment = read(args.acceptance / 'blind' / case / 'grades' / (label + '.json'))
            grades = {entry['id']: entry['grade'] for entry in judgment['primary']}
            assert len(grades) == len(judgment['primary']) and set(grades) == set(rubric)
            assert set(grades.values()) <= set('FPU') and all(entry.get('why') for entry in judgment['primary'])
            assert grades == expected['blind_grades']
            rows.append({'case': case, 'arm': {'base': 'retained_without_semantic_retry', 'ordinary': 'new_reviewer_ordinary_retry', 'criterion': 'same_reviewer_text_criterion'}[mode],
                         'historical': True, 'seconds': seconds, 'model_calls': calls,
                         'accepted': True, 'three_output_hashes': output_hashes,
                         'semantic_grades': grades,
                         'grade_scope': 'Original historical blinded proposal assessment; current P114 all-three-output assessments are separate.'})
    groups = {}
    for name, cases in [('primary_three', set(CASES[:3])), ('all_four_including_failed_control', set(CASES))]:
        groups[name] = {}
        for arm in sorted({row['arm'] for row in rows}):
            selected = [row for row in rows if row['case'] in cases and row['arm'] == arm]
            groups[name][arm] = {'seconds': sum(row['seconds'] for row in selected),
                                 'accepted': sum(row['accepted'] for row in selected),
                                 'candidates': len(selected), 'model_calls_including_common_prefix':sum(row['model_calls'] for row in selected),
                                 'grades': {grade: sum(list((row['semantic_grades'] or {}).values()).count(grade) for row in selected) for grade in 'FPU'}}
    result = {'schema_version': 1, 'scope': 'Verified historical comparison readback; zero new model calls, no contemporary timing claim.',
              'rows': rows, 'groups': groups, 'source_sha256': sources,
              'archive_sha256': {name: data['sha256'] for name, data in provenance.items()},
              'original_fourth_control_failed': not integrity['p106-r4']['stage']['integrity']['valid']}
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(result, ensure_ascii=False, indent=2) + '\n')
    print(json.dumps(groups, indent=2))


if __name__ == '__main__':
    main()
