"""Independent acceptance checks reject missing, stale or substituted observations."""
import importlib.util
from pathlib import Path
import tempfile
import unittest
import sys
import json

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
import p117_readiness as ready
import p117_study_protocol as protocol
from p117_observer_calibration import inspect


def sample(parent):
    phase = dict(ordered=[], controls=[], exit=0, unparsed=0)
    launcher = parent - 1
    # The observer drops numbers while it settles, before the barrier only.
    number, count = 29, {'lookup':12}

    def add(pid, kind, *names):
        nonlocal number
        phase['ordered'].append([number,count.get(kind,0),0,kind,pid,'',list(names)])
        number += 1
        count[kind] = count.get(kind,0) + 1

    add(launcher,'exec')
    add(launcher,'lookup')
    number, count['lookup'] = number + 11, count['lookup'] + 3
    add(launcher,'lookup')
    add(launcher,'lookup','p117-barrier')
    add(launcher,'lookup','p117-barrier')
    add(launcher,'fork')
    add(parent,'fork')
    for role, pid in [('parent',parent),('child',parent+1)]:
        phase['controls'].append(f'{role} {pid} parent_pid={pid-1} missing_stat=ENOENT operations=6')
        old, new, absent = (f'p117-{name}-{role}' for name in ('original','renamed','never-created'))
        add(pid,'lookup',absent)
        for k in ('create','write','close'):
            add(pid,k,old)
        add(pid,'rename',old,new)
        for k in ('open','close','unlink'):
            add(pid,k,new)
        add(pid,'exit')
    return phase


