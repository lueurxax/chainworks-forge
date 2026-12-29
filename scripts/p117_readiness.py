"""Join the original trial records with independently collected P117 evidence.

This command cannot start a run, change the rollout flag or modify a prior
report. A partial driver exit remains visible even after collecting supplements.
"""
import argparse
import collections
import gzip
import hashlib
import json
import lzma
from pathlib import Path
import re
import sys
import runpy
import signal
import datetime
import uuid

import p117_acceptance as acceptance
import p117_study_protocol as editor
from p117_evidence import ROOT, manifest_digest, sha256, source_manifest, verify_candidate
from p117_observer_calibration import inspect as inspect_calibration
from p117_workload import verify_windows
from p117_study import STUDY
from p117_observer_calibration import LAUNCHER, PROBE
import p117_file_trace as file_trace
import p117_route_journal as route_journal


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def unique(pairs):
    record = dict(pairs)
    require(len(record) == len(pairs), 'duplicate JSON key')
    return record


def load(path):
    if not path.is_file() or path.is_symlink():
        raise ValueError('missing or indirect ' + path.name)
    return json.loads(path.read_bytes(), object_pairs_hook=unique)


def digest(value):
    return hashlib.sha256(value.encode()).hexdigest()


def ident(value):
    return bool(isinstance(value, str) and re.fullmatch('[a-f0-9]{64}', value))


def indexed(rows, key):
    result = {r[key]: r for r in rows}
    require(result and len(result) == len(rows), 'empty or duplicate ' + key)
    return result


def census(data):
    require(data['source'] == 'MCP runs_list / runs_get / runs_list'
            and data['stable'] is True and data['active'] == 0
            and data['by_status_snapshot_mode'] == {}, 'unsettled legacy census')


def verify_inventory(matrix):
    presets = indexed(matrix['workflows'], 'id')
    live = {k: v for k, v in presets.items() if v['status'] != 'compact_reference'}
    require({'full_mvp_live', 'proposal_to_release'} <= live.keys(), 'missing executable preset')
    require(all(v['transport'] == 'versioned_api' and v['api_admission'] ==
                {'status': 'admitted', 'scope': 'shipped_new_run'} for v in live.values()),
            'automatic file exchange on new runs')
    require(matrix['opt_in_repair']['model'] == editor.PIN, 'compiler and model study disagree')
    return live


def adapter_rows(log, matrix):
    profiles = indexed(matrix['profiles'], 'adapter_trial')
    catalog = verify_inventory(matrix)['full_mvp_live']['catalog_snapshot_sha256']
    rows = [json.loads(line[len('P117 adapter '):], object_pairs_hook=unique)
            for line in log.splitlines() if line.startswith('P117 adapter {')]
    records = indexed(rows, 'trial')
    require(profiles.keys() == records.keys(), 'adapter population')
    identities = set()
    for trial, settings in profiles.items():
        row = records[trial]
        observed = row['observed']
        record = observed['record']
        run = row['run_id']
        for field in ('run_id', 'refused', 'recovered'):
            uid = uuid.UUID(row[field])
            require(uid not in identities and uid.int != 0, 'reused adapter identity')
            identities.add(uid)
        require(row['adapter'] == settings['adapter'] and observed['model'] == settings['settings']['model']
                and row['catalog_snapshot_sha256'] == catalog and record['content'] == trial
                and record['sha256'] == digest(trial) and record['generation'] > 0
                and row['refusal_sha256'] == digest(f"refuse/{settings['id']}/{run}"),
                'unbound adapter response')
    return rows


def ui(directory, manifest):
    receipt = load(directory/'ui.json')
    files = load(directory/'remote-manifest.json')
    log = directory/'remote-ui.log'
    require(receipt['host'] == 'test@SMacBook.local' and receipt['exit_code'] == 0
            and receipt['log_sha256'] == sha256(log) and receipt['manifest'] == manifest_digest(files)
            and all(files.get(k) == v for k, v in manifest.items() if not k.startswith('docs/')),
            'remote source or UI receipt')
    lines = log.read_text(errors='replace').splitlines()
    require(any('testProposal117FilesLoadOnlyOnSelectionAndRespectWithdrawal]' in s and 'passed' in s
                for s in lines) and '** TEST SUCCEEDED **' in lines
            and any('mixed_ui::p117_mixed_files_ui_session ... ok' in s for s in lines)
            and sum('verified=true' in s and 'P117 UI response=' in s for s in lines) == 3
            and all(sum(f'machine_outputs={size} PostgreSQL visits=3 ' in s for s in lines) == 1
                    for size in (100, 1000)), 'incomplete UI assertions')


