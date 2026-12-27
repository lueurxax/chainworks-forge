#!/usr/bin/env python3
"""Current-binary P117 trials with private ACP supplier and independent receiver."""
from __future__ import annotations

import argparse
import contextlib
import copy
import datetime as dt
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib
import json
import multiprocessing
import os
import platform
import zipfile
from pathlib import Path
import shutil
import shlex
import sqlite3
import subprocess
import sys
import tarfile
import time
import uuid
from unittest.mock import patch

# Receiver-only callers load this file through importlib from other directories.
sys.path.insert(0,str(Path(__file__).resolve().parent))
from p117_evidence import (ARCHIVE_REG, obligations, update_obligation, relative_history,
                           source_manifest, manifest_digest, sha256, verify_candidate)
import p117_workload as workload
from p117_postgres import archive_labs
import p117_observation as observation
import p117_reply_loss as reply_loss

ROOT = Path(__file__).resolve().parents[1]
PRIOR = ROOT / 'docs/evidence/2026-12-08-p117/native-cutover'
STOCK = ROOT / 'docs/evidence/2026-12-09-p117-default-api'


def serve(root: str, channel, drop_ack: bool = False) -> None:
    directory = Path(root)
    directory.mkdir(parents=True, exist_ok=True)
    database = directory / 'receiver.db'
    with contextlib.closing(sqlite3.connect(database)) as db, db:
        db.execute('CREATE TABLE uploads(operation TEXT PRIMARY KEY, sha256 TEXT, byte_length INTEGER, upload_id TEXT)')
        db.execute('CREATE TABLE requests(operation TEXT, sha256 TEXT, byte_length INTEGER)')

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

        def acknowledge(self, code, key, checksum, length, upload_id):
            response = json.dumps({'status': 'accepted', 'upload_id': upload_id, 'sha256': checksum,
                                   'byte_length': length, 'idempotency_key': key}).encode()
            self.send_response(code)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(response)))
            self.send_header('Connection', 'close')
            self.end_headers()
            self.wfile.write(response)

        def do_GET(self):
            key = self.headers.get('Idempotency-Key', '')
            with contextlib.closing(sqlite3.connect(database)) as db:
                row = db.execute('SELECT sha256,byte_length,upload_id FROM uploads WHERE operation=?', (key,)).fetchone()
            if self.path != '/upload' or row is None:
                self.send_error(404)
                return
            checksum, length, upload_id = row
            with (directory / upload_id).open('rb') as binary:
                digest = hashlib.sha256()
                for block in iter(lambda: binary.read(65536), b''):
                    digest.update(block)
                if digest.hexdigest() != checksum or binary.tell() != length:
                    self.send_error(409)
                    return
            self.acknowledge(200, key, checksum, length, upload_id)

        def do_POST(self):
            key = self.headers.get('Idempotency-Key', '')
            try:
                length = int(self.headers.get('Content-Length', '-1'))
            except ValueError:
                length = -1
            if self.path != '/upload' or not key or len(key) > 256 or not 0 <= length <= 256 * 1024 * 1024:
                self.send_error(400)
                return
            self.connection.settimeout(30)
            digest = hashlib.sha256()
            remaining = length
            # The receiver owns this build artifact; it is outside Forge's tree.
            temporary = directory / (uuid.uuid4().hex + '.incoming')
            with temporary.open('xb') as output:
                while remaining:
                    block = self.rfile.read(min(65536, remaining))
                    if not block:
                        raise ConnectionError('incomplete upload')
                    output.write(block)
                    digest.update(block)
                    remaining -= len(block)
            checksum = digest.hexdigest()
            with contextlib.closing(sqlite3.connect(database, timeout=30)) as db, db:
                db.execute('INSERT INTO requests VALUES (?,?,?)', (key, checksum, length))
                prior = db.execute('SELECT sha256,byte_length,upload_id FROM uploads WHERE operation=?', (key,)).fetchone()
                if prior:
                    temporary.unlink()
                    upload_id = prior[2]
                else:
                    upload_id = hashlib.sha256((key + ':' + checksum).encode()).hexdigest()
                    temporary.replace(directory / upload_id)
                    db.execute('INSERT INTO uploads VALUES (?,?,?,?)', (key, checksum, length, upload_id))
            # The caller may shut the receiver down as soon as it sees any
            # response. Commit the request log before sending conflicts too.
            if prior and prior[:2] != (checksum, length):
                self.send_error(409)
                return
            if not drop_ack:
                self.acknowledge(201, key, checksum, length, upload_id)

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    channel.send(server.server_address[1])
    channel.close()
    server.serve_forever()


@contextlib.contextmanager
def receiver(directory: Path):
    parent, child = multiprocessing.get_context('spawn').Pipe(duplex=False)
    process = multiprocessing.get_context('spawn').Process(target=serve, args=(str(directory), child))
    process.start()
    child.close()
    try:
        if not parent.poll(30):
            raise TimeoutError('independent receiver did not start')
        yield f'http://127.0.0.1:{parent.recv()}/upload'
    finally:
        parent.close()
        process.terminate()
        process.join(5)
        if process.is_alive():
            process.kill()
            process.join(5)


def write(path: Path, payload: dict) -> None:
    path.write_text(json.dumps(payload, ensure_ascii=False, indent=2) + '\n')


def capture_release_receipts(lab, version, rid, arm):
    for name in ('release_bundle_manifest', 'connect_upload_receipt'):
        record = version(lab.client, rid, 'latest', name)
        arm[name] = json.loads(record['content'])
    effects = lab.read("SELECT idempotency_key FROM side_effects WHERE run_id=? AND effect_kind='connect_upload' AND status='settled'", (rid,))
    arm['native_upload_keys'] = [effect['idempotency_key'] for effect in effects]


def verify_release_receiver(storage, arm, completed):
    with contextlib.closing(sqlite3.connect((storage / 'receiver.db').as_uri()+'?mode=ro', uri=True)) as db:
        arm['independent_receiver_actions'] = db.execute('SELECT COUNT(*) FROM uploads').fetchone()[0]
        arm['independent_receiver_requests'] = db.execute('SELECT COUNT(*) FROM requests').fetchone()[0]
        arm['received'] = [dict(zip(('sha256', 'byte_length', 'upload_id', 'operation'), row)) for row in
                           db.execute('SELECT sha256,byte_length,upload_id,operation FROM uploads')]
    arm['receiver_verified'] = False
    if completed and len(arm['received']) == 1 and not arm.get('error'):
        received = arm['received'][0]
        bundle = arm['release_bundle_manifest']
        upload = arm['connect_upload_receipt']
        arm['receiver_verified'] = (arm['independent_receiver_requests'] == 1
                                    and upload['artifact_id'] == received['upload_id']
                                    and bundle['checksum_sha256'] == received['sha256']
                                    and bundle['size_bytes'] == received['byte_length']
                                    and arm['native_upload_keys'] == [received['operation']])


RELEASE_ARMS = ('files', 'api', 'api-recovery')
API_RELEASE_ARMS = RELEASE_ARMS[1:]
RELEASE_EQUALITIES = ('base', 'receiver_parent', 'receiver_commit', 'tree',
                      'workflow_without_transport_sha256', 'catalog_snapshot_sha256', 'logical_approvals',
                      'logical_parents', 'logical_hashes', 'canonical_results')
