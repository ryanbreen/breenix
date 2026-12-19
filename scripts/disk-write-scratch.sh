#!/usr/bin/env bash
# Make the scratch disk disk-write_test writes to (docs/suites/README.md, "Disk
# write test"): its mark, then an empty BreenFS volume at sector 8192.
set -euo pipefail
[ "$#" -eq 1 ] || { echo "usage: $0 NEW_IMAGE" >&2; exit 2; }
root="$(cd "$(dirname "$0")/.." && pwd)"
# The image is created only if nothing has its name.
(set -C; : > "$1") 2>/dev/null || { echo "$1 already exists or cannot be created" >&2; exit 2; }
work="$(mktemp -d "${TMPDIR:-/tmp}/disk-write.XXXXXX")"
trap 'rm -f "$work/volume"; rmdir "$work"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/tools/breenfs/target}"
cargo build --release --locked --jobs "${CARGO_BUILD_JOBS:-4}" --manifest-path "$root/tools/breenfs/Cargo.toml" --bin breenfs-mkfs
"$CARGO_TARGET_DIR/release/breenfs-mkfs" --size 67108864 "$work/volume"
dd if="$work/volume" of="$1" bs=512 seek=8192 conv=notrunc 2>/dev/null
# A little past the volume, so the disk's end is not the volume's.
dd if=/dev/zero of="$1" bs=512 count=0 seek=141312 2>/dev/null
# The mark goes last: an image that was not finished is not a scratch disk.
printf 'BREENIX DISK WRITE TEST SCRATCH\n' | dd of="$1" conv=notrunc 2>/dev/null
