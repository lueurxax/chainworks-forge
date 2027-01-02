"""A route receipt cannot claim more than the stored journal of its run."""
import copy
import gzip
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
import uuid

import yaml

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import p117_readiness as ready
import p117_route_journal as journals
import p117_routes as routes
import p117_study_protocol as protocol
import review_storage_fixture as fixture
from p117_evidence import PRIOR
sys.path.append(str(PRIOR))
import common as historical

T = '2026-01-01T00:00:{:02d}+00:00'.format
BODY, NEXT = 'b' * 64, 'c' * 64


def preset(name='full_mvp_live'):
    """gate -> edit (loop of two) -> end, with one adapter action."""
    main, failure = name + '/nominal', name + '/edit/run/0/escalation/transport_failure'

    def stage(key, **changes):
        return {'id': key, 'trial': main, 'manual_gate': False, 'terminal': False, 'rejection_trial': None,
                'loop': None, 'loop_exhaustion_trial': None, **changes}
    action = {'id': name + '/edit/run/0', 'stage': 'edit', 'agent': 'writer', 'profile': 'small', 'dispatch': 'adapter',
              'task': {'kind': 'run', 'name': 'edit_file'}, 'success_trial': main, 'escalation_policy': 'ladder',
              'failure_trials': [failure, *(f'{name}/edit/run/0/third_provider/{t}' for t in ('stale_no_output', 'provider_quota_exhausted'))]}
    tiers = [{'tier_id': f't{i}', 'kind': 'backend_profile', 'backend_profile_id': p} for i, p in enumerate(('small', 'large', 'critical'))]
    return {'id': name, 'status': 'unverified', 'transport': 'versioned_api', 'nominal_trial': main,
            'api_admission': {'scope': 'shipped_new_run', 'status': 'admitted'}, 'nominal_stages': ['gate', 'edit', 'end'],
            'workflow_snapshot_sha256': 'a' * 64, 'catalog_snapshot_sha256': 'd' * 64, 'bindings': [action],
            'escalation_policies': [{'policy_id': 'ladder', 'tiers': [*tiers, {'tier_id': 'human_pause', 'kind': 'pause'}]}],
            'stages': [stage('gate', manual_gate=True, rejection_trial=name + '/gate/rejected'),
                       stage('edit', loop={'max': 2, 'counter': 'edits'}, loop_exhaustion_trial=name + '/edit/loop_exhausted'),
                       stage('end', terminal=True)],
            'routes': [{'from': a, 'ordinal': 0, 'to': b, 'when': 'true', 'trial': main, 'status': 'unverified'}
                       for a, b in (('gate', 'edit'), ('edit', 'end'))]}


def execution(key, start, *, status='completed', profile='small', stage='s2', failure=None, ledger=None):
    return {'id': key, 'stage_execution_id': stage, 'agent_id': 'writer', 'backend_profile_id': profile, 'status': status,
            'started_at': T(start), 'completed_at': T(start + 2), 'escalation_ledger_id': ledger, 'escalation_tier_id': None,
            'failure_kind': failure}


def invoke(key, generation, stage='s2'):
    return {'execution': key, 'stage_execution_id': stage, 'agent': 'writer', 'task': 'edit_file', 'data_plane': 'forge_api_v1',
            'granted_generation': generation, 'inputs': ['idea'], 'outputs': ['text'], 'last_error': None}


def nominal():
    return {
        'trial': 'full_mvp_live/nominal',
        'run': {'id': '00000000-0000-4000-8000-000000000001', 'status': 'completed', 'current_state': 'end', 'workflow_id': 'full_mvp_live',
                'transport': 'versioned_api', 'workflow_snapshot_hash': 'a' * 64, 'catalog_snapshot_hash': 'd' * 64},
        'stages': [{'id': f's{i}', 'stage_id': n, 'status': 'completed', 'iteration': 1} for i, n in enumerate(('gate', 'edit', 'end'), 1)],
        'executions': [execution('e1', 10)], 'invokes': [invoke('e1', 1)],
        'generations': [{'generation': 1, 'agent_execution_id': None, 'created_at': T(1)},
                        {'generation': 2, 'agent_execution_id': 'e1', 'created_at': T(11)}],
        'versions': [{'generation': 1, 'name': 'idea', 'sha256': BODY}, {'generation': 2, 'name': 'text', 'sha256': NEXT}],
        'artifacts': [{'id': 'v2', 'file_path': '/r/workflow-outputs/2/text', 'checksum_sha256': NEXT, 'agent_execution_id': 'e1'}],
        'approvals': [{'id': 'a1', 'stage_id': 'gate', 'decision': 'granted'}], 'escalations': [], 'conflicts': [],
        'cursors': [], 'calls': [{'agent_execution_id': 'e1', 'stage_execution_id': 's2', 'outcome': 'published'}],
        'restarts': [{'before': {'generation': 1}, 'after': {'generation': 1}, 'later_executions': 1}]}


