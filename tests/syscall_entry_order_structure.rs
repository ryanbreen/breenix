//! E2.7 (docs/plans/e2-sleepable-contexts.md §4.3, §8 "E2.7: x86 syscalls
//! with interrupts enabled"): the x86 syscall entry order.
//!
//! * ENTRY: `entry.asm` saves the frame with interrupts masked, and
//!   `rust_syscall_handler` takes the brake, opens kill custody and then
//!   enables interrupts, once, before it dispatches. A call from Ring 0 is
//!   refused before the enable and keeps them masked.
//! * EXIT: `entry.asm` masks interrupts again after the handler returns and
//!   before the reschedule check (`cmp byte [gs:36], 0`) and the register
//!   restore, and the stub has 0 `sti` instructions.
//! * BASELINE: the park baseline an x86 syscall records says its interrupts
//!   are enabled (`task::park::enter_syscall`), as on ARM64, so a park with
//!   interrupts masked inside a syscall is a contract violation (§3.1).
//! * FORK: the fork copy no longer unmasks interrupts by hand
//!   (`syscall/handlers.rs`, Window 3), because the syscall already runs with
//!   them enabled.
//!
//! Red on the tree before E2.7: the handler had no enable, the baseline was
//! `cfg!(target_arch = "x86_64")`, and the fork copy unmasked by hand. EXIT is
//! green there too: it pins what E2.7 keeps.
//!
//! Run: scripts/run-structure-tests.sh syscall_entry_order_structure

use std::fs;
use std::path::PathBuf;

fn source(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|_| panic!("read {}", path.display()))
}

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

/// Assembly with `;` comments blanked; offsets kept.
fn asm_code(src: &str) -> String {
    src.lines()
        .map(|line| match line.find(';') {
            Some(at) => format!("{}{}", &line[..at], " ".repeat(line.len() - at)),
            None => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The body of the first `fn name` in `code`, braces included.
fn fn_body<'a>(code: &'a str, name: &str) -> &'a str {
    let needle = format!("fn {name}");
    let mut from = 0;
    while let Some(off) = code[from..].find(&needle) {
        let at = from + off;
        from = at + needle.len();
        let next = code[from..].chars().next();
        if next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let open = at + code[at..].find('{').expect("fn body");
        let mut depth = 0usize;
        for (i, c) in code[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &code[open..open + i + 1];
                    }
                }
                _ => {}
            }
        }
    }
    panic!("no fn {name}");
}

fn offsets(text: &str, needle: &str) -> Vec<usize> {
    text.match_indices(needle).map(|(at, _)| at).collect()
}

fn first(text: &str, needle: &str) -> usize {
    text.find(needle).unwrap_or_else(|| panic!("`{needle}` not found"))
}

const INTERRUPT_ENABLES: &[&str] = &["interrupts::enable()", "arch_enable_interrupts()", "enable_and_hlt()"];

fn enables(text: &str) -> Vec<usize> {
    let mut all: Vec<usize> = INTERRUPT_ENABLES.iter().flat_map(|n| offsets(text, n)).collect();
    all.sort_unstable();
    all
}

/// The ENTRY rule over the text of `rust_syscall_handler`.
fn entry_order(handler: &str) -> Result<(), String> {
    let body = fn_body(handler, "rust_syscall_handler");
    let brake = first(body, "preempt_disable()");
    let refusal = first(body, "if !frame.is_from_userspace()");
    let custody = first(body, "KillCustody::enter_syscall()");
    let dispatch = first(body, "SyscallNumber::from_u64(");
    let found = enables(body);
    let [enable] = found.as_slice() else {
        return Err(format!("rust_syscall_handler enables interrupts {} times; it must do so once", found.len()));
    };
    if !(brake < refusal && refusal < custody) {
        return Err("the brake, then the Ring 0 refusal, then custody".into());
    }
    if !(custody < *enable && *enable < dispatch) {
        return Err("interrupts must be enabled after custody opens and before the dispatch".into());
    }
    Ok(())
}

