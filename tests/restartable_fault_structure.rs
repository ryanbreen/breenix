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
//!   no signal frame: they name no frame writer. The ARM64 IRQ
//!   return runs the continuation (`aarch64_user_work`) after `handle_irq`
//!   (its EOI) and before the switch decision; the x86 interrupt return hands
//!   owed work to the continuation (`user_work::redirect_x86`).
//!
//! Check-first: each test fails on the parent tree (86bad12bb) on the
//! property. Its epilogue loads SP from `[x16, #40]` on its EL1 return and
//! clears DAIF.I and DAIF.F with one `bic` for both ELs, and both
//! architectures' interrupt returns call `install_planned_frame`.
//!
//! The #3377 review's x86 return-path findings and the kill's interrupt are
//! checked at the end of this file, against the review seam.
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

// ------------------------------------------------- #3377 review answers
//
// Check-first against the review seam 20fc099c7: each test below fails there
// on its property.

/// The text from `open` (at the first occurrence of `start` in `code`) to
/// its matching `close`, inclusive; `code` has comments and strings blanked.
fn delimited<'a>(code: &'a str, start: &str, open: u8, close: u8) -> &'a str {
    let at = code.find(start).unwrap_or_else(|| panic!("no `{start}`"));
    let bytes = code.as_bytes();
    let first = at + code[at..].bytes().position(|b| b == open).unwrap_or_else(|| panic!("no body after `{start}`"));
    let mut depth = 0usize;
    for (offset, &b) in bytes[first..].iter().enumerate() {
        if b == open {
            depth += 1;
        } else if b == close {
            depth -= 1;
            if depth == 0 {
                return &code[first..=first + offset];
            }
        }
    }
    panic!("unbalanced body after `{start}`")
}

/// The braced body that follows `start`.
fn body<'a>(code: &'a str, start: &str) -> &'a str {
    delimited(code, start, b'{', b'}')
}

/// The x86 dispatch arm re-arms an interrupt for the continuation without
/// asking for a reschedule: one that also requests a switch lets two
/// signalled threads hand the CPU to each other forever, neither reaching
/// its continuation.
#[test]
fn x86_dispatch_rearm_requests_no_reschedule() {
    let switch = rust_code(&repo_text("kernel/src/interrupts/context_switch.rs"));
    let arm = body(&switch, "fn deliver_signals_on_user_return(");
    assert!(
        !arm.contains("retry_after_interrupts_x86("),
        "the dispatch arm re-arms with `retry_after_interrupts_x86`, which requests a reschedule"
    );
    assert!(arm.contains("arm_user_work_x86("), "the dispatch arm does not re-arm the continuation's interrupt");
    let scheduler = rust_code(&repo_text("kernel/src/task/scheduler.rs"));
    let rearm = body(&scheduler, "pub fn arm_user_work_x86(");
    for request in ["RESCHED_REQUESTED", "set_resched_wanted"] {
        assert!(!rearm.contains(request), "`arm_user_work_x86` requests a reschedule (`{request}`)");
    }
    assert!(rearm.contains("RETRY_VECTOR"), "`arm_user_work_x86` sends no self-interrupt");
}

/// A killed user-mode fault arms its interrupt only once the fault's regime
/// has masked interrupts again, so the interrupt is taken from user mode,
/// where its return runs the continuation, not in kernel mode on the way out.
#[test]
fn a_killed_fault_arms_its_interrupt_after_remasking() {
    let code = rust_code(&repo_text("kernel/src/memory/fault.rs"));
    let release = body(&code, "impl Drop for Regime");
    const ARMS: &[&str] = &["send_sgi(", "arm_user_work_x86(", "retry_after_interrupts_x86("];
    let outside = code.replacen(release, "", 1);
    for arm in ARMS {
        assert!(!outside.contains(arm), "fault.rs arms `{arm}` outside the regime's release");
    }
    let masked = release.find("arch_disable_interrupts()").expect("the release masks interrupts");
    let armed = ARMS.iter().filter_map(|arm| release.find(arm)).min().expect("the release arms the kill's interrupt");
    assert!(masked < armed, "the release arms the kill's interrupt before it masks interrupts");
}