def study(directory, source, binary):
    binding = load(directory/'study-study-binding.json')
    inputs = {p.name: sha256(p) for p in (STUDY/'study.py', STUDY/'supplier.py',
              ROOT/'scripts/p117_study.py', Path(editor.__file__))}
    require(binding['inputs'] == inputs and not binding['smoke'] and binding['protocol'] == editor.VERSION
            and binding['owner'] == 'postgresql' and binding['binary_sha256'] == binary
            and binding['source_sha256'] == source, 'model study binding')
    base = directory/'study'
    meta = load(base/'registered.json')
    model = load(base/'model.json')
    report = load(base/'summary.json')
    require(not meta['smoke'] and meta['files']['control-plane'] == binary
            and meta['files']['study.py'] == inputs['study.py']
            and meta['files']['supplier.py'] == inputs['supplier.py']
            and binding['pin'] == meta['pin'] == editor.PIN
            and meta['pin'] == model['tag']+'@'+model['requested']
            and meta['options'] == dict(num_ctx=65536, num_predict=6144, seed=713, temperature=0),
            'study budgets or model differ')
    all_rows = report['measurements']
    arms = ('files-1', 'files-2', 'api', 'regenerate')
    primary = ('p070-r14', 'p070-r4', 'p106-r5')
    expected = {(c, a) for c in (*primary, 'p106-r4') for a in arms}
    require(len(all_rows) == len(expected) and {(r['case'], r['arm']) for r in all_rows} == expected
            and [[r['case'], r['arm']] for r in all_rows] == meta['schedule'], 'study population')
    for r in all_rows:
        case, arm = r['case'], r['arm']
        raw = load(base/case/arm/'result.json')
        require(raw == {k:v for k,v in r.items() if k not in ('assessment_id', 'grades')}
                and r['measured'] is True and 0 < r['seconds'] and 0 < len(r['calls']) <= 5
                and all(c['served_model'] == model['requested'] for c in r['calls']),
                'unmeasured or substituted arm')
        if r['status'] == 'complete':
            accepted = load(base/case/arm/'accepted.json')
            require(len(accepted) == 3 and {k:digest(v) for k,v in accepted.items()} == r['outputs'],
                    'study output changed')
    counts = {'p070-r14':7, 'p070-r4':9, 'p106-r5':9}
    require(all(r['status'] == 'complete' and r['coverage_count'] == counts[r['case']]
                and ident(r['initial_prompt_sha256']) and r['recovery']['completed']
                and r['recovery']['ack_dropped'] for r in all_rows if r['case'] in primary),
            'incomplete primary deliveries')
    wall = dict.fromkeys(arms, 0)
    for case in primary:
        group = [r for r in all_rows if r['case'] == case]
        require(len({r['initial_prompt_sha256'] for r in group}) == 1, 'editor inputs diverged')
        spec = meta['cases'][case]
        protected = {k for k,v in spec['prior'].items() if v == 'F'}
        for r in group:
            require(type(r.get('assessment_id')) is int, 'missing blind assessment')
            assessment = load(base/'masked'/str(r['assessment_id'])/'assessment.json')
            require(not assessment.get('failure') and set(assessment['grades']) == set(spec['required']),
                    'wrong rubric')
            for key, grade in assessment['grades'].items():
                require(grade['grade'] in ('F','P','U') and grade['reason'].strip()
                        and r['grades'][key] == grade['grade'], 'invalid grade or reason')
                if r['arm'] != 'api' and grade['grade'] == 'F':
                    protected.add(key)
            wall[r['arm']] += r['seconds']
        api = next(r for r in group if r['arm'] == 'api')
        require(all(api['grades'][k] == 'F' for k in protected), 'full correction lost')
    require(wall == report['wall'] and wall['api'] <= max(wall['files-1'], wall['files-2'])
            and wall['api'] < wall['regenerate'] and report['qualified'] is True,
            'quality or time requirement failed')


