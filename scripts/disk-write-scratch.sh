#!/usr/bin/env bash
# Make the scratch disk disk-write_test writes to (docs/suites/README.md, "Disk
# write test"): its mark, then an empty BreenFS volume at sector 8192.
set -euo pipefail
[ "$#" -eq 1 ] || { echo "usage: $0 NEW_IMAGE" >&2; exit 2; }
root="$(cd "$(dirname "$0")/.." && pwd)"
# A path that exists is refused, whatever its type. This check only saves the
# build: the link at the end is what keeps a file that takes the name later.
[ ! -e "$1" ] && [ ! -L "$1" ] || { echo "$1 already exists" >&2; exit 2; }
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/tools/breenfs/target}"
cargo build --release --locked --jobs "${CARGO_BUILD_JOBS:-4}" --manifest-path "$root/tools/breenfs/Cargo.toml" --bin breenfs-mkfs
# Beside the image, because a link cannot cross filesystems.
work="$(mktemp -d "$(dirname "$1")/.disk-write.XXXXXX")"
trap 'rm -f "$work/volume" "$work/image"; rmdir "$work"' EXIT
"$CARGO_TARGET_DIR/release/breenfs-mkfs" --size 67108864 "$work/volume"
dd if="$work/volume" of="$work/image" bs=512 seek=8192 conv=notrunc 2>/dev/null
# A little past the volume, so the disk's end is not the volume's.
dd if=/dev/zero of="$work/image" bs=512 count=0 seek=141312 2>/dev/null
printf 'BREENIX DISK WRITE TEST SCRATCH\n' | dd of="$work/image" conv=notrunc 2>/dev/null
# link(2) gives the finished image its name, and fails if the name is taken.
link "$work/image" "$1" || { echo "$1 already exists or cannot be created" >&2; exit 2; }