def failure():
    """One transport failure, then a recovery on the next profile."""
    run = nominal()
    run['trial'] = 'full_mvp_live/edit/run/0/escalation/transport_failure'
    run['executions'] = [execution('e0', 5, status='failed', failure='transport', ledger='l1'), execution('e1', 10, profile='large')]
    run['invokes'] = [invoke('e0', 1), invoke('e1', 1)]
    run['escalations'] = [{'id': 'l1', 'trigger_raw': 'transport_failure'}]
    run['calls'].insert(0, {'agent_execution_id': 'e0', 'stage_execution_id': 's2', 'outcome': 'fault'})
    return run


def silence():
    """Two providers stay silent in a row, then the third one finishes the action."""
    run = nominal()
    run['trial'] = 'full_mvp_live/edit/run/0/third_provider/stale_no_output'
    run['executions'] = [{**execution(f'e{i}', 5 + 5 * i, status=status, profile=profile, failure=kind, ledger='l1'), 'escalation_tier_id': f't{i}'}
                         for i, (status, profile, kind) in enumerate((('failed', 'small', 'internal'), ('failed', 'large', 'internal'),
                                                                      ('completed', 'critical', None)))]
    run['invokes'] = [invoke(e['id'], 1) for e in run['executions']]
    run['generations'][1].update(agent_execution_id='e2', created_at=T(16))
    run['artifacts'][0]['agent_execution_id'] = 'e2'
    run['escalations'] = [{'id': 'l1', 'trigger_raw': 'stale_no_output', 'current_tier_id': 't2'}]
    run['calls'] = [{'agent_execution_id': e['id'], 'stage_execution_id': 's2', 'outcome': 'fault'} for e in run['executions']]
    return run


