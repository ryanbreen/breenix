//! S1 fix 3 (docs/plans/phase3-gap-plan-20261201.md section 23.7(1), ruling
//! DEV-225(2)): ARM64 preemption-count updates and reads run as restartable
//! windows that the IRQ path rewinds, with no DAIF write.
//!
//! - The 12 ARM64 count updaters in `UPDATERS` (`preemption_hold`,
//!   `preemption_release`, `bh_*`, `irq_*`, `softirq_*`, `nmi_*`,
//!   `*_preempt_active`) and the count read reach no DAIF write in
//!   `arch_impl/aarch64/percpu.rs`, and they reach the out-of-line routines
//!   `breenix_preempt_update` and `breenix_preempt_read`.
//! - Each routine's window, from its first instruction to its commit
//!   instruction, holds exactly the instructions section 23.4 models: no store
//!   before the commit, and the commit is the `stlr` (update) or the `ldr`
//!   (read). The kernel test `task/preempt_window_oracle.rs` synthesises the
//!   register state at each boundary from this same list.
//! - `handle_irq`'s first statement rewinds the frame, its frame parameter is
//!   `*mut`, and IRQ and FIQ from EL1 both reach it through `irq_handler`
//!   before any other call there, so before the switch decision.
//!
//! Check-first: each test fails on origin/main d0a094eb0, whose
//! `update_preempt_count` brackets each of the 12 updaters' writes with
//! `msr daifset, #3` and `msr daif`, which has no update routine, and whose `handle_irq` takes
//! `*const` and starts with the profile scope.
//!
//! - DEV-278: `current_thread_ptr` reads the current-thread pointer through
//!   `breenix_current_thread_read`, a window of the same shape that the
//!   rewind names. It fails on f621be370, whose `current_thread_ptr` loads
//!   the pointer after a separate `mrs` of `TPIDR_EL1` with no window.
//!
//! Host-side only: a text read of the tree.
//! Run: `scripts/run-structure-tests.sh arm64_preempt_update_structure`.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

const PERCPU: &str = "kernel/src/arch_impl/aarch64/percpu.rs";
const EXCEPTION: &str = "kernel/src/arch_impl/aarch64/exception.rs";
const BOOT_S: &str = "kernel/src/arch_impl/aarch64/boot.S";
const CONSTANTS: &str = "kernel/src/arch_impl/aarch64/constants.rs";

/// The count-update entry points of the ARM64 HAL.
const UPDATERS: &[&str] = &[
    "preemption_hold",
    "preemption_release",
    "deferred_hold",
    "deferred_release",
    "device_irq_begin",
    "device_irq_end",
    "deferred_begin",
    "deferred_end",
    "nmi_begin",
    "nmi_end",
    "set_return_guard",
    "clear_return_guard",
];

/// `breenix_preempt_update`'s window before its commit (section 23.4).
const UPDATE_WINDOW: &[&str] = &[
    "mrs x9, tpidr_el1",
    "cbz x9, 1f",
    "add x9, x9, #32",
    "ldr w10, [x9]",
    "and w11, w10, w1",
    "add w11, w11, w0",
];
const UPDATE_COMMIT: &str = "stlr w11, [x9]";
/// What follows the commit: the old value is returned.
const UPDATE_TAIL: &[&str] = &["mov w0, w10", "ret"];

/// `breenix_preempt_read`'s window before its commit.
const READ_WINDOW: &[&str] = &["mrs x9, tpidr_el1", "cbz x9, 1f"];
const READ_COMMIT: &str = "ldr w0, [x9, #32]";

fn repo_text(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|_| panic!("read {relative}"))
}

/// Rust source with `//` and `/* */` comments blanked to spaces. String
/// literals stay, because the instructions under test are `asm!` strings.
fn strip_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        if in_string {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_string = false;
            }
            i += 1;
        } else if bytes[i] == b'"' {
            in_string = true;
            i += 1;
        } else if bytes[i] == b'\'' && bytes.get(i + 2) == Some(&b'\'') {
            i += 3;
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                out[i] = b' ';
                i += 1;
            }
        } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                }
                i += 1;
            }
            out[i] = b' ';
            out[i + 1] = b' ';
            i += 2;
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).expect("blanking keeps UTF-8")
}

