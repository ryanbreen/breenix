# Breenix userland

The commands on PATH and the `bu-*` crates they share, built from this Cargo workspace.

## Checks

- A change to a crate the toolchain workspace uses (`userland/crates/bu-ar`, `bu-bytes`, `bu-locale`, or `bu-quote`, the shared crates in `toolchain/elfcheck/tests/toolchain_workspace.rs`) runs that workspace's build once, the way `scripts/toolchain-build-tools.py` runs it: `cargo build --release --locked` in `toolchain/`.
