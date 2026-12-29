#!/usr/bin/env python3
"""Replay the registered P117 blind study against isolated PostgreSQL owners."""
import argparse
import importlib.util
import json
from pathlib import Path
import sys
from unittest.mock import patch

from p117_evidence import ROOT, sha256, verify_candidate, manifest_digest, source_manifest
from p117_postgres import archive_labs
import p117_study_protocol as protocol

STUDY = ROOT / 'scripts/p117/study'


def load():
    spec = importlib.util.spec_from_file_location('p117_study', STUDY / 'study.py')
    study = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(study)
    return study


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('archives', type=Path)
    parser.add_argument('out', type=Path)
    parser.add_argument('--smoke', action='store_true')
    args = parser.parse_args()
    if Path.cwd() != ROOT or sys.flags.optimize:
        raise ValueError('run from the repository root with assertions enabled')
    binary = args.binary.resolve(strict=True)
    registration = json.loads((binary.parent / 'acceptance/registration.json').read_text())
    verify_candidate(binary, registration['binary_sha256'])
    if str(binary) != registration['candidate'] or binary.stat().st_mode & 0o222:
        raise ValueError('a pinned gate candidate is required')
    source = manifest_digest(source_manifest())
    if not args.smoke and source != registration['source_sha256']:
        raise ValueError('model measurements require a current registered gate')
    inputs = {p.name: sha256(p) for p in (STUDY/'study.py', STUDY/'supplier.py', Path(__file__), Path(protocol.__file__))}
    marker = args.out.with_name(args.out.name + '-study-binding.json')
    with marker.open('x') as stream:
        json.dump({'source_sha256': source, 'inputs': inputs, 'protocol': protocol.VERSION, 'pin': protocol.PIN, 'binary_sha256': registration['binary_sha256'],
                   'smoke': args.smoke, 'owner': 'postgresql'}, stream, indent=2)
    study = load()
    with archive_labs(args.out) as Lab, patch.object(study, 'Lab', Lab):
        status = protocol.execute(study)
    verify_candidate(binary, registration['binary_sha256'])
    if source != manifest_digest(source_manifest()):
        raise RuntimeError('source changed during study')
    return status


if __name__ == '__main__':
    sys.exit(main())
