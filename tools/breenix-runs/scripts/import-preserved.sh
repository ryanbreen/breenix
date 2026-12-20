#!/usr/bin/env bash
set -euo pipefail
PACKAGE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# The preserved serials live in the local planning repository, not in this tree.
PLANNING_DIR="${BREENIX_PLANNING_DIR:?set BREENIX_PLANNING_DIR to the planning folder that holds green-program}"
[ -d "$PLANNING_DIR/green-program" ] || { echo "no green-program folder under BREENIX_PLANNING_DIR" >&2; exit 1; }
BIN_DIR="$(cd "$PACKAGE_DIR" && swift build --show-bin-path -c release)"
paths=()
while IFS= read -r -d '' directory; do
    paths+=("$directory")
done < <(find "$PLANNING_DIR/green-program" -type d -name serials -print0)
if [ "${#paths[@]}" -eq 0 ]; then
    echo "Total: imported=0 skipped=0 existing=0 (no green-program serials directories)"
    exit 0
fi
"$BIN_DIR/breenix-runs" import "${paths[@]}"
