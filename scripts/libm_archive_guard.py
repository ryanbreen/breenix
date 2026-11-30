"""Reject foreign math markers in compiler archives and their metadata."""

from pathlib import Path
import re
import sys


MATH_MARKER = re.compile(
    rb"libm_math|compiler_builtins4math|compiler_builtins\.\.math\.\.|libm/src/math/(?!support/)"
)


def require_clean_archives(archives):
    for archive in archives:
        if MATH_MARKER.search(Path(archive).read_bytes()):
            raise ValueError(f"{archive} carries libm math")


if __name__ == "__main__":
    try:
        require_clean_archives(sys.argv[1:])
    except ValueError as error:
        sys.exit(str(error))