RELEASE_RULES = {
    'workflow': 'One controlled handoff and shipped release/finalizer. Compare all logical parents and provider outputs.',
    'identity': 'Check each run ID, its provisioned branch, worktree, repo and receiver against its frozen inputs.',
    'state': 'Keep the raw terminal hash. Compare the system-owned file projection and the versioned result by terminal state and status.',
    'provenance': 'Check preflight against the approved hash. File diagnostics mask the workspace. API diagnostics use a logical name.',
    'commit': 'A repository-local prepare-commit-msg hook removes the generated run UUID. Compare exact commit and parent.',
    'build': 'Disable Xcode debug paths in the fixture. Compare retained and independently rehashed tar bytes.',
    'time': 'Check native timestamps inside the approval-to-completion interval.',
    'recovery': 'Stop after the private Git receiver accepts. Verify, lose the clear reply, restart again and replay.',
}


def require_release(condition, message):
    if not condition:
        raise ValueError(message)


# The retained file runner uses SQLite's implicit rowid. Artifacts under
# PostgreSQL are ordered by the durable creation timestamp and stable key.
HISTORICAL_PATH_QUERY = 'SELECT file_path FROM artifacts WHERE run_id=? AND name=? ORDER BY rowid DESC'
ARTIFACT_PATH_QUERY = 'SELECT file_path FROM artifacts WHERE run_id=? AND name=? ORDER BY created_at DESC, id DESC'


def release_file_rows(lab, rid, name):
    if name != 'run_state':
        return lab.read(ARTIFACT_PATH_QUERY + ' LIMIT 1', (rid, name))
    # run_state belongs to Forge. The index records its physical name, not
    # a supplier output. Match the exact run-scoped projection, not a basename
    # from another stage, and reject aliases outside this workspace.
    workspace = lab.workspaces[0].resolve()
    expected = workspace / '.chainworks' / 'runs' / rid / 'state/run-state.json'
    require_release(expected.resolve() == expected and expected.is_relative_to(workspace),
                    'unexpected terminal projection path')
    rows = lab.read(ARTIFACT_PATH_QUERY, (rid, 'run-state.json'))
    require_release(rows and all(workspace / row['file_path'] == expected for row in rows),
                    'unregistered or ambiguous terminal projection')
    return rows[:1]


def controlled_file(lab, rid, name):
    rows = release_file_rows(lab, rid, name)
    require_release(len(rows) == 1, 'missing file artifact ' + name)
    source = (lab.workspaces[0] / rows[0]['file_path']).resolve()
    require_release(source.is_relative_to(lab.root), 'file control escaped its private workspace')
    return source.read_text()


def standalone_report(module):
    # The file collector stamps P116 provenance before publishing. Give both
    # writers the same complete, canonical *input* for an independent run. Do
    # not drop any fields or rewrite a single byte of the observed reports.
    report = module.FINAL['run_report']
    require_release(set(report) == {'summary'}, 'release report schema changed')
    return {**report, 'continued_from_run_id': None, 'continued_as_run_id': None,
            'carry_forward_readback': None, 'carry_forward_input_provenance': []}


def file_final_outputs(module):
    # The current file executor reserves run_state for the control plane.
    # The peer still writes every declared supplier output and hands the
    # native receipt back unchanged in meaning.
    require_release(set(module.FINAL) == {'run_report', 'run_state'}, 'unexpected release fixture outputs')
    return {'run_report': module.FINAL['run_report']}


def file_terminal_state(projection, rid, end):
    require_release(projection['run_id'] == rid and projection['current_state'] == end
                    and projection['status'] == 'completed', 'invalid terminal file projection')
    return {'status': projection['status'], 'next_stage': projection['current_state']}


def capture_controlled_release(lab, module, mode, arm):
    """Read both transports while the isolated daemon, checkout and archive still exist."""
    rid = arm['run_id']
    is_file = mode == 'files'
    records = {}

    def read(name):
        if name not in records:
            if is_file:
                records[name] = controlled_file(lab, rid, name)
            else:
                record = module.version(lab.client, rid, 'latest', name)
                require_release(module.digest(record['content']) == record['sha256'], f'bad {name} digest')
                records[name] = record['content']
        return records[name]

    for name in ('release_bundle_manifest', 'connect_upload_receipt', 'release_manifest',
                 'git_push_receipt', 'delivery_receipt'):
        arm[name] = json.loads(read(name))
    require_release(all(arm['delivery_receipt'][k] == value for k, value in module.FINAL['run_report'].items()
                        if k != 'summary'), 'unexpected carry-forward provenance in release')
    keys = lab.read("SELECT idempotency_key FROM side_effects WHERE run_id=? AND effect_kind='connect_upload' AND status='settled'", (rid,))
    arm['native_upload_keys'] = [row['idempotency_key'] for row in keys]
    bundle = arm['release_bundle_manifest']
    product = Path(bundle['archive_path']).resolve()
    require_release(product.is_relative_to(lab.root) and product.is_file()
                    and product.stat().st_size == bundle['size_bytes'] and sha256(product) == bundle['checksum_sha256'],
                    'retained archive does not match the bundle manifest')

    if mode == 'api-recovery':
        arm.update(receiver_commit=arm['received_commit'], tree=arm['receiver_tree'], finished=module.utc())
        arm['peer'] = lab.log_events()
        require_release(arm['lost_response'] == {'http_status': 200, 'reply_bytes_consumed': 0}
                        and arm['kill_after_receive']['exit'] == arm['kill_after_clear']['exit'] == -9
                        and len({arm['kill_after_receive']['pid'], arm['restarted_pid'], arm['second_restart_pid']}) == 3
                        and arm['receipt'] == arm['replayed_clear']['receipt'] == arm['same_disposition_new_key']['receipt']
                        and arm['receipt']['sha256'] == module.digest(read('git_push_receipt')),
                        'Git restart or receipt redelivery mismatch')

    frozen = lab.read('SELECT workflow_snapshot_json,catalog_snapshot_hash,delivery_configuration_json FROM runs WHERE id=?', (rid,))[0]
    snapshot = json.loads(frozen['workflow_snapshot_json'])
    expected = 'files' if is_file else 'versioned_api'
    require_release(snapshot['workflow']['execution'].pop('artifact_transport') == expected, 'wrong frozen transport')
    require_release(json.loads(frozen['delivery_configuration_json']) == arm['frozen_delivery'], 'delivery configuration drift')
    arm['workflow_without_transport_sha256'] = module.digest(module.body(snapshot))
    arm['catalog_snapshot_sha256'] = frozen['catalog_snapshot_hash']

    for name in [*module.SEEDS, *module.SETUP_TEST, 'approved_proposal', 'run_report']:
        read(name)
    peers = arm['peer']
    require_release([event['task'] for event in peers] == [
        'supply_controlled_release_inputs', 'initial_implementation', 'finalize_run_and_produce_receipts'],
        'unexpected supplier route or repeated invocation')
    outputs = {name: value for event in peers for name, value in event['output_hashes'].items()
               if name != 'delivery_receipt'}
    require_release(outputs == {name: module.digest(module.body(value)) for name, value in
                                {**module.SEEDS, **module.SETUP_TEST, **module.FINAL}.items()},
                    'fixture output bytes changed')
    require_release(all(module.digest(read(name)) == digest for name, digest in outputs.items()), 'accepted output differs from supplier')
    raw_state = read('run_state')
    arm['terminal_state_sha256'] = module.digest(raw_state)
    require_release(arm['terminal_state_sha256'] == (arm['output_hashes']['run_state'] if is_file else outputs['run_state']),
                    'terminal state changed during readback')
    if is_file:
        state = file_terminal_state(json.loads(raw_state), rid, module.END)
        outputs['run_state'] = module.digest(module.body(state))
    arm['logical_hashes'] = {**outputs, 'approved_proposal': module.digest(read('approved_proposal'))}
    require_release(read('approved_proposal') == read('proposal_current') == module.PROPOSAL,
                    'approved bytes differ from the request')
    readback = arm['delivery_receipt']['rollout_contract_readback']
    basis, = lab.read("""SELECT c.proposal_content_hash, c.contract_object_hash, c.redaction_state,
                     c.diagnostics_json, a.file_path FROM rollout_contract_checks c
                     JOIN artifacts a ON a.run_id=c.run_id AND a.id=c.content_snapshot_id
                     WHERE c.id=? AND c.run_id=? AND c.lifecycle_state='terminal' AND a.name='approved_proposal'""",
                     (readback['authoritative_record_id'], rid))
    # File diagnostics scrub their absolute workspace prefix. API diagnostics
    # name a logical record. Validate each provenance against its own source.
    if is_file:
        relative = (lab.workspaces[0] / basis['file_path']).resolve().relative_to(lab.workspaces[0])
        source = '<workspace>/' + str(relative)
    else:
        source = 'approved_proposal'
        require_release(basis['file_path'].startswith(f'chainworks://runs/{rid}/workflow-outputs/'),
                        'approved preflight input is not a run-scoped record')
    require_release(basis['proposal_content_hash'] == 'sha256:' + arm['logical_hashes']['approved_proposal']
                    and basis['redaction_state'] == readback['diagnostic_redaction'] == ('partial' if is_file else 'none')
                    and f'rollout_contract_v1 not_applicable source={source}#rollout_contract_v1'
                    in json.loads(basis['diagnostics_json']), 'rollout diagnostic provenance mismatch')
    arm['preflight_basis'] = {**basis, 'source': source}
    if not is_file:
        for event in peers[1:]:
            require_release(event['inputs']['approved_proposal']['sha256'] == arm['logical_hashes']['approved_proposal']
                            and all(module.digest(read(k)) == v['sha256'] for k, v in event['inputs'].items()),
                            'supplier read a different input version')

    # Use the actual dispatched parents. The file finalizer reserializes the
    # native receipt, whereas the API finalizer consumes it as a pinned input.
    parents = {'approved_proposal': ['proposal_current']}
    items = lab.read("SELECT payload_json FROM work_items WHERE run_id=? AND kind='invoke_agent' ORDER BY rowid", (rid,))
    for row in items:
        task = json.loads(row['payload_json'])
        inputs, names = list(task['task_inputs']), list(task['task_outputs'])
        if task['task_name'] == 'finalize_run_and_produce_receipts' and is_file:
            names.remove('delivery_receipt')
            inputs.append('delivery_receipt')
        if task['task_name'] == 'build_and_distribute':
            names.append('delivery_receipt')
        for name in names:
            require_release(name not in parents, 'duplicate release output ' + name)
            parents[name] = sorted(inputs)
    require_release(set(parents) == set(arm['logical_hashes']) | {'git_push_receipt', 'release_manifest',
                    'release_bundle_manifest', 'connect_upload_receipt', 'delivery_receipt'},
                    'incomplete controlled output lineage')
    arm['logical_parents'] = parents
    arm['logical_approvals'] = sorted((item['stage_id'], item['decision']) for item in arm['decisions'])
    require_release(arm['logical_approvals'] == sorted([(module.SETUP_APPROVAL, 'granted'), (module.GATE, 'granted')]),
                    'missing, repeated or changed approval')
    arm['canonical_results'] = canonical_release_results(arm, is_file)


