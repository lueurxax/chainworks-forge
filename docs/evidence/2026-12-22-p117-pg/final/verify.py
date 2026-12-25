"""Read back the P117 dossier from a checkout. Does not launch trials or grant admission."""
import gzip
import hashlib
import json
import math
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[3]
sys.path.insert(0, str(ROOT / 'scripts'))
from p117_evidence import source_manifest, manifest_digest
from p117_load_trace import verify_trace
from p117_load_search import verify_search


def check(ok, message):
    if not ok:
        raise ValueError(message)


def read(name):
    return json.loads((HERE / name).read_bytes())


def digest(data):
    return hashlib.sha256(data).hexdigest()


def verify_files():
    retained = {}
    for line in (HERE / 'SHA256SUMS').read_text().splitlines():
        expected, file = line.split('  ', 1)
        check(Path(file).name == file and file not in retained, 'invalid evidence name')
        retained[file] = expected
    check(set(retained) == {p.name for p in HERE.iterdir() if p.is_file() and p.name != 'SHA256SUMS'},
          'evidence inventory changed')
    for name, value in retained.items():
        check(not (HERE / name).is_symlink() and digest((HERE / name).read_bytes()) == value, name)


def verify_native(source):
    native = read('behavior.json')
    summary = native['summary']
    checks = native['checks']
    check(summary['source'] == source and summary['checks'] == len(checks) == 41, 'behavioral scope')
    check(native['status'] == 'pass' and all(c['exit_code'] == 0 for c in checks), 'native exit')
    by_id = {c['id']: c for c in checks}
    check(len(by_id) == len(checks), 'duplicate check')
    check(sum(c['executed_tests'] for c in checks[5:]) == summary['rust'], 'Rust count')
    check(sum(c['executed_tests'] for c in checks[:5]) == summary['python'], 'Python count')
    predicates = [p for case in native['cases'] for p in case['predicates']]
    check(len(predicates) == summary['predicates'] == summary['credited'], 'predicate count')
    for item in predicates:
        observed = item['executed_test']
        check(observed in by_id[item['check']]['passed_tests']
              and observed.endswith(item['expected_test']), item['expected_test'])


def verify_ui(manifest, source):
    ui = read('remote-ui.json')
    check(ui['local_source_sha256'] == source and not ui['changed'] and ui['exit_code'] == 0,
          'remote binding')
    check(all(p.startswith('docs/') for p in ui['omitted_only_docs']), 'omitted source code')
    common = {p: v for p, v in manifest.items() if p not in ui['omitted_only_docs']}
    check(len(common) == ui['common_count'] and not set(common).intersection(ui['additional']),
          'ambiguous bindings')
    files = common | ui['additional']
    encoded = json.dumps(files, sort_keys=True, separators=(',', ':')).encode()
    check(len(files) == ui['remote_file_count'] and digest(encoded) == ui['manifest'], 'remote files')
    check(sum('verified=true' in line for line in ui['tests']) == 3, 'expected three live responses')
    for size in (100, 1000):
        check(sum(f'machine_outputs={size} PostgreSQL visits=3 ' in line for line in ui['tests']) == 1,
              f'plan at {size}')
    trace = json.loads((HERE.parent / 'estrace.json').read_bytes())
    check(not trace['qualified'] and all(row['global_and_type_gaps'] > 0 for row in trace['runs']),
          'missing calibration limitation')


