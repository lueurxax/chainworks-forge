"""Read back the P117 dossier from a checkout. Does not launch trials or grant admission."""
import gzip
import hashlib
import json
import math
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
from p117_evidence import manifest_digest
from p117_load_trace import verify_trace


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
    check(summary['source'] == source and summary['checks'] == len(checks) == 39, 'behavioral scope')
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
    trace = read('estrace.json')
    check(not trace['qualified'] and all(row['global_and_type_gaps'] > 0 for row in trace['runs']),
          'missing calibration limitation')


def verify_windows(binary):
    windows = read('windows.json')
    comparisons = []
    for tier, group in windows.items():
        for key, row in group.items():
            if not key.startswith('load-'):
                continue
            data = gzip.decompress((HERE / f'tier-{tier}-{key}.gz').read_bytes())
            check(digest(data) == row['source']['sha256'], key)
            w = json.loads(data)
            check(w['binary_sha256'] == binary and w['tier'] == int(tier), 'load binding')
            if not row['complete']:
                continue
            check(verify_trace(w) == row['waits'], 'command trace')
            for kind, values in row['commands'].items():
                requests = [item for item in w['operator'] if item['command'] == kind]
                valid = [item for item in requests if item['accepted']
                         and item['state_verified'] and item['journal_unique']]
                check(len(requests) == values['n'] and len(valid) == values['valid'], 'counts')
                replies = sorted(x['latency_ms'] for x in valid)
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
    print(f'DB1 comparisons within bound {sum(comparisons)}/{len(comparisons)}, required 24/24')


def main():
    verify_files()
    manifest = read('source-manifest.json')
    # Retain this closed, failed candidate. A later source manifest is checked
    # separately and must never be treated as the input of this earlier trial.
    check(manifest_digest(manifest) ==
          'd6c34c6c45b9928fe64f421fc8546275413692c513778a14b7babd79708f611a',
          'initial candidate changed')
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
    verify_windows(trials['binary'])
    print('Retained evidence consistent. Full cutover remains on hold.')


if __name__ == '__main__':
    main()
