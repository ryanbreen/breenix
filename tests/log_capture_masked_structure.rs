//! E2.7 review (PR #3321): the kernel log's record lock runs masked.
//!
//! `log_buffer::capturing` spins on `CAPTURING` and does not mask interrupts
//! itself; its callers must (`capture_bytes`, `capture_fmt` and
//! `capture_serial_output` say "Call with interrupts masked"). With x86
//! syscalls running with interrupts enabled, a caller that captures unmasked
//! can hold `CAPTURING` when an interrupt on its CPU logs (the COM1 receive
//! handler's "Serial input queue full" warning reaches `enqueue_log`, which
//! captures), and that CPU spins on its own lock forever. Opening
//! `/proc/trace/counters` reached one: its teardown census `diag_println!`
//! went through `_diag_print`, which captured with interrupts as the syscall
//! had them.
//!
//! Rule: a call to one of those three outside `log_buffer.rs` is inside an
//! `arch_without_interrupts(...)` argument, or follows an
//! `arch_disable_interrupts()` in its function with no enable between. The
//! scan covers `kernel/src`; at this change it finds 3 call sites, 3 of 3 in
//! `serial.rs`.
//!
//! Red on the tree before the fix: 1 of those 3, `serial.rs` `_diag_print`.
//!
//! Run: scripts/run-structure-tests.sh log_capture_masked_structure

use std::fs;
use std::path::{Path, PathBuf};

// DEV-587 added `capture_debug_fmt`, the same capture for x86's debug records.
const CAPTURES: &[&str] = &[
    "log_buffer::capture_fmt(",
    "log_buffer::capture_debug_fmt(",
    "log_buffer::capture_bytes(",
    "log_buffer::capture_serial_output(",
];
const ENABLES: &[&str] = &["arch_enable_interrupts()", "interrupts::enable()"];

/// Rust source with comments and string literals blanked; offsets kept.
fn code_only(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = bytes.to_vec();
    let blank = |out: &mut Vec<u8>, from: usize, to: usize| {
        for b in &mut out[from..to] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    };
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                let end = src[i..].find('\n').map_or(bytes.len(), |n| i + n);
                blank(&mut out, i, end);
                i = end;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let end = src[i + 2..].find("*/").map_or(bytes.len(), |n| i + 2 + n + 2);
                blank(&mut out, i, end);
                i = end;
            }
            b'"' => {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] != b'"' {
                    j += if bytes[j] == b'\\' { 2 } else { 1 };
                }
                let end = (j + 1).min(bytes.len());
                blank(&mut out, i + 1, end.saturating_sub(1).max(i + 1));
                i = end;
            }
            b'\'' => {
                let close = if bytes.get(i + 1) == Some(&b'\\') { i + 3 } else { i + 2 };
                if bytes.get(close) == Some(&b'\'') {
                    blank(&mut out, i, close + 1);
                    i = close + 1;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).unwrap()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|_| panic!("read {}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Start of the innermost `fn` whose body contains `at`.
fn enclosing_fn(code: &str, at: usize) -> usize {
    let mut best = None;
    for (start, _) in code.match_indices("fn ") {
        if start >= at {
            break;
        }
        let Some(open) = code[start..].find('{').map(|n| start + n) else { continue };
        if open > at {
            continue;
        }
        let mut depth = 0usize;
        let mut end = code.len();
        for (i, c) in code[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + i;
                        break;
                    }
                }
                _ => {}
            }
        }
        if at < end {
            best = Some(start);
        }
    }
    best.unwrap_or(0)
}

/// Whether the capture at `at` runs with interrupts masked, by the rule.
fn masked(code: &str, at: usize) -> bool {
    let body = &code[enclosing_fn(code, at)..at];
    let inside_without = body.match_indices("arch_without_interrupts(").any(|(off, n)| {
        let mut depth = 0i64;
        for c in body[off + n.len() - 1..].chars() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
        }
        depth > 0
    });
    let after_disable = body.rfind("arch_disable_interrupts()").is_some_and(|off| {
        !ENABLES.iter().any(|e| body[off..].contains(e))
    });
    inside_without || after_disable
}

fn unmasked_captures(root: &Path) -> Vec<String> {
    let mut files = Vec::new();
    rust_files(&root.join("kernel/src"), &mut files);
    files.sort();
    let mut bad = Vec::new();
    for path in files {
        if path.ends_with("log_buffer.rs") {
            continue;
        }
        let code = code_only(&fs::read_to_string(&path).unwrap());
        for needle in CAPTURES {
            for (at, _) in code.match_indices(needle) {
                if !masked(&code, at) {
                    let line = code[..at].matches('\n').count() + 1;
                    let rel = path.strip_prefix(root).unwrap().display();
                    bad.push(format!("{rel}:{line} {needle}...)"));
                }
            }
        }
    }
    bad
}

#[test]
fn every_log_capture_runs_with_interrupts_masked() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let bad = unmasked_captures(&root);
    assert!(bad.is_empty(), "log captures with interrupts as the caller has them:\n{}", bad.join("\n"));
}

#[test]
fn the_rule_sees_masked_and_unmasked_captures() {
    let unmasked = code_only("fn a() { crate::log_buffer::capture_fmt(x); }");
    assert!(!masked(&unmasked, unmasked.find("log_buffer").unwrap()));
    let wrapped = code_only("fn a() { crate::arch_without_interrupts(|| { crate::log_buffer::capture_fmt(x); }); }");
    assert!(masked(&wrapped, wrapped.find("log_buffer").unwrap()));
    let closed = code_only("fn a() { crate::arch_without_interrupts(|| y()); crate::log_buffer::capture_fmt(x); }");
    assert!(!masked(&closed, closed.find("log_buffer").unwrap()));
    let disabled = code_only("fn a() { unsafe { crate::arch_disable_interrupts(); } crate::log_buffer::capture_bytes(x); }");
    assert!(masked(&disabled, disabled.find("log_buffer").unwrap()));
    let reenabled = code_only(
        "fn a() { crate::arch_disable_interrupts(); crate::arch_enable_interrupts(); crate::log_buffer::capture_bytes(x); }",
    );
    assert!(!masked(&reenabled, reenabled.find("log_buffer").unwrap()));
}