/// x86 writes the signal frame's xstate bytes with interrupts enabled: the
/// image is taken under `export_signal`'s mask and copied out after it.
/// Since #3383 the delivery hands its user-stack copy to `export_signal` as
/// the writer, so the rule is checked where the writer runs: `export_signal`
/// masks interrupts only around the export and calls the writer after that
/// section, the writer the delivery passes does not mask interrupts, and the
/// delivery.rs functions on the path to the export call contain no masking
/// call (`xstate_delivery_check`).
#[test]
fn x86_xstate_is_written_outside_the_masked_export() {
    let fpu = rust_code(&repo_text("kernel/src/arch_impl/x86_64/fpu.rs"));
    let export = body(&fpu, "pub fn export_signal<");
    let masked = delimited(export, "arch_without_interrupts(", b'(', b')');
    assert!(!masked.contains("write("), "the xstate image is written to the user stack inside `export_signal`");
    let after = &export[export.find(masked).expect("the masked section is in the body") + masked.len()..];
    assert!(after.contains("write("), "`export_signal` does not call its writer after the masked section");
    assert_eq!(export.matches("without_interrupts").count(), 1, "`export_signal` masks interrupts outside its one section");
    for mask in ["disable_interrupts", "interrupts::disable"] {
        assert!(!export.contains(mask), "`export_signal` masks interrupts (`{mask}`) outside its one section");
    }
    if let Err(error) = xstate_delivery_check(&repo_text("kernel/src/signal/delivery.rs")) {
        panic!("{error}");
    }
}

/// Each `fn NAME` in blanked code with the byte span of its braced body.
fn function_spans(code: &str) -> Vec<(String, usize, usize)> {
    let bytes = code.as_bytes();
    let ident = |b: u8| b == b'_' || b.is_ascii_alphanumeric();
    let mut spans = Vec::new();
    for (at, _) in code.match_indices("fn ") {
        if at > 0 && ident(bytes[at - 1]) {
            continue;
        }
        let name_start = at + 3;
        let name_end = name_start + code[name_start..].bytes().take_while(|b| ident(*b)).count();
        if name_end == name_start {
            continue;
        }
        let Some(open) = code[name_end..].find(|c| c == '{' || c == ';').map(|o| name_end + o) else { continue };
        if bytes[open] != b'{' {
            continue;
        }
        let mut depth = 0usize;
        for (offset, &b) in bytes[open..].iter().enumerate() {
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
                if depth == 0 {
                    spans.push((code[name_start..name_end].to_string(), open, open + offset));
                    break;
                }
            }
        }
    }
    spans
}

