"""Identities and unfulfilled obligations shared by the P117 gate and trial driver."""
import hashlib
import json
from pathlib import Path
import re
import shutil

ROOT = Path(__file__).resolve().parents[1]
CONTRACT = ROOT / 'docs/evidence/rollout-contract/versioned-workflow-api/rollout-contract.json'
PRIOR = ROOT / 'docs/evidence/2026-12-08-p117/native-cutover'
STOCK = ROOT / 'docs/evidence/2026-12-09-p117-default-api'
ARCHIVE_REG = PRIOR.parent / 'receipt-recovery/candidate-28e0660b08a6/registration.json'
HISTORY = STOCK / 'load/summary.json'


def sha256(path):
    digest = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


# The engine exports run projections to the run UUID's meta-root using an
# adjacent .tmp file and rename. The crate-local daemon principal store is mutable auth data.
_RUN_EXPORT = re.compile(
    r'control-plane/crates/(?:engine|mcp-server)/\.chainworks/runs/'
    r'[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}/'
    r'(?:state/run-state\.json|artifacts/active-index\.json)(?:\.tmp)?'
)


def _generated_runtime_output(path):
    relative = path.relative_to(ROOT).as_posix()
    return (relative == 'control-plane/crates/daemon/principals.json'
            or _RUN_EXPORT.fullmatch(relative) is not None)


def source_manifest():
    paths = {ROOT / name for name in ('control-plane/Cargo.toml', 'control-plane/Cargo.lock','rust-toolchain.toml',
             'ChainworksForgeInfo.plist', 'docs/proposals/117-versioned-forge-api-without-intermediate-files.md')}
    for tree in ('control-plane/crates', 'control-plane/contracts', 'control-plane/test-support', 'Chainworks Forge', 'Chainworks ForgeTests', 'Chainworks ForgeUITests',
                 'Chainworks Forge.xcodeproj', 'TestPlans', 'examples', 'scripts'):
        paths.update(p for p in (ROOT / tree).rglob('*') if p.is_file()
                     and not {'__pycache__','xcuserdata','.git','.DS_Store'}.intersection(p.parts)
                     and p.suffix != '.pyc' and not _generated_runtime_output(p))
    for folder in (PRIOR, PRIOR.parent / 'db', PRIOR.parent / 'native', PRIOR.parent / 'replay',
                   PRIOR.parent / 'receipt-recovery', STOCK):
        paths.update(folder.glob('*.py'))
    study = ROOT / 'docs/evidence/2026-12-12-p117-r5/blind-study'
    paths.update([study/'study.py', study/'supplier.py'])
    from p117_observer_calibration import CALIBRATOR, PROBE
    paths.update([ROOT / CALIBRATOR, ROOT / PROBE,
                  ROOT / 'docs/evidence/2026-12-22-p117-pg/final/postgres-costs.py'])
    native_inputs = PRIOR.parent / 'native/native-results.json'
    paths.update([ARCHIVE_REG, HISTORY, native_inputs, PRIOR/'candidate-d7752e27b912/clean.json'])
    paths.update(ROOT / p for p in json.loads(native_inputs.read_text())['full_control_verified_retry']['attached_fixture_sha256'])
    for folder in (CONTRACT.parent, PRIOR/'retained-scopes'):
        paths.update(p for p in folder.rglob('*') if p.is_file())
    return {str(p.relative_to(ROOT)): sha256(p) for p in sorted(paths)}


def manifest_digest(manifest):
    return hashlib.sha256(json.dumps(manifest, sort_keys=True, separators=(',', ':')).encode()).hexdigest()


def verify_candidate(candidate, expected):
    if not candidate.is_file() or sha256(candidate) != expected:
        raise ValueError('candidate digest changed')


def pin_candidate(build, supplied, destination):
    expected = sha256(build)
    if supplied is not None:
        verify_candidate(supplied, expected)
    with build.open('rb') as src, destination.open('xb') as dest:
        shutil.copyfileobj(src, dest, length=1024 * 1024)
    destination.chmod(0o500)
    verify_candidate(destination, expected)
    return destination


def obligations():
    reasons = {
        'E1': 'Complete process-tree observation including both negative controls, restart and loss calibration',
        'E2': 'Original archive repair/quality comparison, complete matched route and stale competitor',
        'E3': 'Original archive matched crash windows, replay and complete route comparison',
        'E4': 'Complete stock route, receiver reconciliation, identity and second restart',
        'DB1': 'Verified operator windows at both tiers, absolute and relative command latency and durable outcome',
        'DB2': 'WAL, pinned exact version and marked authorized search/queue catch-up during continued writes',
        'DB3': 'Matched loaded restart, replay, accepted versions, conflict and pinned receipt identity',
        'profile_matrix': 'All supported workflows and installed real adapter profiles',
        'remote_ui': 'Approved remote UI execution',
    }
    return {key: {'status':'not_proven','requirement':reason,'observations':[]} for key,reason in reasons.items()}


def update_obligation(rows, key, status, observation):
    row = rows[key]
    row['observations'].append(observation)
    if row['status'] != 'failed':
        row['status'] = status


def relative_history():
    measured = json.loads(HISTORY.read_text())
    windows = [w['commands']['retry']['p99'] for w in measured['windows'] if w['mode']=='api']
    ceiling = measured['file_ceiling_ms']['retry']['p99']
    return {'source':str(HISTORY.relative_to(ROOT)), 'source_sha256':sha256(HISTORY),
            'binary_sha256':measured['binary_sha256'],'api_max_retry_p99_ms':max(windows),
            'file_ceiling_retry_p99_ms':ceiling,'status':'failed' if max(windows)>ceiling else 'passed'}