def canonical_release_results(arm, is_file):
    """Validate assigned identities first. Preserve every other deterministic field."""
    rid, branch = arm['run_id'], arm['branch']
    expected = dict(arm['frozen_delivery'])
    require_release(expected.pop('sandbox_delivery') == {'protocol': 'verified_v1'} and
                    branch == 'cw/controlled-release/' + rid[:8], 'unexpected fixture release binding')
    expected['target_branch'] = branch
    url = expected['release_target_id']
    start = dt.datetime.fromisoformat(arm['approval'].get('time') or arm['approval']['at'])
    end = dt.datetime.fromisoformat(arm['finished'])

    def check_time(record, key):
        require_release(start <= dt.datetime.fromisoformat(record.pop(key)) <= end, 'receipt outside release interval')

    names = ('release_manifest', 'git_push_receipt', 'release_bundle_manifest', 'connect_upload_receipt', 'delivery_receipt')
    result = {key: copy.deepcopy(arm[key]) for key in names}
    manifest, push, bundle, upload, receipt = (result[key] for key in names)
    for record in result.values():
        check_time(record, 'timestamp')
    check_time(receipt['p080_reconciliation'], 'projection_updated_at')
    require_release(receipt.pop('run_id') == rid and receipt.pop('worktree_root') == arm['worktree']
                    and receipt['base_revision'] == arm['base'] == arm['receiver_parent']
                    and receipt['delivery_config'] == expected, 'delivery identity mismatch')
    for field in ('repo_root', 'worktree_base_path', 'release_target_id', 'target_branch'):
        receipt['delivery_config'].pop(field)
    for record in (manifest, push, receipt['release_result']):
        require_release(record.pop('branch') == branch and record['commit_sha'] == arm['receiver_commit'],
                        'Git target does not match receiver')
    require_release(manifest['commit_message'].startswith(f'[{rid}] '), 'manifest lost its run identity')
    manifest['commit_message'] = manifest['commit_message'][len(rid) + 3:]
    require_release(push['status'] == upload['status'] == 'success' and receipt['release_result']['succeeded'] is True
                    and upload.pop('destination') == upload.pop('release_target_id') == url
                    and upload['release_mode'] == 'sandbox' and bundle['build_number'] == arm['receiver_commit'][:8],
                    'upload target or release result mismatch')
    # These are verified against actual files and the separate receiver database.
    bundle.pop('archive_path')
    upload.pop('artifact_id')
    readback = receipt.get('rollout_contract_readback', {})
    if not is_file:
        require_release(readback.pop('artifact_transport') == 'versioned_api'
                        and readback.pop('accepted_generation') == arm['peer'][-1]['inputs']['delivery_receipt']['generation']
                        and readback.pop('input_generation') == arm['peer'][-1]['inputs']['git_push_receipt']['generation']
                        and readback.pop('p117_full_cutover_status') == 'hold'
                        and readback.pop('p117_behavioral_gate_status') == 'not_run'
                        and readback.pop('p117_missing_proofs'), 'release readback does not match the accepted frontier')
    if 'authoritative_record_id' in readback:
        check_id = readback.pop('authoritative_record_id')
        require_release(readback.pop('diagnostic_redaction') == arm['preflight_basis']['redaction_state'],
                        'rollout diagnostic redaction mismatch')
        result['preflight_hashes'] = {key: arm['preflight_basis'][key] for key in
                                     ('proposal_content_hash', 'contract_object_hash')}
        require_release(readback.pop('run_id') == rid and readback.pop('action_id') == 'rollout_contract_check:' + check_id,
                        'rollout readback owner changed')
        # The preflight precedes the final approval. Wall clock and live storage
        # counters are observations, retained verbatim in the original receipt.
        require_release(dt.datetime.fromisoformat(readback.pop('updated_at')) <= end, 'invalid rollout timestamp')
        for key in ('p087_restart_reaper_last_run', 'p087_maintenance_status_age_ms', 'p087_total_requests_min',
                    'p087_flap_free_hours_min', 'p087_per_surface_promotion_budget', 'p087_would_open_rate'):
            readback.pop(key, None)
    if not readback:
        receipt.pop('rollout_contract_readback', None)
    return result