/// The delivery half of `x86_xstate_is_written_outside_the_masked_export`,
/// over `signal/delivery.rs` source text. `export_signal` restores the
/// interrupt state it found before calling its writer, so the writer runs
/// unmasked only when its caller is unmasked: the function holding the
/// export call, and each delivery.rs function that reaches it through
/// delivery.rs calls, contains no masking call (review of #3531).
fn xstate_delivery_check(source: &str) -> Result<(), String> {
    const MASKS: &[&str] = &["without_interrupts", "disable_interrupts", "interrupts::disable", "mask_irq", "asm!"];
    let code = rust_code(source);
    let call = delimited(&code, "fpu::export_signal(", b'(', b')');
    if !call.contains(".write(") {
        return Err("the delivery no longer writes the xstate image through `export_signal`'s writer".into());
    }
    for mask in MASKS {
        if call.contains(mask) {
            return Err(format!("the xstate writer masks interrupts (`{mask}`)"));
        }
    }
    let at = code.find("fpu::export_signal(").expect("the export call");
    let spans = function_spans(&code);
    let enclosing = (0..spans.len())
        .filter(|&i| spans[i].1 < at && at < spans[i].2)
        .min_by_key(|&i| spans[i].2 - spans[i].1)
        .ok_or("the export call is in no function")?;
    // The enclosing function, then each function calling one already found.
    let mut chain = vec![enclosing];
    let mut next = 0;
    while next < chain.len() {
        let callee = format!("{}(", spans[chain[next]].0);
        next += 1;
        for (i, (_, open, close)) in spans.iter().enumerate() {
            let body = &code[*open..=*close];
            let calls = body.match_indices(&callee).any(|(offset, _)| {
                offset == 0 || !(body.as_bytes()[offset - 1] == b'_' || body.as_bytes()[offset - 1].is_ascii_alphanumeric())
            });
            if calls && !chain.contains(&i) {
                chain.push(i);
            }
        }
    }
    // Follow-up review of #3531: names delivery.rs gives a masking function
    // mask too. An import's local name (alias, group or plain) of a masking
    // function, a `<local>::disable`/`<local>::without_interrupts` through an
    // imported `interrupts` module, and, to a fixed point, a delivery.rs
    // function whose body masks.
    let mut names: Vec<String> = Vec::new();
    for (path, local) in use_imports(&code) {
        let last = path.last().map(String::as_str).unwrap_or("");
        let parent = path.len().checked_sub(2).map(|i| path[i].as_str()).unwrap_or("");
        let masking_fn = MASKS.iter().any(|mask| last.contains(mask.trim_end_matches('!')))
            || (last == "disable" && parent == "interrupts");
        if masking_fn && local != "_" {
            names.push(local.clone());
        }
        if last == "interrupts" && local != "_" {
            names.push(format!("{local}::disable"));
            names.push(format!("{local}::without_interrupts"));
        }
        if last == "*" && parent == "interrupts" {
            names.push("disable".into());
        }
    }
    let masks_in = |body: &str, names: &[String]| -> Option<String> {
        MASKS.iter().find(|mask| body.contains(*mask)).map(|mask| mask.to_string())
            .or_else(|| names.iter().find(|name| has_word(body, name)).cloned())
    };
    loop {
        let before = names.len();
        for (name, open, close) in &spans {
            if !names.contains(name) && masks_in(&code[*open..=*close], &names).is_some() {
                names.push(name.clone());
            }
        }
        if names.len() == before {
            break;
        }
    }
    for &i in &chain {
        let (name, open, close) = &spans[i];
        if let Some(mask) = masks_in(&code[*open..=*close], &names) {
            return Err(format!("`{name}`, on the xstate export's delivery path, masks interrupts (`{mask}`)"));
        }
    }
    Ok(())
}

/// Whether `name` (a path such as `irq::disable` allowed) occurs in `code`
/// with no identifier character on either side.
fn has_word(code: &str, name: &str) -> bool {
    let bytes = code.as_bytes();
    let ident = |b: u8| b == b'_' || b.is_ascii_alphanumeric();
    code.match_indices(name).any(|(at, _)| {
        (at == 0 || !ident(bytes[at - 1])) && bytes.get(at + name.len()).map_or(true, |b| !ident(*b))
    })
}

