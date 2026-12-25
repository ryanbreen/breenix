#!/bin/bash
# Fill a directory with what belongs in /usr/share/zoneinfo: the IANA zones, compiled by a
# host build of Wonderland's zic, and the tables that tzselect and bprefs read.
# Usage: scripts/time-zones.sh DIRECTORY
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SOURCE="$ROOT/userspace/programs/share/timezones"
OUTPUT="${1:?usage: time-zones.sh DIRECTORY}"
TOOLS="$ROOT/target/host-tools"

cd "$ROOT"
cargo build --quiet --release --manifest-path userland/Cargo.toml -p zic --target-dir "$TOOLS"
regions=()
for region in africa antarctica asia australasia europe northamerica southamerica etcetera backward; do
    regions+=("$SOURCE/$region")
done
"$TOOLS/release/zic" -b slim -d "$OUTPUT" "${regions[@]}"
install -m 0644 "$SOURCE"/*.tab "$OUTPUT/"
