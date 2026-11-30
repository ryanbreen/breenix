//! E3-8b (docs/plans/e3-page-cache.md 9.5 and 11.2): a store through a
//! shared writable file mapping's read-only entry is resolved by the file
//! mapping, which re-dirties the page and makes the entry writable. A mapped
//! admission write-protects such entries, so the kernel's own copies to user
//! memory (a `read()` into a shared mapping) take that fault too.
//!
//! On x86-64 the user-copy routine's fault path sent a write-protection
//! fault only to copy-on-write: a copy into a write-protected shared page
//! took the routine's fault exit and the syscall returned EFAULT. ARM64's
//! data abort already passes a permission fault the copy-on-write path does
//! not take to the file mapping.
//!
//! Check-first: red on the parent tree, whose copy-on-write branch of the
//! x86-64 user-copy path does not reach `file_mapping_fault`. Host-side only:
//! a text read of the tree.
//! Run: `cargo test --test shared_store_fault_structure`.

use std::fs;
use std::path::PathBuf;

fn repo_text(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|_| panic!("read {relative}"))
}

/// The text from `start` to the first `end` after it.
fn between<'a>(text: &'a str, start: &str, end: &str) -> &'a str {
    let from = text.find(start).unwrap_or_else(|| panic!("missing {start:?}"));
    let rest = &text[from..];
    let to = rest.find(end).unwrap_or_else(|| panic!("missing {end:?} after {start:?}"));
    &rest[..to]
}

#[test]
fn x86_user_copy_write_protection_faults_reach_the_file_mapping() {
    let source = repo_text("kernel/src/interrupts.rs");
    let fixup = between(&source, "uaccess_fixup(rip, cr2)", "if !resolved");
    let cow = between(fixup, "if is_potential_cow {", "} else {");
    assert!(cow.contains("handle_cow_fault("), "the copy-on-write branch no longer tries copy-on-write");
    assert!(
        cow.contains("file_mapping_fault("),
        "a user copy's write-protection fault that is not copy-on-write never reaches the file mapping"
    );
}

#[test]
fn arm64_permission_faults_reach_the_file_mapping() {
    let source = repo_text("kernel/src/arch_impl/aarch64/exception.rs");
    let resolver = between(&source, "fn file_mapping_fault(", "crate::memory::fault::outcome_of");
    assert!(
        resolver.contains("(0x04..=0x0F).contains(&(iss & 0x3F))"),
        "ARM64 no longer passes translation, access-flag and permission faults to the file mapping"
    );
}