class Receipts(unittest.TestCase):
    def setUp(self):
        self.matrix = {'workflows': [preset(), preset('proposal_to_release')], 'profiles': [{'id': 'small'}],
                       'opt_in_repair': {'model': protocol.PIN}}
        self.trials = ready.route_trials(self.matrix)

    def derive(self, journal):
        rows, gaps = journals.receipts(journal, self.trials[journal['trial']], 'f' * 64)
        return {r['binding']: r for r in rows}, gaps

    def broken(self, journal, key, change, reason):
        changed = copy.deepcopy(journal)
        change(changed)
        rows, gaps = self.derive(changed)
        self.assertNotIn(key, rows, reason)
        self.assertRegex(gaps[key], reason)

    def test_nominal_run_proves_its_own_branches_only(self):
        rows, gaps = self.derive(nominal())
        self.assertEqual(gaps, {})
        self.assertEqual(rows['']['restart_verified'], True)
        self.assertEqual(rows['edge/gate/0']['edge'], ['gate', 0, 'edit'])
        self.assertEqual(rows['full_mvp_live/edit/run/0']['version_ids'], ['v2'])
        for key, change, reason in [
                ('', lambda j: j['restarts'].clear(), 'no verified restart'),
                ('', lambda j: j['restarts'][0]['after'].update(generation=0), 'no verified restart'),
                ('', lambda j: j['run'].update(status='blocked'), 'run stopped'),
                ('', lambda j: j['stages'].pop(1), 'another path'),
                ('edge/gate/0', lambda j: j['stages'].pop(1), 'edge not taken'),
                ('edge/gate/0', lambda j: j['cursors'].append({'selected_transition_id': 'gate__to__end__0'}), 'without the stage visits'),
                ('stage/edit', lambda j: j['stages'][1].update(status='running'), 'stage not completed'),
                ('full_mvp_live/edit/run/0', lambda j: j['artifacts'].clear(), 'no accepted version'),
                ('full_mvp_live/edit/run/0', lambda j: j['artifacts'][0].update(checksum_sha256=BODY), 'differs from its artifact'),
                ('full_mvp_live/edit/run/0', lambda j: j['invokes'][0].update(data_plane='files'), 'outside the versioned API'),
                ('full_mvp_live/edit/run/0', lambda j: j['executions'][0].update(backend_profile_id='large'), 'on its profile'),
                ('full_mvp_live/edit/run/0', lambda j: j['calls'].clear(), 'adapter was not observed'),
                ('stage/edit', lambda j: j['run'].update(transport='files'), 'another workflow or transport')]:
            self.broken(nominal(), key, change, reason)

    def test_failure_needs_its_trigger_and_an_unchanged_frontier(self):
        key = 'full_mvp_live/edit/run/0'
        row = self.derive(failure())[0][key]
        self.assertEqual((row['failed_execution'], row['recovered_execution'], row['recovered_profile']), ('e0', 'e1', 'large'))
        self.assertEqual({row[k] for k in ('accepted_before', 'accepted_at_failure', 'resumed_from')}, {1})
        for change, reason in [
                (lambda j: j['executions'].pop(0), 'injected failure was not recorded'),
                (lambda j: j['executions'][0].update(backend_profile_id='large'), 'registered profile'),
                (lambda j: j['executions'].pop(), 'no recovered execution'),
                (lambda j: j['executions'][1].update(started_at=T(4)), 'no recovered execution'),
                (lambda j: j['escalations'][0].update(trigger_raw='provider_quota_exhausted'), 'did not record this trigger'),
                (lambda j: j['calls'].pop(0), 'adapter was not observed')]:
            self.broken(failure(), key, change, reason)
        # A partial publication by the failed attempt stays visible to the check.
        leaked = failure()
        leaked['generations'][1].update(agent_execution_id='e0', created_at=T(6))
        leaked['generations'].append({'generation': 3, 'agent_execution_id': 'e1', 'created_at': T(11)})
        leaked['versions'].append({'generation': 3, 'name': 'text', 'sha256': NEXT})
        leaked['artifacts'][0].update(file_path='/r/workflow-outputs/3/text')
        row = self.derive(leaked)[0][key]
        self.assertNotEqual(row['accepted_before'], row['accepted_at_failure'])

    def test_two_failures_must_reach_the_third_provider_in_order(self):
        key = 'full_mvp_live/edit/run/0'
        rows, gaps = self.derive(silence())
        self.assertEqual(gaps, {})
        self.assertEqual((rows[key]['handoffs'], rows[key]['recovered_execution']), (['small', 'large', 'critical'], 'e2'))
        self.assertEqual(rows[key]['invoked_profiles'], ['critical', 'large', 'small'])
        for change, reason in [
                (lambda j: j['executions'].pop(1), 'tier order'),
                (lambda j: j['executions'][1].update(backend_profile_id='critical'), 'tier order'),
                (lambda j: j['executions'][2].update(backend_profile_id='large'), 'tier order'),
                (lambda j: j['executions'][2].update(escalation_tier_id=None), 'tier order'),
                (lambda j: j['executions'][1].update(escalation_ledger_id='other'), 'tier order'),
                (lambda j: j['escalations'][0].update(current_tier_id='t1'), 'tier order'),
                (lambda j: j['calls'].pop(), 'adapter was not observed'),
                (lambda j: j['calls'].pop(1), 'adapter was not observed')]:
            self.broken(silence(), key, change, reason)
        # One failure never counts as the longer chain.
        self.broken({**failure(), 'trial': silence()['trial']}, key,
                    lambda j: j['escalations'][0].update(trigger_raw='stale_no_output', current_tier_id='t1'), 'tier order')

    def test_the_supplier_fails_as_often_as_the_trial_asks(self):
        quota = 'full_mvp_live/edit/run/0/third_provider/provider_quota_exhausted'
        for trial, times in ((failure()['trial'], 1), (silence()['trial'], 2), (quota, 2)):
            made = routes.plan(trial, self.trials[trial])
            trigger = trial.rpartition('/')[2]
            self.assertEqual((made.fault['left'], made.fault['times'], made.fault['trigger']), (times, times, trigger))
            self.assertEqual('refuse' in made.fault, trigger == 'stale_no_output')

    def test_the_operator_retries_the_failed_agent_once_per_failure(self):
        class Lab:
            def __init__(self):
                self.client, self.asked, self.failures = self, [], []

            def call(self, _, request):
                self.asked.append(request.get('agent_execution_id'))

            def read(self, query, _):
                return [] if 'escalation_ledger' in query else [{'id': 'a1' if 'agent_executions' in query else 's1'}]
        for times, asked in ((1, ['a1', None, None]), (2, ['a1', 'a1', None])):
            lab = Lab()
            for retries in range(3):
                self.assertTrue(routes.recover(lab, lab, 'run', retries < times))
            self.assertEqual(lab.asked, asked)

    def test_refused_sessions_prove_only_an_exact_count(self):
        run = failure()
        run['calls'][0].update(agent_execution_id=None, outcome='session refused')
        self.assertIn('full_mvp_live/edit/run/0', self.derive(run)[0])
        self.broken(run, 'full_mvp_live/edit/run/0', lambda j: j['executions'].append(execution('e9', 5, status='failed')),
                    'adapter was not observed')

    def test_rejection_and_loop_budget_need_the_stored_decision(self):
        run = {**nominal(), 'trial': 'full_mvp_live/gate/rejected'}
        self.assertIn('rejected/gate', self.derive(run)[1])
        run['approvals'][0]['decision'] = 'rejected'
        self.assertEqual(self.derive(run)[0]['rejected/gate']['approval_id'], 'a1')
        run = {**nominal(), 'trial': 'full_mvp_live/edit/loop_exhausted', 'conflicts': [{'id': 'c'}]}
        run['run']['status'] = 'blocked'
        self.assertRegex(self.derive(run)[1]['loop_exhausted/edit'], '1 of 2 rounds')
        run['stages'].append({'id': 's4', 'stage_id': 'edit', 'status': 'completed', 'iteration': 2})
        self.assertEqual(self.derive(run)[0]['loop_exhausted/edit']['stage_execution_id'], 's4')
        self.broken(run, 'loop_exhausted/edit', lambda j: j['conflicts'].clear(), 'did not stop on its budget')

    def test_published_receipts_must_equal_their_journals(self):
        with tempfile.TemporaryDirectory() as name:
            path = Path(name) / 'route-journals.jsonl.gz'

            def publish(*runs):
                lines = [journals.canonical(run) for run in runs]
                with gzip.open(path, 'wt', encoding='utf-8') as stream:
                    stream.writelines(line + '\n' for line in lines)
                rows = [r for run, line in zip(runs, lines)
                        for r in journals.receipts(run, self.trials[run['trial']], journals.sha(line))[0]]
                return {'journals_sha256': ready.sha256(path), 'receipts': rows}
            second = failure()
            second['run']['id'] = '00000000-0000-4000-8000-000000000002'
            good = publish(nominal(), second)
            ready.route_receipts(path, self.matrix, good)
            forged = copy.deepcopy(good)
            forged['receipts'][0]['run_id'] = second['run']['id']
            for bad in (forged, {**good, 'receipts': good['receipts'][1:]}, {**good, 'journals_sha256': '0' * 64}):
                with self.assertRaises(ValueError):
                    ready.route_receipts(path, self.matrix, bad)
            for runs in ((nominal(), nominal()), (nominal(), failure())):
                with self.assertRaises(ValueError):
                    ready.route_receipts(path, self.matrix, publish(*runs))



