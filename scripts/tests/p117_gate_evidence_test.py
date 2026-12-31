"""Gate claims require the named executed predicate and a registered candidate."""
from contextlib import closing, nullcontext
import importlib.util
from pathlib import Path
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
spec = importlib.util.spec_from_file_location('gate', SCRIPTS / 'p117-gate.py')
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class PostgresOwnershipTests(unittest.TestCase):
    def test_only_a_new_store_is_provisioned_before_use(self):
        from p117_postgres import NewStore
        calls = []

        class Owner:
            def __init__(self):
                self.store_id = "fresh"
                self.process = None
                self.recovery_point = None

            def admin(self, operation):
                calls.append(operation)
                return dict(verified=True, owner=self.store_id, operation=operation)

            def start(self):
                calls.append("start")

        class Lab(NewStore, Owner):
            pass

        lab = Lab()
        lab.start()
        lab.start()
        self.assertEqual(calls, ["provision", "start", "start"])

    def test_foreign_or_unverified_provision_receipt_fails_closed(self):
        from p117_postgres import NewStore
        closed = []

        class Owner:
            store_id, process, recovery_point = "mine", None, None

            def __init__(self, value):
                self.value = value

            def admin(self, operation):
                return dict(dict(verified=True, operation=operation, owner=self.store_id), **self.value)

            def close(self):
                closed.append(True)

        class Lab(NewStore, Owner):
            pass

        for value in (dict(owner="other"), dict(verified=False), dict(operation="recover")):
            with self.assertRaises(RuntimeError):
                Lab(value)
        self.assertEqual(len(closed), 3)


class HostPortTests(unittest.TestCase):
    """A ready server is useless to the tests until its published port forwards."""

    def setUp(self):
        import runpy
        import socket
        self.answers = runpy.run_path(str(SCRIPTS / 'review-storage-postgres.py'))['host_port_answers']
        self.listener = socket.create_server(('127.0.0.1', 0))
        self.addCleanup(self.listener.close)
        self.port = self.listener.getsockname()[1]

    def test_silent_or_closed_port_is_not_ready(self):
        # The kernel accepts this connection, but nobody forwards the request.
        self.assertFalse(self.answers(self.port, .2))
        self.listener.close()
        self.assertFalse(self.answers(self.port, .2))

    def test_a_new_attempt_recovers_after_a_stuck_connection(self):
        import threading
        requests = []

        def forward_second_connection():
            stuck, _ = self.listener.accept()
            with stuck, self.listener.accept()[0] as peer:
                requests.append(peer.recv(8))
                peer.sendall(b'N')

        proxy = threading.Thread(target=forward_second_connection, daemon=True)
        proxy.start()
        self.assertFalse(self.answers(self.port, .2))
        self.assertTrue(self.answers(self.port, 2))
        proxy.join(2)
        self.assertEqual(requests, [bytes.fromhex('0000000804d2162f')])


class FixtureLifetimeTests(unittest.TestCase):
    def setUp(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location('review_storage_postgres', SCRIPTS / 'review-storage-postgres.py')
        self.fixture = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.fixture)

    def test_a_slow_docker_answer_is_a_missed_attempt_inside_the_same_deadline(self):
        import subprocess
        from unittest.mock import Mock, patch
        slow = subprocess.TimeoutExpired('docker exec', 3)
        with patch.object(self.fixture.subprocess, 'run', side_effect=[slow, Mock(returncode=1), Mock(returncode=0)]) as run, \
                patch.object(self.fixture, 'host_port_answers', side_effect=[False, True]) as port:
            self.fixture.await_server('cid', 5432)
        self.assertEqual((run.call_count, port.call_count), (3, 2))
        with patch.object(self.fixture.subprocess, 'run', side_effect=slow), \
                self.assertRaisesRegex(RuntimeError, 'PostgreSQL startup timed out'):
            self.fixture.await_server('cid', 5432, 0)
        with patch.object(self.fixture.subprocess, 'run', return_value=Mock(returncode=0)), \
                patch.object(self.fixture, 'host_port_answers', return_value=False), \
                self.assertRaisesRegex(RuntimeError, 'PostgreSQL host port timed out'):
            self.fixture.await_server('cid', 5432, 0)

    def test_a_failed_stop_never_hides_the_failure_that_ended_the_fixture(self):
        import contextlib
        import io
        import subprocess
        stops = []

        def stop():
            stops.append(1)
            raise subprocess.TimeoutExpired('docker stop', 30)
        with contextlib.redirect_stderr(io.StringIO()) as said, self.assertRaisesRegex(ValueError, 'original'):
            with self.fixture.stopped_after_use(stop):
                raise ValueError('original')
        self.assertIn('docker stop', said.getvalue())
        with self.assertRaises(subprocess.TimeoutExpired):
            with self.fixture.stopped_after_use(stop):
                pass
        self.assertEqual(len(stops), 2)


