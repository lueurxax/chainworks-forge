"""PostgreSQL outage verification for the isolated P115 fixture."""
from __future__ import annotations
from pathlib import Path
import importlib.util
from types import ModuleType

HERE = Path(__file__).resolve()

EVIDENCE = HERE.parents[2] / "docs/evidence/review-storage"

BUDGETS = EVIDENCE / "trial-budgets.json"

TABLES = (
    "session_lineages", "session_generations", "session_events", "provider_sessions",
    "provider_cancellation_intents", "session_lineages_legacy",
)

QUERY_TIMEOUT = 30

def _module(path: Path) -> ModuleType:
    """Import the existing gate helpers without invoking their command-line entry points."""
    spec = importlib.util.spec_from_file_location(path.stem, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module