class OperatorDecisionTest(unittest.TestCase):
    MANIFEST = '{"version_id":"v2"}'
    SAVED = {'subject_id': 'a1', 'presentation_contract': 'immutable_v1', 'presentation_state': 'ready', 'request_version': 2,
             'bundle_sha256': journals.sha(MANIFEST), 'readback_ref': 'run://r1/human-files/v2/manifest'}

    def client(self, *lists):
        """Answers approvals.list with the given lists in turn and serves one saved manifest."""
        answers, opened = iter(lists), []

        def rpc(method, params):
            opened.append((method, params['uri']))
            return {'contents': [{'text': json.dumps({'manifest_utf8': self.MANIFEST})}]}
        return SimpleNamespace(call=lambda name, arguments: next(answers), rpc=rpc, opened=opened)

    def test_an_immutable_approval_is_decided_on_its_opened_version(self):
        preparing = {'subject_id': 'a1', 'presentation_contract': 'immutable_v1', 'presentation_state': 'preparing'}
        client = self.client([], [preparing], [{'subject_id': 'other'}, self.SAVED])
        request = fixture.approval_request(client, 'a1', 'reject')
        uuid.UUID(request.pop('caller_request_id'))
        self.assertEqual(request, {'approval_id': 'a1', 'resolution': 'reject', 'request_version': 2,
                                   'bundle_sha256': journals.sha(self.MANIFEST)})
        self.assertEqual(client.opened, [('resources/read', 'run://r1/human-files/v2/manifest')])

    def test_changed_material_is_not_decided(self):
        with self.assertRaisesRegex(RuntimeError, 'saved manifest'):
            fixture.approval_request(self.client([{**self.SAVED, 'bundle_sha256': '0' * 64}]), 'a1', 'approve')

    def test_an_older_approval_names_no_version(self):
        client = self.client([{'subject_id': 'a1', 'presentation_contract': 'legacy'}])
        self.assertEqual(set(fixture.approval_request(client, 'a1', 'approve')), {'approval_id', 'resolution', 'caller_request_id'})
        self.assertEqual(client.opened, [])

    def test_the_stock_workflow_keeps_its_immutable_approval_on_the_versioned_api(self):
        stock = yaml.safe_load((routes.ROOT / 'examples/workflows/full-mvp-live.yaml').read_text())
        for module in (fixture, historical):
            frozen = module.versioned_workflow(copy.deepcopy(stock))
            self.assertEqual(frozen['workflow']['execution']['artifact_transport'], 'versioned_api')
            self.assertEqual([state['presentation_contract'] for state in frozen['states'].values()
                              if 'presentation_contract' in state], ['immutable_v1'], module.__name__)
            bare = module.versioned_workflow({'workflow': {}, 'states': {}})
            self.assertEqual(bare['workflow']['execution'], {'artifact_transport': 'versioned_api'})


if __name__ == '__main__':
    unittest.main()
