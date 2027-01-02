"""Identities and unfulfilled obligations shared by the P117 gate and trial driver."""
import hashlib
import json
from pathlib import Path
import shutil

ROOT = Path(__file__).resolve().parents[1]
CONTRACT = ROOT / 'control-plane/contracts/rollout/versioned-workflow-api/rollout-contract.json'
PRIOR = ROOT / 'scripts/p117/history/native-cutover'
STOCK = ROOT / 'scripts/p117/default-api'
PEER = ROOT / 'scripts/review_storage_pg/peer.py'
ARCHIVE_REG = PRIOR.parent / 'receipt-recovery/candidate-28e0660b08a6/registration.json'


def sha256(path):
    digest = hashlib.sha256()
    with Path(path).open('rb') as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b''):
            digest.update(chunk)
    return digest.hexdigest()


def rollout_fixture(name):
    """Locate a fixture the archived runs know by its retired evidence path."""
    return (ROOT / 'control-plane/contracts/rollout'
            / Path(name).relative_to('docs/evidence/rollout-contract'))


# The crate-local daemon principal store is mutable auth data.
PRINCIPALS = ROOT / 'control-plane/crates/daemon/principals.json'


def source_manifest():
    paths = {ROOT / name for name in ('control-plane/Cargo.toml', 'control-plane/Cargo.lock','rust-toolchain.toml',
             'ChainworksForgeInfo.plist', 'docs/proposals/117-versioned-forge-api-without-intermediate-files.md')}
    for tree in ('control-plane/crates', 'control-plane/contracts', 'control-plane/test-support', 'Chainworks Forge', 'Chainworks ForgeTests', 'Chainworks ForgeUITests',
                 'Chainworks Forge.xcodeproj', 'TestPlans', 'examples', 'scripts'):
        paths.update(p for p in (ROOT / tree).rglob('*') if p.is_file()
                     and not {'__pycache__','xcuserdata','.git','.DS_Store'}.intersection(p.parts)
                     and p.suffix != '.pyc' and p != PRINCIPALS)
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
        'DB1': 'Verified operator windows at both tiers, absolute command latency and durable outcome',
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
