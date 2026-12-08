#!/usr/bin/env python3
"""Materialize the P080 negative rollout contracts at their original evidence paths."""
import hashlib
import json
import os
from pathlib import Path
from tempfile import NamedTemporaryFile

CONTRACTS = Path(__file__).resolve().parents[1] / "docs/evidence/rollout-contract"
SOURCE = CONTRACTS / "p080-negative-fixtures.source.json"
MANIFEST = CONTRACTS / "p080-negative-fixtures.sha256"


def render_fixtures():
    source = json.loads(SOURCE.read_bytes())
    fixtures = {}
    checksums = []
    for name, case in sorted(source["cases"].items()):
        if Path(name).name != name:
            raise ValueError(f"Expected a P080 fixture filename, got {name!r}")
        fixture = {**source["common"], **case, "hold_conditions": [case["expected_outcome"]]}
        data = (json.dumps(fixture, sort_keys=True, indent=2) + "\n").encode()
        checksums.append(f"{hashlib.sha256(data).hexdigest()}  {name}\n")
        fixtures[name] = data

    if "".join(checksums) != MANIFEST.read_text():
        raise ValueError(f"P080 negative fixtures differ from the original checksums in {MANIFEST.name}")
    return fixtures


def write_fixture(path, data):
    try:
        if path.read_bytes() == data:
            return
    except FileNotFoundError:
        pass

    temporary = NamedTemporaryFile(dir=path.parent, prefix=".p080-", delete=False)
    try:
        with temporary:
            temporary.write(data)
            os.fchmod(temporary.fileno(), 0o644)
        os.replace(temporary.name, path)
    finally:
        Path(temporary.name).unlink(missing_ok=True)


if __name__ == "__main__":
    for filename, contents in render_fixtures().items():
        write_fixture(CONTRACTS / "negative" / filename, contents)