def verify_windows(binary):
    windows = read('windows.json')
    comparisons = []
    effects = {}
    check(set(windows) == {'1', '10'}, 'missing tier')
    for tier, group in windows.items():
        required = {f'load-{r}-{arm}.json' for r in (1, 2, 3) for arm in 'AF'}
        check(set(group) == required | {'replay', 'verdict'}, 'window keys')
        verdict = group['verdict']
        mark = verdict['db2_marked_search']
        check(verify_search(HERE / f'db2-{tier}.json', binary, int(tier)) == mark,
              'DB2 observations do not replay')
        check(verdict['db1_response_thresholds'] and verdict['db2_wal_threshold']
              and verdict['db2_thresholds'] and mark['passed'], 'threshold verdict')
        check(mark['agent_history']['passed'] and len(set(mark['queued_request_ids'])) == 2
              and 0 <= mark['last_pending_reply_ms'] <= 30000
              and 0 <= mark['visible_during_publication_ms'] <= 30000
              and mark['wal_peak_bytes'] < 128 * 1024**2, 'DB2 catch-up')
        for key, row in group.items():
            if not key.startswith('load-'):
                continue
            data = gzip.decompress((HERE / f'tier-{tier}-{key}.gz').read_bytes())
            check(digest(data) == row['source']['sha256'], key)
            w = json.loads(data)
            check(w['binary_sha256'] == binary and w['tier'] == int(tier), 'load binding')
            check(row['complete'] and row['live'] == 2 * int(tier)
                  and row['publication_count'] == 8 * int(tier), 'saturation and writes')
            check(row['reader']['whole_workload_wal_peak_bytes'] < 128 * 1024**2, 'WAL')
            check(row['mode'] == ('api' if key.endswith('-A.json') else 'files'), 'arm')
            if row['mode'] == 'api':
                check(row['reader']['exact_while_pinned'], 'pinned version')
            check(set(row['commands']) == {'retry', 'approve'}, 'operator kinds')
            check(verify_trace(w) == row['waits'], 'command trace')
            for kind, values in row['commands'].items():
                requests = [item for item in w['operator'] if item['command'] == kind]
                valid = [item for item in requests if item['accepted']
                         and item['state_verified'] and item['journal_unique']]
                check(len(requests) == values['n'] and len(valid) == values['valid'], 'counts')
                check(values['n'] == values['valid'] == values['traced'] == 20
                      and not values['timeouts'] and not values['invalid']
                      and values['p95'] < 2000, 'DB1 responses')
                replies = sorted(x['latency_ms'] for x in valid)
                follow = [r for r in w['operator_followthrough'] if r['command'] == kind]
                check(len(follow) == 20 and all(r['verified'] for r in follow)
                      and len({r['request_id'] for r in follow}) == 20
                      and {(r['request_id'], r['journal_id'], r['run_id']) for r in follow}
                      == {(r['request_id'], r['journal_id'], r['run_id']) for r in valid},
                      'request to committed effect')
                spans = sorted(r['from_send_ms'] for r in follow)
                effects.setdefault((tier, kind, row['mode']), []).append((spans[-2], spans[-1]))
                for p in [95, 99]:
                    if replies:
                        check(replies[math.ceil(p * len(replies) / 100) - 1] == values[f'p{p}'],
                              'percentile')
        for label, recorded in group['replay'].items():
            file, kind, percentile = label.rsplit('-', 2)
            bounds = [g['commands'][kind][percentile] for k, g in group.items()
                      if k.endswith('-F.json') and g['complete']]
            measured = group[file]['commands'][kind][percentile]
            check(len(bounds) == 3 and max(bounds) == recorded['ceiling']
                  and measured == recorded['api'] and (measured <= max(bounds)) == recorded['within'],
                  label)
            comparisons.append(recorded['within'])
    check(len(comparisons) == 24 and all(comparisons), 'DB1 bounds')
    print(f'DB1 comparisons within bound {sum(comparisons)}/{len(comparisons)}, required 24/24')
    return {key: tuple(map(max, zip(*pairs))) for key, pairs in sorted(effects.items())}


