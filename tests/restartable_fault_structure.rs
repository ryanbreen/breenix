//! E2.9 (docs/plans/e2-sleepable-contexts.md §5.1, §5.2 and the E2.9
//! section): the exception paths can resume a fault that slept, and only the
//! return-to-user continuation writes signal frames.
//!
//! - The ARM64 synchronous-exception epilogue takes an EL1 return's SP from
//!   the exception frame, which lives on the thread's own stack, and reads
//!   the per-CPU `user_rsp_scratch` slot only for a return redirected to
//!   idle. An IRQ nested after a fault unmasks writes that slot, and a fault
//!   that slept may resume on another CPU, whose slot is not its own.
//! - The same epilogue restores the saved SPSR's DAIF on an EL1 return and
//!   clears DAIF.I and DAIF.F only on an EL0 return, so a user-copy fault
//!   taken in an interrupts-masked section returns masked.
//! - The interrupt- and exception-return paths on both architectures write
//!   no signal frame: they name none of the frame writers. The ARM64 IRQ
//!   return runs the continuation (`aarch64_user_work`) after `handle_irq`
//!   (its EOI) and before the switch decision; the x86 interrupt return hands
//!   owed work to the continuation (`user_work::redirect_x86`).
//!
//! Check-first: each test fails on the parent tree (86bad12bb) on the
//! property. Its epilogue loads SP from `[x16, #40]` on every EL1 return and
//! clears DAIF.I and DAIF.F with one `bic` for both ELs, and both
//! architectures' interrupt returns call `install_planned_frame`.
//!
//! Host-side only: a text read of the tree.
//! Run: `scripts/run-structure-tests.sh restartable_fault_structure`.

use std::fs;
use std::path::PathBuf;

fn repo_text(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|_| panic!("read {relative}"))
}

/// Rust source with comments, string and character literals blanked to
/// spaces, so a name in prose does not count.
fn rust_code(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                out[i] = b' ';
                i += 1;
            }
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            if i < bytes.len() {
                out[i] = b' ';
                out[i + 1] = b' ';
                i += 2;
            }
        } else if bytes[i] == b'"' {
            out[i] = b' ';
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' {
                    out[i] = b' ';
                    i += 1;
                }
                if i < bytes.len() && bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            if i < bytes.len() {
                out[i] = b' ';
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).expect("blanking keeps UTF-8 boundaries")
}