def controlled_receiver_bytes(storage, arm):
    if not arm.get('receiver_verified'):
        return False
    observed = arm['received'][0]
    expected_id = hashlib.sha256((observed['operation'] + ':' + observed['sha256']).encode()).hexdigest()
    archive = storage / expected_id
    if (observed['upload_id'] != expected_id or not archive.is_file()
            or archive.stat().st_size != observed['byte_length'] or sha256(archive) != observed['sha256']):
        return False
    with tarfile.open(archive, 'r:') as tar:
        return any(member.isfile() and Path(member.name) == Path('Fixture') and member.size > 0 for member in tar)


def compare_release_arms(arms, names=RELEASE_ARMS):
    """Match every named arm to the first. DB3 needs only the API pair whose stores it reuses."""
    arms = {name: arms[name] for name in names}
    control = arms[names[0]]

    def equal(key):
        return all(key in arm and arm[key] == control.get(key) for arm in arms.values())

    def freshness(arm):
        receipt = arm.get('canonical_results', {}).get('delivery_receipt', {})
        return receipt.get('rollout_contract_readback', {}).get('p087_per_projection_freshness')
    checks = {f'equal_{key}': equal(key) for key in RELEASE_EQUALITIES}
    # Equal arms can share one fault. A poisoned projection is never a valid control or result.
    checks['projections_not_poisoned'] = all(freshness(arm) != 'degraded' for arm in arms.values())
    checks['all_completed'] = all(not arm.get('error') and arm.get('checks') and all(arm['checks'].values())
                                  and arm.get('outcome', {}).get('state') == 'state_12_workflow_complete'
                                  and arm['outcome']['status'] == 'completed' for arm in arms.values())
    checks['one_external_action_each'] = all(arm.get('receiver_verified') and arm.get('receiver_bytes_verified')
                                           and arm['independent_receiver_actions'] == arm['independent_receiver_requests'] == 1
                                           and len(arm['receiver_updates']) == 1 for arm in arms.values())
    return checks


def failed_release_checks(comparison):
    return sorted(key for key, passed in comparison.items() if not passed)


class DeliveryFixtures:
    """Keep the verified native databases and their receivers alive through DB3."""

    def __init__(self):
        self.stack = contextlib.ExitStack()
        self.labs = {}
        self.matched = False
        self.postgres_port = None

    def lab_type(self, out):
        # Both DB3 arms borrow their own release store. The cluster outlives
        # all daemons, observers and receivers through the replay comparison.
        from p117_postgres import isolated_postgres
        from p117_load_trace import storage_driver
        if self.postgres_port is not None:
            raise ValueError('release PostgreSQL fixture already installed')
        folder = out / 'release-postgres'
        folder.mkdir(mode=0o700)
        _, port = self.stack.enter_context(isolated_postgres(folder))
        self.postgres_port = port

        class DeliveryLab(storage_driver().TrialLab):
            def read(self, sql, args=()):
                if sql == HISTORICAL_PATH_QUERY:
                    return release_file_rows(self, *args)
                return super().read(sql, args)

            def __init__(self, binary):
                super().__init__(binary, port, archive_peer=True)

            def close(self):
                try:
                    super().close()
                finally:
                    if self.observer is not None:
                        self.observer.close()

        return DeliveryLab

    def close(self):
        self.stack.close()

    def compare_receivers(self, folder):
        checks = {}
        for label, mode in [('control','api'), ('restart','api-recovery')]:
            _, original = self.labs[label]
            observed = dict(original)
            storage = folder / ('receiver-' + mode)
            verify_release_receiver(storage, observed, True)
            checks[label] = (observed['receiver_verified'] and controlled_receiver_bytes(storage, observed)
                             and original['received'] == observed['received']
                             and observed['independent_receiver_actions'] == observed['independent_receiver_requests'] == 1)
        return checks


def release(binary: Path, out: Path, expected_digest: str, retained=None) -> dict:
    sys.path.insert(0, str(PRIOR))
    module = importlib.import_module('release_suffix')
    sys.path.insert(0, str(PRIOR.parent / 'receipt-recovery'))
    recovery = importlib.import_module('receiver_trial')
    with patch.dict(module.FINAL, run_report=standalone_report(module)):
        return release_with_report(binary, out, expected_digest, retained, module, recovery)


def release_with_report(binary, out, expected_digest, retained, module, recovery):
    if retained is None:
        local = DeliveryFixtures()
        try:
            return _release(binary, out, expected_digest, None, module, recovery, local.lab_type(out))
        finally:
            local.close()
    return _release(binary, out, expected_digest, retained, module, recovery, retained.lab_type(out))


def _release(binary, out, expected_digest, retained, module, recovery, original_lab):
    results = {'scope': 'controlled_release_suffix', 'stock_idea_to_completion': False, 'rules': RELEASE_RULES,
               'binary_sha256': sha256(binary), 'recovery_driver_sha256': sha256(recovery.__file__), 'arms': {}}
    for mode in RELEASE_ARMS:
        verify_candidate(binary, expected_digest)
        arm = {}
        storage = out / ('receiver-' + mode)
        keep = retained is not None and mode != 'files'
        owner = receiver(storage)
        scope = contextlib.nullcontext(retained.stack.enter_context(owner)) if keep else owner
        with scope as url:
            class ReceiverLab(original_lab):
                capture_release = True

                def __init__(self, *args, **kwargs):
                    super().__init__(*args, **kwargs)
                    if keep:
                        label = 'control' if mode == 'api' else 'restart'
                        retained.labs[label] = self, arm
                        retained.stack.callback(self.close)

                def start(self):
                    self.provider.write_text('#!/bin/sh\nexport P117_RELEASE_FIXTURE_ROOT='
                                             + shlex.quote(str(self.root)) + '\nexec '
                                             + shlex.join([sys.executable, '-B', __file__, 'file-release-peer']
                                                          if mode == 'files' else
                                                          [sys.executable, '-B', __file__, 'api-release-peer'])
                                             + ' "$@"\n')
                    super().start()
                    call = self.client.call

                    def with_receiver(name, arguments):
                        if name == 'runs.start':
                            workspace = Path(arguments['workspace_root'])
                            native = ROOT / 'control-plane/crates/acp/tests/fixtures/xcode_headless_i1'
                            (workspace / 'Fixture.xcodeproj').mkdir()
                            (workspace / 'Sources').mkdir()
                            project = (native / 'project.pbxproj').read_text().replace(
                                'PRODUCT_NAME = Fixture;', 'PRODUCT_NAME = Fixture; GCC_GENERATE_DEBUGGING_SYMBOLS = NO;')
                            (workspace / 'Fixture.xcodeproj/project.pbxproj').write_text(project)
                            shutil.copyfile(native / 'main.c', workspace / 'Sources/main.c')
                            subprocess.run(['git', 'add', '--', 'Fixture.xcodeproj/project.pbxproj', 'Sources/main.c'],
                                           cwd=workspace, check=True)
                            subprocess.run(['git', '-c', 'user.name=Replay', '-c', 'user.email=replay@example.invalid',
                                            'commit', '-qm', 'Native release fixture'], cwd=workspace, check=True)
                            # Git embeds the run ID in the subject. Normalize only
                            # this private repo's generated first-line prefix.
                            hook = workspace / '.git/hooks/prepare-commit-msg'
                            hook.parent.mkdir(exist_ok=True)
                            hook.write_text('#!/bin/sh\nsed -E "1s/^\\[[[:xdigit:]-]{36}\\] //" "$1" > "$1.normalized" && mv "$1.normalized" "$1"\n')
                            hook.chmod(0o700)
                            delivery = json.loads(arguments['delivery_configuration_json'])
                            delivery.update(release_target_id=url, sandbox_delivery={'protocol': 'verified_v1'})
                            arm['frozen_delivery'] = delivery
                            arguments = {**arguments, 'delivery_configuration_json': json.dumps(delivery)}
                        return call(name, arguments)
                    self.client.call = with_receiver

                def stop(self):
                    # The historic runner stops the daemon, then close stops it again.
                    capture = self.capture_release
                    self.capture_release = False
                    try:
                        if capture and arm.get('checks'):
                            capture_controlled_release(self, module, mode, arm)
                    except Exception as error:
                        arm['error'] = f'{type(error).__name__}: {error}'
                    finally:
                        super().stop()

            try:
                # The historical runner sets GIT_AUTHOR_DATE/GIT_COMMITTER_DATE
                # for its own baseline. Keep these out of later trials.
                with patch.dict(os.environ), patch.object(module, 'Lab', ReceiverLab):
                    if mode == 'api-recovery':
                        module.run_arm(binary, 'api', arm, keep, recovery.exercise)
                    elif mode == 'files':
                        with patch.object(module, 'FINAL', file_final_outputs(module)):
                            module.run_arm(binary, mode, arm, keep)
                    else:
                        module.run_arm(binary, mode, arm, keep)
            except Exception as error:
                arm['error'] = f'{type(error).__name__}: {error}'
        arm.pop('fixture_root', None)
        verify_release_receiver(storage, arm, bool(arm.get('checks')))
        try:
            arm['receiver_bytes_verified'] = controlled_receiver_bytes(storage, arm)
        except (OSError, ValueError, tarfile.TarError) as error:
            arm.update(receiver_bytes_verified=False, error=str(error))
        verify_candidate(binary, expected_digest)
        write(out / ('release-' + mode + '.json'), arm)
        results['arms'][mode] = arm
    results['comparison'] = compare_release_arms(results['arms'])
    results['controlled_release_passed'] = all(results['comparison'].values())
    return results


