#!/bin/bash
# Exercise the ordinary image recipe in two independent source and target trees.
set -euo pipefail
cd "$(dirname "$0")/../../.."
scratch=$1
# Exercise both spellings of the checkout even when TMPDIR is a real directory.
ln -s . "$scratch/alias"
export RAYON_NUM_THREADS=8
fork=$(scripts/rust-fork.sh e6-library)
git ls-files -z -- .cargo rust-toolchain.toml rust-fork.toml aarch64-breenix.json \
    toolchain/targets/e6 scripts libs userland userspace/programs userspace/commands userspace/sdk-suite/hello.c \
    > "$scratch/sources"
find build/wonderland -name .git -prune -o ! -type d -print0 >> "$scratch/sources"
for lane in image sync-cache; do
    root="$scratch/alias/$lane"
    mkdir -p "$root"/stage/{bin,sbin,usr} "$root/out"
    tar -cf - --null -T "$scratch/sources" | tar -xf - -C "$root"
    (
        cd "$root"
        # devvm can stage a revision with its own snapshot. bdev materializes
        # the same pin under rust-fork-e6 in the sync checkout.
        if [[ $lane == image ]]; then
            export CARGO_BUILD_JOBS=4
            snapshot=rust-fork
        else
            export CARGO_BUILD_JOBS=8 CARGO_NET_OFFLINE=true BREENIX_REPRODUCIBLE_EXT2=1
            snapshot=rust-fork-e6
        fi
        cp -R "$(dirname "$fork")" "$snapshot"
        cp -R "$(dirname "$fork")-hosted" "$snapshot-hosted"
        export BREENIX_RUST_FORK_LIBRARY="$root/$snapshot/library"
        nice -n 15 userspace/programs/build.sh --arch aarch64 -p cat
        cp userspace/programs/target/aarch64-breenix/release/cat stage/bin/cat
        # C commands also carry Rust code from the image's static libc.
        nice -n 15 scripts/breenix-cc --arch aarch64 -O2 userspace/sdk-suite/hello.c -o stage/bin/hello
        mke2fs -q -t ext2 -d stage disk.img 4M
    )
done