/// Index just past the brace that closes the one at `open`, skipping string
/// literals.
fn close_brace(code: &str, open: usize) -> usize {
    let bytes = code.as_bytes();
    assert_eq!(bytes[open], b'{');
    let mut depth = 0usize;
    let mut i = open;
    let mut in_string = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_string {
            if c == b'\\' {
                i += 2;
                continue;
            }
            if c == b'"' {
                in_string = false;
            }
        } else if c == b'"' {
            in_string = true;
        } else if c == b'{' {
            depth += 1;
        } else if c == b'}' {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        }
        i += 1;
    }
    panic!("unbalanced braces from byte {open}");
}

fn ident_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// The `fn name` definitions in `code`: (signature, body including braces).
fn functions<'a>(code: &'a str, name: &str) -> Vec<(&'a str, &'a str)> {
    let needle = format!("fn {name}");
    let bytes = code.as_bytes();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(rel) = code[from..].find(&needle) {
        let at = from + rel;
        from = at + needle.len();
        let before_ok = at == 0 || !ident_byte(bytes[at - 1]);
        let after = bytes.get(at + needle.len()).copied().unwrap_or(b' ');
        if !before_ok || ident_byte(after) {
            continue;
        }
        let Some(open_rel) = code[at..].find('{') else { continue };
        let semi = code[at..].find(';').unwrap_or(usize::MAX);
        if semi < open_rel {
            continue; // a declaration, such as an extern or trait item
        }
        let open = at + open_rel;
        let close = close_brace(code, open);
        found.push((&code[at..open], &code[open..close]));
    }
    found
}

/// Identifiers followed by `(` in `body`: the calls it makes.
fn called_names(body: &str) -> BTreeSet<String> {
    let bytes = body.as_bytes();
    let mut names = BTreeSet::new();
    let mut i = 0;
    while i < bytes.len() {
        if ident_byte(bytes[i]) && (i == 0 || !ident_byte(bytes[i - 1])) {
            let start = i;
            while i < bytes.len() && ident_byte(bytes[i]) {
                i += 1;
            }
            let mut j = i;
            while j < bytes.len() && bytes[j] == b' ' {
                j += 1;
            }
            if bytes.get(j) == Some(&b'(') {
                names.insert(body[start..i].to_string());
            }
        } else {
            i += 1;
        }
    }
    names
}

/// The bodies of `roots` and of the functions in the same file they reach.
fn reached_bodies<'a>(code: &'a str, roots: &[&str]) -> Vec<(String, &'a str)> {
    let mut seen = BTreeSet::new();
    let mut queue: Vec<String> = roots.iter().map(|name| name.to_string()).collect();
    let mut bodies = Vec::new();
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        for (_, body) in functions(code, &name) {
            for callee in called_names(body) {
                if !seen.contains(&callee) {
                    queue.push(callee);
                }
            }
            bodies.push((name.clone(), body));
        }
    }
    bodies
}