def storage_costs(directory, source, binary):
    data = load(directory/'costs/summary.json')
    reg = data['registration']
    require(reg == load(directory/'costs/registration.json') and
            reg['source'] == source and reg['binary'] == binary and
            reg['observer'] == sha256(ROOT/'scripts/p117/postgres_costs.py'),
            'cost registration')
    require([[r['tier'], r['arm']] for r in data['records']] == reg['order']
            == [[1,'F'], [1,'A'], [10,'A'], [10,'F']], 'cost population')
    ids = set()
    for r in data['records']:
        series = r['sample_series']
        identity = r['before']['system_id']
        require(r['status'] == 'observed' and identity not in ids
                and identity == r['initial']['system_id'] == r['after']['system_id']
                and len(series) == r['sample_count'] > 2
                and r['wal_delta'] == series[-1]['inserted'] - series[0]['inserted'] >= 0
                and r['peak_distance'] == max(s['inserted']-s['redo'] for s in series)
                and r['before']['vacuum'] < r['after']['vacuum']
                and min(r['before']['dead'], r['after']['dead']) >= 0
                and r['window_sha256'] == sha256(directory/f"costs/window-{r['tier']}-{r['arm']}.json"),
                'cost measurements')
        ids.add(identity)


def check_logs(gate, report):
    driver = runpy.run_path(str(ROOT/'scripts/p117-gate.py'))
    rows = indexed(report['checks'], 'id')
    required = {k for k,_ in driver['TESTS']} | {
        'declaration','receiver-oracle','gate-evidence','response-oracle','load-oracle',
        'editor-protocol','readiness-oracle','route-journal-oracle','file-trace-oracle','current-daemon-build','current-binary-acceptance-trials'}
    require(rows.keys() == required, 'incomplete check list')
    for key, row in rows.items():
        name = 'acceptance' if key == 'current-binary-acceptance-trials' else key
        path = gate/(name+'.log')
        require(not path.is_symlink() and row['log'] == str(path)
                and sha256(path) == row['log_sha256'], 'unbound log '+key)
        if name == 'acceptance':
            continue  # Assess the complete trial population separately.
        require(row['exit_code'] == 0, 'failed check '+key)
        if key == 'current-daemon-build':
            require('--release' in row['command'], 'candidate is not the shipped build profile')
        if key in ('declaration','current-daemon-build'):
            continue
        log = path.read_text(errors='replace')
        if key in dict(driver['TESTS']):
            passed = re.findall(r'^test (\S+) \.\.\. ok$', log, re.MULTILINE)
            require(passed and row['passed_tests'] == passed and row['executed_tests'] > 0
                    and 'test result: FAILED' not in log, 'missing Rust owner '+key)
        else:
            require(row['executed_tests'] > 0 and re.search(r'^OK$', log, re.MULTILINE),
                    'empty Python suite '+key)
    cases = driver['case_evidence'](report['checks'])
    require(report['case_evidence'] == cases and cases and
            all(p['executed_test'] for c in cases for p in c['predicates'])
            and not report['behavioral_failures'] and report['behavioral_status'] == 'pass',
            'unproven case owner')


def registration(gate, report, manifest, source, binary):
    root = gate/'acceptance'
    reg = load(root/'registration.json')
    summary = load(root/'summary.json')
    require(report['schema_version'] == 'p117_native_gate_report_v2' and report['scope'] == 'acceptance_trials'
            and load(gate/'source-manifest.json') == manifest == reg['source_inputs']
            and source == report['source_sha256'] == report['native_source_sha256']
            == report['final_source_sha256'] == reg['source_sha256']
            and binary == reg['binary_sha256'] == report['daemon_binary_sha256']
            and reg['candidate'] == str(gate/'control-plane')
            and report['acceptance_trials'] == summary
            and summary['registration_sha256'] == sha256(root/'registration.json')
            and reg['profiles']['sha256'] == sha256(root/'p117-profiles.json'), 'candidate drift')
    candidate = gate/'control-plane'
    require(not candidate.is_symlink() and not candidate.stat().st_mode & 0o222, 'mutable candidate')
    verify_candidate(candidate, binary)
    matrix = load(root/'p117-profiles.json')
    require(all(manifest[w['source']] == w['source_sha256'] for w in matrix['workflows'])
            and matrix['catalog_sha256'] == manifest['examples/agents/agents.yaml'],
            'preset changed after inventory')
    files = reg['archives']
    require(files['available'] and files['observed'] == files['expected']
            == load(acceptance.ARCHIVE_REG)['archive_sha256'], 'original archive binding')
    expect = acceptance.schedule(root, candidate, Path(files['directory']))
    require(expect == reg['schedule'] and reg['load_protocol'] == json.loads(json.dumps(acceptance.workload.protocol()))
            and reg['filesystem_protocol'] == acceptance.observation.protocol()
            and summary['trials'].keys() == indexed(expect,'name').keys(),
            'trial schedule mismatch')