/// Each name a `use` declaration in blanked code brings into scope, as
/// (full path, local name): `use a::{b as c, d::*}` gives
/// (`a::b`, `c`) and (`a::d::*`, `*`).
fn use_imports(code: &str) -> Vec<(Vec<String>, String)> {
    fn tokens(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let chars: Vec<char> = text.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            if c == '_' || c.is_ascii_alphanumeric() {
                let start = i;
                while i < chars.len() && (chars[i] == '_' || chars[i].is_ascii_alphanumeric()) {
                    i += 1;
                }
                out.push(chars[start..i].iter().collect());
                continue;
            }
            if c == ':' && chars.get(i + 1) == Some(&':') {
                out.push("::".into());
                i += 2;
                continue;
            }
            if "{},*".contains(c) {
                out.push(c.to_string());
            }
            i += 1;
        }
        out
    }
    fn tree(tokens: &[String], pos: &mut usize, prefix: &[String], out: &mut Vec<(Vec<String>, String)>) {
        let mut path = prefix.to_vec();
        while *pos < tokens.len() {
            match tokens[*pos].as_str() {
                "{" => {
                    *pos += 1;
                    while *pos < tokens.len() && tokens[*pos] != "}" {
                        tree(tokens, pos, &path, out);
                        if tokens.get(*pos).map(String::as_str) == Some(",") {
                            *pos += 1;
                        }
                    }
                    *pos += 1;
                    return;
                }
                "*" => {
                    path.push("*".into());
                    *pos += 1;
                    out.push((path, "*".into()));
                    return;
                }
                "::" => *pos += 1,
                "," | "}" => break,
                segment => {
                    path.push(segment.to_string());
                    *pos += 1;
                    if tokens.get(*pos).map(String::as_str) == Some("as") {
                        let local = tokens.get(*pos + 1).cloned().unwrap_or_default();
                        *pos += 2;
                        out.push((path, local));
                        return;
                    }
                }
            }
        }
        if let Some(local) = path.last().cloned() {
            if path.len() > prefix.len() {
                out.push((path, local));
            }
        }
    }
    let bytes = code.as_bytes();
    let mut out = Vec::new();
    for (at, _) in code.match_indices("use ") {
        if at > 0 && (bytes[at - 1] == b'_' || bytes[at - 1].is_ascii_alphanumeric()) {
            continue;
        }
        let Some(end) = code[at..].find(';') else { continue };
        let toks = tokens(&code[at + 4..at + end]);
        let mut pos = 0;
        tree(&toks, &mut pos, &[], &mut out);
    }
    out
}

/// Review of #3531: a mask around the whole `export_signal` call leaves its
/// writer running masked, since `export_signal` restores the state it found.
#[test]
fn x86_xstate_delivery_masked_around_the_export_is_rejected() {
    let source = repo_text("kernel/src/signal/delivery.rs");
    let call = "fpu::export_signal(thread_id, |image| target.write(fp_addr, image))";
    assert_eq!(source.matches(call).count(), 1, "the export call in delivery.rs");
    let wrapped = source.replacen(call, &format!("crate::arch_without_interrupts(|| {call})"), 1);
    let error = xstate_delivery_check(&wrapped).expect_err("a mask around the export call passed");
    assert!(error.contains("`install_user_handler_x86_64`"), "unexpected message: {error}");
    // The same mask one call up, around the planned-frame install.
    let install = "install_user_handler_x86_64(\n        &mut PlanTarget { plan },";
    assert_eq!(source.matches(install).count(), 1, "the planned-frame install in delivery.rs");
    let caller = source.replacen(install, &format!("unsafe {{ crate::arch_disable_interrupts() }};\n    {install}"), 1);
    let error = xstate_delivery_check(&caller).expect_err("a mask in a delivery caller passed");
    assert!(error.contains("`install_planned_frame`"), "unexpected message: {error}");
}

