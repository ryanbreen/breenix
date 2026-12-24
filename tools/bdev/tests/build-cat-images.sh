#!/bin/bash
# Run the ordinary image recipe in this checkout, as a sync's checkout has it, and in a second
# tree with its own target, as devvm stages a revision. Both keep what they compiled for the next run.
set -euo pipefail
cd "$(dirname "$0")/../../.."
scratch=$1
trees=$PWD/target/bdev-cat-images
mkdir -p "$trees/image"
# Reach the second tree through a link: the recipe must not depend on how its path is spelled.
ln -sfn . "$trees/alias"
root=$trees/alias/image
export RAYON_NUM_THREADS=8
fork=$(scripts/rust-fork.sh e6-library)
# Files keep their times, so Cargo compiles what changed here since the last run.
rsync -a --delete --relative --exclude target --exclude .git --exclude '*.elf' \
    .cargo rust-toolchain.toml rust-fork.toml aarch64-breenix.json toolchain/targets/e6 scripts libs \
    userland build/wonderland/userland build/wonderland/libs userspace/programs userspace/commands \
    userspace/sdk-suite/hello.c "$root/"
# bdev's snapshot of the pinned library is rust-fork-e6, and devvm's is rust-fork.
rsync -a --delete "$(dirname "$fork")/" "$root/rust-fork"
rsync -a --delete "$(dirname "$fork")-hosted/" "$root/rust-fork-hosted"

build() ( # LANE CHECKOUT
    stage=$scratch/$1/stage
    mkdir -p "$stage"/{bin,sbin,usr} "$scratch/$1/out"
    cd "$2"
    nice -n 15 userspace/programs/build.sh --arch aarch64 -p cat
    cp userspace/programs/target/aarch64-breenix/release/cat "$stage/bin/cat"
    # C commands also carry Rust code from the image's static libc.
    nice -n 15 scripts/breenix-cc --arch aarch64 -O2 userspace/sdk-suite/hello.c -o "$stage/bin/hello"
    mke2fs -q -t ext2 -d "$stage" "$scratch/$1/disk.img" 4M
)
BREENIX_RUST_FORK_LIBRARY="$root/rust-fork/library" CARGO_BUILD_JOBS=4 build image "$root" &
image=$!
CARGO_BUILD_JOBS=4 CARGO_NET_OFFLINE=true BREENIX_REPRODUCIBLE_EXT2=1 build sync-cache "$PWD"
wait "$image"
