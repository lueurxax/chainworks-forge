#!/usr/bin/env python3
"""Own the public gate, its detached sessions and its disposable containers through teardown."""
import fcntl
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import sys
import time
import uuid

SCRIPTS = Path(__file__).resolve().parent
LABEL = 'org.chainworks.review-storage-attestation'
IMAGE = 'postgres@sha256:742f40ea20b9ff2ff31db5458d127452988a2164df9e17441e191f3b72252193'
HOLD = 75
BUSY = 73


def start_fixture(docker, args, directory, owner):
    """Journal a possible create before contacting Docker; ambiguous creates require a hold."""
    if not owner:
        return docker(*args)
    name = args[args.index('--name') + 1]
    if (not re.fullmatch(r'chainworks-review-storage-(tls-)?[0-9a-f]{12}', name)
            or not re.fullmatch(r'[0-9a-f]{32}', owner) or IMAGE not in args or args[0] != 'run'):
        raise ValueError('invalid attestation fixture identity')
    intent = directory / ('container-intent-' + name)
    intent.write_text('creating')
    cid = docker('run', '--label', f'{LABEL}={owner}', *args[1:])
    if not re.fullmatch(r'[0-9a-f]{64}', cid):
        raise RuntimeError('unconfirmed Docker creation')
    intent.write_text(cid)
    return cid


def drain_containers(directory, owner, docker=subprocess.check_output):
    intents = {p.name.removeprefix('container-intent-'): p.read_text()
               for p in directory.glob('container-intent-*')}
    if not intents:
        return
    deadline = time.monotonic() + 30

    def call(*args):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError('container cleanup deadline')
        return docker(['docker', *args], text=True, timeout=min(remaining, 10)).strip()

    selector = f'label={LABEL}={owner}'
    def inventory():
        return call('ps', '-aq', '--no-trunc', '--filter', selector).splitlines()

    for cid in inventory():
        if not re.fullmatch(r'[0-9a-f]{64}', cid):
            raise RuntimeError('invalid container identity')
        data = json.loads(call('inspect', '--type', 'container', cid))[0]
        name = data['Name'].removeprefix('/')
        if (data['Id'] != cid or name not in intents or intents[name] not in ('creating', cid)
                or data['Config']['Image'] != IMAGE or data['Config']['Labels'].get(LABEL) != owner):
            raise RuntimeError('unconfirmed container ownership')
        call('rm', '--force', cid)
        intents[name] = cid
    if inventory() or any(not re.fullmatch(r'[0-9a-f]{64}', v) for v in intents.values()):
        raise RuntimeError('container cleanup unconfirmed')


def run(database, budget):
    deadline = time.monotonic() + min(budget, 5 * 60 * 60)
    directory = Path(os.environ['CHAINWORKS_REVIEW_STORAGE_REPORT_DIR'])
    # Daemons restarting with the same PostgreSQL authority share this lock.
    # An unconfirmed owner's report path remains in the marker across restart.
    fd = os.open(str(database) + '.review-storage-attestation', os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, 'r+') as marker, (directory/'attestation-owner.log').open('wb') as log:
        try:
            fcntl.flock(marker, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return BUSY
        if marker.read():
            return HOLD
        marker.write(str(directory) + '\n')
        marker.flush()
        os.fsync(marker.fileno())
        owner = uuid.uuid4().hex
        process = runpy.run_path(str(SCRIPTS/'review-storage-process.py'))
        env = dict(os.environ, CHAINWORKS_REVIEW_STORAGE_CONTAINER_OWNER=owner)
        try:
            try:
                status = process['supervise']([SCRIPTS/'test-gate.sh', 'review-storage'], log,
                                               SCRIPTS.parent, env, max(0,deadline-time.monotonic()), owner_fd=0)
            except process['OwnerCancellationConfirmed']:
                status = 1
        finally:
            # Even an unverified process drain attempts disposal of proven-owned fixtures.
            drain_containers(directory, owner)
        if status == 0:
            try:
                verifier = runpy.run_path(str(SCRIPTS/"review-storage-v6.py"))
                verifier["verify_qualification"](directory.resolve(strict=True))
            except Exception as error:
                print(f"review_storage_v6_replay_failed: {type(error).__name__}", file=sys.stderr)
                status = 1
        marker.seek(0)
        marker.truncate()
        marker.flush()
        os.fsync(marker.fileno())
        return 10 if status or time.monotonic() > deadline else 0


if __name__ == '__main__':
    try:
        sys.exit(run(Path(sys.argv[1]), min(float(sys.argv[2]), 5 * 60 * 60)))
    except Exception as error:
        print(f'review_storage_attestation_cleanup_unconfirmed: {type(error).__name__}: {error}', file=sys.stderr)
        sys.exit(HOLD)
