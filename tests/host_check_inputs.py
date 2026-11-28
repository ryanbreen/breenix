"""Report an unavailable artifact or host tool without hiding a broken input."""
import os
from pathlib import Path
import shutil
import sys


def skip_input(case, reason):
    print(f"SKIP: {case.id()}: {reason}", file=sys.stderr)
    case.skipTest(reason)


def require_paths(case, *paths):
    missing = [str(path) for path in paths if not Path(path).exists()]
    if missing:
        skip_input(case, "missing " + ", ".join(missing))


def require_env(case, *names):
    missing = [name for name in names if not os.environ.get(name)]
    if missing:
        skip_input(case, "missing " + ", ".join(missing))


def require_tools(case, *tools):
    missing = [str(tool) for tool in tools if shutil.which(tool) is None]
    if missing:
        skip_input(case, "missing executable " + ", ".join(missing))
