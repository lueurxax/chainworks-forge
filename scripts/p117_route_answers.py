"""Deterministic supplier outputs for the two shipped presets.

One function returns the body of every declared output. A scenario overrides
only the values that select its branch, so each trial differs from the nominal
route by the decision under test and nothing else.
"""
import hashlib
import json

PROPOSAL = {
    'title': 'Controlled route fixture', 'description': 'Change one text file in a disposable repository.',
    'rollout_contract_v1': {
        'schema_version': 'rollout_contract_v1', 'applicability': 'not_applicable',
        'not_applicable_justification': 'This controlled fixture changes one text file in a disposable local repository.'}}


def body(value):
    return value if isinstance(value, str) else json.dumps(value, separators=(',', ':'), sort_keys=True)


def record(inputs, name, default=None):
    if name not in inputs:
        return default
    return json.loads(inputs[name]['content'])


def backlog_items(inputs):
    return [item['id'] for item in record(inputs, 'score_lift_backlog', {}).get('items', [])]


def outputs(binding, inputs, choice, visit):
    """Bodies for exactly the outputs that this invocation declared."""
    names = binding['outputs']
    score = choice.get('score', 9.5)
    blockers = choice.get('review_blockers', [])
    corpus = record(inputs, 'review_corpus_bundle_v2', {})
    pass_id = choice.get('review_pass_id') or corpus.get('review_pass_id') or binding['stage_execution_id']
    fixed = {
        'idea_brief': 'Change one text file in a disposable repository.\n',
        'orchestrator_summary': f"Controlled route: {binding['task_name']} visit {visit}.\n",
        'run_state': {'status': 'running', 'stage': binding['stage_id'], 'visit': visit},
        'proposal_current': {**PROPOSAL, 'revision': visit, 'stage': binding['stage_id']},
        'proposal_revision_summary': f"Revision {visit} from {binding['stage_id']}.\n",
        'proposal_review_summary': {
            'pass': score >= 8.5 and not blockers, 'average_score': score, 'aggregate_score': score,
            'min_individual_score': score, 'blocker_count': len(blockers), 'blocking_issues': blockers,
            'summary': 'Controlled aggregate.', 'blocking_required_changes': blockers, 'advisory_follow_ups': [],
            'recurring_themes': [], 'decision': 'approve' if score >= 8.5 and not blockers else 'revise'},
        'score_lift_backlog': {
            'review_pass_id': pass_id, 'source_proposal_artifact': 'proposal_current',
            'items': [{'id': f'ROUTE-{visit}', 'priority': 1, 'required': True, 'owner_class': 'proposal_writer',
                       'status': 'required_before_re_review', 'status_basis': 'Controlled finding.',
                       'action': 'State the revision number.', 'source_issue_ids': []}] if score < 8.5 else []},
        'proposal_fact_digest': {'proposal_revision_id': f'route-{visit}', 'claims': [
            {'id': 'ROUTE-FACT-1', 'claim': 'One text file changes.', 'status': 'proposal_claim'}]},
        'reviewer_scope_plan': {'schema_version': 'reviewer_scope_plan_v1', 'reviewers': [], 'notes': 'Controlled.'},
        'proposal_feedback_coverage': {
            'proposal_revision_id': f'route-{visit}',
            'source_review_pass_id': record(inputs, 'score_lift_backlog', {}).get('review_pass_id', pass_id),
            'backlog_items_addressed': [{'id': i} for i in backlog_items(inputs)], 'backlog_items_unresolved': [],
            'backlog_items_deferred': [], 'backlog_items_disputed': [], 'sections_changed': ['description'],
            'factual_claims_added_or_corrected': [], 'notes': 'Controlled.'},
        'proposal_decomposition_plan': {
            'schema_version': 'proposal_decomposition_plan_v1', 'requires_split': choice.get('split', False),
            'implementation_start_decision': 'split_required' if choice.get('split') else 'ready_with_declared_boundaries',
            'split_candidates': [{'candidate_id': 'ROUTE-SPLIT-1', 'reason': 'Controlled split.'}] if choice.get('split') else []},
        'approved_proposal': None,
        'implementation_plan': 'Change the file, then run the check.\n',
        'implementation_backlog': 'items:\n  - id: ROUTE-CODE-1\n    status: open\n',
        'implementation_progress': {'status': 'complete', 'current_phase': 'done', 'completed_items': ['ROUTE-CODE-1'],
                                    'deferred_items': [], 'notes': f'visit {visit}'},
        'implementation_self_assessment': {
            'implementation_complete': not choice.get('code_tasks'), 'verification_green': not choice.get('code_tasks'),
            'remaining_code_tasks': choice.get('code_tasks', []), 'handoff_tasks': [], 'known_risks': [],
            'tests_run': ['controlled check'], 'docs_impacted': []},
        'changed_files_manifest': {'status': 'complete', 'files': ['release.txt']},
        'tests_result': {'status': 'green', 'summary': 'Controlled check passed.'},
        'security_report': {'status': 'pass', 'critical': 0, 'high': 0, 'medium': 0, 'low': 0, 'findings': [],
                            'required_fixes': []},
        'docs_report': {'status': 'not_needed', 'changed_docs': [], 'missing_docs': [], 'followups': []},
        'docs_delta': {'files': [], 'summary': 'No documentation change.'},
        'audit_report': {'status': 'implemented', 'matches_proposal': True, 'missing_items': [], 'extra_items': [],
                         'defects': [], 'required_fixes': []},
        'prepush_review_report': {'status': 'pass', 'major_concerns': [], 'cleanup_items': [], 'test_coverage_notes': [],
                                  'release_note': 'Controlled fixture.'},
        'implementation_review_summary': {
            'status': choice.get('review_status', 'code_complete'), 'open_blockers': [],
            'must_fix': [f'ROUTE-FIX-{visit}'] if choice.get('review_status') == 'needs_code_fixes' else [],
            'recommended_next_step': 'release'},
        'quality_gate_blocker_assessment': {
            'schema_version': 'quality_gate_blocker_assessment_v1', 'blockers': choice.get('boundary', [])},
        'followup_proposal_seed': {'schema_version': 'followup_proposal_seed_v1', 'title': 'Controlled follow-up',
                                   'problem': 'Controlled.', 'proposed_scope': 'One text file.'},
        'run_report': {'summary': 'Controlled route completed.', 'continued_from_run_id': None,
                       'continued_as_run_id': None, 'carry_forward_readback': None, 'carry_forward_input_provenance': []},
        'final_feature_report': {'final_status': 'completed', 'summary': 'Controlled route completed.',
                                 'started_at': '2026-01-01T00:00:00Z', 'completed_at': '2026-01-01T00:00:01Z',
                                 'duration_seconds': 1, 'total_cost': 0, 'cost_currency': 'USD'},
    }
    result = {}
    for name in names:
        if name == 'review_corpus_bundle_v2':  # engine-owned: hand back the exact accepted bytes
            fixed[name] = inputs[name]['content']
        if name.startswith('proposal_review_') and name != 'proposal_review_summary':
            reviewer = 'proposal_reviewer_' + name.removeprefix('proposal_review_')
            fixed[name] = {'agent_id': reviewer, 'role': 'reviewer', 'score': score, 'decision': 'approve',
                           'verdict': 'Controlled review.', 'summary': 'Controlled review.', 'issues': [],
                           'blocking_issues': [], 'non_blocking_issues': [], 'suggestions': [], 'assumptions': []}
        if fixed.get(name) is None:
            raise KeyError(f"no controlled answer for {name} in {binding['task_name']}")
        result[name] = body(choice.get('bodies', {}).get(name, fixed[name]))
    return result


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()