class Acceptance(unittest.TestCase):
    def test_control_is_not_a_qualification(self):
        probe = inspect([sample(100),sample(200)])
        self.assertTrue(probe['continuous'])
        self.assertFalse(probe['qualified_for_e1'])

    def test_gaps_and_missing_descendant_cannot_pass(self):
        for field in (0,1):
            for position in range(4,len(sample(200)['ordered'])):
                partial = sample(200)
                partial['ordered'][position][field] += 2
                self.assertFalse(inspect([sample(100),partial])['continuous'], (field,position))
        restart = sample(200)
        restart['ordered'] = [r for r in restart['ordered'] if r[4] != 201]
        self.assertFalse(inspect([sample(100),restart])['continuous'])
        with self.assertRaises(ValueError):
            inspect([sample(100),sample(100)])

    def test_barrier_is_required_before_any_observed_process(self):
        def without():
            phase = sample(200)
            phase['ordered'] = [r for r in phase['ordered'] if 'p117-barrier' not in r[6]]
            return phase

        def late():
            phase = sample(200)
            phase['ordered'][5][6] = []
            phase['ordered'][-1][6] = ['p117-barrier']
            phase['ordered'][-1][3] = 'lookup'
            return phase

        def early_process():
            phase = sample(200)
            phase['ordered'][0][4] = 200
            return phase

        def shared():
            phase = sample(200)
            phase['ordered'][4][4] = 300
            return phase
        for broken in (without(),late(),early_process(),shared()):
            with self.assertRaises(ValueError):
                inspect([sample(100),broken])
        stranger = sample(200)
        stranger['ordered'][-1][4] = 300
        self.assertFalse(inspect([sample(100),stranger])['continuous'])

    def test_muse_pin_applies_to_author_and_masked_grader(self):
        import types
        study = types.SimpleNamespace(PIN='historical',TARGET='previous',DIGEST='old',
                                      author=None,blind=None)
        def run():
            self.assertEqual(study.PIN, 'muse-glimmer-1.5:30b-nvfp4@sha256:4cf00de1d52460d18f0db1f3af41f2be666c46e95aa6b8f0120d923f9a6b63ab')
            self.assertEqual(study.TARGET+'@'+study.DIGEST,study.PIN)
            self.assertEqual(study.PIN, protocol.PIN)
            self.assertTrue(callable(study.author) and callable(study.blind))
            return 37
        study.main=run
        self.assertEqual(protocol.execute(study),37)
        self.assertEqual((study.PIN,study.TARGET,study.DIGEST),('historical','previous','old'))

    def test_census(self):
        data = dict(source='MCP runs_list / runs_get / runs_list',stable=True,active=0,by_status_snapshot_mode={})
        ready.census(data)
        for change in (dict(stable=False),dict(active=1),dict(by_status_snapshot_mode={'files':1})):
            with self.assertRaises(ValueError):
                ready.census({**data,**change})

    def test_duplicate_keys_and_stale_registration(self):
        with tempfile.TemporaryDirectory() as name:
            path = Path(name)
            trial = path/'registration.json'
            trial.write_text('{}')
            evidence = path/'census.json'
            evidence.write_text('{"active":1,"active":0}')
            with self.assertRaises(ValueError):
                ready.load(evidence)
            evidence.write_text(json.dumps(dict(source_sha256='a', binary_sha256='b',
                                                registration_sha256=ready.sha256(trial))))
            ready.bound(path,'census.json','a','b',path)
            trial.write_text('{"repeated":true}')
            with self.assertRaises(ValueError):
                ready.bound(path,'census.json','a','b',path)

    def test_inventory_must_include_both_shipped_presets(self):
        rows = [dict(id=k,status='unverified',transport='versioned_api',
                     api_admission=dict(scope='shipped_new_run',status='admitted'))
                for k in ('full_mvp_live','proposal_to_release')]
        ready.verify_inventory({'workflows':rows,'opt_in_repair':{'model':protocol.PIN}})
        with self.assertRaises(ValueError):
            ready.verify_inventory({'workflows':rows,'opt_in_repair':{'model':'unbound'}})
        rows[-1]['transport'] = 'files'
        for items in (rows,rows[:1],rows[:1]*2):
            with self.assertRaises(ValueError):
                ready.verify_inventory({'workflows':items,'opt_in_repair':{'model':protocol.PIN}})

    def test_all_nominal_edges_and_stage_cases_are_required(self):
        rows = []
        for name in ('full_mvp_live', 'proposal_to_release'):
            main = name + '/nominal'
            rows.append(dict(id=name, status='unverified', transport='versioned_api',
                             api_admission=dict(scope='shipped_new_run',status='admitted'),
                             nominal_trial=main, workflow_snapshot_sha256='a'*64, catalog_snapshot_sha256='b'*64,
                             bindings=[dict(id=name+'/edit/run/0',stage='edit',agent='reviewer',profile='agent',
                                            success_trial=main,dispatch='adapter',failure_trials=[name+'/edit/error'])],
                             stages=[dict(id='gate',trial=main,manual_gate=True,terminal=False,
                                          rejection_trial=name+'/gate/rejected',loop=None,
                                          loop_exhaustion_trial=None),
                                     dict(id='edit',trial=main,manual_gate=False,terminal=False,
                                          rejection_trial=None,loop={'max':2,'counter':'edits'},
                                          loop_exhaustion_trial=name+'/edit/loop_exhausted'),
                                     dict(id='end',trial=main,manual_gate=False,terminal=True,
                                          rejection_trial=None,loop=None,loop_exhaustion_trial=None)],
                             routes=[{'from':s,'ordinal':0,'to':t,'when':'true','trial':main,
                                      'status':'unverified'} for s,t in [('gate','edit'),('edit','end')]]))
        used = {'id':'agent', 'adapter_trial':'profile/agent/real_adapter',
                'binding_trials':[t for row in rows for a in row['bindings']
                                  for t in (a['success_trial'], *a['failure_trials'])]}
        matrix = {'workflows': rows, 'profiles':[used], 'opt_in_repair':{'model':protocol.PIN}}
        expected = ready.route_inventory(matrix)
        self.assertEqual(len(expected), 20)
        for wf in rows:
            main = wf['nominal_trial']
            self.assertIsNone(expected[main,''][1])
            self.assertIn((main,'edge/gate/0'),expected)
            self.assertIn((main,'edge/edit/0'),expected)
            self.assertIn((main,'stage/end'),expected)
            self.assertIn((wf['id']+'/gate/rejected','rejected/gate'),expected)
            self.assertIn((wf['id']+'/edit/loop_exhausted','loop_exhausted/edit'),expected)
        from uuid import uuid4
        runs = {t:str(uuid4()) for t,_ in expected}
        receipts = []
        for (t,key),(wf,action) in expected.items():
            r = dict(trial=t,binding=key,workflow=wf['id'],run_id=runs[t],transport='versioned_api',
                     snapshot='a'*64,catalog='b'*64,journal_sha256='c'*64,invoked_profiles=['agent'])
            if not key:
                r.update(final_status='completed',restart_verified=True)
            elif key.startswith('edge/'):
                r.update(edge=[action['from'],action['ordinal'],action['to']])
            elif 'agent' in action:
                r.update(stage='edit',agent='reviewer',profile='agent',version_ids=[str(uuid4())],
                         error='held',failed_execution=str(uuid4()),recovered_execution=str(uuid4()),
                         accepted_before=1,accepted_at_failure=1,resumed_from=1)
            else:
                r.update(stage=action['id'],stage_execution_id=str(uuid4()),
                         decision='rejected',approval_id=str(uuid4()),counter='edits',limit=2,exhausted=True)
            receipts.append(r)
        proof = dict(receipts=receipts,adapters_sha256=ready.manifest_digest([]))
        ready.routes(matrix, proof, [])
        # A profile without a registered trial counts by its own adapter exchange only.
        spare = {'id':'spare', 'adapter_trial':'profile/spare/real_adapter', 'binding_trials':[]}
        rows_seen = [{'trial':'profile/spare/real_adapter'}]
        direct = dict(proof, adapters_sha256=ready.manifest_digest(rows_seen))
        ready.routes({**matrix,'profiles':[used,spare]}, direct, rows_seen)
        for profiles, data, seen in (
                ([used,spare], proof, []),
                # A profile with a trial needs that route, whatever its adapter did alone.
                ([used,{**spare,'binding_trials':[rows[0]['nominal_trial']]}], direct, rows_seen),
                # The registered list must agree with the actions and their trials.
                ([{**used,'binding_trials':[]},spare], direct, rows_seen),
                ([{**used,'binding_trials':used['binding_trials'][1:]},spare], direct, rows_seen),
                ([used,{**spare,'binding_trials':['full_mvp_live/unknown']}], direct, rows_seen),
                # Nor may a route use a profile that no trial names.
                ([used,spare], dict(direct,receipts=[dict(r,invoked_profiles=['agent','spare'])
                                                    for r in receipts]), rows_seen)):
            with self.subTest(profiles=profiles), self.assertRaises(ValueError):
                ready.routes({**matrix,'profiles':profiles}, data, seen)
        for i in range(len(receipts)):
            with self.assertRaises(ValueError):
                ready.routes(matrix, {**proof,'receipts': receipts[:i]+receipts[i+1:]}, [])
        for idx,r in enumerate(receipts):
            if r['binding']=='edge/gate/0':
                with self.assertRaises(ValueError):
                    ready.routes(matrix,{**proof,'receipts':receipts[:idx]+[dict(r,run_id=str(uuid4()))]
                                         +receipts[idx+1:]},[])
        routes = rows[0]['routes']
        routes.append({'from':'end','to':'end','when':'true','ordinal':0,
                       'trial':None,'status':'terminal_or_false'})
        self.assertEqual(ready.route_inventory(matrix),expected)
        routes[-1].update({'from':'edit','ordinal':1})
        with self.assertRaises(ValueError):
            ready.route_inventory(matrix)
        routes[-1]=routes[0]
        with self.assertRaises(ValueError):
            ready.route_inventory(matrix)

    def test_partial_stock_cannot_be_filled_from_a_release_suffix(self):
        with self.assertRaises(ValueError):
            ready.matched_stock(None, {'cases':[{'case':'p070-r4'}]})

    def test_skipped_trial_is_not_positive_evidence(self):
        data = dict(checks=[dict(id='current-binary-acceptance-trials',exit_code=2)], trial_failures=[],
                    acceptance_trials=dict(failed_trials=[],trials={'one':{'status':'not_run'}},
                                           obligations=ready.acceptance.obligations()))
        with self.assertRaises(ValueError):
            ready.complete_trials(data)