/// The string literals between `from` and `to` in `code`, in order, split
/// into lines, with assembler comments removed and whitespace collapsed.
fn asm_lines(code: &str, from: usize, to: usize) -> Vec<String> {
    let bytes = code.as_bytes();
    let mut lines = Vec::new();
    let mut i = from;
    while i < to {
        if bytes[i] == b'"' {
            let start = i + 1;
            i += 1;
            while i < to && bytes[i] != b'"' {
                if bytes[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            let literal = &code[start..i.min(to)];
            for line in literal.split("\\n") {
                let line = line.split("//").next().unwrap_or("");
                let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
                if !line.is_empty() {
                    lines.push(line);
                }
            }
        }
        i += 1;
    }
    lines
}

/// The instructions of routine `name` from its label through `name_commit:`
/// exclusive, the commit instruction, and the instructions after it up to
/// the next label or directive.
fn routine(code: &str, name: &str) -> Result<(Vec<String>, String, Vec<String>), String> {
    let label = format!("\"{name}:\"");
    let commit_label = format!("\"{name}_commit:\"");
    let start = code
        .find(&label)
        .ok_or_else(|| format!("{PERCPU} defines no `{name}:` label in a global_asm! string"))?;
    let commit = code
        .find(&commit_label)
        .ok_or_else(|| format!("{PERCPU} defines no `{name}_commit:` label"))?;
    if commit < start {
        return Err(format!("`{name}_commit:` precedes `{name}:`"));
    }
    let window = asm_lines(code, start + label.len(), commit);
    let after_start = commit + commit_label.len();
    let end = code[after_start..]
        .find(".size")
        .map(|rel| after_start + rel)
        .ok_or_else(|| format!("`{name}` has no .size directive after its commit"))?;
    let mut after = asm_lines(code, after_start, end);
    if after.is_empty() {
        return Err(format!("`{name}` has no commit instruction"));
    }
    let commit_insn = after.remove(0);
    let tail = after
        .into_iter()
        .take_while(|line| !line.ends_with(':') && !line.starts_with('.') && !line.starts_with("1:"))
        .collect();
    Ok((window, commit_insn, tail))
}

fn update_path_violations(percpu: &str) -> Vec<String> {
    let code = strip_comments(percpu);
    let mut problems = Vec::new();
    for updater in UPDATERS {
        if functions(&code, updater).is_empty() {
            problems.push(format!("{PERCPU} defines no `fn {updater}`"));
            continue;
        }
        let reached = reached_bodies(&code, &[updater]);
        for (name, body) in &reached {
            if body.contains("daif") {
                problems.push(format!("`{updater}` reaches `{name}`, which writes DAIF"));
            }
        }
        if !reached.iter().any(|(_, body)| body.contains("bl breenix_preempt_update")) {
            problems.push(format!("`{updater}` does not call `breenix_preempt_update`"));
        }
    }
    let reads = reached_bodies(&code, &["context_count"]);
    for (name, body) in &reads {
        if body.contains("daif") {
            problems.push(format!("`context_count` reaches `{name}`, which writes DAIF"));
        }
    }
    if !reads.iter().any(|(_, body)| body.contains("bl breenix_preempt_read")) {
        problems.push("`context_count` does not call `breenix_preempt_read`".to_string());
    }
    problems
}

fn window_violations(percpu: &str, constants: &str) -> Vec<String> {
    let code = strip_comments(percpu);
    let mut problems = Vec::new();
    let expect = |name: &str, window: &[&str], commit: &str, tail: Option<&[&str]>, problems: &mut Vec<String>| {
        match routine(&code, name) {
            Err(err) => problems.push(err),
            Ok((got_window, got_commit, got_tail)) => {
                if got_window != window {
                    problems.push(format!("`{name}`'s window is {got_window:?}, not {window:?}"));
                }
                if got_commit != commit {
                    problems.push(format!("`{name}` commits with `{got_commit}`, not `{commit}`"));
                }
                if let Some(tail) = tail {
                    if got_tail != tail {
                        problems.push(format!("`{name}` continues with {got_tail:?}, not {tail:?}"));
                    }
                }
            }
        }
    };
    expect("breenix_preempt_update", UPDATE_WINDOW, UPDATE_COMMIT, Some(UPDATE_TAIL), &mut problems);
    expect("breenix_preempt_read", READ_WINDOW, READ_COMMIT, None, &mut problems);
    let offset = "pub const PERCPU_CONTEXT_COUNT_OFFSET: usize = 32;";
    if !constants.contains(offset) {
        problems.push(format!("{CONSTANTS} no longer says `{offset}`; the windows hard-code #32"));
    }
    problems
}

fn rewind_violations(exception: &str, percpu: &str, boot: &str) -> Vec<String> {
    let code = strip_comments(exception);
    let mut problems = Vec::new();
    match functions(&code, "handle_irq").as_slice() {
        [(signature, body)] => {
            if !signature.contains("*mut Aarch64ExceptionFrame") {
                problems.push(format!("handle_irq's frame parameter is not `*mut`: `{}`", signature.trim()));
            }
            let first = body[1..].trim_start();
            let statement = &first[..first.find(';').unwrap_or(first.len())];
            if statement.starts_with("#[") || !statement.contains("rewind_preempt_window(frame)") {
                problems.push(format!(
                    "handle_irq's first statement is `{}`, not the preempt-window rewind",
                    statement.split_whitespace().collect::<Vec<_>>().join(" ")
                ));
            }
        }
        other => problems.push(format!("{EXCEPTION} defines {} `fn handle_irq`, not one", other.len())),
    }

    let percpu_code = strip_comments(percpu);
    match functions(&percpu_code, "rewind_preempt_window").as_slice() {
        [(_, body)] => {
            for needed in ["restart_point", "spsr", "elr"] {
                if !body.contains(needed) {
                    problems.push(format!("rewind_preempt_window does not use `{needed}`"));
                }
            }
            let windows = reached_bodies(&percpu_code, &["rewind_preempt_window"]);
            for symbol in [
                "breenix_preempt_read",
                "breenix_preempt_read_commit",
                "breenix_preempt_update",
                "breenix_preempt_update_commit",
            ] {
                let named = windows.iter().any(|(_, body)| {
                    body.match_indices(symbol).any(|(at, _)| {
                        !body.as_bytes().get(at + symbol.len()).copied().is_some_and(ident_byte)
                    })
                });
                if !named {
                    problems.push(format!("the rewind's windows do not name `{symbol}`"));
                }
            }
        }
        other => problems.push(format!("{PERCPU} defines {} `fn rewind_preempt_window`, not one", other.len())),
    }

    for vector in ["curr_el_spx_irq:", "curr_el_spx_fiq:"] {
        let Some(at) = boot.find(vector) else {
            problems.push(format!("{BOOT_S} has no `{vector}`"));
            continue;
        };
        let next = boot[at + vector.len()..]
            .lines()
            .map(|line| line.split("//").next().unwrap_or("").trim())
            .find(|line| !line.is_empty())
            .unwrap_or("");
        if next != "b irq_handler" {
            problems.push(format!("`{vector}` branches with `{next}`, not to irq_handler"));
        }
    }
    match boot.find("\nirq_handler:") {
        None => problems.push(format!("{BOOT_S} has no irq_handler")),
        Some(at) => {
            let first_call = boot[at..]
                .lines()
                .map(|line| line.split("//").next().unwrap_or("").trim())
                .find(|line| line.starts_with("bl ") || line.starts_with("blr "));
            if first_call != Some("bl handle_irq") {
                problems.push(format!("irq_handler's first call is {first_call:?}, not `bl handle_irq`"));
            }
        }
    }
    problems
}

/// `breenix_current_thread_read`'s window before its commit.
const THREAD_READ_WINDOW: &[&str] = &["mrs x9, tpidr_el1", "cbz x9, 1f"];
const THREAD_READ_COMMIT: &str = "ldr x0, [x9, #8]";

/// DEV-278: the current-thread pointer is read through its own rewound
/// window, as the count is. `current_thread_ptr` reaches the routine and no
/// DAIF write, the window holds the modeled instructions, and the rewind
/// names the routine and its commit.
fn current_thread_read_violations(percpu: &str, constants: &str) -> Vec<String> {
    let code = strip_comments(percpu);
    let mut problems = Vec::new();
    let reads = reached_bodies(&code, &["current_thread_ptr"]);
    if reads.is_empty() {
        problems.push(format!("{PERCPU} defines no `fn current_thread_ptr`"));
    }
    for (name, body) in &reads {
        if body.contains("daif") {
            problems.push(format!("`current_thread_ptr` reaches `{name}`, which writes DAIF"));
        }
    }
    if !reads.iter().any(|(_, body)| body.contains("bl breenix_current_thread_read")) {
        problems.push("`current_thread_ptr` does not call `breenix_current_thread_read`".to_string());
    }
    match routine(&code, "breenix_current_thread_read") {
        Err(err) => problems.push(err),
        Ok((window, commit, _)) => {
            if window != THREAD_READ_WINDOW {
                problems.push(format!(
                    "`breenix_current_thread_read`'s window is {window:?}, not {THREAD_READ_WINDOW:?}"
                ));
            }
            if commit != THREAD_READ_COMMIT {
                problems.push(format!(
                    "`breenix_current_thread_read` commits with `{commit}`, not `{THREAD_READ_COMMIT}`"
                ));
            }
        }
    }
    let windows = reached_bodies(&code, &["rewind_preempt_window"]);
    for symbol in ["breenix_current_thread_read", "breenix_current_thread_read_commit"] {
        let named = windows.iter().any(|(_, body)| {
            body.match_indices(symbol)
                .any(|(at, _)| !body.as_bytes().get(at + symbol.len()).copied().is_some_and(ident_byte))
        });
        if !named {
            problems.push(format!("the rewind's windows do not name `{symbol}`"));
        }
    }
    let offset = "pub const PERCPU_CURRENT_THREAD_OFFSET: usize = 8;";
    if !constants.contains(offset) {
        problems.push(format!("{CONSTANTS} no longer says `{offset}`; the window hard-codes #8"));
    }
    problems
}

fn report(problems: Vec<String>) {
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn count_updates_and_reads_reach_no_daif_write() {
    report(update_path_violations(&repo_text(PERCPU)));
}

#[test]
fn windows_hold_exactly_the_modeled_instructions() {
    report(window_violations(&repo_text(PERCPU), &repo_text(CONSTANTS)));
}

#[test]
fn handle_irq_rewinds_before_anything_else() {
    report(rewind_violations(&repo_text(EXCEPTION), &repo_text(PERCPU), &repo_text(BOOT_S)));
}

#[test]
fn the_current_thread_read_is_a_rewound_window() {
    report(current_thread_read_violations(&repo_text(PERCPU), &repo_text(CONSTANTS)));
}

// The checks above against fixtures, so each can fail.

const MASKED_FIXTURE: &str = r#"
fn update_preempt_count(f: impl FnOnce(u32) -> u32) {
    unsafe { core::arch::asm!("mrs {}, daif", "msr daifset, #3", out(reg) daif); }
}
fn preemption_hold() { update_preempt_count(|c| c + 1); }
"#;

#[test]
fn a_masked_updater_is_refused() {
    let problems = update_path_violations(MASKED_FIXTURE);
    assert!(problems.iter().any(|p| p.contains("`preemption_hold` reaches `update_preempt_count`, which writes DAIF")));
    assert!(problems.iter().any(|p| p.contains("`preemption_hold` does not call `breenix_preempt_update`")));
}

const WINDOW_FIXTURE: &str = r#"
core::arch::global_asm!(
    "breenix_preempt_update:",
    "    mrs x9, tpidr_el1",
    "    cbz x9, 1f",
    "    add x9, x9, #32",
    "    ldr w10, [x9]",
    "    str w10, [x9]",
    "    and w11, w10, w1",
    "    add w11, w11, w0",
    "breenix_preempt_update_commit:",
    "    stlr w11, [x9]",
    "    mov w0, w10",
    "    ret",
    ".size breenix_preempt_update, . - breenix_preempt_update",
    "breenix_preempt_read:",
    "    mrs x9, tpidr_el1",
    "    cbz x9, 1f",
    "breenix_preempt_read_commit:",
    "    ldr w0, [x9, #32]",
    "    ret",
    ".size breenix_preempt_read, . - breenix_preempt_read",
);
"#;

#[test]
fn a_store_inside_the_window_is_refused() {
    let problems = window_violations(WINDOW_FIXTURE, "pub const PERCPU_CONTEXT_COUNT_OFFSET: usize = 32;");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].starts_with("`breenix_preempt_update`'s window is"));
    let clean = WINDOW_FIXTURE.replace("    \"    str w10, [x9]\",\n", "");
    assert!(window_violations(&clean, "pub const PERCPU_CONTEXT_COUNT_OFFSET: usize = 32;").is_empty());
}

#[test]
fn a_rewind_after_the_profile_scope_is_refused() {
    let exception = r#"
pub extern "C" fn handle_irq(frame: *mut Aarch64ExceptionFrame) {
    let _profile_irq = crate::profile::IrqScope::enter(frame);
    super::percpu::rewind_preempt_window(frame);
}
"#;
    let problems = rewind_violations(exception, "", "");
    assert!(problems.iter().any(|p| p.contains("handle_irq's first statement is `let _profile_irq")));
}
