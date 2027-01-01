"""Regression checks for the two archive fault boundaries in P117."""
from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
import signal
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import p117_reply_loss as trial


def digest(value):
    return sha256(value.encode()).hexdigest()


def example():
    source = {'inputs': {key: digest('input-' + key) for key in trial.INPUTS},
              'outputs': {key: digest('output-' + key) for key in trial.OUTPUTS}}
    binding = dict(run_id='run', agent_execution_id='author', stage_execution_id='stage',
                   idempotency_key='fixture-author', expected_generation=1)
    receipt = dict(binding, schema_version=1, status='staged')
    pending = dict(receipt, accepted_generation=None)
    committed = dict(receipt, accepted_generation=2)
    buffered = digest(json.dumps(pending, sort_keys=True))
    generation = [dict(name=name, sha256=value, generation=2, base_generation=1, request_hash=digest('req'),
                       **{k:v for k,v in binding.items() if k != 'expected_generation'})
                  for name,value in source['outputs'].items()]
    public = {record['name']: {**{k:record[k] for k in ('name','sha256','generation','agent_execution_id',
                                                       'stage_execution_id')}, 'exact_bytes':True}
              for record in generation}
    witness = digest('witness')
    observation = [dict(name=k, generation=2, sha256=v, received_content_sha256=v)
                   for k,v in source['outputs'].items()]
    final = dict(workflow_snapshot_hash=digest('snapshot'), effects_count=0, stages=[{}, {'id':'stage'}],
                 frozen_transport=dict(run_id='run', artifact_transport='versioned_api',
                                       workflow_snapshot_hash=digest('snapshot')),
                 peer=[dict(type='begin',stage='observe',versioned_inputs=observation)],
                 records=dict(public,accepted_archive_receipt=dict(generation=3,sha256=witness,exact_bytes=True)))
    control = dict(id='clean', final=deepcopy(final), expected_witness_sha256=witness)
    row = dict(id='run', request=dict(binding,include_accepted_generation=True,output_sha256=source['outputs'].copy()),
               old_pid=1, new_pid=2, exit=-signal.SIGKILL, writer_before_return='pending',
               buffer_at_cut=buffered, discarded_buffer_sha256=buffered, events_ns=[1,2,3,4,5],
               inputs=source['inputs'].copy(), author_invocations=1, held_reply=pending,
               redelivery=committed, repeated=committed.copy(), before_release=[], at_cut=generation,
               after_restart=deepcopy(generation), after_replay=deepcopy(generation),
               after_completion=deepcopy(generation), exact_replay=deepcopy(public),
               final=final, approval_rows=1, decision_count=1, approval_reply='ok', approval_request_id='ok')
    retained = dict(source['outputs'], proposal_feedback_coverage=digest('bad'))
    failed = dict(agent_execution_id='previous', stage_execution_id='previous-stage', attempt_number=1,
                  failure_class='output_contract_mismatch',
                  failure_summary='proposal_feedback_coverage: Missing required fields: notes')
    diagnostic = dict(source_agent_execution_id='previous', source_stage_execution_id='previous-stage',
                      failures=[dict(output_name='proposal_feedback_coverage', contract_id='proposal_feedback_coverage_v1',
                                     missing_fields=['notes'], sha256=retained['proposal_feedback_coverage'])])
    api = dict(run_id='run', new_public=deepcopy(public), validation_failures=[failed],
               drafts_before_retry=[dict(agent_execution_id='previous', attempt_number=1,
                                         hashes=retained.copy(), expected_generation=1)],
               drafts_after_retry=[dict(binding,attempt_number=2,hashes=source['outputs'].copy())],
               generations_after_retry=[dict(r,stage_id='author',attempt_number=2) for r in generation],
               stale_competitor=dict(run_id='run',agent_execution_id='author',stage_execution_id='stage',
                   base=1,stale_base=0,changed_sha256=digest('competing'),
                   before=dict(key='first',conflict='WORKFLOW_OUTPUT_GENERATION_CONFLICT'),
                   parallel=dict(key='second',conflict='WORKFLOW_OUTPUT_IDEMPOTENCY_CONFLICT'),
                   winner=receipt.copy(), diagnostic=diagnostic, retained=retained))
    return row, source, control, api