class CostTests(unittest.TestCase):
    def test_the_cost_script_writes_what_acceptance_reads(self):
        spec = importlib.util.spec_from_file_location('postgres_costs', ready.ROOT/'scripts/p117/postgres_costs.py')
        costs = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(costs)
        points = [dict(inserted=n, redo=5) for n in (10, 20, 40)]
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            (root/'costs').mkdir()
            registration = dict(source='s', binary='b', order=list(costs.SEQUENCE),
                                observer=ready.sha256(Path(costs.__file__)))
            records = []
            for tier in costs.SEQUENCE:
                window = root/f'costs/window-{tier}.json'
                window.write_text('{}')
                stats = [dict(system_id=str(tier), vacuum=n, dead=0) for n in (0, 0, 1)]
                records.append(dict(tier=tier, status='observed', window_sha256=ready.sha256(window),
                                    **dict(zip(('initial', 'before', 'after'), stats)), **costs.measured(points)))
            (root/'costs/registration.json').write_text(json.dumps(registration))
            (root/'costs/summary.json').write_text(json.dumps(dict(registration=registration, records=records)))
            ready.storage_costs(root, 's', 'b')
            for reason, change in (('population', lambda rows: rows.pop()), ('population', lambda rows: rows.reverse()),
                                   ('measurements', lambda rows: rows[1].update(status='failed')),
                                   ('measurements', lambda rows: rows[1].update(window_sha256='0' * 64)),
                                   ('measurements', lambda rows: rows[1].update(wal_delta=1))):
                changed = json.loads(json.dumps(records))
                change(changed)
                (root/'costs/summary.json').write_text(json.dumps(dict(registration=registration, records=changed)))
                with self.assertRaisesRegex(ValueError, reason):
                    ready.storage_costs(root, 's', 'b')