#[test]
fn entry_enables_interrupts_after_custody_and_before_dispatch() {
    let handler = code_only(&source("kernel/src/syscall/handler.rs"));
    entry_order(&handler).unwrap();
}

#[test]
fn entry_order_rejects_an_enable_before_custody() {
    let handler = code_only(&source("kernel/src/syscall/handler.rs"));
    let mutant = handler.replacen(
        "if !frame.is_from_userspace()",
        "x86_64::instructions::interrupts::enable(); if !frame.is_from_userspace()",
        1,
    );
    assert!(entry_order(&mutant).is_err());
    let none = handler.replace("interrupts::enable()", "interrupts::are_enabled()");
    assert!(entry_order(&none).is_err());
}

/// The EXIT rule over `entry.asm`.
fn exit_masks(asm: &str) -> Result<(), String> {
    if asm.lines().any(|line| line.split_whitespace().next() == Some("sti")) {
        return Err("entry.asm must not unmask interrupts".into());
    }
    let call = first(asm, "call rust_syscall_handler");
    let after = &asm[call..];
    let resched = first(after, "cmp byte [gs:36], 0");
    let cli = after[..resched]
        .lines()
        .position(|line| line.split_whitespace().next() == Some("cli"))
        .ok_or("no cli between the handler's return and the reschedule check")?;
    let calls_before = after[..resched].lines().skip(1).take(cli).any(|l| l.trim_start().starts_with("call "));
    if calls_before {
        return Err("a call runs between the handler's return and the cli".into());
    }
    let entry = first(asm, "syscall_entry:");
    let save = first(asm, "syscall_save_registers:");
    if !asm[entry..save].lines().any(|line| line.split_whitespace().next() == Some("cli")) {
        return Err("the INT 0x80 entry must mask interrupts before it saves the frame".into());
    }
    Ok(())
}

#[test]
fn exit_masks_before_the_reschedule_check() {
    let asm = asm_code(&source("kernel/src/syscall/entry.asm"));
    exit_masks(&asm).unwrap();
}

#[test]
fn exit_rule_rejects_a_late_mask() {
    let asm = asm_code(&source("kernel/src/syscall/entry.asm"));
    let at = first(&asm, "call rust_syscall_handler");
    let tail = asm[at..].replacen("    cli\n", "    nop\n", 1);
    assert!(exit_masks(&format!("{}{}", &asm[..at], tail)).is_err());
}

#[test]
fn an_x86_syscall_baseline_has_interrupts_enabled() {
    let park = code_only(&source("kernel/src/task/park.rs"));
    let body = fn_body(&park, "enter_syscall");
    let store = first(body, "baseline_irqs_masked.store(");
    let argument = body[store..].split(',').next().unwrap();
    assert!(
        argument.trim_end().ends_with("store(false"),
        "park::enter_syscall must record an unmasked baseline on both architectures (design §4.3): {argument}"
    );
}

#[test]
fn the_fork_copy_does_not_unmask_by_hand() {
    let handlers = code_only(&source("kernel/src/syscall/handlers.rs"));
    let copy = first(&handlers, "fork.copy()");
    // The item that holds the copy: the last top-level `fn` before it.
    let start = handlers[..copy]
        .match_indices('\n')
        .map(|(at, _)| at + 1)
        .filter(|&at| {
            let line = &handlers[at..];
            line.starts_with("fn ") || line.starts_with("pub fn ") || line.starts_with("pub(crate) fn ")
        })
        .last()
        .unwrap();
    let signature = &handlers[start..];
    let after_fn = &signature[signature.find("fn ").unwrap() + 3..];
    let name = &after_fn[..after_fn.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap()];
    let body = fn_body(signature, name);
    assert!(
        enables(body).is_empty() && !body.contains("are_enabled()"),
        "{name}: the fork copy runs in a syscall, which already has interrupts enabled"
    );
}
