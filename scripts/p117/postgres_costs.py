"""Supplement P117 DB2 on clean, disposable clusters. No latency credit."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
from unittest.mock import patch

sys.path.insert(0, str(Path.cwd() / 'scripts'))
import p117_workload as workload
from p117_load_trace import storage_driver, verify_trace
from p117_postgres import isolated_postgres
from p117_evidence import sha256, source_manifest, manifest_digest, verify_candidate

SEQUENCE = ((1, 'F'), (1, 'A'), (10, 'A'), (10, 'F'))
STATS = """SELECT json_build_object(
    'database', current_database(),
    'instance', current_setting('chainworks.test_instance'),
    'system_id', (SELECT system_identifier::text FROM pg_control_system()),
    'wal_bytes', (SELECT wal_bytes FROM pg_stat_wal),
    'db_bytes', pg_database_size(current_database()),
    'tables', count(*), 'dead', sum(n_dead_tup),
    'live', sum(n_live_tup), 'vacuum', sum(vacuum_count),
    'autovacuum', sum(autovacuum_count)
) FROM pg_stat_user_tables"""


def require(ok, message):
    if not ok:
        raise ValueError(message)


def write(path, data):
    with path.open('x') as out:
        json.dump(data, out, sort_keys=True, indent=2)
        out.write('\n')


def measured(points):
    return dict(sample_count=len(points), sample_series=points, first=points[0], last=points[-1],
                wal_delta=points[-1]['inserted'] - points[0]['inserted'],
                peak_distance=max(p['inserted'] - p['redo'] for p in points))


def measure(candidate, digest, outfile, tier, arm, result):
    driver = storage_driver()
    points = []

    # Keep one query in each original sampling slot. Record two independent
    # coordinates so checkpoint movement cannot hide cumulative WAL growth.
    class MeteredLab(driver.TrialLab):
        def close(self):
            # Diagnostics only. Query no additional data from the daemon. The
            # original load function closes the lab after the timing interval.
            try:
                trace = self.root / 'daemon.log'
                if trace.is_file():
                    counts = {}
                    with trace.open('rb') as lines:
                        for line in lines:
                            if b'process_returned' not in line:
                                continue
                            clean = re.sub(rb'\x1b\[[0-9;]*m', b'', line)
                            match = re.search(rb'advance_event="process_returned".*?'
                                              rb'work_item_id_hash="?([a-f0-9]{16})"?.*?'
                                              rb'work_item_attempt=(\d+) outcome="([a-z_]+)"', clean)
                            if match:
                                name = match[3].decode('ascii')
                                counts[name] = counts.get(name, 0) + 1
                    result['advance_outcomes_before_close'] = counts
            finally:
                super().close()

        def retained_wal(self):
            row, = self.read("""SELECT pg_wal_lsn_diff(x.pos, '0/0'::pg_lsn)::bigint AS inserted,
                             pg_wal_lsn_diff(redo_lsn,'0/0'::pg_lsn)::bigint AS redo
                             FROM (SELECT pg_current_wal_insert_lsn() AS pos OFFSET 0) x
                             CROSS JOIN pg_control_checkpoint()""")
            value = row['inserted'] - row['redo']
            require(value >= 0 and (not points or row['inserted'] >= points[-1]['inserted']),
                    'nonmonotone WAL sample')
            points.append(row)
            return value

    @contextmanager
    def meter(directory):
        with isolated_postgres(directory) as (cid, port):
            intent, = directory.glob('container-intent-*')
            require(re.fullmatch('[a-f0-9]{64}', cid) and intent.read_text() == cid,
                    'unregistered container')
            instance = os.environ['REVIEW_STORAGE_TEST_INSTANCE']

            def sql(query):
                return subprocess.check_output(
                    ['docker', 'exec', cid, 'psql', '-X', '-v', 'ON_ERROR_STOP=1',
                     '-U', 'postgres', '-d', 'review_storage', '-Atc', query],
                    text=True, timeout=90).strip()

            def stats():
                row = json.loads(sql(STATS))
                require(row.pop('instance') == instance and row.pop('database') == 'review_storage'
                        and row['tables'] > 0, 'not the disposable fixture')
                return row

            initial = stats()
            try:
                yield cid, port
            finally:
                # Lab.close runs on success and failure. Keep incomplete evidence separate.
                # Do not issue VACUUM against a server supplied by the caller.
                before = stats()
                require(before['system_id'] == initial['system_id'], 'changed PostgreSQL owner')
                started = time.monotonic()
                require(sql('VACUUM (ANALYZE)') == 'VACUUM', 'vacuum did not finish')
                elapsed = time.monotonic() - started
                after = stats()
                limit = time.monotonic() + 5
                while after['vacuum'] <= before['vacuum'] and time.monotonic() < limit:
                    time.sleep(0.25)
                    after = stats()
                require(after['system_id'] == before['system_id']
                        and after['vacuum'] > before['vacuum'], 'missing vacuum observation')
                result.update(initial=initial, before=before, after=after, vacuum_s=elapsed)

    try:
        with patch.object(workload, 'isolated_postgres', meter), patch.object(driver, 'TrialLab', MeteredLab):
            workload.run_window(candidate, digest, outfile, tier, arm)
    finally:
        # Keep the samples even when an advance needed a second attempt.
        # The registered window verifier still controls the arm's status.
        if points:
            result.update(measured(points))
            write(outfile.with_suffix('.samples.json'), points)

    window = json.loads(outfile.read_text())
    verify_trace(window)
    require(len(points) > 2, 'missing WAL interval')
    require(window['initial_live_provider_processes'] == tier * 2, 'profile not saturated')
    require(len(window['publications']) == tier * workload.WAVES * 2, 'incomplete publications')
    result['window_sha256'] = sha256(outfile)


def main():
    binary, out = (Path(arg).resolve() for arg in sys.argv[1:])
    registration = json.loads((binary.parent / 'acceptance/registration.json').read_text())
    require(str(binary) == registration['candidate'] and not binary.stat().st_mode & 0o222,
            'expected a registered read-only candidate')
    digest = registration['binary_sha256']
    source = registration['source_sha256']
    verify_candidate(binary, digest)
    require(manifest_digest(source_manifest()) == source, 'source changed')
    out.mkdir(mode=0o700)
    rules = dict(source=source, binary=digest, observer=sha256(Path(__file__)), order=SEQUENCE,
                 scope='Extra DB2 series. No DB1 timing credit. One fresh cluster per arm.',
                 wal='Insert LSN growth and distance to redo from baseline to last drain sample',
                 dead='pg_stat_user_tables estimates after daemon exit, before and after VACUUM ANALYZE')
    write(out / 'registration.json', rules)
    records = []
    for tier, arm in SEQUENCE:
        path = out / f'window-{tier}-{arm}.json'
        row = dict(tier=tier, arm=arm, status='failed')
        try:
            measure(binary, digest, path, tier, arm, row)
            row['status'] = 'observed'
        except Exception as error:
            row['error'] = type(error).__name__ + ': ' + str(error)[:200]
        write(path.with_suffix('.stats.json'), row)
        print(tier, arm, row['status'], row.get('error', ''), flush=True)
        records.append(row)
        verify_candidate(binary, digest)
        require(manifest_digest(source_manifest()) == source and rules['observer'] == sha256(Path(__file__)),
                'source or observer changed')
    write(out / 'summary.json', dict(registration=rules, records=records))
    return int(any(r['status'] != 'observed' for r in records))


if __name__ == '__main__':
    sys.exit(main())
