#!/bin/sh
# Run from the checkout root. Keep generated files local to this suite.
set -eu
suite=tests/shell-acid/fuzz
target=aarch64-unknown-linux-musl
image=sha256:2ebb339fb1200ef3c48f1793889e013bba1fb8ab1cef00f54a7099568c76ea2a
build="$PWD/target/shell-acid"
mkdir -p "$build"
export RAYON_NUM_THREADS=8
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
nice -n 15 cargo build --locked -j 8 --manifest-path userland/Cargo.toml \
    -p psh --target "$target" --target-dir "$build"
nice -n 15 rustc --edition 2021 -Dwarnings -C linker=rust-lld --target "$target" \
    "$suite/fuzz.rs" -o "$build/fuzz"
exec nice -n 15 docker run --rm --network none --read-only --cap-drop ALL \
    --tmpfs /tmp:rw,noexec,nosuid,nodev --workdir /tmp \
    -v "$build/$target/debug/psh:/psh:ro" -v "$build/fuzz:/fuzz:ro" \
    -v "$PWD/$suite:/cases:rw" "$image" /usr/bin/nice -n 15 /fuzz "$@"
