#!/usr/bin/env bash
# Build the disposable disks and stage their manifests on the writable ext2 seed.
set -euo pipefail
if [ "$#" -ne 2 ] && { [ "$#" -ne 3 ] || { [ "$3" != --toolchain-companions ] && [ "$3" != --ext2-fixture ]; }; }; then
    echo "usage: $0 ROOT_IMAGE OUTPUT_DIRECTORY [--toolchain-companions | --ext2-fixture]" >&2
    exit 2
fi
scripts="$(cd "$(dirname "$0")" && pwd)"
out="$2"
mkdir -p "$out"
export CARGO_BUILD_JOBS=4
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$scripts/../tools/breenfs/target}"
bash "$scripts/breenfs-read-fixture.sh" "$out/breenfs-read.img" "$out/breenfs-read.manifest"
bash "$scripts/breenfs-corrupt-fixture.sh" "$out/breenfs-corrupt-data.img" \
    "$out/breenfs-corrupt-node.img" "$out/breenfs-corrupt.manifest"
# The toolchain builder supplies its own sealed scratch disk for slot four.
[ "${3:-}" != --toolchain-companions ] || exit 0
rm -f "$out/breenfs-scratch.img"
"$CARGO_TARGET_DIR/release/breenfs-mkfs" --size 67108864 "$out/breenfs-scratch.img"
if [ "${3:-}" = --ext2-fixture ]; then
    # A BreenFS test root's only ext2 mount: buffer-cache/synced-writes-on-disk
    # reads what is on its disk (scripts/metal/metal_disk.py EXT2_FIXTURE).
    rm -f "$out/ext2-fixture.img"
    dd if=/dev/zero of="$out/ext2-fixture.img" bs=1048576 count=0 seek=64 2>/dev/null
    # Homebrew keeps e2fsprogs off PATH on macOS, as kernel/build.rs finds.
    mke2fs=$(command -v mke2fs || echo "$(brew --prefix e2fsprogs)/sbin/mke2fs")
    "$mke2fs" -q -t ext2 -b 4096 -m 0 -F "$out/ext2-fixture.img"
fi
python3 "$scripts/filesystem-suite.py" --image "$1" \
    --read-manifest "$out/breenfs-read.manifest" --corrupt-manifest "$out/breenfs-corrupt.manifest"