def verify_experiments(source, binary):
    limits = read('costs.json')
    reg = limits['registration']
    check(reg['binary'] == binary and reg['source'] == source, 'cost binding')
    check(reg['observer'] == digest((HERE / 'postgres-costs.py').read_bytes()), 'cost code')
    check([[r['tier'], r['arm']] for r in limits['records']] == reg['order']
          == [[1, 'F'], [1, 'A'], [10, 'A'], [10, 'F']], 'cost population')
    identities = set()
    for rec in limits['records']:
        if rec['status'] != 'observed':
            raise ValueError('incomplete observed cost controls')
        series = rec['sample_series']
        check(len(series) == rec['sample_count'] > 2 and rec['first'] == series[0]
              and rec['last'] == series[-1], 'cost samples')
        check(all(a['inserted'] <= b['inserted'] for a, b in zip(series, series[1:])), 'WAL order')
        check(series[-1]['inserted'] - series[0]['inserted'] == rec['wal_delta']
              and max(x['inserted'] - x['redo'] for x in series) == rec['peak_distance'], 'WAL')
        i = rec['before']['system_id']
        check(i == rec['initial']['system_id'] == rec['after']['system_id'] and i not in identities
              and rec['before']['vacuum'] < rec['after']['vacuum'], 'disposable server')
        identities.add(i)
    blind = read('study.json')
    check(blind['binding']['binary_sha256'] == binary and blind['binding']['source_sha256'] == source,
          'study binding')
    expected = {(c, arm) for c in ('p070-r14', 'p070-r4', 'p106-r5', 'p106-r4')
                for arm in ('api', 'files-1', 'files-2', 'regenerate')}
    rows = blind['rows']
    check(len(rows) == 16 and {(r['case'], r['arm']) for r in rows} == expected, 'study arms')
    meta = blind['predeclared']
    check(not blind['binding']['smoke'] and not meta['smoke']
          and meta['files']['control-plane'] == binary
          and [[r['case'], r['arm']] for r in rows] == meta['schedule'], 'registered study')
    control = blind['bounded']['cases']
    check(blind['bounded']['exit_code'] == 0 and len(control) == 2
          and {r['file_control'] for r in control} == {False, True}
          and all(r['model'] == meta['pin'] and r['bundle_publications'] == 1 for r in control)
          and control[0]['output_hashes'] == control[1]['output_hashes'], 'bounded model probe')
    assessments = {r['id']: r['grades'] for r in blind['assessments']}
    check(len(assessments) == len(blind['assessments']) == 11
          and sum(1 for grades in assessments.values() if grades) == 2, 'assessment count')
    for receipt in blind['assessments']:
        valid = receipt['shape'] == 'grades_with_reasons'
        check(bool(receipt['grades']) == valid and receipt['has_error'] != valid
              and bool(receipt['failure']) != valid, 'grading failures')
    check(sum(len(meta['cases'][c]['required']) for c in meta['primary']) == 14,
          'primary rubric')
    check(blind['expected_counts'] == {'p070-r14': 7, 'p070-r4': 9, 'p106-r5': 9,
                                        'p106-r4': 11}, 'backlog population')
    for r in rows:
        calls = r['calls']
        measured = dict(calls=len(calls), rejected=sum(c['rejected'] for c in calls),
                        input=sum(c.get('prompt_eval_count') or 0 for c in calls),
                        output=sum(c.get('eval_count') or 0 for c in calls))
        check(measured == blind['usage'][r['case']][r['arm']], 'study usage')
        if 'grades' in r:
            check(r['grades'] == assessments[str(r['assessment_id'])]
                  and set(r['grades']) == set(meta['cases'][r['case']]['required']), 'masked rubric')
    primary = [r for r in rows if r['case'] != 'p106-r4']
    comparable = all(r['status'] == 'complete' and r['measured']
                     and r.get('recovery', {}).get('completed') is True
                     and r.get('coverage_count') == blind['expected_counts'][r['case']]
                     and r.get('initial_prompt_sha256') for r in primary)
    comparable = comparable and all(len({r['initial_prompt_sha256'] for r in primary
                                         if r['case'] == name}) == 1 for name in meta['primary'])
    check(comparable == blind['comparable'], 'matching editor controls')
    check(sum(r['status'] == 'complete' for r in primary) == blind['delivered_primary']
          and len(primary) == blind['required_primary'], 'study deliveries')
    if not blind['comparable']:
        check(not blind['qualified'], 'unmatched controls')
    else:
        wall = {arm: sum(r['seconds'] for r in primary if r['arm'] == arm)
                for arm in ('api', 'files-1', 'files-2', 'regenerate')}
        check(wall == blind['wall'] and blind['timing_pass'] == (
            wall['api'] <= max(wall['files-1'], wall['files-2'])
            and wall['api'] < wall['regenerate']), 'study times')
        if all('grades' in r for r in primary):
            lost = []
            for name in meta['primary']:
                keep = {k for k, v in meta['cases'][name]['prior'].items() if v == 'F'}
                for row in primary:
                    if row['case'] == name and row['arm'] != 'api':
                        keep.update(k for k, v in row['grades'].items() if v == 'F')
                api = next(r for r in primary if r['case'] == name and r['arm'] == 'api')
                lost.extend(sorted(k for k in keep if api['grades'].get(k) != 'F'))
            check(lost == blind['full_regressions'] and (not lost) == blind['quality_pass'],
                  'quality regressions')
    check(blind['qualified'] == bool(blind.get('quality_pass') and blind.get('timing_pass')
                                     and all(r['measured'] for r in rows)), 'study decision')


