#!/bin/sh
# Run in a fresh directory on the pinned Linux container's native filesystem.
# The replay tree normalizes directory sizes, so compare allocated blocks here.
set -eu
mkdir -m 700 empty
"$@"
test -d lost+found
test -z "$(ls -A lost+found)"
empty=$(stat -c %b empty)
allocated=$(stat -c %b lost+found)
echo "512-byte blocks in empty and preallocated directories: $empty $allocated"
test "$allocated" -gt "$empty"
