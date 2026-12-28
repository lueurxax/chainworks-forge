#!/usr/bin/env python3
"""Reconstruct the original 2024-11-05 MCP capture from the matching raw 2025 capture."""
import hashlib
import json
import os
import subprocess
from pathlib import Path
from tempfile import NamedTemporaryFile


DIRECTORY = Path(__file__).resolve().parents[1] / "control-plane/crates/domain/tests/fixtures/xcode_contract"
SOURCE = DIRECTORY / "mcp-2025-06-18.json"
DESTINATION = DIRECTORY / "mcp-2024-11-05.json"
SOURCE_SHA256 = "e00d534d7dbbc705ecc2211da80759281d8f42f423c408f67529a535723ab020"
DESTINATION_SHA256 = "8f6c31fbccae1cac96e10f6018724bf57534b4cbae7226fcc9c7e0d5302981a0"


def main():
    if not SOURCE.exists():
        subprocess.run([str(Path(__file__).with_name("materialize-frozen-fixtures"))], check=True)
    source = SOURCE.read_bytes()
    if hashlib.sha256(source).hexdigest() != SOURCE_SHA256:
        raise ValueError(f"Source capture differs from the original {SOURCE.name}")

    capture = json.loads(source)
    capture["captured_at"] = "2026-09-19T13:59:10.868017+00:00"
    capture["requests"][0]["params"]["protocolVersion"] = "2024-11-05"
    result = capture["initialize_response"]["result"]
    result["protocolVersion"] = "2024-11-05"
    del result["instructions"]
    data = (json.dumps(capture, indent=2) + "\n").encode()
    if hashlib.sha256(data).hexdigest() != DESTINATION_SHA256:
        raise ValueError(f"Reconstructed capture differs from the original {DESTINATION.name}")

    try:
        if DESTINATION.read_bytes() == data:
            return
    except FileNotFoundError:
        pass

    temporary = NamedTemporaryFile(dir=DIRECTORY, prefix=".xcode-capture-", delete=False)
    try:
        with temporary:
            temporary.write(data)
            os.fchmod(temporary.fileno(), 0o644)
        os.replace(temporary.name, DESTINATION)
    finally:
        Path(temporary.name).unlink(missing_ok=True)


if __name__ == "__main__":
    main()
