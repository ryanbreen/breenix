//! Proofs with Kani of parts of the frame allocator, over the kernel's own
//! files. Each file includes its proofs from here when Kani compiles it, so
//! they reach what is private there. docs/UNSAFE.md names the claims that
//! rest on them, and what they leave out.
//!
//! `cargo kani --harness NAME` in this directory runs one.
#![allow(dead_code, unused_imports)]

#[path = "../../../kernel/src/memory/boot_ranges.rs"]
mod boot_ranges;
#[path = "../../../kernel/src/memory/buddy.rs"]
mod buddy;
#[path = "../../../kernel/src/memory/frame_meta.rs"]
mod frame_meta;
