#!/usr/bin/env python3
"""Expand the P082 readback fixture to its historical JSON representation."""
import hashlib
import json
import os
from pathlib import Path
from tempfile import NamedTemporaryFile


DIRECTORY = Path(__file__).resolve().parents[1] / "control-plane/contracts/rollout/operator-readback"
SOURCE = DIRECTORY / "p082-full-surface.source.json"
DESTINATION = DIRECTORY / "p082-full-surface.fixture.json"
EXPECTED_SHA256 = "4d222c6271c7ecb683a858ff122b0baf2a3904db5a48efc51fb5c2860c3ce5c4"


def expand(node, references):
    if isinstance(node, dict):
        if node.keys() == {"$ref"}:
            return expand(references[node["$ref"]], references)
        return {key: expand(value, references) for key, value in node.items()}
    if isinstance(node, list):
        return [expand(value, references) for value in node]
    return node


def main():
    fixture = json.loads(SOURCE.read_bytes())
    readback = fixture["rollout_contract_readback"]
    rows = readback["p082_recovery_matrix_readbacks"]
    references = {row["scenario_id"]: row for row in rows}
    references.update(matrix=rows, rollout_contract_readback=readback)
    data = (json.dumps(expand(fixture, references), indent=2) + "\n").encode()
    digest = hashlib.sha256(data).hexdigest()
    if digest != EXPECTED_SHA256:
        raise ValueError(f"P082 fixture changed: expected {EXPECTED_SHA256}, got {digest}")

    try:
        if DESTINATION.read_bytes() == data:
            return
    except FileNotFoundError:
        pass

    tmp = NamedTemporaryFile(dir=DIRECTORY, prefix=".p082-", delete=False)
    try:
        with tmp:
            tmp.write(data)
            os.fchmod(tmp.fileno(), 0o644)
        os.replace(tmp.name, DESTINATION)
    finally:
        Path(tmp.name).unlink(missing_ok=True)


if __name__ == "__main__":
    main()