def complete_trials(report):
    result = report['acceptance_trials']
    status = indexed(report['checks'], 'id')['current-binary-acceptance-trials']['exit_code']
    require(not report['trial_failures'] and not result['failed_trials'] and status in (0, 2)
            and all(row['status'] == 'observed' for row in result['trials'].values())
            and set(result['obligations']) == set(acceptance.obligations())
            and not any(r['status'] == 'failed' for r in result['obligations'].values()),
            'failed or skipped native trial')


def archives(root, reg, binary, kinds):
    for trial in reg['schedule']:
        kind, name = trial['kind'], trial['name']
        if kind not in kinds:
            continue
        data = load(root/(name+'.json'))
        if kind == 'reply-loss':
            case = trial['case']
            require(data['case'] == case and data['binary_sha256'] == binary, 'wrong reply-loss case')
            control = load(root/(trial['control']+'.json'))
            acceptance.check_scoped_route(data['run'])
            acceptance.reply_loss.verify_cut(data['run'],control['source'][case],control['runs'][case+'-api-clean'])
        else:
            receiver = load(root/(name+'.receiver.json')) if kind == 'stock' else None
            acceptance.check_archive(trial, data, binary, receiver)
            if receiver is not None:
                require(receiver['independent_receiver_actions'] == 1
                        and len(receiver['receiver_updates']) == 1, 'unverified stock effects')


def release(root, binary):
    data = load(root/'release.json')
    arms = data['arms']
    require(set(arms) == set(acceptance.RELEASE_ARMS)
            and data['binary_sha256'] == binary and data['controlled_release_passed'] is True
            and data['comparison'] == acceptance.compare_release_arms(arms)
            and all(data['comparison'].values()), 'release arms do not match')
    for name, arm in arms.items():
        storage = root/('receiver-'+name)
        observed = dict(arm)
        acceptance.verify_release_receiver(storage, observed, True)
        require(observed['receiver_verified'] and observed['received'] == arm['received']
                and acceptance.controlled_receiver_bytes(storage,observed), 'receiver readback')


def matched_stock(root, matches):
    # The release suffix has its own receiver. It must not be used to fill in
    # a missing receipt from the original full workflow.
    cases = indexed(matches['cases'], 'case')
    require(cases.keys() == set(acceptance.CASES), 'stock comparison population')
    identities = set()
    for case, record in cases.items():
        raw = load(root/('stock-'+case+'.json'))
        arms = record['arms']
        require(set(arms) == set(acceptance.RELEASE_ARMS)
                and arms['api']['run_id'] == raw['run_id']
                and all(acceptance.compare_release_arms(arms).values()), 'unmatched stock arms')
        for name, row in arms.items():
            ident_run = uuid.UUID(row['run_id'])
            require(ident_run.int and ident_run not in identities
                    and row['preset_sha256'] == raw['preset_sha256']
                    and row['idea_input_sha256'] == raw['idea_input_sha256']
                    and row['route'] == raw['route'] and len(row['route']) > 1
                    and row['supplier_sha256'] == arms['api']['supplier_sha256']
                    and ident(row['supplier_sha256'])
                    and row['logical_parents'] and row['logical_hashes'] and row['canonical_results']
                    and row['logical_approvals'] and row['delivery_receipt'],
                    'unverified stock run')
            identities.add(ident_run)
        recovery = arms['api-recovery']
        require(recovery['after_second_restart'] == recovery['delivery_receipt']
                and recovery['reply_lost_before_settlement'] is True,
                'missing stock recovery')