CASES = ('p070-r14','p070-r4','p106-r5','p106-r4')


def archive_cli(argv):
    """Run the pinned case and mode selection with a private PostgreSQL owner."""
    sys.path.insert(0, str(PRIOR))
    import archive
    parser = argparse.ArgumentParser(description=archive.__doc__)
    for name in ('binary', 'archives', 'out'):
        parser.add_argument('--' + name, required=True, type=Path)
    parser.add_argument('--cases', nargs='+', required=True, choices=archive.CASES)
    parser.add_argument('--modes', nargs='+', required=True, choices=['files', 'api'])
    parser.add_argument('--scenario', required=True, choices=['clean', 'crash'])
    parser.add_argument('--timeout', type=int, default=240)
    parser.set_defaults(matrix=None, retained=PRIOR / 'retained-scopes', fast_p070_r4=False,
                        p106_workspace_retry=False, p106_workspace_at_start=False)
    args = parser.parse_args(argv)
    if args.out.exists():
        raise FileExistsError(args.out)
    with archive_labs(args.out) as Lab, patch.object(archive, 'Lab', Lab):
        result = archive.run(args)
    if result['errors']:
        raise ValueError('archive replay encountered errors')


def repair_cli(argv):
    """Run the archived comparison under a scoped guard without changing historical evidence."""
    sys.path.insert(0, str(PRIOR))
    import p070_r4_repair_retry as repair

    parser = argparse.ArgumentParser(description=repair.__doc__)
    for name in ('binary', 'archives', 'out'):
        parser.add_argument('--' + name, required=True, type=Path)
    args = parser.parse_args(argv)
    if args.out.exists():
        raise FileExistsError(args.out)
    guard = {}
    competitors = []

    class GuardedRepair:
        def __init__(self, *values, **options):
            super().__init__(*values, **options)
            reply_loss.install_peer(self, repair=True)

        def stop(self, **options):
            try:
                super().stop(**options)
            finally:
                competitors[:] = [e for e in self.log_events() if e['type']=='stale_competitor']

        def spawn(self, label, workflow, catalog, fixture, idea_body, **kwargs):
            # In this archive the correction changes only coverage. Use the
            # same explicit reuse contract in both arms. Still require real
            # provider writes and verify the bytes independently below.
            stages = fixture['stages']
            old = stages['seed']['outputs']
            writer = stages['author']
            same = sorted(name for name, body in writer['outputs'].items()
                          if old.get(name)==body==writer['first_outputs'].get(name))
            if same != ['proposal_current','proposal_revision_summary']:
                raise ValueError('unexpected P070-R4 unchanged outputs')
            task = workflow['states']['author']['run']['sequence'][0]
            if sorted(task['outputs']) != sorted(writer['outputs']):
                raise ValueError('unbound P070-R4 output')
            task['output_policies'] = {name:{'reuse_policy':'allow_unchanged_existing'} for name in same}
            return super().spawn(label, workflow, catalog, fixture, idea_body, **kwargs)


        def start_session_process(self, command, **kwargs):
            if command != [str(self.binary)]:
                raise RuntimeError('unexpected process during backlog calibration')
            prefix, evidence = observation.guard_repair(self.root)
            guard.update(evidence)
            return super().start_session_process([*prefix, *command], **kwargs)

    with archive_labs(args.out) as Lab:
        class GuardedLab(GuardedRepair, Lab):
            pass
        with patch.object(repair, 'Lab', GuardedLab):
            repair.run(args)
    if not guard:
        raise RuntimeError('archive ran without guard')
    result = json.loads(args.out.read_bytes())
    result['allow_unchanged_existing'] = ['proposal_current','proposal_revision_summary']
    result['backlog_guard'] = guard
    if len(competitors) != 1:
        raise ValueError('missing or duplicate competitor against corrected author')
    result['arms']['api']['stale_competitor'] = competitors[0]
    result['guard_driver_sha256'] = sha256(Path(observation.__file__))
    write(args.out, result)


def stock_workspace_evidence(lab):
    # These are immutable project inputs referenced by the retained proposals.
    # Supply them before ideas.create, never as a provider repair or run output.
    source = PRIOR.parent / 'native/native-results.json'
    expected = json.loads(source.read_text())['full_control_verified_retry']['attached_fixture_sha256']
    prefix = 'docs/evidence/rollout-contract/'
    if set(expected) != {prefix + suffix for suffix in (
            'negative/missing-operator-decision-fields.json',
            'negative/missing-hold-and-rollback.json',
            'operator-readback/p084-full-surface.fixture.json')}:
        raise ValueError('unexpected stock rollout fixture population')
    for name, digest in expected.items():
        path = ROOT / name
        if path.resolve() != path or sha256(path) != digest or lab.put(path.read_bytes()) != digest:
            raise ValueError('stock rollout fixture changed: ' + name)
    return expected