def verify_cutover(trials):
    archive = read('release-and-recovery.json')
    failed = {'stock-' + case for case in ('p070-r14', 'p070-r4', 'p106-r5', 'p106-r4')}
    check(set(trials['failed_trials']) == failed and len(trials['trials']) == 30, 'trial count')
    for key, trial in trials['trials'].items():
        if key in failed:
            check(trial['status'] == 'failed' and not archive[key]['completed_stock_route'],
                  'missing stock failure')
        else:
            check(trial['status'] == 'observed', key)
    states = {k: v['status'] for k, v in trials['obligations'].items()}
    check(states == dict(DB1='passed', DB2='passed', DB3='passed', E1='partial',
                         E2='failed', E3='failed', E4='failed', profile_matrix='not_proven',
                         remote_ui='not_proven'), 'local decision')
    e1 = read('negative-controls.json')
    check(digest((HERE / 'negative-controls.json').read_bytes()) ==
          archive['filesystem-calibration']['original']['sha256']
          and not e1['qualified_for_e1'] and not e1['missing_stat_detected']
          and e1['old_read_and_rename_blocked'], 'E1 limitations')
    restart = archive['loaded-restart']
    check(len(restart['checks']) == 13 and all(restart['checks'].values()), 'DB3 recovery')
    fault = restart['interlock']['fault']
    check(fault['delivered_tcp_requests'] == 8
          and fault['durable_before_kill'] == fault['blocked_by_write_interlock'] == 4
          and fault['daemon_exit_code'] == -9, 'DB3 fault point')
    pilot = archive['release']
    check(pilot['controlled_release_passed'] and all(pilot['comparison'].values())
          and not pilot['stock_idea_to_completion'], 'controlled release scope')


def main():
    verify_files()
    manifest = read('source-manifest.json')
    check(source_manifest() == manifest, 'checkout differs from measured inputs')
    source = manifest_digest(manifest)
    verify_native(source)
    verify_ui(manifest, source)
    trials = read('trials.json')
    registration = read('registration.json')
    check(source == registration['source_sha256'] == trials['source'], 'source')
    check(trials['registration_sha256'] == registration['original']['sha256'], 'registration')
    check(trials['full_cutover_status'] == 'hold', 'unexpected attestation')
    check(set(trials['trials']) == {x['name'] for x in registration['schedule']}, 'population')
    check(trials['binary'] == registration['binary_sha256'], 'candidate')
    verify_cutover(trials)
    verify_windows(trials['binary'])
    before = json.loads((HERE.parent / 'source-manifest.json').read_bytes())
    changed = read('changes.json')
    check(manifest_digest(before) == changed['previous'] and source == changed['current'], 'delta')
    check(set(before) == set(manifest) and changed['delta'] == {
        p: {'prior': before[p], 'now': value} for p, value in manifest.items() if before[p] != value
    }, 'changed files')
    extra = read('extra.json')
    check(extra['source'] == source and len(extra['checks']) == 3
          and all(v['exit_code'] == 0 for v in extra['checks'].values()), 'additional checks')
    verify_experiments(source, trials['binary'])
    census = read('census.json')
    check(census['stable_visible_ids_and_status'] and census['unresolved'] == 0
          and census['active'] == sum(census['by_status_snapshot_mode'].values()) == 8,
          'visible file contracts')
    cleanup = read('cleanup.json')
    check(not cleanup['present'] and cleanup['distinct'] == cleanup['intents']
          == sum(cleanup['grouped'].values()), 'recorded containers')
    print('Retained evidence consistent. Full cutover remains on hold.')


if __name__ == '__main__':
    main()