def restart(root, binary):
    data = load(root/'loaded-restart.json')
    names = {'pinned_versions_and_publication_keys_stable','matched_control_history',
             'eight_replayed_commands','same_journal_and_outcome_as_control',
             'restart_preserved_committed_prefix','all_submission_receipts_replayed',
             'concurrent_changed_body_conflicts','all_command_effects_observed',
             'control_verified','replay_verified','pinned_delivery_receipts_and_effects_stable',
             'matched_delivery_results','connect_receiver_unchanged'}
    events = data['command_interlock']
    require(data['binary_sha256'] == binary and set(data['checks']) == names and
            all(v is True for v in data['checks'].values()) and len(events['redeliveries']) == 8
            and len(events['control_responses']) == 8 and events['normalized_control_matches']
            and data['connect_recheck'] == {'control':True,'restart':True}, 'restart observations')


def windows(root, binary, criterion):
    for tier in (1, 10):
        actual = verify_windows(binary, root/f'load-{tier}', tier)
        require(json.loads(json.dumps(actual)) == load(root/f'verify-load-{tier}.json')
                and actual[criterion] is True, f'{criterion} tier {tier}')


def route_inventory(matrix):
    required = {}

    def add(trial, key, item):
        require(isinstance(trial, str) and trial.startswith(workflow + '/')
                and (trial,key) not in required, 'missing or repeated route identity')
        required[trial,key] = (preset,item)

    for workflow, preset in verify_inventory(matrix).items():
        add(preset['nominal_trial'], '', None)
        stages = indexed(preset['stages'], 'id')
        for name, stage in stages.items():
            add(stage['trial'], 'stage/'+name, stage)
            if stage['manual_gate']:
                add(stage['rejection_trial'], 'rejected/'+name, stage)
            if stage['loop'] is not None:
                add(stage['loop_exhaustion_trial'], 'loop_exhausted/'+name, stage)
        # One nominal run supplies several distinct transitions. Do not let a
        # shared trial name replace its end receipt, or merge two disabled edges.
        seen = set()
        for edge in preset['routes']:
            origin = stages[edge['from']]
            key = f"edge/{edge['from']}/{edge['ordinal']}"
            require(key not in seen and edge['to'] in stages, 'invalid edge identity')
            seen.add(key)
            if edge['trial'] is None:
                require(edge['status'] == 'terminal_or_false' and
                        (origin['terminal'] or edge['when'].strip() == 'false'),
                        'missing reachable edge')
                continue
            add(edge['trial'], key, edge)
        for key, action in indexed(preset['bindings'],'id').items():
            require(key.startswith(workflow+'/') and action['stage'] in stages, 'binding origin')
            for trial in [action['success_trial'], *action['failure_trials']]:
                add(trial, key, action)
    return required


def routed_profiles(matrix, expected, adapters):
    """Profiles a workflow run must use. One without a trial counts by its own adapter exchange."""
    profiles = indexed(matrix['profiles'], 'id')
    assigned = {name: set(p['binding_trials']) for name, p in profiles.items()}
    for _, action in expected.values():
        if action and action.get('dispatch') == 'adapter':
            require({action['success_trial'], *action['failure_trials']} <= assigned.get(action['profile'], set()),
                    'action missing from its profile')
    require(set().union(*assigned.values()) <= {trial for trial, _ in expected}, 'unknown profile trial')
    observed = {row['trial'] for row in adapters}
    require(all(assigned[name] or p['adapter_trial'] in observed for name, p in profiles.items()),
            'unobserved adapter profile')
    return {name for name, trials in assigned.items() if trials}


