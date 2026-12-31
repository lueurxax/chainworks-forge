#!/usr/bin/env python3
"""Run the P116 software checks on one disposable PostgreSQL server.

--with-swift also starts the macOS client test against a real daemon on that server.
"""
import argparse
import contextlib
import os
from pathlib import Path
import re
import runpy
import subprocess
import tempfile
import uuid

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ('REVIEW_STORAGE_TEST_DATABASE_URL', 'REVIEW_STORAGE_TEST_INSTANCE',
           'CHAINWORKS_REVIEW_STORAGE_TEST_POSTGRES')
# (package, target, test name filter)
CHECKS = (
    ('domain', ['--test', 'human_presentations'], ''),
    ('workflow', ['--test', 'p116_approval_contract'], ''),
    ('db', ['--test', 'p116_human_presentations'], ''),
    ('db', ['--test', 'human_files'], ''),
    ('engine', ['--test', 'p116_approval_settlement'], ''),
    ('engine', ['--test', 'command_journal_audit'], ''),
    ('engine', ['--lib'], 'p116_'),
    ('graphql-server', ['--test', 'p116_approvals'], ''),
    ('graphql-server', ['--lib'], 'p116_'),
    ('mcp-server', ['--test', 'p116_approvals'], ''),
    ('daemon', ['--test', 'review_context_quarantine'], 'p116_'),
)


def executed(output):
    """A filter that matches nothing also exits with zero, so count the tests."""
    return sum(int(n) for n in re.findall(r'^test result: ok\. (\d+) passed; 0 failed;', output, re.M))


def cargo_test(env, package, target, arguments):
    command = [str(ROOT / 'scripts/cargo-managed'), 'test', '--locked', '--offline', '-p', package,
               *target, '--', *arguments]
    run = subprocess.run(command, cwd=ROOT / 'control-plane', env=env, text=True,
                         stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    count = executed(run.stdout)
    passed = run.returncode == 0 and count > 0
    if not passed:
        print(run.stdout[-20000:], flush=True)
    return passed, count


def swift_client(env, scratch):
    """The exported store lives only as long as this gate's PostgreSQL server."""
    fixture = Path(scratch).resolve() / 'swift'
    fixture.mkdir(mode=0o700)
    exported_to = {'CHAINWORKS_P116_SWIFT_FIXTURE': str(fixture)}
    exported, _ = cargo_test({**env, **exported_to}, 'daemon', ['--test', 'review_context_quarantine'],
                             ['p116_export_swift_client_store', '--ignored'])
    # The Xcode build keeps the build directories that the caller chose.
    return exported and subprocess.run([str(ROOT / 'scripts/test-gate.sh'), 'proposal-116-swift'],
                                       cwd=ROOT, env={**os.environ, **exported_to}).returncode == 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--with-swift', action='store_true')
    with_swift = parser.parse_args().with_swift
    env = {**os.environ, 'MODE': 'test', 'RUST_MIN_STACK': os.environ.get('RUST_MIN_STACK', '8388608')}
    env.setdefault('CARGO_BUILD_JOBS', '2')
    # The shared directory would win over this gate's own one, and builds of two
    # checkouts in one directory can link each other's crates.
    env.pop('CHAINWORKS_SHARED_CARGO_TARGET_DIR', None)
    env['CARGO_TARGET_DIR'] = os.environ.get('CHAINWORKS_P116_CARGO_TARGET_DIR', 'target/proposal-116')
    threads = '--test-threads=' + os.environ.get('CHAINWORKS_P116_TEST_THREADS', '3')
    failed = []
    # Tests run with their own TMPDIR. They accept a store from outside it only under /tmp.
    with tempfile.TemporaryDirectory(prefix='p116-gate-', dir='/tmp') as scratch, contextlib.ExitStack() as server:
        if not any(os.environ.get(key) for key in FIXTURE):
            postgres = runpy.run_path(str(ROOT / 'scripts/review-storage-postgres.py'))
            server.enter_context(postgres['temporary_cluster'](Path(scratch), uuid.uuid4().hex))
        if not all(os.environ.get(key) for key in FIXTURE):
            raise SystemExit('incomplete_isolated_postgresql_fixture')
        env.update({key: os.environ[key] for key in FIXTURE})
        for package, target, name in CHECKS:
            label = ' '.join([package, *target, name]).strip()
            print(f'P116: {label}', flush=True)
            passed, count = cargo_test(env, package, target, [*([name] if name else []), threads])
            print(f'P116: {label}: {count} passed', flush=True)
            if not passed:
                failed.append(label)
        if with_swift:
            print('P116: Swift client against a restarted daemon', flush=True)
            if not swift_client(env, scratch):
                failed.append('Swift client')
    if failed:
        raise SystemExit('P116 checks failed: ' + '; '.join(failed))


if __name__ == '__main__':
    main()