class GateEvidenceTests(unittest.TestCase):
    def test_stock_workspace_uses_only_registered_rollout_fixtures(self):
        import hashlib
        import p117_acceptance as acceptance
        from unittest.mock import Mock
        lab = Mock()
        lab.put.side_effect = lambda data: hashlib.sha256(data).hexdigest()
        entries = acceptance.stock_workspace_evidence(lab)
        self.assertEqual({Path(p).name for p in entries}, {
            'missing-operator-decision-fields.json', 'missing-hold-and-rollback.json',
            'p084-full-surface.fixture.json'})
        self.assertEqual(lab.put.call_count, 3)
        lab.put.side_effect = lambda data: '0' * 64
        with self.assertRaisesRegex(ValueError, 'rollout fixture'):
            acceptance.stock_workspace_evidence(lab)

    def outage(self, names):
        rows = gate.case_evidence([{'id': name, 'exit_code': 0, 'executed_tests': 1, 'passed_tests': names}
                                   for name in ('versioned-engine', 'workflow-output-store')])
        return next(r for r in rows if r['case_id'] == 'required-api-read-outage')

    def test_unrelated_success_never_credits_outage(self):
        self.assertEqual(self.outage(['unrelated'])['native_regressions'], 'not_proven')

    def test_outage_evidence_names_exact_test_and_remaining_predicates(self):
        name = 'orchestrator::tests::versioned_boundary_outputs::p117_required_read_outage_preserves_exact_generation_and_blocks_boundary'
        row = self.outage([name, 'p117_right_operand_requires_readable_record_and_field',
                           'p117_branch_uses_one_frontier_for_operator_override_and_accepted_records'])
        self.assertEqual(row['native_regressions'], 'partial')
        self.assertEqual(row['predicates'][0]['executed_test'], name)
        self.assertTrue(row['remaining'])

    @staticmethod
    def scoped_run():
        names = ('seed','author','approve','observe','done')
        stages = [dict(stage_id=name, id=str(i), attempt_number=1, status='completed',
                       settlement_kind='completed', failure_reason=None) for i,name in enumerate(names)]
        return dict(id='r', observation_deadline_reached=False,
                   route=[['seed','running'],['approve','waiting_approval'],['done','completed']],
                   final=dict(id='r', status='completed', state='done', stages=stages))

    def test_archive_uses_exact_stage_attempts_even_between_polls(self):
        import copy
        from p117_acceptance import check_scoped_route
        row = self.scoped_run()
        stages = row['final']['stages']
        check_scoped_route(row)
        for replacement in (stages[1:], stages+[stages[-1]], stages[::-1],
                            [dict(stages[0], attempt_number=2), *stages[1:]],
                            [dict(stages[0], id='1'), *stages[1:]],
                            [dict(stages[0], settlement_kind='failed'), *stages[1:]]):
            bad = copy.deepcopy(row)
            bad['final']['stages'] = replacement
            with self.assertRaises(ValueError):
                check_scoped_route(bad)
        row['route'].insert(2,['seed','running'])
        with self.assertRaises(ValueError):
            check_scoped_route(row)

    def test_gate_pins_bytes_and_rejects_replaced_candidate(self):
        from p117_evidence import sha256, pin_candidate, verify_candidate
        with tempfile.TemporaryDirectory() as name:
            folder = Path(name)
            build = folder / 'built'
            build.write_bytes(b'current binary')
            candidate = pin_candidate(build, None, folder / 'candidate')
            checksum = sha256(candidate)
            build.write_bytes(b'later build')
            verify_candidate(candidate, checksum)
            self.assertEqual(candidate.read_bytes(), b'current binary')
            candidate.chmod(0o700)
            candidate.write_bytes(b'changed')
            with self.assertRaises(ValueError):
                verify_candidate(candidate, checksum)
            with self.assertRaises(ValueError):
                pin_candidate(build, candidate, folder / 'wrong')

    def test_trial_failure_keeps_every_hold_and_the_native_verdict(self):
        from p117_evidence import obligations, update_obligation
        rows = obligations()
        update_obligation(rows, 'DB1', 'failed', 'current p99 exceeded')
        self.assertEqual(rows['DB1']['status'], 'failed')
        self.assertEqual(set(rows), {'E1','E2','E3','E4','DB1','DB2','DB3','profile_matrix','remote_ui'})
        self.assertEqual(rows['E4']['status'], 'not_proven')
        self.assertEqual(rows['DB3']['status'], 'not_proven')

    def test_shared_lab_supplies_fixtures_under_the_path_archived_proposals_name(self):
        import hashlib
        from review_storage_fixture import Lab

        body = b'archived fixture'
        digest = hashlib.sha256(body).hexdigest()
        for name, allowed in [('docs/evidence/rollout-contract/negative/a.json', True),
                              ('control-plane/contracts/rollout/negative/a.json', True),
                              ('docs/evidence/other/a.json', False),
                              ('docs/evidence/rollout-contract/../../../../a.json', False)]:
            with self.subTest(name=name), tempfile.TemporaryDirectory() as directory:
                lab = object.__new__(Lab)
                lab.root, lab.workspaces, lab.matrix = Path(directory), [], Path(directory) / 'no-matrix'
                (lab.root / 'workspaces').mkdir()
                (lab.root / 'payloads').mkdir()
                (lab.root / 'payloads' / digest).write_bytes(body)
                # The missing matrix stops the start right after the fixtures are written.
                with self.assertRaises(FileNotFoundError if allowed else ValueError):
                    lab.spawn('case', {}, '', {'workspace_evidence': {name: digest}}, '')
                if allowed:
                    self.assertEqual((lab.root / 'workspaces/case' / name).read_bytes(), body)

    def test_source_fence_includes_active_trial_inputs(self):
        from p117_evidence import source_manifest
        manifest = source_manifest()
        for name in ['scripts/cargo-managed','scripts/lint-rollout-contract','scripts/with-build-scratch',
                     'control-plane/crates/acp/tests/fixtures/xcode_headless_i1/main.c',
                     'scripts/p117/history/native-cutover/verify_load.py',
                     'scripts/p117/default-api/stock_route.py']:
            self.assertIn(name, manifest)

    def test_source_fence_distinguishes_generated_run_exports_and_auth_from_fixtures(self):
        import p117_evidence as evidence
        from unittest.mock import patch

        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            # Keep the real pinned contract and replay inputs available to the public manifest.
            (root / 'docs').symlink_to(evidence.ROOT / 'docs', target_is_directory=True)
            paths = {key: root / getattr(evidence, key).relative_to(evidence.ROOT)
                     for key in ('CONTRACT', 'PRIOR', 'STOCK', 'ARCHIVE_REG', 'HISTORY')}
            paths['ROOT'] = root
            def write(relative, data):
                path = root / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)

            for source in ('control-plane/Cargo.toml', 'control-plane/Cargo.lock',
                           'rust-toolchain.toml', 'ChainworksForgeInfo.plist'):
                write(source, b'source')
            run = 'control-plane/crates/engine/.chainworks/runs/9271cf68-b4ad-4314-9f06-048680a7a5a0'
            mcp = run.replace('/engine/', '/mcp-server/')
            generated = [f'{mcp}/state/run-state.json', f'{mcp}/artifacts/active-index.json',
                         f'{run}/state/run-state.json', f'{run}/artifacts/active-index.json',
                         f'{run}/state/run-state.json.tmp', f'{run}/artifacts/active-index.json.tmp',
                         'control-plane/crates/daemon/principals.json']
            fixtures = ['control-plane/crates/daemon/tests/fixtures/principals.json',
                        'control-plane/test-support/pg-test-support/src/lib.rs',
                        f'{mcp}/state/schema.json',
                        f'{run}/state/schema.json',
                        'control-plane/crates/engine/.chainworks/runs/example/state/run-state.json',
                        f'{run.replace("/engine/", "/engine/tests/fixtures/")}/artifacts/active-index.json',
                        'control-plane/crates/engine/src/orchestrator.rs']
            for path in fixtures:
                write(path, b'original')
            with patch.multiple(evidence, **paths):
                before = evidence.source_manifest()
                for path in generated:
                    write(path, b'synthetic runtime data')
                after = evidence.source_manifest()
                self.assertEqual(set(after) - set(before), set())
                self.assertEqual(evidence.manifest_digest(before), evidence.manifest_digest(after))
                for path in fixtures:
                    write(path, b'changed source')
                changed = evidence.source_manifest()
                self.assertEqual({p for p in changed if after.get(p) != changed[p]}, set(fixtures))
                self.assertNotEqual(evidence.manifest_digest(changed), evidence.manifest_digest(before))

    def test_replay_transport_and_validation_bytes_are_registered(self):
        import hashlib
        from p117_evidence import ROOT, source_manifest

        manifest = source_manifest()
        for module in ('transport.py', 'validation.py'):
            path = Path('scripts/p117/history/replay') / module
            with self.subTest(module=module):
                expected = hashlib.sha256((ROOT / path).read_bytes()).hexdigest()
                self.assertEqual(manifest.get(path.as_posix()), expected)

    def test_native_verdict_uses_its_reported_final_source_sample(self):
        import json
        from unittest.mock import patch

        original = {'source': 'before'}
        changed = {'source': 'after'}
        # A third sample can differ from the one taken when native checks finish.
        for samples in ([original, original, changed], [original, changed, changed]):
            with self.subTest(samples=samples), tempfile.TemporaryDirectory() as name:
                out = Path(name) / 'report'
                with (patch.object(gate, 'source_manifest', side_effect=samples),
                      patch.object(gate, 'isolated_postgres', return_value=nullcontext()),
                      patch.object(gate, 'TESTS', []),
                      patch.object(gate, 'case_evidence', return_value=[]),
                      patch.object(gate, 'run', return_value={'exit_code': 0}),
                      patch.object(sys, 'argv', ['gate', '--out', str(out)])):
                    status = gate.main()
                report = json.loads((out / 'report.json').read_text())
                drifted = report['final_source_sha256'] != report['source_sha256']
                self.assertEqual(report['final_source_sha256'], gate.manifest_digest(samples[1]))
                self.assertEqual(status, 1 if drifted else 0)
                self.assertEqual(report['behavioral_status'], 'fail' if drifted else 'pass')
                self.assertEqual('source_changed_during_native_checks' in report['behavioral_failures'], drifted)
                self.assertEqual(report['acceptance_trial_status'], 'not_run')
                self.assertEqual(report['trial_failures'], [])

    def test_release_captures_receipts_once_during_historical_stop_and_close(self):
        import contextlib
        import json
        import sqlite3
        from unittest.mock import patch
        import p117_acceptance as acceptance

        with patch.object(sys, 'path', [str(acceptance.PRIOR), *sys.path]):
            suffix = importlib.import_module('release_suffix')
        run_arm = suffix.run_arm
        bundle, receipt, keys = 'release_bundle_manifest', 'connect_upload_receipt', 'native_upload_keys'
        records = {bundle: {'checksum_sha256': 'digest', 'size_bytes': 5}, receipt: {'artifact_id': 'id'}}

        class EndFixtureWork(Exception):
            pass

        # Run the archived run_arm's real finally and inherited Fixture.close.
        # Only the workflow work and the responding services are substituted.
        def finish_arm(binary, mode, row, keep, release_fault=None):
            self.assertFalse(keep)
            row.update(run_id='run', checks={'fixture_complete': True})
            try:
                run_arm(binary, mode, row, keep)
            except EndFixtureWork:
                pass

        def capture(lab, module, mode, arm):
            if mode != 'files':
                acceptance.capture_release_receipts(lab, module.version, arm['run_id'], arm)

        @contextlib.contextmanager
        def receiver(storage):
            storage.mkdir()
            with closing(sqlite3.connect(storage / 'receiver.db')) as db, db:
                db.executescript('CREATE TABLE requests(operation); CREATE TABLE uploads(operation, sha256, byte_length, upload_id);')
                if storage.name == 'receiver-api':
                    db.execute("INSERT INTO requests VALUES ('key')")
                    db.execute("INSERT INTO uploads VALUES ('key','digest',5,'id')")
            yield 'http://fixture.invalid'

        for failed_read in (None, bundle, receipt, keys):
            with self.subTest(failed_read=failed_read), tempfile.TemporaryDirectory() as name:
                root = Path(name)
                candidate = root / 'candidate'
                candidate.write_bytes(b'local candidate')
                calls, roots = [], []

                class Lab(suffix.Lab):
                    def __init__(self, _):
                        self.root = Path(tempfile.mkdtemp(dir=root))
                        roots.append(self.root)
                        self.provider = self.root / 'peer'
                        self.client = self
                        self.online = True

                    def start(self):
                        raise EndFixtureWork

                    def stop(self):
                        self.online = False

                    def record_read(self, operation):
                        calls.append(operation)
                        if not self.online:
                            raise ConnectionRefusedError('daemon already stopped')
                        if operation == failed_read:
                            raise RuntimeError(f'missing {operation}')

                    def rpc(self, method, params):
                        operation = params['uri'].rsplit('/', 1)[1]
                        self.record_read(operation)
                        record = {'content': json.dumps(records[operation])}
                        return {'contents': [{'text': json.dumps(record)}]}

                    def read(self, sql, args):
                        self.record_read(keys)
                        return [{'idempotency_key': 'key'}]

                with (patch.object(acceptance, 'receiver', receiver), patch.object(acceptance.DeliveryFixtures, 'lab_type', return_value=Lab),
                      patch.object(acceptance, 'capture_controlled_release', capture),
                      patch.object(suffix, 'run_arm', finish_arm), patch.object(sys, 'path', list(sys.path))):
                    result = acceptance.release(candidate, root, acceptance.sha256(candidate))
                arm = result['arms']['api']
                expected_calls = [bundle, receipt, keys]
                if failed_read:
                    expected_calls = expected_calls[:expected_calls.index(failed_read) + 1]
                    self.assertEqual(arm['error'], f'RuntimeError: missing {failed_read}')
                else:
                    self.assertNotIn('error', arm)
                    self.assertTrue(all(not path.exists() for path in roots))
                    self.assertTrue(all('fixture_root' not in a for a in result['arms'].values()))
                self.assertEqual(calls, expected_calls * 2)
                self.assertEqual(arm['receiver_verified'], failed_read is None)
                # The historical oracle accepted zero file-side requests. Even
                # a successfully captured API receipt cannot satisfy that pair.
                self.assertFalse(result['controlled_release_passed'])

    def test_release_requires_matched_parents_approval_commit_and_receiver_including_recovery(self):
        import copy
        import p117_acceptance as acceptance

        baseline = dict(base='base', receiver_parent='base', receiver_commit='commit', tree='tree',
                        workflow_without_transport_sha256='wf', catalog_snapshot_sha256='catalog',
                        logical_approvals=[('release', 'granted')], logical_hashes={'approved_proposal': 'sha'},
                        logical_parents={'approved_proposal': ['proposal_current']},
                        canonical_results={'release_result': {'files_changed': 1}},
                        checks={'complete': True}, outcome={'status': 'completed', 'state': 'state_12_workflow_complete'},
                        receiver_verified=True, receiver_bytes_verified=True, receiver_updates=['commit'],
                        independent_receiver_actions=1, independent_receiver_requests=1)
        arms = {name: copy.deepcopy(baseline) for name in acceptance.RELEASE_ARMS}
        self.assertTrue(all(acceptance.compare_release_arms(arms).values()))
        for mode, name, changed in (
                ('files', 'independent_receiver_requests', 0), ('api', 'independent_receiver_requests', 2),
                ('files', 'receiver_bytes_verified', False), ('api', 'receiver_commit', 'other'),
                ('files', 'logical_parents', {}), ('api', 'logical_hashes', {'approved_proposal': 'other'}),
                ('api-recovery', 'logical_approvals', []), ('api-recovery', 'checks', {'lost_reply': False}),
                ('api-recovery', 'canonical_results', {'release_result': {'files_changed': 2}})):
            with self.subTest(mode=mode, name=name):
                trial = copy.deepcopy(arms)
                trial[mode][name] = changed
                self.assertFalse(all(acceptance.compare_release_arms(trial).values()))

    def test_api_pair_is_judged_apart_from_the_file_control_and_poisoned_storage_fails(self):
        import copy
        import p117_acceptance as acceptance

        def readback(freshness):
            return {'delivery_receipt': {'rollout_contract_readback': {'p087_per_projection_freshness': freshness}}}
        arm = dict({name: 'same' for name in acceptance.RELEASE_EQUALITIES}, canonical_results=readback('unproven'),
                   checks={'complete': True}, outcome={'status': 'completed', 'state': 'state_12_workflow_complete'},
                   receiver_verified=True, receiver_bytes_verified=True, receiver_updates=['commit'],
                   independent_receiver_actions=1, independent_receiver_requests=1)
        arms = {name: copy.deepcopy(arm) for name in acceptance.RELEASE_ARMS}
        self.assertEqual(acceptance.failed_release_checks(acceptance.compare_release_arms(arms)), [])
        # A disturbed file control still fails the release, never the independent API pair.
        arms['files']['canonical_results'] = readback('degraded')
        self.assertEqual(acceptance.failed_release_checks(acceptance.compare_release_arms(arms)),
                         ['equal_canonical_results', 'projections_not_poisoned'])
        self.assertTrue(all(acceptance.compare_release_arms(arms, acceptance.API_RELEASE_ARMS).values()))
        # Equality alone would accept the same fault in every arm.
        for name in arms:
            arms[name]['canonical_results'] = readback('degraded')
        for scope in (acceptance.RELEASE_ARMS, acceptance.API_RELEASE_ARMS):
            self.assertEqual(acceptance.failed_release_checks(acceptance.compare_release_arms(arms, scope)),
                             ['projections_not_poisoned'])
        del arms['api-recovery']
        with self.assertRaises(KeyError):
            acceptance.compare_release_arms(arms, acceptance.API_RELEASE_ARMS)

    def test_release_rehashes_actual_receiver_archive_and_rejects_replaced_bytes(self):
        import hashlib
        import io
        import tarfile
        import p117_acceptance as acceptance

        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            path = root / 'product.tar'
            with tarfile.open(path, 'w') as archive:
                product = tarfile.TarInfo('./Fixture')
                product.size = 3
                archive.addfile(product, io.BytesIO(b'abc'))
            digest = acceptance.sha256(path)
            upload_id = hashlib.sha256(('operation:' + digest).encode()).hexdigest()
            path = path.rename(root / upload_id)
            observation = {'operation': 'operation', 'sha256': digest,
                           'upload_id': upload_id, 'byte_length': path.stat().st_size}
            arm = {'receiver_verified': True, 'received': [observation]}
            self.assertTrue(acceptance.controlled_receiver_bytes(root, arm))
            path.write_bytes(b'X' * path.stat().st_size)
            self.assertFalse(acceptance.controlled_receiver_bytes(root, arm))

    def test_file_window_waits_for_projection_and_preserves_a_failed_fixture(self):
        import json
        from unittest.mock import patch, Mock
        import p117_workload as workload
        import p117_postgres_window as window

        lab = Mock()
        lab.read.side_effect = [[dict(accepted=2, indexed=1)], [dict(accepted=2, indexed=2)]]
        with patch.object(window.time, 'sleep') as sleep:
            window.wait_for_projection(lab, [('r', None)], 'files', 1)
            sleep.assert_called_once_with(.1)
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            candidate = root / 'candidate'
            candidate.write_bytes(b'local test candidate')
            output = root / 'window.json'
            lab.read.side_effect = None
            lab.read.return_value = [dict(artifact_id=1), dict(artifact_id=2)]
            lab.root = root
            driver = Mock()
            driver.TrialLab.return_value = lab
            with (patch('p117_load_trace.storage_driver', return_value=driver),
                  patch.object(workload, 'isolated_postgres', return_value=nullcontext(('owned', 6543))),
                  patch.object(window, 'run_window', side_effect=ValueError('public receipt mismatch'))):
                with self.assertRaisesRegex(ValueError, 'public receipt mismatch'):
                    workload.run_window(candidate, workload.sha256(candidate), output, 1, 'F')
                self.assertEqual(len(json.loads((root / 'window-fixture/artifact-index.json').read_text())), 2)
                lab.observer.close.assert_called_once()
                lab.close.assert_called_once()

    def test_load_setup_binds_each_real_gate_attempt(self):
        from unittest.mock import Mock
        from p117_postgres_window import operator_plans
        targets = [{'approve': {'args': {'approval_id': 'a'}, 'stage': 's', 'run': 'r'}}]
        for api in (False, True):
            for prior in (None, 's', 'other'):
                with self.subTest(api=api, prior=prior):
                    lab, driver, db = Mock(), Mock(), Mock()
                    lab.offline.return_value = nullcontext(db)
                    db.execute.return_value.fetchone.side_effect = [(prior,), ('s',)]
                    driver.postgres_operator_plans.return_value = (
                        [dict(approval_id='a', stage_after=prior or 's')] if api else [])
                    if prior == 'other':
                        with self.assertRaisesRegex(ValueError, 'attempt'):
                            operator_plans(driver, lab, 'source', targets)
                        lab.start.assert_not_called()
                    else:
                        operator_plans(driver, lab, 'source', targets)
                        lab.start.assert_called_once()
                    inserts = [c.args[1] for c in db.execute.call_args_list if c.args[0].startswith('INSERT')]
                    self.assertEqual(inserts, [('a', 's')] if not api and prior is None else [])

    def test_archive_profiles_are_confined_to_known_fixture_roles(self):
        import json
        from p117_postgres import archive_catalog
        base = {'backend_profiles': {
                    'fixture': {'provider': 'auggie', 'mcp': []},
                    'fixture_claude': {'provider': 'claude', 'mcp': []}},
                'agents': [{'id': 'writer', 'backend_profile': 'qwen4'},
                           {'id': 'historical', 'backend_profile': 'fixture'}]}
        raw = json.dumps(base)
        live = {'workflow': {'id': 'full-mvp-live'}}
        self.assertEqual(archive_catalog(live, raw), raw)
        for name in ('p117_editor', 'p117_archive_continuation'):
            wf = {'workflow': {'id': name}}
            actual = json.loads(archive_catalog(wf, raw))
            self.assertEqual(actual['backend_profiles'], base['backend_profiles'])
            self.assertEqual(actual['agents'], [base['agents'][0],
                {'id': 'historical', 'backend_profile': 'fixture_claude'}])
            for role in ('fixture', 'fixture_claude'):
                changed = json.loads(raw)
                changed['backend_profiles'][role]['mcp'] = ['unexpected']
                with self.assertRaisesRegex(ValueError, 'profile changed'):
                    archive_catalog(wf, json.dumps(changed))

    def test_permanent_owner_fence_stops_incomplete_window(self):
        from p117_postgres_window import reject_fenced_owner
        with tempfile.TemporaryDirectory() as name:
            path = Path(name)/'daemon.log'
            previous = b' WARN engine::executor: session_commit_unknown_restart_required\n'
            path.write_bytes(previous + b' INFO peer: session_store_restart_required\n')
            reject_fenced_owner(path, len(previous))
            with self.assertRaisesRegex(RuntimeError,'restart required'):
                reject_fenced_owner(path, 0)
            path.write_bytes(b' ERROR engine::executor::advance_ownership: Owned AdvanceRun failed '
                             b'error=ledger_readback_error: session_store_restart_required\n')
            with self.assertRaisesRegex(RuntimeError,'restart required'):
                reject_fenced_owner(path, 0)

    def test_recovery_barrier_counts_completion_for_exact_fixture_only(self):
        from p117_postgres_window import startup_completions
        import uuid
        a, b = str(uuid.uuid4()), str(uuid.uuid4())
        prefix = '\x1b[32m INFO\x1b[0m db::repos::projections: '
        self.assertEqual(list(startup_completions([
            prefix + 'Rebuilt run_summary projection run_id=' + a,
            prefix + 'Full projection rebuild complete run_id=' + a,
            prefix + 'Startup projection rebuilt in PostgreSQL run_id=' + b,
            prefix + 'Full projection rebuild complete run_id=' + b[:10],
        ])), [a, b])
        with self.assertRaisesRegex(RuntimeError, 'projection failed'):
            list(startup_completions(['WARN engine::recovery: Failed to rebuild startup read projections']))

    def test_archive_adapter_translates_both_diagnostics_only(self):
        from p117_postgres import archive_query
        for column, key in (('v.record_json', 'output_results'),
                            ('d.discovery_diagnostics_json', 'decisions')):
            sql = f"SELECT j.value->>'$.status' FROM records JOIN json_each({column},'$.{key}') j WHERE run_id=?"
            self.assertEqual(archive_query(sql), f"SELECT j.value->>'status' FROM records CROSS JOIN LATERAL jsonb_array_elements({column}::jsonb->'{key}') j(value) WHERE run_id=?")
        self.assertEqual(archive_query("SELECT '$.status'"), "SELECT '$.status'")

    def test_standalone_report_fixes_inputs_before_dispatch(self):
        from types import SimpleNamespace
        from p117_acceptance import standalone_report
        original = {'summary': 'done'}
        fixture = SimpleNamespace(FINAL={'run_report': original})
        self.assertEqual(standalone_report(fixture), {
            'summary': 'done', 'continued_from_run_id': None, 'continued_as_run_id': None,
            'carry_forward_readback': None, 'carry_forward_input_provenance': []})
        self.assertEqual(original, {'summary': 'done'})
        original['continued_from_run_id'] = 'another-run'
        with self.assertRaisesRegex(ValueError, 'schema changed'):
            standalone_report(fixture)

    def test_controlled_projection_uses_only_registered_owner_path(self):
        from p117_acceptance import ARTIFACT_PATH_QUERY, controlled_file
        from unittest.mock import Mock
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            source = root / '.chainworks/runs/r/state/run-state.json'
            source.parent.mkdir(parents=True)
            source.write_text('terminal projection')
            lab = Mock(root=root, workspaces=[root])
            registered = {'file_path': str(source)}
            lab.read.return_value = [registered, registered]
            self.assertEqual(controlled_file(lab, 'r', 'run_state'), 'terminal projection')
            lab.read.assert_called_once_with(ARTIFACT_PATH_QUERY, ('r', 'run-state.json'))
            for rows in ([], [registered, {'file_path': 'unrelated/run-state.json'}]):
                lab.read.return_value = rows
                with self.assertRaisesRegex(ValueError, 'unregistered or ambiguous'):
                    controlled_file(lab, 'r', 'run_state')
            lab.read.return_value = [registered]
            target = root / 'different.json'
            source.rename(target)
            source.symlink_to(target)
            with self.assertRaisesRegex(ValueError, 'unexpected terminal'):
                controlled_file(lab, 'r', 'run_state')

    def test_file_terminal_state_preserves_scope_and_requires_completion(self):
        from p117_acceptance import file_final_outputs, file_terminal_state
        from types import SimpleNamespace
        module = SimpleNamespace(FINAL={'run_report': {'summary': 'done'}, 'run_state': {}})
        self.assertEqual(file_final_outputs(module), {'run_report': {'summary': 'done'}})
        self.assertIn('run_state', module.FINAL)
        data = dict(run_id='r', current_state='end', status='completed')
        self.assertEqual(file_terminal_state(data, 'r', 'end'),
                         {'status': 'completed', 'next_stage': 'end'})
        for bad in (dict(status='running'), dict(current_state='other'), dict(run_id='other')):
            with self.assertRaisesRegex(ValueError, 'terminal file projection'):
                file_terminal_state({**data, **bad}, 'r', 'end')

    def test_imported_db3_retry_requires_the_exact_startup_completion(self):
        from unittest.mock import Mock
        from p117_workload import imported_retry_receipts
        lab = Mock()
        targets = [{'retry': {'run': 'r'}}]
        row = dict(run_id='r', id='w', status='completed', receipt_id='c',
                   payload_json='{"reason":"startup_catchup","run_id":"r"}')
        for records in ([], [dict(row, receipt_id=None)], [dict(row, status='running')]):
            lab.read.return_value = records
            self.assertIsNone(imported_retry_receipts(lab, targets))
        lab.read.return_value = [row]
        self.assertEqual(imported_retry_receipts(lab, targets), [row])
        for bad in ([row, row], [dict(row, payload_json='{}')], [dict(row, run_id='other')]):
            lab.read.return_value = bad
            with self.assertRaisesRegex(ValueError, 'unexpected advance'):
                imported_retry_receipts(lab, targets)

    def test_broker_conflicts_are_typed_and_bound_to_each_producer(self):
        from p117_workload import verify_broker_replays
        owners = [dict(run_id='r', stage_execution_id='s', agent_execution_id=a, scope_id=a)
                  for a in ('alpha', 'beta')]
        receipts = [dict(owner, duplicate_equal=True) for owner in owners]
        error = dict(code=-32009, message='workflow_output_idempotency_conflict')
        conflicts = [dict(owner, error=error) for owner in owners]
        verify_broker_replays(receipts, conflicts[::-1])
        for bad in (dict(error=str(error)), dict(error=dict(error, code=-32001)),
                    dict(scope_id='beta'), dict(result={}), dict(error=dict(error, message='denied'))):
            with self.assertRaisesRegex(ValueError, 'same-key'):
                verify_broker_replays(receipts, [{**conflicts[0], **bad}, conflicts[1]])

    def test_restart_archives_exact_release_peer_history_while_stopped(self):
        from unittest.mock import Mock
        from p117_workload import begin_restart_capture
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            events = root / 'fixture-events'
            events.mkdir()
            (events / '1.json').write_text('{}')
            owner = Mock(root=root, events=events, relay=None)
            release = {'peer': [{'task': 'original'}]}
            owner.process.poll.return_value = None
            owner.log_events.return_value = release['peer']
            with self.assertRaisesRegex(ValueError, 'events changed'):
                begin_restart_capture(owner, release)
            owner.process.poll.return_value = 0
            owner.log_events.return_value = []
            with self.assertRaisesRegex(ValueError, 'events changed'):
                begin_restart_capture(owner, release)
            owner.log_events.return_value = release['peer']
            begin_restart_capture(owner, release)
            self.assertEqual(list(events.iterdir()), [])
            self.assertEqual((root / 'release-fixture-events/1.json').read_text(), '{}')
            with self.assertRaisesRegex(ValueError, 'event directory'):
                begin_restart_capture(owner, release)

    def test_loaded_restart_counts_bind_and_require_all_three_relations(self):
        from unittest.mock import Mock
        from p117_workload import verify_counts
        lab = Mock()
        expected = dict(staged=8, generations=8, versions=8)
        lab.read.return_value = [expected]
        verify_counts(lab, 'one-store-run')
        sql, args = lab.read.call_args.args
        self.assertEqual(sql.count('run_id=?)'), 3)
        self.assertEqual(args, ('one-store-run',) * 3)
        for key in expected:
            for delta in (-1, 1):
                lab.read.return_value = [{**expected, key: 8 + delta}]
                with self.assertRaisesRegex(ValueError, 'unbound'):
                    verify_counts(lab, 'one-store-run')

    def test_loaded_restart_checks_live_receiver_again_after_replay(self):
        import p117_acceptance as acceptance
        from unittest.mock import patch
        retained = acceptance.DeliveryFixtures()
        original = dict(received=[{'operation':'key'}], receiver_verified=True,
                        independent_receiver_actions=1, independent_receiver_requests=1)
        retained.labs = {label:(None,original.copy()) for label in ('control','restart')}

        def replay(storage, record, completed):
            if storage.name.endswith('-recovery'):
                record['independent_receiver_requests'] += 1

        with patch.object(acceptance,'verify_release_receiver',side_effect=replay), \
                patch.object(acceptance,'controlled_receiver_bytes',return_value=True):
            self.assertEqual(retained.compare_receivers(Path('.')), {'control':True,'restart':False})
        self.assertEqual(retained.labs['restart'][1],original)

    def test_filesystem_probes_are_insufficient_for_whole_tree_acceptance(self):
        from p117_observation import protocol
        self.assertFalse(protocol()['qualified_for_e1'])
        self.assertIn('stat',protocol()['operations_required'])
        self.assertIn('event losses',protocol()['uncovered'])

    def test_repair_calibration_is_scoped_and_leaves_no_crash_input(self):
        import p117_observation as guard
        from unittest.mock import patch
        import subprocess
        with tempfile.TemporaryDirectory() as root:
            ws = Path(root) / 'workspaces'
            ws.mkdir()
            control = ws / 'p070-r4-files-reject'
            control.mkdir()
            with patch.object(guard.subprocess, 'run', return_value=subprocess.CompletedProcess([], -9)):
                command, evidence = guard.guard_repair(Path(root))
            self.assertIn('p070', command[2])
            self.assertEqual(len(evidence['negative_exits']), 2)
            self.assertFalse(evidence['absent_stat_qualified'])
            self.assertEqual(list(ws.iterdir()), [control])
            with patch.object(guard.subprocess, 'run', return_value=subprocess.CompletedProcess([], 1)):
                with self.assertRaises(RuntimeError):
                    guard.guard_repair(Path(root))
            self.assertEqual(list(ws.iterdir()), [control])

    def test_schedule_keeps_database_trials_without_historical_archives(self):
        import p117_acceptance as acceptance
        import p117_workload as workload
        with tempfile.TemporaryDirectory() as name:
            path = Path(name)
            trials = acceptance.schedule(path,path/'candidate',None)
            self.assertFalse(acceptance.archive_inputs(None)['available'])
            self.assertEqual(len([t for t in trials if t['kind']=='load']),12)
            cuts = [t for t in trials if t['kind']=='reply-loss']
            self.assertEqual([t['case'] for t in cuts], ['p070-r14','p106-r5'])
            for cut in cuts:
                self.assertEqual(cut['obligations'], ['E3'])
                self.assertTrue(cut['requires_original_archives'])
                self.assertIn(cut['control'], [t['name'] for t in trials[:trials.index(cut)]
                                               if t['kind']=='clean' and t['case']==cut['case']])
            self.assertEqual({t['expected_live_agents'] for t in trials if t['kind']=='load'},{2,20})
            self.assertTrue(all(not t.get('requires_original_archives') for t in trials if t['kind'] in ('load','db3','verify-load')))
            self.assertEqual({tuple(t['modes']) for t in trials if t['kind']=='crash'},{('files',),('api',)})
            load, verifier, _ = workload.drivers()
            expected, actual = verifier.expected_workload(workload.documents(),10)
            self.assertEqual(len(expected),80)
            self.assertGreater(actual['logical_bytes'],actual['unique_bytes'])
            self.assertEqual(set(actual['size_distribution']),{4096,32768})

    def test_registered_stock_route_preserves_approval_restart_and_requires_terminal_receiver(self):
        import contextlib
        import json
        import shlex
        import sqlite3
        from types import SimpleNamespace
        from unittest.mock import patch
        import p117_acceptance as acceptance

        with patch.object(sys, 'path', [str(acceptance.STOCK), *sys.path]):
            stock = importlib.import_module('stock_route')
        url = 'http://127.0.0.1:12345/upload'
        bundle, receipt = 'release_bundle_manifest', 'connect_upload_receipt'
        for scenario in ('complete', 'incomplete', 'missing-receipt', 'missing-key', 'wrong-key'):
            with self.subTest(scenario=scenario), tempfile.TemporaryDirectory() as name:
                root = Path(name)
                candidate = root / 'candidate'
                candidate.write_bytes(b'local candidate')
                output = root / 'stock-p070-r4.json'
                starts, stops, captures, targets = [], [], [], []
                case = self

                class Lab(stock.Lab):
                    def __init__(self, binary):
                        self.binary = binary
                        self.relay = None
                        self.root = root / 'lab'
                        self.provider = self.root / 'peer'
                        self.plans = self.root / 'plans'
                        self.plans.mkdir(parents=True)
                        (self.root / 'workspaces').mkdir()
                        (self.root / 'payloads').mkdir()
                        self.workspaces = []
                        self.matrix = acceptance.ROOT / 'examples/agents/codex-model-variant-matrix.v1.json'
                        self.process = None

                    def start(self):
                        peer = stock.HERE / 'route_peer.py'
                        expected = ('#!/bin/sh\nexport P117_ROUTE_ROOT=' + shlex.quote(str(self.root)) + '\nexec '
                                    + shlex.join([sys.executable, '-B', str(peer)]) + ' "$@"\n')
                        case.assertEqual(self.provider.read_text(), expected)
                        starts.append(len(starts) + 1)
                        self.process = SimpleNamespace(pid=starts[-1], poll=lambda: None)
                        self.client = SimpleNamespace(call=self.call, rpc=self.rpc, known={'approvals.resolve'})

                    def stop(self, *, crash=False):
                        stops.append(crash)
                        self.process.returncode = -9 if crash else 0

                    def check_transport(self, rid, mode):
                        return {'workflow_snapshot_hash': acceptance.sha256(stock.PRESET)}

                    def log_events(self):
                        return []

                    def call(self, tool, args):
                        if tool == 'ideas.create':
                            return {'idea': {'id': 'idea'}}
                        if tool == 'runs.start':
                            config = json.loads(args['delivery_configuration_json'])
                            targets.append(config['release_target_id'])
                            case.assertEqual(config, {'repo_identifier': 'p117-isolated',
                                'repo_root': args['workspace_root'], 'base_branch': 'main',
                                'worktree_base_path': str(self.root / 'worktrees'), 'target_branch': 'fixture/p117',
                                'release_mode': 'sandbox', 'release_target_id': url})
                            case.assertEqual(Path(args['workflow_yaml_path']).read_bytes(), stock.PRESET.read_bytes())
                            case.assertEqual(Path(args['agent_catalog_yaml_path']).read_bytes(), stock.CATALOG.read_bytes())
                            case.assertFalse((Path(args['workspace_root']) / 'Fixture.xcodeproj').exists())
                            return {'id': 'run'}
                        if tool == 'runs.get':
                            state, status = (stock.GATE, 'waiting_approval') if len(starts) == 1 else (
                                (stock.REFINE, 'failed') if scenario == 'incomplete' else (stock.END, 'completed'))
                            return {'current_state': state, 'status': status}
                        if tool == 'approvals.list':
                            return [{'subject_id': 'approval', 'run_id': 'run', 'presentation_contract': 'legacy'}]
                        return {}

                    def rpc(self, method, params):
                        if params['uri'].endswith('/stages'):
                            return {'contents': [{'text': '[]'}]}
                        output_name = params['uri'].rsplit('/', 1)[1]
                        captures.append(output_name)
                        case.assertEqual((starts, stops), ([1, 2], [True]))
                        if scenario == 'missing-receipt' and output_name == receipt:
                            raise RuntimeError('missing accepted Connect receipt')
                        value = {bundle: {'checksum_sha256': 'digest', 'size_bytes': 5}, receipt: {'artifact_id': 'id'}}[output_name]
                        return {'contents': [{'text': json.dumps({'content': json.dumps(value)})}]}

                    def read(self, sql, args):
                        if 'FROM command_journal' in sql:
                            return [{'id': 'cmd', 'result_status': 'completed', 'command_type': 'approve'}]
                        if 'SELECT idempotency_key FROM side_effects' in sql:
                            captures.append('key')
                            if scenario == 'missing-key':
                                raise RuntimeError('missing settled upload key')
                            return [{'idempotency_key': 'key'}]
                        return []

                @contextlib.contextmanager
                def receiver(storage):
                    storage.mkdir()
                    with closing(sqlite3.connect(storage / 'receiver.db')) as db, db:
                        db.executescript('CREATE TABLE requests(operation); CREATE TABLE uploads(operation, sha256, byte_length, upload_id);')
                        db.execute("INSERT INTO requests VALUES ('key')")
                        db.execute("INSERT INTO uploads VALUES (?,'digest',5,'id')", ('other' if scenario == 'wrong-key' else 'key',))
                    yield url

                trial = next(t for t in acceptance.schedule(root, candidate, root) if t['name'] == output.stem)
                data = {'historical_run_id': 'old', 'historical_review_pass_id': 'pass', 'inputs': {'idea_brief': 'idea'}}
                with (patch.object(acceptance, 'receiver', receiver), patch.object(acceptance, 'archive_labs', return_value=nullcontext(Lab)),
                      patch.object(stock, 'fixture', return_value=(data, {}, {'after_retry': {}})),
                      patch.object(stock, 'guarded_daemon', return_value={}), patch.object(stock, 'get_body', return_value=b'idea'),
                      patch.object(stock, 'discard_reply', return_value={'reply_bytes_consumed': 0}),
                      patch.object(stock, 'read_latest', return_value={}), patch.object(stock.time, 'sleep'),
                      patch.object(sys, 'path', list(sys.path))):
                    self.assertEqual(trial['command'][3:5], [str(acceptance.ROOT / 'scripts/p117_acceptance.py'), 'stock'])
                    error = {'missing-receipt': 'missing accepted Connect receipt', 'missing-key': 'missing settled upload key'}.get(scenario)
                    if error:
                        with self.assertRaisesRegex(RuntimeError, error):
                            acceptance.stock_cli(trial['command'][5:])
                    else:
                        acceptance.stock_cli(trial['command'][5:])
                report = json.loads(output.read_text())
                observed = json.loads(output.with_suffix('.receiver.json').read_text())
                self.assertEqual(len(observed['workspace_evidence']), 3)
                for name, digest in observed['workspace_evidence'].items():
                    self.assertEqual(acceptance.sha256(root / 'lab/workspaces' / trial['case'] / name), digest)
                self.assertEqual(targets, [url])
                self.assertEqual(stops, [True, False])
                self.assertEqual(report['approvals'][stock.GATE]['stopped']['exit'], -9)
                if error:
                    self.assertIn(error, report['error'])
                    self.assertIn(error, observed['error'])
                expected_reads = [] if scenario == 'incomplete' else ([bundle, receipt] if scenario == 'missing-receipt' else [bundle, receipt, 'key'])
                self.assertEqual(captures, expected_reads)
                self.assertEqual(observed['receiver_verified'], scenario == 'complete')
                if scenario == 'complete':
                    acceptance.check_archive(trial, report, acceptance.sha256(candidate), observed)
                    with self.assertRaises(ValueError):
                        acceptance.check_archive(trial, report, acceptance.sha256(candidate))
                    with self.assertRaises(ValueError):
                        acceptance.check_archive(trial, report, acceptance.sha256(candidate), {**observed, 'run_id': 'other'})
                else:
                    with self.assertRaises(ValueError):
                        acceptance.check_archive(trial, report, acceptance.sha256(candidate), observed)

    def test_frozen_verifiers_reject_incomplete_and_wrong_candidate_archive_reports(self):
        import p117_acceptance as acceptance
        import json
        directory = acceptance.PRIOR / 'candidate-d7752e27b912'
        clean = json.loads((directory/'clean.json').read_text())
        trial = {'kind':'clean','case':'p070-r14'}
        # The frozen input contains all four runs; isolate this case's matched pair.
        case = trial['case']
        clean['source'] = {case:clean['source'][case]}
        clean['runs'] = {name:row for name,row in clean['runs'].items() if name.startswith(case+'-')}
        acceptance.check_archive(trial,clean,clean['binary_sha256'])
        with self.assertRaises(ValueError):
            acceptance.check_archive(trial,clean,'wrong')
        clean['runs'].pop(next(iter(clean['runs'])))
        with self.assertRaises(ValueError):
            acceptance.check_archive(trial,clean,clean['binary_sha256'])

    def test_crash_requires_same_command_reply_at_each_restart(self):
        import p117_acceptance as acceptance
        trial = dict(case='p070-r14', kind='crash', modes=['api'])
        receipt = dict(agent_execution_id='A', status='staged', idempotency_key='A')
        cut = dict(exit=-9,old_pid=1,new_pid=2,staged_receipt=receipt,redelivery=dict(result=receipt))
        second = dict(exit=-9,old_pid=2,new_pid=3,before={'proof':'A'},after={'proof':'A'},redelivery=dict(result=receipt))
        checks = dict(one_provider_invocation=True,restore_key_binds_original_and_settling_execution=True,
                      all_three_bytes_match=True,one_author_generation=True,unchanged_after_redelivery=True)
        row = self.scoped_run()
        row.update(crash=cut,after_commit_restart=second,durable_recovery_checks=checks)
        report = dict(binary_sha256='candidate',runs={'p070-r14-api-crash':row})
        acceptance.check_archive(trial,report,'candidate')
        for restart in (cut,second):
            for failed in [dict(error='refused'),dict(result=dict(receipt,idempotency_key='B'))]:
                restart['redelivery']=failed
                with self.assertRaises(ValueError):
                    acceptance.check_archive(trial,report,'candidate')
            restart['redelivery']=dict(result=receipt)

    def test_partial_trial_failure_keeps_successful_native_report_and_all_holds(self):
        import json
        from unittest.mock import patch
        from p117_evidence import sha256
        with tempfile.TemporaryDirectory() as name:
            out = Path(name)/'new-report'
            build = Path(name)/'built'
            build.write_bytes(b'current candidate')
            def execute(command,cwd,log):
                group = log.stem
                if group == 'current-daemon-build':
                    log.write_text(json.dumps({'reason':'compiler-artifact','target':{'name':'control-plane','kind':['bin']},'executable':str(build)}))
                if group == 'acceptance':
                    # The child fails before creating a summary.
                    return {'exit_code':1}
                names = sorted({name for predicates,_ in gate.CASE_CHECKS.values() for owner,name in predicates if owner==group})
                return {'exit_code':0,'passed_tests':names or ['other_test'],'executed_tests':len(names) or 1,'log':str(log)}
            with (patch.object(gate, 'isolated_postgres', return_value=nullcontext()),
                  patch.object(gate, 'run', execute),
                  patch.object(sys, 'argv', ['gate', '--acceptance-trials', '--out', str(out)])):
                self.assertEqual(gate.main(),1)
            report = json.loads((out/'report.json').read_text())
            self.assertEqual(report['behavioral_status'],'pass')
            self.assertEqual(report['behavioral_failures'],[])
            self.assertEqual(report['acceptance_trial_status'],'failed')
            self.assertIn('DB3',report['missing_acceptance'])
            self.assertIn('E4',report['missing_acceptance'])
            self.assertEqual(report['daemon_binary_sha256'],sha256(build))

    def test_an_interrupted_gate_never_leaves_a_running_report(self):
        import json
        from unittest.mock import patch
        import os
        import signal
        original = signal.getsignal(signal.SIGTERM)
        # A shell that starts this suite in the background ignores SIGINT for it.
        self.addCleanup(signal.signal, signal.SIGINT,
                        signal.signal(signal.SIGINT, signal.default_int_handler))
        for stage, field, number, cause in (
                ('declaration', 'behavioral_status', signal.SIGINT, KeyboardInterrupt),
                ('frozen-transport', 'behavioral_status', signal.SIGTERM, SystemExit),
                ('current-daemon-build', 'acceptance_trial_status', signal.SIGTERM, SystemExit)):
            with self.subTest(stage=stage), tempfile.TemporaryDirectory() as name:
                out = Path(name)/'report'

                def execute(command, cwd, log):
                    if log.stem == stage:
                        os.kill(os.getpid(), number)
                    names = sorted({name for predicates,_ in gate.CASE_CHECKS.values() for owner,name in predicates if owner==log.stem})
                    return {'exit_code':0,'passed_tests':names or ['other_test'],'executed_tests':len(names) or 1,'log':str(log)}
                with (patch.object(gate, 'isolated_postgres', return_value=nullcontext()),
                      patch.object(gate, 'run', execute), self.assertRaises(cause),
                      patch.object(sys, 'argv', ['gate', '--acceptance-trials', '--out', str(out)])):
                    gate.main()
                report = json.loads((out/'report.json').read_text())
                self.assertEqual((report[field], report['full_cutover_status']), ('interrupted', 'hold'))
                self.assertEqual(report['interrupted_by'].split(':')[0], cause.__name__)
                self.assertEqual(signal.getsignal(signal.SIGTERM), original)
                self.assertNotIn('running', (report['behavioral_status'], report['acceptance_trial_status']))

    def test_top_level_count_excludes_child_harness(self):
        with tempfile.TemporaryDirectory() as name:
            path = Path(name)
            lines = 'test child ... ok\ntest result: ok. 1 passed; 0 failed\ntest parent ... ok\ntest result: ok. 2 passed; 0 failed'
            report = gate.run([sys.executable,'-c','print('+repr(lines)+')'],path,path/'harness.log')
            self.assertEqual(report['harness_pass_counts'],[1,2])
            self.assertEqual(report['executed_tests'],2)


if __name__ == '__main__':
    unittest.main()