def stock_cli(argv):
    sys.path.insert(0, str(STOCK))
    route = importlib.import_module('stock_route')
    from common import version

    parser = argparse.ArgumentParser(description=route.__doc__)
    for name in ('binary', 'archives', 'out'):
        parser.add_argument('--' + name, required=True, type=Path)
    parser.add_argument('--case', required=True, choices=route.CASES)
    parser.add_argument('--timeout', type=int, default=540)
    args = parser.parse_args(argv)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    storage = args.out.parent / ('receiver-' + args.out.stem)
    observed = {'case': args.case, 'binary_sha256': sha256(args.binary), 'receiver_verified': False}
    outcome = route.outcome
    captured = False

    def observe_outcome(lab, rid):
        nonlocal captured
        result = outcome(lab, rid)
        observed['run_id'] = rid
        if not captured and result['id'] == rid and result['state'] == route.END and result['status'] == 'completed':
            captured = True
            capture_release_receipts(lab, version, rid, observed)
        return result

    with receiver(storage) as url, archive_labs(args.out) as Lab:
        class StockLab(Lab):
            def spawn(self, label, workflow, catalog, fixture, idea_body, *, delivery=False):
                original_call = self.client.call
                evidence = stock_workspace_evidence(self)
                observed['workspace_evidence'] = evidence
                fixture = {**fixture, 'workspace_evidence': evidence}

                def with_receiver(name, arguments):
                    if name == 'runs.start':
                        config = json.loads(arguments['delivery_configuration_json'])
                        config['release_target_id'] = url
                        arguments = {**arguments, 'delivery_configuration_json': json.dumps(config)}
                    return original_call(name, arguments)

                with patch.object(self.client, 'call', with_receiver):
                    return super().spawn(label, workflow, catalog, fixture, idea_body, delivery=delivery)

        error = None
        try:
            with patch.object(route, 'Lab', StockLab), patch.object(route, 'outcome', observe_outcome):
                route.main(args)
        except Exception as failure:
            error = failure
            observed['error'] = repr(failure)
        try:
            verify_release_receiver(storage, observed, captured)
        finally:
            write(args.out.with_suffix('.receiver.json'), observed)
            if error is not None:
                raise error


def archive_inputs(directory):
    expected = json.loads(ARCHIVE_REG.read_text())['archive_sha256']
    actual = {name:sha256(directory/name) if directory and (directory/name).is_file() else None for name in expected}
    available = actual == expected
    historical = {}
    if available:
        # The stock driver also uses surviving artifact bytes from the original
        # run alongside each ZIP. Fence all catalog/review inputs it can select.
        import yaml
        catalog = yaml.safe_load((ROOT/'examples/agents/agents.yaml').read_text())
        runs = ROOT/'.chainworks/runs'
        with zipfile.ZipFile(directory/'forge-refinement-replay-2026-12-07.zip') as archive:
            for case in CASES:
                rid = str(uuid.UUID(json.loads(archive.read(f'corpus/{case}/case.json'))['run_id']))
                root = runs/rid
                paths = {root/p.removeprefix('${CHAINWORKS_META_ROOT:-.chainworks}/') for p in catalog['artifacts'].values()}
                paths.update((root/'reviews/proposal').glob('*.json'))
                for path in sorted(paths):
                    if not path.resolve().is_relative_to(root.resolve()):
                        raise ValueError(f'out-of-run historical input in {case}')
                    historical[str(path.relative_to(ROOT))] = sha256(path) if path.is_file() else None
    return {'available':available,'expected':expected,'observed':actual,'directory':str(directory) if directory else None,
            'historical_inputs':historical}


def schedule(out, binary, archives):
    trials = [{'name':'release','kind':'release','obligations':['E4'],'arms':list(RELEASE_ARMS), 'rules':RELEASE_RULES,
               'profile':'controlled release suffix, independent private HTTP receiver'}]
    trials.append({'name':'loaded-restart','kind':'db3','obligations':['DB3'],'arms':['control','restart'],
                   'databases':{'control':'api','restart':'api-recovery'},
                   'receipts':['git_push_receipt','connect_upload_receipt','delivery_receipt'],
                   'commands':8,'durable_before_kill':4,'interlocked':4,'history_runs_per_arm':1,'waves':4})
    for i in range(1,4):
        for tier,orders in workload.ORDERS.items():
            order = orders[i-1]
            for arm in order:
                trials.append({'name':f'load-{tier}-{i}-{arm}', 'kind':'load','obligations':['DB1','DB2'],
                               'tier':tier,'repetition':i,'arm':arm,'waves':workload.WAVES,
                               'expected_live_agents':tier*2,'commands_per_kind':workload.COMMANDS})
    for tier in workload.ORDERS:
        trials.append({'name':f'verify-load-{tier}','kind':'verify-load','tier':tier,'obligations':['DB1','DB2']})
    trials.append({'name':'p070-r4-repair','kind':'repair','case':'p070-r4','obligations':['E2'],
                   'requires_original_archives':True,'historical_driver':str(PRIOR/'p070_r4_repair_retry.py'),
                   'args':[str(ROOT/'scripts/p117_acceptance.py'),'repair']})
    for case in CASES:
        trials.append({'name':'stock-'+case,'kind':'stock','case':case,'obligations':['E2','E3','E4'],
                       'requires_original_archives':True,'historical_driver':str(STOCK/'stock_route.py'),
                       'args':[str(ROOT/'scripts/p117_acceptance.py'),'stock','--case',case]})
    for case in ('p070-r14','p106-r5'):
        for scenario, modes in [('clean',['files','api']),('crash',['files']),('crash',['api'])]:
            name = '-'.join([case,scenario,*modes])
            trials.append({'name':name,'kind':scenario,'case':case,'modes':modes,'obligations':['E2','E3'],
                           'requires_original_archives':True,'args':[str(ROOT/'scripts/p117_acceptance.py'),'archive','--scenario',scenario,
                           '--cases',case,'--modes',*modes,'--timeout','240']})
        trials.append({'name':case+'-reply-loss','kind':'reply-loss','case':case,
                       'requires_original_archives':True, 'obligations':['E3'],
                       'control':case+'-clean-files-api', 'archives':str(archives) if archives else None,
                       'cut':'author bundle visible in PostgreSQL while MCP response is held upstream of caller'})
    for trial in trials:
        if 'args' in trial:
            trial['command'] = [sys.executable,'-E','-B',*trial.pop('args'),'--binary',str(binary),
                                '--archives',str(archives) if archives else '<original archives unavailable>',
                                '--out',str(out/(trial['name']+'.json'))]
    trials.insert(0,{'name':'filesystem-calibration','kind':'calibration','obligations':['E1']})
    return trials


def check_scoped_route(row):
    # Polling runs.get can miss a fast state. Require all five persisted
    # settlements, exactly once and in order, even after an API restart.
    expected = ('seed','author','approve','observe','done')
    final = row['final']
    stages = final['stages']
    if (row['observation_deadline_reached'] or final['id'] != row['id']
            or final['state'] != 'done' or final['status'] != 'completed'
            or tuple(stage['stage_id'] for stage in stages) != expected
            or len({stage['id'] for stage in stages}) != len(expected)
            or any(not stage['id'] or stage['attempt_number'] != 1
                   or stage['status'] != 'completed' or stage['settlement_kind'] != 'completed'
                   or stage['failure_reason'] for stage in stages)):
        raise ValueError('incomplete or duplicated durable archive route')
    samples = [expected.index(state) for state, _ in row['route']]
    if not samples or samples != sorted(samples) or samples[-1] != len(expected)-1:
        raise ValueError('sampled state contradicts durable archive route')


