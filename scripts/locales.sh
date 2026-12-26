#!/bin/bash
# Fill a directory with what belongs in /usr/lib/locale: the locales of
# userspace/programs/share/locales, compiled by a host build of Wonderland's localedef.
# Usage: scripts/locales.sh DIRECTORY
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SOURCE="$ROOT/userspace/programs/share/locales"
OUTPUT="${1:?usage: locales.sh DIRECTORY}"
TOOLS="$ROOT/target/host-tools"

cd "$ROOT"
cargo build --quiet --release --manifest-path userland/Cargo.toml -p localedef --target-dir "$TOOLS"
# The sources have no LC_CTYPE and no LC_COLLATE (README.md there says why). localedef warns of
# that, ends with 1, and writes those of C, which do not belong in the image.
status=0
"$TOOLS/release/localedef" --quiet --no-archive -i "$SOURCE/en_US" -f UTF-8 "$OUTPUT/en_US.utf8" || status=$?
[[ $status -le 1 ]] || exit "$status"
rm -f "$OUTPUT/en_US.utf8/LC_CTYPE" "$OUTPUT/en_US.utf8/LC_COLLATE"
test -f "$OUTPUT/en_US.utf8/LC_IDENTIFICATION"
