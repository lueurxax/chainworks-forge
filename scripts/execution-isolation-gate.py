#!/usr/bin/env python3
"""Prove execution-scoped source confinement on owned native fixtures."""
import argparse
import contextlib
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import uuid
import datetime

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location('review_storage_gate', ROOT / 'scripts/review-storage-gate.py')
storage = importlib.util.module_from_spec(spec)
spec.loader.exec_module(storage)


def executed_tests(code, output):
    summaries = re.findall(r'^test result: ok\. (\d+) passed; (\d+) failed;', output, re.M)
    if code or not summaries or any(int(failed) for _,failed in summaries) or 'test result: FAILED.' in output:
        raise RuntimeError('execution_isolation_stage_failed')
    count = sum(int(passed) for passed,_ in summaries)
    if not count:
        raise RuntimeError('execution_isolation_no_executed_tests')
    return count


def test_artifact(output, name):
    matches = set()
    for line in output.splitlines():
        if not line.startswith('{'):
            continue
        row = json.loads(line)
        target = row.get('target', {})
        if (row.get('reason') == 'compiler-artifact' and target.get('name') == name
                and ('test' in target.get('kind', []) or row.get('profile', {}).get('test') is True)
                and row.get('executable')):
            matches.add(row['executable'])
    if len(matches) != 1:
        raise RuntimeError('execution_isolation_test_artifact_missing_or_ambiguous')
    return Path(matches.pop())


def production_artifact(output):
    matches = set()
    manifest = str(ROOT / 'control-plane/crates/daemon/Cargo.toml')
    for line in output.splitlines():
        if not line.startswith('{'):
            continue
        row = json.loads(line)
        target = row.get('target', {})
        if (row.get('reason') == 'compiler-artifact' and target.get('name') == 'control-plane'
                and target.get('kind') == ['bin'] and row.get('profile', {}).get('test') is False
                and row.get('manifest_path') == manifest and row.get('executable')):
            matches.add(row['executable'])
    if len(matches) != 1:
        raise RuntimeError('execution_isolation_production_artifact_missing_or_ambiguous')
    return Path(matches.pop())


def capture(command, log, env, timeout=1800):
    return storage.run(command, log, env=env, timeout=timeout)


def cargo(*args):
    return ['./scripts/cargo-managed', '--config',
            'target.aarch64-apple-darwin.runner=["env","CHAINWORKS_CARGO_SCCACHE=auto"]',
            *args, '--locked', '--offline', '--manifest-path', 'control-plane/Cargo.toml']