/// Follow-up review of #3531: the same wrap through a name delivery.rs gives
/// a masking function (an import alias, a group import, a module alias, a
/// local wrapper function).
#[test]
fn x86_xstate_delivery_masked_through_an_alias_is_rejected() {
    let source = repo_text("kernel/src/signal/delivery.rs");
    let call = "fpu::export_signal(thread_id, |image| target.write(fp_addr, image))";
    let anchor = "use crate::memory::anon_map::PrepareWriteError;\n";
    assert_eq!(source.matches(call).count(), 1, "the export call in delivery.rs");
    assert_eq!(source.matches(anchor).count(), 1, "the import anchor in delivery.rs");
    for (import, callee) in [
        ("use crate::arch_without_interrupts as with_irqs_off;", "with_irqs_off"),
        ("use crate::{arch_without_interrupts as with_irqs_off, memory};", "with_irqs_off"),
        ("use x86_64::instructions::{interrupts as irq, port};", "irq::without_interrupts"),
        ("use x86_64::instructions::interrupts::without_interrupts;", "without_interrupts"),
        ("fn with_irqs_off<R>(f: impl FnOnce() -> R) -> R { crate::arch_without_interrupts(f) }", "with_irqs_off"),
    ] {
        let mutated = source
            .replacen(anchor, &format!("{anchor}{import}\n"), 1)
            .replacen(call, &format!("{callee}(|| {call})"), 1);
        let error = xstate_delivery_check(&mutated)
            .expect_err(&format!("a mask through `{import}` passed"));
        assert!(error.contains("`install_user_handler_x86_64`"), "`{import}`: unexpected message: {error}");
    }
}

/// The x86 continuation's own return to Ring 3 resumes user time, as the
/// interrupt return it replaces does (`ReturnUserTime`).
#[test]
fn x86_continuation_resumes_user_time_before_its_iretq() {
    let code = rust_code(&repo_text("kernel/src/signal/user_work.rs"));
    let continuation = body(&code, "fn x86_user_work_continue(");
    let masked = continuation.rfind("arch_disable_interrupts()").expect("the continuation masks interrupts");
    let resumed = continuation.find("resume_user_time()").expect("the continuation does not resume user time");
    let exit = continuation.find("x86_user_work_exit(").expect("the continuation returns to Ring 3");
    assert!(masked < resumed && resumed < exit, "user time resumes after the mask and before the IRETQ");
}

// The #3377 review's Major on the M7 and M8 probes
// (arch_impl/aarch64/user_space_probe.rs): each creates a process, so its
// root, tables and kernel stack come from the frame allocator, and its row
// is retired by a receipt on the deferred-reclaim queue. The parallel cohort's
// fork/exit pairing test scores both exactly over its window
// (`allocator_used_after == allocator_used_before`, one retired root per
// child), so a probe in that cohort can move its figures.
//
// Check-first against 5f64c27c4: the probes are PostScheduler tests and
// `finish_probe` returns once the receipt is queued.

/// The `stage:` of the registry entry named `name`.
fn registry_stage(registry: &str, name: &str) -> String {
    let quoted = format!("name: \"{name}\"");
    let at = registry.find(&quoted).unwrap_or_else(|| panic!("no registry entry `{name}`"));
    let entry = &registry[at..at + registry[at..].find('}').expect("entry closes")];
    let stage = entry.find("stage:").unwrap_or_else(|| panic!("`{name}` names no stage"));
    entry[stage + "stage:".len()..].split(',').next().unwrap_or("").trim().to_string()
}

/// The two user-space probes run alone, before the parallel cohort, and
/// each leaves the machine as it found it: `finish_probe` waits until the
/// probe's receipt has left both reclaim queues.
#[test]
fn user_space_probes_run_alone_and_retire_before_returning() {
    let registry = repo_text("kernel/src/test_framework/registry.rs");
    for name in ["nofault_copy_that_would_wait_takes_its_fixup", "caught_signal_frame_fault_parks_and_completes_once"]
    {
        assert_eq!(
            registry_stage(&registry, name),
            "TestStage::SerialBoot",
            "`{name}` runs in the parallel cohort, beside exact frame and reclaim accounting"
        );
    }
    let code = rust_code(&repo_text("kernel/src/arch_impl/aarch64/user_space_probe.rs"));
    let finish = body(&code, "fn finish_probe(");
    let queued = finish.find("retire_through_exit_path(").expect("`finish_probe` retires the probe's row");
    let retired = finish.rfind("boot_reclaim_locations(").expect("`finish_probe` never waits for the receipt to retire");
    assert!(queued < retired, "`finish_probe` checks the reclaim queues before it queues the receipt");
}