def check_archive(trial, report, digest, stock_receiver=None):
    if report['binary_sha256'] != digest or report.get('error') or report.get('errors'):
        raise ValueError('archive report missing the registered run or contains an execution error')
    if trial['kind']=='repair':
        files = report['arms']['files']
        # The archived driver's file_reader rehashes the actual destinations
        # of every write reported by the controlled peer, for each attempt.
        for phase, expected in [('before_retry', report['invalid_attempt']),
                                ('after_retry', report['corrected']['hashes'])]:
            actual = {name: row['sha256'] for name, row in files[phase]['canonical_files'].items()}
            if actual != expected:
                raise ValueError(f'file control did not write the archived outputs at {phase}')
        if report['allow_unchanged_existing'] != ['proposal_current','proposal_revision_summary']:
            raise ValueError('unexpected reuse policy on the archived correction')
        api = report['arms']['api']
        reply_loss.verify_competitor(api)
        coverage = api['published_coverage']
        exits = report['backlog_guard']['negative_exits']
        if (exits != {'outputs/score_lift_backlog.json':-9, 'reviews/proposal/score-lift-backlog.json':-9}
                or report['guard_driver_sha256'] != sha256(Path(observation.__file__))):
            raise ValueError('missing scoped API backlog guard')
        if (report['accepted_prior']['coverage']['covered'] != 8 or coverage['covered'] != 9
                or not coverage['all_required_exactly_once'] or coverage['deferred'] != ['P070-OBSROLL-R4-003']
                or any(report['arms'][mode]['final_status'] != 'completed' for mode in ('files','api'))
                or not all(v['exact_bytes'] for v in api['old_public_after_retry'].values())
                or len(api['drafts_after_retry']) != 2 or len(api['new_public']) != 3):
            raise ValueError('archived correction, coverage or previous version unavailable')
        return
    if trial['kind']=='stock':
        if not (report.get('completed_stock_route') and report.get('approval_replay_once')):
            raise ValueError('stock route or replay incomplete')
        if (not stock_receiver or not stock_receiver.get('receiver_verified') or stock_receiver.get('error')
                or stock_receiver['case'] != trial['case'] or stock_receiver['binary_sha256'] != digest
                or stock_receiver['run_id'] != report['run_id']):
            raise ValueError('stock route lacks matching independent receiver verification')
        return
    if trial['kind']=='clean':
        workload.drivers()
        from archive_checks import clean_rows
        expected = {f"{trial['case']}-{mode}-clean" for mode in ('files','api')}
        if set(report['runs']) != expected:
            raise ValueError('missing or unexpected archive arm')
        for row in report['runs'].values():
            check_scoped_route(row)
        rows = clean_rows(report)
        required = ('completed','all_accepted_bytes_match','one_generation_for_three_writer_outputs',
                    'all_six_archive_inputs_match','observer_pinned_approved_bundle')
        if (len(rows)!=1 or rows[0]['case']!=trial['case'] or not all(rows[0][key] for key in required)
                or rows[0]['approval_accepted_once_per_arm'] != {'files':True, 'api':True}
                or rows[0]['api_declared_file_paths'] or any(rows[0]['external_effects'].values())):
            raise ValueError('matched clean byte/route comparison failed')
        return
    row = report['runs'][f"{trial['case']}-{trial['modes'][0]}-crash"]
    crash = row['crash']
    if crash['exit'] != -9 or crash['old_pid']==crash['new_pid'] or row['observation_deadline_reached']:
        raise ValueError('missing cut point or recovery deadline reached')
    if trial['modes']==['api']:
        check_scoped_route(row)
        settled = row['after_commit_restart']
        receipt = crash['staged_receipt']
        if (receipt.get('status') != 'staged' or not receipt.get('agent_execution_id')
                or crash['redelivery'].get('result') != receipt or settled['redelivery'].get('result') != receipt
                or settled['exit'] != -9 or settled['old_pid'] == settled['new_pid']
                or settled['before'] != settled['after']):
            raise ValueError('replayed command did not return the same staging receipt and accepted bytes')
        checks = row['durable_recovery_checks']
        required = ('one_provider_invocation','restore_key_binds_original_and_settling_execution',
                    'all_three_bytes_match','one_author_generation','unchanged_after_redelivery')
    else:
        checks = row['file_recovery_checks']
        required = ('all_three_visible_before_settlement','unregistered_at_pre_return_cut','provider_invoked_again')
    if not all(checks[k] for k in required):
        raise ValueError('archive crash/replay predicate failed')


def execute_trial(trial, out, candidate, digest, retained=None):
    kind = trial['kind']
    if kind == 'calibration':
        result = observation.calibrate()
        write(out/'filesystem-calibration.json',result)
        if result['status']=='failed':
            raise ValueError('negative filesystem controls failed')
        if result['status']=='not_run':
            raise RuntimeError(result['reason'])
    elif kind == 'reply-loss':
        control = json.loads((out/(trial['control']+'.json')).read_bytes())
        case = trial['case']
        check_archive({'kind':'clean','case':case},control,digest)
        report = reply_loss.run(candidate,Path(trial['archives']),case,out/(trial['name']+'.json'))
        if report['binary_sha256'] != digest or report['case'] != case:
            raise ValueError('reply-loss trial identity mismatch')
        check_scoped_route(report['run'])
        reply_loss.verify_cut(report['run'],control['source'][case],control['runs'][case+'-api-clean'])
    elif kind == 'release':
        result = release(candidate,out,digest,retained)
        if retained is not None:
            retained.matched = not failed_release_checks(compare_release_arms(result['arms'], API_RELEASE_ARMS))
        write(out/'release.json',result)
        if not result['controlled_release_passed']:
            raise ValueError('controlled release or independent receiver verification failed: '
                             + ', '.join(failed_release_checks(result['comparison'])))
    elif kind == 'db3':
        paired = retained is not None and retained.matched
        try:
            if not paired:
                raise ValueError('DB3 requires both verified PostgreSQL release stores')
            result = workload.loaded_restart(candidate, digest, retained.labs)
            result['connect_recheck'] = retained.compare_receivers(out)
            result['checks']['connect_receiver_unchanged'] = all(result['connect_recheck'].values())
            result['remaining'] = 'P115 restore and backend costs require their own owner evidence'
            write(out/'loaded-restart.json',result)
        finally:
            if retained is not None:
                retained.close()
        if not all(result['checks'].values()):
            raise ValueError('loaded restart version/command comparison failed')
    elif kind == 'load':
        folder = out/f"load-{trial['tier']}"
        folder.mkdir(exist_ok=True)
        workload.run_window(candidate,digest,folder/f"load-{trial['repetition']}-{trial['arm']}.json",trial['tier'],trial['arm'])
    elif kind == 'verify-load':
        result = workload.verify_windows(digest,out/f"load-{trial['tier']}",trial['tier'],candidate)
        write(out/(trial['name']+'.json'),result)
        return {'DB1':result['db1_response_thresholds'],'DB2':result['db2_thresholds']}
    else:
        with (out/(trial['name']+'.log')).open('wb') as log:
            subprocess.run(trial['command'],stdout=log,stderr=subprocess.STDOUT,check=True)
        report = out / (trial['name'] + '.json')
        observed = json.loads(report.with_suffix('.receiver.json').read_text()) if kind == 'stock' else None
        check_archive(trial, json.loads(report.read_text()), digest, observed)
    return {}


