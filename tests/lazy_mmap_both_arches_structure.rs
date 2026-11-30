//! E3-11 (F6), review of PR #3406: lazy file mappings on both architectures.
//!
//! A file fault fills an absent page when the fault may park
//! (`memory::fault::mapping_fault`, `FaultMode::Sleepable`), so mmap reads
//! no page ahead unless asked to. Whether a fault may park is decided at run time from
//! the interrupted context's interrupt state (`Regime::enter`). Since E2.7 an
//! x86 syscall runs with interrupts enabled (kernel/src/syscall/handler.rs),
//! so its user copies fault in the sleepable mode as ARM64's do. A
//! compile-time architecture gate on the fill would keep x86's mmap reading
//! its pages ahead for a reason the code no longer has.
//!
//! The host builds for one architecture, so no host test can see the other's
//! `cfg`; this reads the production source.
//!
//! Run: scripts/run-structure-tests.sh lazy_mmap_both_arches_structure

use std::fs;
use std::path::PathBuf;

fn source(rel: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// The text of `fn name` up to the next top-level item or the file's end.
fn function<'a>(text: &'a str, name: &str) -> &'a str {
    let start = text
        .find(&format!("fn {name}("))
        .unwrap_or_else(|| panic!("fn {name} not found"));
    let rest = &text[start..];
    let end = rest[1..]
        .find("\n}\n")
        .map_or(rest.len(), |at| at + 3);
    &rest[..end]
}

/// The x86 syscall path enables interrupts before dispatch, which is what
/// lets its user copies fault in the sleepable mode. If this ever stops
/// holding, the architecture gate this file forbids may be needed again.
#[test]
fn x86_syscalls_dispatch_with_interrupts_enabled() {
    let handler = source("kernel/src/syscall/handler.rs");
    let enable = handler
        .find("x86_64::instructions::interrupts::enable();")
        .expect("the x86 syscall handler no longer enables interrupts before dispatch");
    let dispatch = handler.find("let result = match number {").expect("dispatch not found");
    assert!(enable < dispatch, "the x86 syscall handler enables interrupts after dispatch");
}

/// No compile-time architecture gate decides whether a file fault fills or
/// whether mmap populates: the fault's mode does, on both architectures.
#[test]
fn the_lazy_fill_has_no_architecture_gate() {
    let file_map = source("kernel/src/memory/file_map.rs");
    for line in file_map.lines().filter(|line| line.contains("const FAULTS_FILL")) {
        assert!(
            !line.contains("target_arch"),
            "file_map.rs gates the lazy fill on the architecture: {line}"
        );
    }
    // The statement in each that decides, up to its `;`.
    for (path, name, decision) in [
        ("kernel/src/memory/fault.rs", "mapping_fault", "let may_fill"),
        ("kernel/src/syscall/mmap.rs", "map_file", "let eager"),
        ("kernel/src/memory/file_map.rs", "prefill_for_population", "let Some(space)"),
    ] {
        let text = source(path);
        let body = function(&text, name);
        let at = body
            .find(decision)
            .unwrap_or_else(|| panic!("{path} {name} has no `{decision}`"));
        let statement = &body[at..at + body[at..].find(';').expect("statement end")];
        assert!(
            !statement.contains("target_arch"),
            "{path} {name} gates the lazy fill on the architecture: {statement}"
        );
        // Anything before the decision that returns early on an
        // architecture switch gates it too.
        assert!(
            !body[..at].contains("target_arch") && !body[..at].contains("FAULTS_FILL"),
            "{path} {name} gates the lazy fill on the architecture before `{decision}`"
        );
    }
}