def build_artifacts(directory, env):
    """The controlled build owns the source-to-artifact mapping; a JSON receipt alone grants nothing."""
    before = storage.fingerprint()
    production = capture(cargo('build', '-p', 'daemon', '--message-format=json'), directory / 'daemon-build.log', env)
    production_binary = production_artifact(production).resolve(strict=True)
    import shutil
    bridge = directory / 'control-plane'
    shutil.copy2(production_binary, bridge)
    bridge.chmod(0o700)
    build = capture(cargo('test', '-p', 'daemon', '--bin', 'control-plane', '--no-run', '--message-format=json'),
                    directory / 'daemon-test-build.log', env)
    daemon_test = test_artifact(build, 'control-plane').resolve(strict=True)
    test_copy = directory / 'control-plane-test'
    shutil.copy2(daemon_test, test_copy)
    test_copy.chmod(0o700)
    storage.prepare_gate_artifact(bridge, supplied=False)
    if before != storage.fingerprint():
        raise RuntimeError('execution_isolation_source_changed_during_build')
    receipt = {'schema_version':'execution_isolation_build_v1', 'source_sha256':before,
               'source_bridge_sha256':storage.digest(bridge), 'daemon_test_sha256':storage.digest(test_copy)}
    storage.write(directory / 'build-receipt.json', receipt)
    return bridge, test_copy


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--out', type=Path, default=Path(os.environ.get('CHAINWORKS_EXECUTION_ISOLATION_EVIDENCE', str(ROOT / 'docs/evidence/execution-isolation' / datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%SZ')))))
    args = parser.parse_args()
    directory = args.out.resolve()
    directory.mkdir(parents=True, exist_ok=False)
    before = storage.fingerprint()
    receipt = {'schema_version':'execution_isolation_gate_v1', 'source_sha256':before, 'passed':False, 'stages':{}}
    build_env = {**os.environ, 'CHAINWORKS_AUTO_CACHE_CLEANUP':'0', 'CHAINWORKS_CARGO_SCCACHE':'0',
                 'RUSTC_WRAPPER':'', 'CARGO_BUILD_JOBS':'2', 'RUST_MIN_STACK':'8388608', 'PYTHONDONTWRITEBYTECODE':'1'}
    try:
        with tempfile.TemporaryDirectory(prefix='execution-isolation-host-') as scratch, contextlib.ExitStack() as fixtures:
            home = Path(scratch)
            # The parent review-storage gate supplies its disposable owner.
            # Standalone invocations provision the same fixture. Never infer
            # an endpoint from daemon configuration or a user's profile.
            keys = ('REVIEW_STORAGE_TEST_DATABASE_URL', 'REVIEW_STORAGE_TEST_INSTANCE',
                    'CHAINWORKS_REVIEW_STORAGE_TEST_POSTGRES')
            if not any(key in os.environ for key in keys):
                fixtures.enter_context(storage.POSTGRES['temporary_cluster'](directory, uuid.uuid4().hex))
            if (not all(os.environ.get(key) for key in keys)
                    or os.environ[keys[0]] != os.environ[keys[2]]):
                raise RuntimeError('incomplete_isolated_postgresql_fixture')
            build_env.update({key: os.environ[key] for key in keys})
            cargo_home = os.environ.get('CARGO_HOME', str(Path.home() / '.cargo'))
            rustup_home = os.environ.get('RUSTUP_HOME', str(Path.home() / '.rustup'))
            tests_env = {**build_env, 'MODE':'test', 'HOME':str(home), 'CODEX_HOME':str(home / '.codex'),
                         'CARGO_HOME':cargo_home, 'RUSTUP_HOME':rustup_home}
            for key in ('CHAINWORKS_MCP_TOKEN','OPENAI_API_KEY','ANTHROPIC_API_KEY','GOOGLE_API_KEY','GEMINI_API_KEY'):
                tests_env.pop(key,None)
            stages = (
                ('acp-native',['-p','acp','--test','source_confinement']),
                ('acp-runtime',['-p','acp','--lib','source_confinement']),
                ('acp-receipts',['-p','acp','--lib','runtime_receipt']),
                ('postgres-scopes',['-p','db','--lib','execution_source_scopes']),
                ('scoped-broker',['-p','engine','--lib','execution_broker']),
                ('source-dispatch',['-p','engine','--lib','execution_source_dispatch::tests']),
                ('source-policy',['-p','db','--test','review_source_access']),
                ('public-workflow',['-p','db','--test','workflow_outputs']),
                ('workspace-guard',['-p','engine','--lib','review_context_settlement::workspace_tests']),
                ('daemon-config',['-p','daemon','--bin','control-plane','malformed_selected_source_configuration_holds_startup']),
            )
            for label, selection in stages:
                print('Checking '+label, flush=True)
                text = capture(cargo('test',*selection)+['--','--test-threads=1','--color','never'], directory / (label+'.log'), tests_env)
                receipt['stages'][label] = executed_tests(0,text)
            artifact_output = capture(cargo('test','-p','acp','--test','source_confinement','--no-run','--message-format=json'),
                                      directory / 'native-test-build.log', build_env)
            native_test = test_artifact(artifact_output,'source_confinement').resolve(strict=True)
            capture([sys.executable,'scripts/execution-isolation-keychain-check.py','--test-binary',str(native_test),
                     '--out',str(directory / 'signed-source-native.log')], directory / 'signed-source-driver.log', build_env,120)
            receipt['signed_source_test_sha256'] = storage.digest(native_test)
            bridge, daemon_test = build_artifacts(directory, build_env)
            receipt['source_bridge_sha256'] = storage.digest(bridge)
            receipt['daemon_test_sha256'] = storage.digest(daemon_test)
            if before != storage.fingerprint():
                raise RuntimeError('execution_isolation_source_changed')
            receipt['passed'] = True
            return 0
    except Exception as error:
        receipt['error'] = str(error)
        print(str(error), file=sys.stderr, flush=True)
        return 1
    finally:
        storage.write(directory / 'receipt.json', receipt)


if __name__ == '__main__':
    raise SystemExit(main())
