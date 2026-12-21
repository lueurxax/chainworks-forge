"""PostgreSQL outage verification for the isolated P115 fixture."""
from __future__ import annotations
from . import native

ADVANCE = "advance_run"
FIRST_NATIVE = 1 << 62
owners = native._module(native.HERE.parent.parent / "review-storage-execution-readback.py")


def require(ok, message):
    if not ok:
        raise RuntimeError(message)