def routes(matrix, supplement, adapters):
    expected = route_inventory(matrix)
    actual = {(r['trial'],r['binding']):r for r in supplement['receipts']}
    require(len(actual) == len(supplement['receipts']) and actual.keys() == expected.keys(),
            'missing or duplicated workflow branch')
    exercised, runs = set(), {}
    for (trial, bound), (preset, action) in expected.items():
        row = actual[trial,bound]
        run = uuid.UUID(row['run_id'])
        require(row['workflow'] == preset['id'] and row['snapshot'] == preset['workflow_snapshot_sha256']
                and row['catalog'] == preset['catalog_snapshot_sha256'] and ident(row['journal_sha256'])
                and row['transport'] == 'versioned_api' and run.int and runs.setdefault(trial,run) == run,
                'route identity')
        if not bound:
            require(row['final_status'] == 'completed' and row['restart_verified'] is True, 'nominal route')
        elif bound.startswith('edge/'):
            require(row['edge'] == [action['from'],action['ordinal'],action['to']], 'edge identity')
        elif bound.startswith(('stage/', 'rejected/', 'loop_exhausted/')):
            require(row['stage'] == action['id'] and uuid.UUID(row['stage_execution_id']).int, 'stage identity')
            if bound.startswith('rejected/'):
                require(row['decision'] == 'rejected' and uuid.UUID(row['approval_id']).int,
                        'missing rejected decision')
            if bound.startswith('loop_exhausted/'):
                require(row['counter'] == action['loop']['counter'] and
                        row['limit'] == action['loop']['max'] and row['exhausted'] is True,
                        'missing loop exhaustion')
        else:
            require(row['stage'] == action['stage'] and row['agent'] == action['agent']
                    and row['profile'] == action['profile'] and row['version_ids']
                    and all(uuid.UUID(v).int for v in row['version_ids']), 'binding identity')
            if action['dispatch'] == 'adapter':
                require(action['profile'] in row['invoked_profiles'], 'unobserved adapter')
            if trial in action['failure_trials']:
                require(row['error'] and row['failed_execution'] != row['recovered_execution']
                        and row['accepted_before'] == row['accepted_at_failure']
                        and row['resumed_from'] == row['accepted_before'], 'recovery receipt')
        exercised.update(row['invoked_profiles'])
    require(exercised == routed_profiles(matrix, expected, adapters), 'unexercised or unregistered adapter profile')
    require(supplement['adapters_sha256'] == manifest_digest(adapters), 'adapter observations changed')


def route_trials(matrix):
    """The registered population: one run for each trial, with every key it owes."""
    grouped = collections.defaultdict(dict)
    for (trial, key), item in route_inventory(matrix).items():
        grouped[trial][key] = item
    return dict(grouped)


def route_receipts(path, matrix, supplement):
    """Derive every receipt again from the published run journals."""
    require(not path.is_symlink() and sha256(path) == supplement['journals_sha256'], 'route journals changed')
    population, runs, derived = route_trials(matrix), {}, []
    with gzip.open(path, 'rt', encoding='utf-8') as stream:
        for line in map(str.rstrip, stream):
            journal = json.loads(line, object_pairs_hook=unique)
            trial, run = journal['trial'], journal['run']['id']
            require(route_journal.canonical(journal) == line and trial in population
                    and trial not in runs and run not in runs.values(), 'unknown or repeated route run')
            runs[trial] = run
            derived += route_journal.receipts(journal, population[trial], route_journal.sha(line))[0]

    def order(row):
        return row['trial'], row['binding']
    require(sorted(derived, key=order) == sorted(supplement['receipts'], key=order),
            'a route receipt differs from its run journal')


def calibration(directory, manifest):
    record = load(directory/'observer.json')
    paths = (LAUNCHER, PROBE, Path('scripts/p117_observer_calibration.py'))
    require(record['inputs'] == {str(p):manifest[str(p)] for p in paths}, 'probe source mismatch')
    require(inspect_calibration(record['runs'])['continuous'], 'calibration missing events')


def bound(directory, name, source, binary, root):
    data = load(directory/name)
    require(source == data['source_sha256'] and binary == data['binary_sha256']
            and data['registration_sha256'] == sha256(root/'registration.json'), 'unbound '+name)
    return data


def filesystem(directory, traces, matrix, reg, supplement):
    """Judge every registered session again from its published events.

    A probe alone, a sandbox policy or a zero counter cannot substitute for the
    events of the whole process tree. The registered purposes of each role, the
    matched file arms and the negative control decide what counts as clean.
    """
    protocol = reg['filesystem_protocol']

    def published(row):
        path = directory/row['file']
        require(path.resolve().is_relative_to(directory.resolve()) and path.is_file() and not path.is_symlink()
                and sha256(path) == row['sha256'], 'unbound trace '+row['file'])
        with lzma.open(path, 'rt', encoding='utf-8') as stream:
            return json.load(stream, object_pairs_hook=unique)

    require(file_trace.caught(published(traces['control'])) == set(protocol['forbidden']), 'negative controls')
    scheduled = {t['name']:t for t in reg['schedule'] if set(t['obligations']) & {'E2','E3','E4'}}
    targets = {(name,arm) for name,t in scheduled.items() for arm in file_trace.modes(t)}
    targets |= {(trial,'api') for trial in route_trials(matrix)}
    rows = {(r['trial'],r.get('arm',r['mode'])):r for r in traces['sessions']}
    require(len(rows) == len(traces['sessions']) and rows.keys() == targets, 'filesystem population')
    runs = {r['trial']:r['run_id'] for r in supplement['receipts']}
    for (trial,arm), row in rows.items():
        mode = arm if arm in ('files','mixed') else 'api'
        record = published(row)
        launches = file_trace.verdicts(record)
        require(record['trial'] == trial and record['mode'] == arm and row['mode'] == mode
                and row['launches'] == launches, 'trace identity '+trial)
        if trial in scheduled:
            killed = scheduled[trial]['kind'] in ('crash','reply-loss')
        else:
            require(record['run_id'] == row['run_id'] == runs.get(trial), 'trace of another run '+trial)
            killed = trial.endswith('/nominal')
        require(not killed or len(launches) > 1 and any(r['exit'] == -signal.SIGKILL for r in launches[:-1]),
                'unobserved restart '+trial)
        kinds = {kind for r in launches for _,_,kind,_ in r['operations']}
        require(set(protocol['operations_required']) <= kinds
                and all(r['roles'].get('control_plane') == 1 for r in launches)
                and any(r['roles'].get('provider') for r in launches), 'incomplete trace '+trial)
        require(file_trace.expected(mode,launches), 'unexpected file use '+trial)


