#!/usr/bin/env bash
# Make the scratch disk disk-write_test writes to (docs/suites/README.md, "Disk
# write test"): its mark, then an empty BreenFS volume at sector 8192.
set -euo pipefail
[ "$#" -eq 1 ] || { echo "usage: $0 NEW_IMAGE" >&2; exit 2; }
[ ! -e "$1" ] && [ ! -L "$1" ] || { echo "$1 already exists" >&2; exit 2; }
root="$(cd "$(dirname "$0")/.." && pwd)"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/tools/breenfs/target}"
cargo build --release --locked --jobs "${CARGO_BUILD_JOBS:-4}" --manifest-path "$root/tools/breenfs/Cargo.toml" --bin breenfs-mkfs
volume="$1.volume"
trap 'rm -f "$volume"' EXIT
rm -f "$volume"
"$CARGO_TARGET_DIR/release/breenfs-mkfs" --size 67108864 "$volume"
printf 'BREENIX DISK WRITE TEST SCRATCH\n' > "$1"
dd if="$volume" of="$1" bs=512 seek=8192 conv=notrunc 2>/dev/null
# A little past the volume, so the disk's end is not the volume's.
dd if=/dev/zero of="$1" bs=512 count=0 seek=141312 2>/dev/null