class StudyTests(unittest.TestCase):
    COUNTS = {'p070-r14': 7, 'p070-r4': 9, 'p106-r5': 9}

    def publish(self, root, change=lambda rows: None):
        study = root/'study'
        inputs = {p.name: ready.sha256(p) for p in (ready.STUDY/'study.py', ready.STUDY/'supplier.py',
                  ready.ROOT/'scripts/p117_study.py', Path(ready.editor.__file__))}
        tag, requested = ready.editor.PIN.split('@')
        rows = []
        for case in (*self.COUNTS, 'p106-r4'):
            for arm in ('api', 'regenerate'):
                row = dict(case=case, arm=arm, status='complete', measured=True, seconds=1.0 if arm == 'api' else 2.0,
                           calls=[{'served_model': requested}], coverage_count=self.COUNTS.get(case, 4),
                           initial_prompt_sha256=ready.digest(case), recovery=dict(completed=True, ack_dropped=True),
                           outputs={name: ready.digest(name + arm) for name in 'xyz'}, assessment_id=len(rows),
                           grades={'finding': 'F', 'other': 'P'})
                rows.append(row)
        change(rows)
        write = lambda path, value: (path.parent.mkdir(parents=True, exist_ok=True), path.write_text(json.dumps(value)))
        for row in rows:
            folder = study/row['case']/row['arm']
            write(folder/'result.json', {k: v for k, v in row.items() if k not in ('assessment_id', 'grades')})
            write(folder/'accepted.json', {name: name + row['arm'] for name in 'xyz'})
            write(study/f"masked/{row['assessment_id']}/assessment.json",
                  {'grades': {k: dict(grade=g, reason='section 1') for k, g in row['grades'].items()}})
        wall = {arm: sum(r['seconds'] for r in rows if r['arm'] == arm and r['case'] in self.COUNTS) for arm in ('api', 'regenerate')}
        write(root/'study-study-binding.json', dict(inputs=inputs, smoke=False, protocol=ready.editor.VERSION, owner='postgresql',
                                                    binary_sha256='b', source_sha256='s', pin=ready.editor.PIN))
        write(study/'registered.json', dict(smoke=False, files={'control-plane': 'b', **inputs}, pin=ready.editor.PIN,
              options=dict(num_ctx=65536, num_predict=6144, seed=713, temperature=0),
              schedule=[[r['case'], r['arm']] for r in rows],
              cases={case: dict(prior={'finding': 'F', 'other': 'P'}, required=['finding', 'other']) for case in self.COUNTS}))
        write(study/'model.json', dict(tag=tag, requested=requested))
        write(study/'summary.json', dict(measurements=rows, wall=wall, qualified=True))

    def test_the_retained_draft_must_be_faster_than_regeneration_and_lose_no_correction(self):
        def assess(change=lambda rows: None):
            with tempfile.TemporaryDirectory() as name:
                self.publish(Path(name), change)
                ready.study(Path(name), 's', 'b')
        assess()
        for reason, change in (
                ('population', lambda rows: rows.pop()),
                ('population', lambda rows: rows[0].update(arm='files-1')),
                ('quality or time', lambda rows: rows[0].update(seconds=9.0)),
                ('full correction lost', lambda rows: rows[0]['grades'].update(finding='P')),
                ('full correction lost', lambda rows: rows[1]['grades'].update(other='F')),
                ('inputs diverged', lambda rows: rows[1].update(initial_prompt_sha256=ready.digest('other'))),
                ('incomplete primary', lambda rows: rows[0].update(coverage_count=6)),
                ('unmeasured', lambda rows: rows[0].update(measured=False))):
            with self.subTest(reason=reason), self.assertRaisesRegex(ValueError, reason):
                assess(change)


if __name__ == '__main__':
    unittest.main()