def main():
    parser = argparse.ArgumentParser(description='Collect a preregistered subset of P117 acceptance trials.')
    for key in ('binary','out','build-artifact'):
        parser.add_argument('--'+key,type=Path,required=True)
    parser.add_argument('--sha256',required=True)
    parser.add_argument('--source-sha256',required=True)
    parser.add_argument('--archives',type=Path)
    args = parser.parse_args()
    out = args.out.expanduser().resolve()
    binary = args.binary.expanduser().resolve()
    archives = args.archives.expanduser().resolve() if args.archives else None
    out.mkdir(parents=True,exist_ok=False)
    results = {'schema_version':'p117_partial_acceptance_trials_v2','full_cutover_status':'hold',
               'scope':'partial_acceptance_trials','obligations':obligations(),'historical_relative_retry':relative_history(),
               'trials':{},'failed_trials':[]}
    destination = out/'summary.json'
    write(destination,results)
    retained = DeliveryFixtures()
    try:
        # Some frozen external drivers use Python asserts for integrity checks.
        if sys.flags.optimize:
            raise ValueError('trial interpreter requires enabled assertions')
        os.environ.pop('PYTHONOPTIMIZE',None)
        verify_candidate(binary,args.sha256)
        if binary.stat().st_mode & 0o222:
            raise ValueError('expected gate-owned read-only executable')
        verify_candidate(args.build_artifact,args.sha256)
        manifest = source_manifest()
        if manifest_digest(manifest) != args.source_sha256:
            raise ValueError('source changed before preregistration')
        try:
            archive = archive_inputs(archives)
        except (OSError,ValueError,KeyError,zipfile.BadZipFile) as error:
            archive = {'available':False,'observed':{},'expected':json.loads(ARCHIVE_REG.read_text())['archive_sha256'],
                       'error':f'{type(error).__name__}: {error}'}

        inventory = subprocess.run(
            [str(ROOT/'scripts/cargo-managed'), 'run', '--locked', '--offline', '--quiet',
             '-p', 'workflow', '--example', 'p117_profiles'],
            cwd=ROOT/'control-plane', check=True, stdout=subprocess.PIPE)
        matrix = json.loads(inventory.stdout)
        if (matrix.get('schema_version') != 'p117_profile_matrix_v1' or not matrix.get('profiles')
                or not matrix.get('workflows') or matrix.get('full_cutover_status') != 'hold'):
            raise ValueError('missing or inconsistent preset inventory')
        write(out/'p117-profiles.json',matrix)
        trials = schedule(out,binary,archives)
        registration = {'schema_version':'p117_trial_registration_v2','started_utc':time.strftime('%Y-%m-%dT%H:%M:%SZ',time.gmtime()),
            'candidate':str(binary),'binary_sha256':args.sha256,'cargo_reported_build_artifact':str(args.build_artifact),
            'source_sha256':args.source_sha256,'source_inputs':manifest,'archives':archive,'schedule':trials,
            'host':platform.platform(),'python':sys.version,'python_path':sys.executable,
            'history_fixture':{'type':'generated UTF-8 test history v1','source_sha256':[
                hashlib.sha256(doc).hexdigest() for doc in workload.documents()]},
            'load_comparison':'nearest-rank p95/p99 per command per window, maximum file percentile at same tier; p95 < 2000 ms; WAL < 128 MiB',
            'load_protocol':workload.protocol(),
            'filesystem_protocol':observation.protocol(),
            'profiles':{'inventory':'p117-profiles.json','sha256':sha256(out/'p117-profiles.json'),
                        'status':'unverified','supplier':'controlled ACP responses'},
            'remaining':results['obligations']}
        write(out/'registration.json',registration)
        results['registration_sha256'] = sha256(out/'registration.json')
        for trial in trials:
            name = trial['name']
            row = results['trials'][name] = {'status':'running','obligations':trial['obligations']}
            if trial.get('requires_original_archives') and not archive['available']:
                row.update(status='not_run',reason='original archive missing or mismatched')
                if archive.get('error') or any(value is not None and value != archive['expected'][key] for key,value in archive['observed'].items()):
                    row['status']='failed'
                    results['failed_trials'].append(name)
                    for key in trial['obligations']:
                        update_obligation(results['obligations'],key,'failed',name+': archive digest differs')
                write(destination,results)
                continue
            try:
                if manifest_digest(source_manifest()) != args.source_sha256:
                    raise ValueError('registered source/driver/fixture changed')
                if sha256(out/'p117-profiles.json') != registration['profiles']['sha256']:
                    raise ValueError('registered preset/profile inventory changed')
                if trial.get('requires_original_archives') and archive_inputs(archives)!=archive:
                    raise ValueError('registered historical inputs changed')
                verify_candidate(binary,args.sha256)
                measures = execute_trial(trial,out,binary,args.sha256,retained)
                verify_candidate(binary,args.sha256)
                if trial.get('requires_original_archives') and archive_inputs(archives)!=archive:
                    raise ValueError('historical inputs changed during trial')
                row['status']='observed'
                for key in trial['obligations']:
                    passed = measures.get(key,True)
                    update_obligation(results['obligations'],key,'partial' if passed else 'failed',name)
                    if not passed:
                        row['status']='failed'
                if row['status']=='failed':
                    results['failed_trials'].append(name)
            except Exception as error:
                row.update(status='failed',error=f'{type(error).__name__}: {error}')
                results['failed_trials'].append(name)
                for key in trial['obligations']:
                    update_obligation(results['obligations'],key,'failed',name+': '+str(error))
            write(destination,results)
        if manifest_digest(source_manifest()) != args.source_sha256:
            raise ValueError('source changed across trials')
        if (results['trials']['release']['status'] == results['trials']['loaded-restart']['status'] == 'observed'
                and results['obligations']['DB3']['status'] != 'failed'):
            update_obligation(results['obligations'],'DB3','passed',
                              'PostgreSQL control and recovered release stores preserved commands, generations, exact receipts and receiver counts. P115 evidence is separate.')
        load_verdicts = [out/f'verify-load-{tier}.json' for tier in workload.ORDERS]
        if (all(path.is_file() and json.loads(path.read_text())['db1_response_thresholds'] for path in load_verdicts)
                and results['obligations']['DB1']['status'] != 'failed'):
            update_obligation(results['obligations'],'DB1','passed','Both current registered tiers met absolute and relative command thresholds')
        if (all(path.is_file() and json.loads(path.read_text())['db2_thresholds'] for path in load_verdicts)
                and results['obligations']['DB2']['status'] != 'failed'):
            update_obligation(results['obligations'],'DB2','passed','Both PostgreSQL tiers met WAL, marked queue and authorized search thresholds. P115 backend costs and restore are separate.')
    except Exception as error:
        results['failed_trials'].append('trial_inputs: '+str(error))
    finally:
        retained.close()
    results['missing'] = [key for key,row in results['obligations'].items() if row['status']!='passed']
    write(destination,results)
    print(f'Partial acceptance trials: {destination}. Full cutover remains on hold.')
    return 1 if results['failed_trials'] else 2


if __name__ == '__main__':
    if sys.argv[1:2] in (['file-release-peer'], ['api-release-peer']):
        sys.path.insert(0, str(PRIOR))
        suffix = importlib.import_module('release_suffix')
        with patch.dict(suffix.FINAL, run_report=standalone_report(suffix)):
            outputs = file_final_outputs(suffix) if sys.argv[1] == 'file-release-peer' else suffix.FINAL
            with patch.object(suffix, 'FINAL', outputs):
                suffix.provider()
    elif sys.argv[1:2] == ['stock']:
        stock_cli(sys.argv[2:])
    elif sys.argv[1:2] == ['archive']:
        archive_cli(sys.argv[2:])
    elif sys.argv[1:2] == ['repair']:
        repair_cli(sys.argv[2:])
    else:
        raise SystemExit(main())