def assess(gate, directory):
    manifest = source_manifest()
    source = manifest_digest(manifest)
    report = load(gate/'report.json')
    binary = report['daemon_binary_sha256']
    root = gate/'acceptance'
    reg = load(root/'registration.json')
    matrix = load(root/'p117-profiles.json')
    checks = {}

    def record(key, fn, *args):
        try:
            fn(*args)
        except Exception as error:
            checks[key] = {'passed':False, 'reason':type(error).__name__+': '+str(error)[:200]}
        else:
            checks[key] = {'passed':True}

    def supplement(name):
        return bound(directory,name,source,binary,root)

    def verify_census():
        data = supplement('census.json')
        census(data)
        require(datetime.datetime.strptime(data['time'],'%Y-%m-%d %H:%M:%S UTC') >=
                datetime.datetime.strptime(reg['started_utc'],'%Y-%m-%dT%H:%M:%SZ'), 'stale census')

    def observations():
        return adapter_rows((gate/'profile-adapters.log').read_text(),matrix)

    def route_matrix():
        data = supplement('routes.json')
        route_receipts(directory/'route-journals.jsonl.gz',matrix,data)
        routes(matrix,data,observations())

    record('candidate',registration,gate,report,manifest,source,binary)
    record('behavior',check_logs,gate,report)
    record('population',complete_trials,report)
    record('presets',verify_inventory,matrix)
    record('legacy',verify_census)
    record('adapters',observations)
    record('profile_matrix',route_matrix)
    record('remote_ui',ui,directory,manifest)
    record('E1_calibration',calibration,directory,manifest)
    record('E1',lambda: filesystem(directory,supplement('traces.json'),matrix,reg,supplement('routes.json')))
    record('E2',archives,root,reg,binary,{'repair','clean'})
    record('E3',archives,root,reg,binary,{'crash','reply-loss'})
    record('E4_receiver',release,root,binary)
    record('E2_E3_E4_stock',archives,root,reg,binary,{'stock'})
    record('stock_comparison',lambda: matched_stock(root,supplement('stock-runs.json')))
    record('blind_study',study,directory,source,binary)
    record('DB1',windows,root,binary,'db1_response_thresholds')
    record('DB2',windows,root,binary,'db2_thresholds')
    record('DB3',restart,root,binary)
    record('storage_costs',storage_costs,directory,source,binary)
    require(source_manifest() == manifest, 'source changed during assessment')
    return {'source_sha256':source,'binary_sha256':binary,'checks':checks,
            'full_cutover_status':'passed' if all(c['passed'] for c in checks.values()) else 'hold'}


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--assess',type=Path,required=True,metavar='NATIVE_GATE')
    parser.add_argument('--evidence',type=Path,required=True)
    args = parser.parse_args(argv)
    try:
        require(__debug__ and Path.cwd() == ROOT, 'run from repository with assertions enabled')
        result = assess(args.assess.resolve(strict=True),args.evidence.resolve(strict=True))
    except Exception as error:
        result = {'full_cutover_status':'hold', 'error':type(error).__name__+': '+str(error)[:200]}
    print(json.dumps(result,indent=2,sort_keys=True))
    return 0 if result['full_cutover_status']=='passed' else 1


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
