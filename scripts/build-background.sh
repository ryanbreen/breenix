#!/usr/bin/env bash
# Run a Mac build at nice 15, so it yields to the user's programs but can use every
# idle processor. renice sets the value, and fails if the caller is already above it.
set -euo pipefail
if [ "$(uname -s)" = Darwin ]; then
    renice 15 -p $$ >/dev/null 2>&1 || true
fi
exec "$@"