/// Assembly lines with `//` comments removed, trimmed, empty lines dropped.
fn asm_lines(source: &str) -> Vec<String> {
    source
        .lines()
        .map(|line| line.split("//").next().unwrap_or("").trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

/// The lines of `boot.S` from `bl <call>` in `handler`'s body to the first
/// `eret` after it.
fn epilogue(handler: &str, call: &str) -> Vec<String> {
    let lines = asm_lines(&repo_text("kernel/src/arch_impl/aarch64/boot.S"));
    let start = lines.iter().position(|l| l == &format!("{handler}:")).unwrap_or_else(|| panic!("no {handler}"));
    let call_at = start
        + lines[start..]
            .iter()
            .position(|l| l == &format!("bl {call}"))
            .unwrap_or_else(|| panic!("{handler} does not call {call}"));
    let end = call_at + lines[call_at..].iter().position(|l| l == "eret").expect("an eret");
    lines[call_at..=end].to_vec()
}

/// The lines of `boot.S`'s `handler` body, to its first `eret`.
fn handler_body(handler: &str) -> Vec<String> {
    let lines = asm_lines(&repo_text("kernel/src/arch_impl/aarch64/boot.S"));
    let start = lines.iter().position(|l| l == &format!("{handler}:")).unwrap_or_else(|| panic!("no {handler}"));
    let end = start + lines[start..].iter().position(|l| l == "eret").expect("an eret");
    lines[start..=end].to_vec()
}

/// Whether `line` loads from per-CPU offset 40 (`user_rsp_scratch`).
fn loads_scratch(line: &str) -> bool {
    line.starts_with("ldr ") && line.replace(' ', "").ends_with(",#40]")
}

/// The label block `line_at` sits in: the nearest label above it.
fn block_of(lines: &[String], line_at: usize) -> &str {
    lines[..line_at].iter().rev().find(|l| l.ends_with(':')).map(String::as_str).unwrap_or("")
}

#[test]
fn sync_entry_records_the_return_sp_in_the_frame() {
    let body = handler_body("sync_exception_handler");
    let call = body.iter().position(|l| l == "bl handle_sync_exception").expect("the Rust handler call");
    let entry = &body[..call];
    let stored = entry.windows(2).any(|pair| {
        pair[0].replace(' ', "") == "addx3,sp,#272" && pair[1].replace(' ', "") == "strx3,[sp,#264]"
    });
    assert!(stored, "sync entry does not store sp + 272 in the frame's slot at 264");
}

#[test]
fn sync_epilogue_el1_return_takes_sp_from_the_frame() {
    let lines = epilogue("sync_exception_handler", "handle_sync_exception");
    for (at, line) in lines.iter().enumerate() {
        if loads_scratch(line) {
            assert_eq!(
                block_of(&lines, at),
                ".Lsync_el1_idle_sp:",
                "the sync epilogue reads user_rsp_scratch outside the idle redirect: `{line}`"
            );
        }
    }
    let el1 = lines.iter().position(|l| l == "70:").expect("the EL1 return arm");
    assert_eq!(
        lines.get(el1 + 1).map(|l| l.replace(' ', "")),
        Some("ldrx16,[sp,#264]".to_string()),
        "the sync epilogue's EL1 return does not take SP from the frame"
    );
}

#[test]
fn sync_epilogue_clears_daif_only_on_an_el0_return() {
    let lines = epilogue("sync_exception_handler", "handle_sync_exception");
    let mut clears = 0;
    for (at, line) in lines.iter().enumerate() {
        let compact = line.replace(' ', "");
        if compact.starts_with("bic") && compact.ends_with("#0xC0") {
            clears += 1;
            assert_eq!(
                block_of(&lines, at),
                ".Lsync_el0_daif:",
                "the sync epilogue clears DAIF.I and DAIF.F outside the EL0 return: `{line}`"
            );
        }
    }
    assert_eq!(clears, 1, "one clear of DAIF.I and DAIF.F, for the EL0 return");
}

const FRAME_WRITERS: &[&str] =
    &["install_planned_frame(", "deliver_current_timer_signal_lockless(", "write_frame_bytes(", "apply_planned_frame("];

const RETURN_PATHS: &[&str] = &[
    "kernel/src/interrupts/context_switch.rs",
    "kernel/src/interrupts.rs",
    "kernel/src/arch_impl/aarch64/context_switch.rs",
    "kernel/src/arch_impl/aarch64/exception.rs",
];

#[test]
fn interrupt_and_exception_returns_write_no_frames() {
    let mut found = Vec::new();
    for file in RETURN_PATHS {
        let code = rust_code(&repo_text(file));
        for writer in FRAME_WRITERS {
            if code.contains(writer) {
                found.push(format!("{file} calls `{writer}`"));
            }
        }
    }
    assert!(found.is_empty(), "an interrupt or exception return writes a signal frame:\n{}", found.join("\n"));
}

#[test]
fn arm64_irq_return_runs_the_continuation_before_its_switch_decision() {
    let body = handler_body("irq_handler");
    let at = |name: &str| body.iter().position(|l| l == &format!("bl {name}"));
    let handled = at("handle_irq").expect("irq_handler calls handle_irq");
    let work = at("aarch64_user_work").expect("irq_handler does not call the continuation");
    let switch = at("check_need_resched_and_switch_arm64").expect("irq_handler makes its switch decision");
    assert!(handled < work && work < switch, "the continuation runs after handle_irq and before the switch decision");
}

#[test]
fn x86_interrupt_return_hands_owed_work_to_the_continuation() {
    let code = rust_code(&repo_text("kernel/src/interrupts/context_switch.rs"));
    assert!(
        code.contains("user_work::redirect_x86("),
        "the x86 interrupt return does not hand owed work to the continuation"
    );
}