class TrialEvidence(unittest.TestCase):
    def test_requires_pending_response_committed_once_before_kill_and_same_approval(self):
        row, source, control, _ = example()
        trial.verify_cut(row, source, control)
        changes = [
            ('exit', 0), ('new_pid', 1), ('writer_before_return', 'received'),
            ('buffer_at_cut', digest('other')), ('events_ns', [1,2,4,4,5]), ('events_ns', []),
            ('held_reply.accepted_generation', 2), ('redelivery.accepted_generation', None),
            ('repeated.accepted_generation', 3), ('request.include_accepted_generation', False),
            ('held_reply.status', 'accepted'), ('redelivery.expected_generation', 2),
            ('before_release', row['at_cut']), ('at_cut', []), ('after_restart.0.generation', 3),
            ('after_replay.0.agent_execution_id', 'other'), ('after_completion', row['at_cut'] * 2),
            ('approval_rows', 2), ('decision_count', 2), ('approval_reply', 'other'),
            ('inputs.idea_brief', digest('wrong')), ('author_invocations', 2),
            ('final.frozen_transport.artifact_transport', 'files'), ('final.workflow_snapshot_hash', 'other'),
            ('exact_replay.proposal_current.exact_bytes', False), ('final.records.proposal_current.generation', 4),
            ('final.peer.0.versioned_inputs.0.received_content_sha256', digest('wrong')),
            ('final.records.accepted_archive_receipt.sha256', digest('wrong'))]
        self.reject_mutations(row, changes, lambda r: trial.verify_cut(r, source, control))

    def test_requires_typed_stale_conflict_and_repaired_winner(self):
        api = example()[3]
        trial.verify_competitor(api)
        self.reject_mutations(api, [
            ('validation_failures.0.failure_summary', 'different'),
            ('stale_competitor.diagnostic.source_agent_execution_id', 'other'),
            ('stale_competitor.diagnostic.failures.0.missing_fields', ['different']),
            ('stale_competitor.diagnostic.failures.0.sha256', digest('unbound')),
            ('stale_competitor.retained.proposal_current', digest('different')),
            ('stale_competitor.before.conflict', 'WORKFLOW_OUTPUT_IDEMPOTENCY_CONFLICT'),
            ('stale_competitor.parallel.conflict', 'timeout'), ('stale_competitor.before.key', 'second'),
            ('stale_competitor.stale_base', 1), ('stale_competitor.stage_execution_id', 'other'),
            ('stale_competitor.winner.agent_execution_id', 'other'),
            ('stale_competitor.changed_sha256', api['new_public']['proposal_current']['sha256']),
            ('drafts_after_retry.0.idempotency_key', 'second'), ('generations_after_retry.0.attempt_number', 1),
            ('generations_after_retry.1.idempotency_key', 'first'), ('generations_after_retry', []),
            ('new_public.proposal_current.exact_bytes', False),
            ('new_public.proposal_revision_summary.generation', 3)], trial.verify_competitor)

    def test_repair_requires_the_archived_bytes_coverage_and_guard(self):
        import p117_acceptance as acceptance
        api = example()[3]
        api.update(final_status='completed', effects_count=0,
                   drafts_after_retry=[dict(api['drafts_before_retry'][0], idempotency_key='rejected'), *api['drafts_after_retry']],
                   published_coverage=dict(covered=9, all_required_exactly_once=True, deferred=['P070-OBSROLL-R4-003']),
                   old_public_after_retry={'proposal_current': dict(exact_bytes=True)})
        report = dict(binary_sha256='candidate', run=api, invalid_attempt=api['drafts_before_retry'][0]['hashes'].copy(),
                      corrected=dict(hashes=api['drafts_after_retry'][1]['hashes'].copy()),
                      accepted_prior=dict(coverage=dict(covered=8)),
                      allow_unchanged_existing=['proposal_current', 'proposal_revision_summary'],
                      backlog_guard=dict(negative_exits={'outputs/score_lift_backlog.json': -9,
                                                         'reviews/proposal/score-lift-backlog.json': -9}),
                      guard_driver_sha256=acceptance.sha256(Path(acceptance.observation.__file__)))

        def check(value):
            acceptance.check_archive({'kind': 'repair'}, value, 'candidate')
        check(report)
        self.reject_mutations(report, [
            ('invalid_attempt.proposal_current', digest('other')), ('corrected.hashes.proposal_current', digest('other')),
            ('run.final_status', 'blocked'), ('run.effects_count', 1), ('run.published_coverage.covered', 8),
            ('run.published_coverage.all_required_exactly_once', False), ('run.published_coverage.deferred', []),
            ('run.old_public_after_retry.proposal_current.exact_bytes', False), ('run.drafts_after_retry', api['drafts_after_retry'][1:]),
            ('run.stale_competitor.before.conflict', 'accepted'), ('allow_unchanged_existing', []),
            ('backlog_guard.negative_exits', {}), ('guard_driver_sha256', digest('other'))], check)

    def reject_mutations(self, valid, changes, check):
        for path, value in changes:
            with self.subTest(path=path):
                changed = deepcopy(valid)
                target = changed
                *steps, key = path.split('.')
                for step in steps:
                    target = target[int(step) if step.isdigit() else step]
                self.assertNotEqual(target[key], value)
                target[key] = value
                with self.assertRaises(ValueError):
                    check(changed)


if __name__ == '__main__':
    unittest.main()
