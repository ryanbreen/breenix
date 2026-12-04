//! Plan section 24.7(1) (docs/plans/phase3-gap-plan-20261201.md; rulings
//! DEV-229(4)-(5), DEV-230(2)-(3)): ARM64 loaded-magazine hits are
//! restartable windows the IRQ path rewinds, with no IRQ mask and no per-CPU
//! lock; misses keep the masked slow path; x86-64 keeps its form.
//!
//! - `KernelSmall::take` and `give` on ARM64 try the window routine first,
//!   outside any `arch_without_interrupts`, and enter the masked owner slow
//!   path only after it misses. `give` checks the object against its slab
//!   before the window.
//! - `breenix_slab_pop` and `breenix_slab_push` hold exactly the instructions
//!   modeled here: the CPU is resolved inside the window from `TPIDR_EL1`, no
//!   call, branch-to-register or system call is inside it, the pop makes no
//!   store before its commit, the push's one store before its commit is the
//!   unpublished slot, the commit is the count's `stlr`, and after the commit
//!   only the result moves to x0 before `ret`. The kernel test
//!   `task/slab_window_oracle.rs` builds its register state from these lists.
//! - `handle_irq`'s first statement is the rewind, and the rewind's windows
//!   include both routines', start through commit.
//! - The drain SGI is enabled, dispatched to the owner's drain, and kept
//!   masked in split-EOI mode. That drain calls `KMEM.drain_interrupt` with
//!   no attribute or condition, so each ARM64 image serves the kernel's own
//!   caches, not only the `boot_tests` fixture's.
//! - x86-64: `Kmem::alloc`, `free`, `drain` and `refill`, the `Magazine`
//!   layout, and the x86 statements of `KernelSmall::take`, `give` and
//!   `drain` are as at origin/main eae00a31a.
//!
//! Check-first: the ARM64 tests fail on origin/main eae00a31a, whose
//! `KernelSmall::take` and `give` run each hit inside
//! `arch_without_interrupts` under the per-CPU lock, which has no window
//! routines and no drain SGI. The x86-64 form test passes there.
//!
//! Host-side only: a text read of the tree.
//! Run: `scripts/run-structure-tests.sh arm64_slab_magazine_structure`.

use std::fs;
use std::path::PathBuf;

const KMEM: &str = "kernel/src/memory/kmem.rs";
const MAGAZINE: &str = "kernel/src/memory/magazine.rs";
const WINDOW: &str = "kernel/src/arch_impl/aarch64/slab_window.rs";
const PERCPU: &str = "kernel/src/arch_impl/aarch64/percpu.rs";
const EXCEPTION: &str = "kernel/src/arch_impl/aarch64/exception.rs";
const GIC: &str = "kernel/src/arch_impl/aarch64/gic.rs";

/// The CPU resolution both windows share, from `TPIDR_EL1` through the
/// owner's loaded magazine (`x12`), with the root in `ROOT`.
fn resolve(root: &str) -> Vec<String> {
    [
        "mrs x9, tpidr_el1".to_string(),
        format!("ldr x10, [{root}]"),
        "sub x10, x9, x10".into(),
        format!("ldr x11, [{root}, #8]"),
        "cmp x10, x11".into(),
        "b.hs 9f".into(),
        "tst x10, #63".into(),
        "b.ne 9f".into(),
        "ldr x11, [x9]".into(),
        format!("ldr x12, [{root}, #16]"),
        "mul x12, x11, x12".into(),
        "cmp x12, x10".into(),
        "b.ne 9f".into(),
        format!("ldr x12, [{root}, #32]"),
        "cmp x11, x12".into(),
        "b.hs 9f".into(),
        format!("ldr x12, [{root}, #24]"),
        "add x12, x12, x11, lsl #3".into(),
        "ldar x12, [x12]".into(),
        "cbz x12, 9f".into(),
        format!("ldr x13, [{root}, #48]"),
        "ldr x13, [x12, x13]".into(),
        "cbnz x13, 9f".into(),
        format!("ldr x13, [{root}, #40]"),
        "add x12, x12, x13".into(),
        "add x12, x12, x0, lsl #4".into(),
        "ldr x12, [x12]".into(),
        "cbz x12, 9f".into(),
    ]
    .to_vec()
}

/// `breenix_slab_pop(class: x0, root: x1) -> object or 0`'s window.
fn pop_window() -> Vec<String> {
    let mut window = resolve("x1");
    window.extend(
        [
            "add x13, x12, #8",
            "ldar w14, [x13]",
            "cbz w14, 9f",
            "sub w14, w14, #1",
            "add x15, x12, #16",
            "ldr x15, [x15, x14, lsl #3]",
        ]
        .map(String::from),
    );
    window
}

/// `breenix_slab_push(class: x0, object: x1, root: x2) -> 1 or 0`'s window.
fn push_window() -> Vec<String> {
    let mut window = resolve("x2");
    window.extend(
        [
            "add x13, x12, #8",
            "ldar w14, [x13]",
            "ldr w15, [x12, #12]",
            "cmp w14, w15",
            "b.hs 9f",
            "add x15, x12, #16",
            "str x1, [x15, x14, lsl #3]",
            "add w14, w14, #1",
        ]
        .map(String::from),
    );
    window
}

const COMMIT: &str = "stlr w14, [x13]";
const POP_TAIL: &[&str] = &["mov x0, x15", "ret"];
const PUSH_TAIL: &[&str] = &["mov x0, #1", "ret"];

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
            continue;
        }
        let open = at + open_rel;
        let close = close_brace(code, open);
        found.push((&code[at..open], &code[open..close]));
    }
    found
}

/// The one `fn name` in `code` with `context` in its signature or body.
fn one_function<'a>(code: &'a str, file: &str, name: &str, context: &str) -> Result<(&'a str, &'a str), String> {
    let found: Vec<_> = functions(code, name)
        .into_iter()
        .filter(|(sig, body)| sig.contains(context) || body.contains(context))
        .collect();
    match found.as_slice() {
        [one] => Ok(*one),
        other => Err(format!("{file} defines {} `fn {name}` containing `{context}`, not one", other.len())),
    }
}

/// Whitespace collapsed to single spaces.
fn norm(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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

/// Routine `name`'s window (its label through `name_commit:` exclusive), its
/// commit instruction, and what follows up to the next label or directive.
fn routine(code: &str, name: &str) -> Result<(Vec<String>, String, Vec<String>), String> {
    let label = format!("\"{name}:\"");
    let commit_label = format!("\"{name}_commit:\"");
    let start = code.find(&label).ok_or_else(|| format!("{WINDOW} defines no `{name}:` label"))?;
    let commit = code.find(&commit_label).ok_or_else(|| format!("{WINDOW} defines no `{name}_commit:` label"))?;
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
    let tail = after.into_iter().take_while(|line| !line.ends_with(':') && !line.starts_with('.')).collect();
    Ok((window, commit_insn, tail))
}

/// Each problem in the window routines.
fn window_violations(window_src: &str) -> Vec<String> {
    let mut problems = Vec::new();
    for (name, modeled, tail, stores) in [
        ("breenix_slab_pop", pop_window(), POP_TAIL, 0usize),
        ("breenix_slab_push", push_window(), PUSH_TAIL, 1usize),
    ] {
        match routine(window_src, name) {
            Err(problem) => problems.push(problem),
            Ok((window, commit, after)) => {
                if window != modeled {
                    problems.push(format!("{name}'s window is {window:?}, not the modeled {modeled:?}"));
                }
                if commit != COMMIT {
                    problems.push(format!("{name}'s commit is `{commit}`, not `{COMMIT}`"));
                }
                if after != tail {
                    problems.push(format!("{name} does {after:?} after its commit, not only {tail:?}"));
                }
                let found_stores = window.iter().filter(|line| line.starts_with("st")).count();
                if found_stores != stores {
                    problems.push(format!("{name} makes {found_stores} stores before its commit, not {stores}"));
                }
                for line in &window {
                    let op = line.split(' ').next().unwrap_or("");
                    if matches!(op, "bl" | "blr" | "br" | "svc" | "hvc" | "msr" | "ret" | "eret") {
                        problems.push(format!("{name}'s window holds `{line}`"));
                    }
                }
                if !window.first().is_some_and(|line| line == "mrs x9, tpidr_el1") {
                    problems.push(format!("{name} does not resolve its CPU at the window's start"));
                }
            }
        }
    }
    problems
}

/// FNV-1a over `text`, for the x86-64 forms.
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3))
}

/// The x86-64 forms at origin/main eae00a31a: (file, signature needle, the
/// FNV-1a of the definition's comment-free, whitespace-collapsed text).
const X86_FORMS: &[(&str, &str, u64)] = &[
    (MAGAZINE, "pub fn alloc(", 0x65236a18e25e1a8c),
    (MAGAZINE, "unsafe fn refill(", 0x1e56ee2a72058fe9),
    (MAGAZINE, "pub fn free(", 0xd8ff0cf961272173),
    (MAGAZINE, "pub fn drain(", 0x024bc9c9bd2b7c34),
    (MAGAZINE, "struct Magazine {", 0xe4d82c0bb40c6d08),
];

/// The x86-64 statements of the kernel glue, as at origin/main eae00a31a.
const X86_GLUE: &[&str] = &[
    "crate::arch_without_interrupts(|| KMEM.alloc(class, named_cpu(), wait)).map_err(miss)",
    "crate::arch_without_interrupts(|| KMEM.free(ptr, class, named_cpu()));",
    "fn drain(&self, cpu: usize) -> bool { crate::arch_without_interrupts(|| KMEM.drain(cpu, false)) }",
];

/// The definition starting at `needle` in `code`, through its closing brace.
fn definition<'a>(code: &'a str, needle: &str) -> Option<&'a str> {
    let at = code.find(needle)?;
    let open = at + code[at..].find('{')?;
    Some(&code[at..close_brace(code, open)])
}

fn report(problems: Vec<String>) {
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

/// ARM64 hits: the window routine first, outside any mask; the masked owner
/// slow path after a miss; the object checked before the push.
#[test]
fn arm64_hits_run_outside_the_mask_and_misses_take_the_masked_slow_path() {
    let kmem = strip_comments(&repo_text(KMEM));
    let mut problems = Vec::new();
    for (name, context, window, slow, check) in [
        ("take", "Miss", "slab_window::pop(", "arch_without_interrupts(|| KMEM.owner_alloc(", None),
        ("give", "layout: Layout)", "slab_window::push(", "arch_without_interrupts(|| KMEM.owner_free(", Some("KMEM.check(")),
    ] {
        let body = match one_function(&kmem, KMEM, name, context) {
            Ok((_, body)) => norm(body),
            Err(problem) => {
                problems.push(problem);
                continue;
            }
        };
        let Some(arm) = body.find("#[cfg(target_arch = \"aarch64\")]") else {
            problems.push(format!("KernelSmall::{name} has no ARM64 branch"));
            continue;
        };
        let x86 = body.find("#[cfg(target_arch = \"x86_64\")]").unwrap_or(body.len());
        let arm_text = &body[arm..x86.max(arm)];
        let window_at = arm_text.find(window);
        let slow_at = arm_text.find(slow);
        let mask_at = arm_text.find("arch_without_interrupts");
        match (window_at, slow_at) {
            (Some(window_at), Some(slow_at)) if window_at < slow_at && mask_at.is_some_and(|mask| window_at < mask) => {}
            _ => problems.push(format!(
                "KernelSmall::{name}'s ARM64 branch does not call `{window}` before, and outside, `{slow}`"
            )),
        }
        if let Some(check) = check {
            match (arm_text.find(check), window_at) {
                (Some(check_at), Some(window_at)) if check_at < window_at => {}
                _ => problems.push(format!("KernelSmall::{name} does not call `{check}` before the window")),
            }
        }
    }
    report(problems);
}

/// The two window routines hold exactly the modeled instructions.
#[test]
fn windows_hold_exactly_the_modeled_instructions() {
    let window_src = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(WINDOW))
        .map(|text| strip_comments(&text))
        .unwrap_or_default();
    if window_src.is_empty() {
        report(vec![format!("{WINDOW} does not exist")]);
    }
    report(window_violations(&window_src));
}

/// The rewind is `handle_irq`'s first statement, and it covers both slab
/// windows besides the preempt windows; the drain SGI is enabled, dispatched
/// to the owner's drain, and stays masked in split-EOI mode.
#[test]
fn the_irq_path_rewinds_the_slab_windows_and_serves_the_drain_sgi_masked() {
    let exception = strip_comments(&repo_text(EXCEPTION));
    let percpu = strip_comments(&repo_text(PERCPU));
    let gic = strip_comments(&repo_text(GIC));
    let mut problems = Vec::new();
    match one_function(&exception, EXCEPTION, "handle_irq", "frame") {
        Ok((_, body)) => {
            let first = norm(body.trim_start_matches('{')).split(';').next().unwrap_or("").to_string();
            if first != "super::percpu::rewind_preempt_window(frame)" {
                problems.push(format!("handle_irq's first statement is `{first}`, not the rewind"));
            }
            let body = norm(body);
            if !body.contains("irq_id != super::constants::SGI_SLAB_DRAIN") {
                problems.push("handle_irq reopens interrupts for the drain SGI in split-EOI mode".into());
            }
        }
        Err(problem) => problems.push(problem),
    }
    match one_function(&exception, EXCEPTION, "dispatch_irq_action", "irq_id") {
        Ok((_, body)) => {
            let body = norm(body);
            if !body.contains("irq_id == constants::SGI_SLAB_DRAIN { crate::memory::kmem::drain_interrupt();") {
                problems.push("dispatch_irq_action does not send the drain SGI to kmem::drain_interrupt".into());
            }
        }
        Err(problem) => problems.push(problem),
    }
    match one_function(&percpu, PERCPU, "rewind_preempt_window", "frame") {
        Ok((_, body)) => {
            let body = norm(body);
            for needle in ["super::slab_window::pop_window()", "super::slab_window::push_window()"] {
                if !body.contains(needle) {
                    problems.push(format!("rewind_preempt_window does not take `{needle}`"));
                }
            }
            if !body.contains("frame.spsr & 0xF == 0") {
                problems.push("rewind_preempt_window edits EL0 frames".into());
            }
        }
        Err(problem) => problems.push(problem),
    }
    if !norm(&gic).contains("| (1u32 << super::constants::SGI_SLAB_DRAIN)") {
        problems.push(format!("{GIC} does not enable SGI_SLAB_DRAIN"));
    }
    report(problems);
}

/// x86-64 keeps its magazines, masking and drain (DEV-229(5)).
#[test]
fn x86_64_take_give_drain_and_magazine_layout_keep_their_form() {
    let magazine = strip_comments(&repo_text(MAGAZINE));
    let kmem = norm(&strip_comments(&repo_text(KMEM)));
    let mut problems = Vec::new();
    for &(file, needle, expected) in X86_FORMS {
        let code = if file == MAGAZINE { &magazine } else { unreachable!() };
        match definition(code, needle) {
            Some(text) => {
                let text = norm(text);
                let hash = fnv(&text);
                if hash != expected {
                    problems.push(format!("{file} `{needle}` changed (FNV-1a {hash:#018x}): {text}"));
                }
            }
            None => problems.push(format!("{file} has no `{needle}`")),
        }
    }
    if !norm(&magazine).contains("#[repr(C)] struct Magazine {") {
        problems.push("Magazine is no longer repr(C)".into());
    }
    for statement in X86_GLUE {
        if !kmem.contains(statement) {
            problems.push(format!("{KMEM} no longer has the x86-64 statement `{statement}`"));
        }
    }
    report(problems);
}

/// The window checks refuse a store before the pop's commit.
#[test]
fn a_store_inside_the_pop_window_is_refused() {
    let mut lines: Vec<String> = pop_window().iter().map(|line| format!("\"{line}\\n\",")).collect();
    lines.insert(30, "\"str x0, [x13]\\n\",".into());
    let fake = format!(
        "\"breenix_slab_pop:\",{}\"breenix_slab_pop_commit:\",\"{COMMIT}\",\"mov x0, x15\",\"ret\",\".size\"",
        lines.join("")
    );
    let problems = window_violations(&fake);
    assert!(problems.iter().any(|problem| problem.contains("breenix_slab_pop makes 1 stores")), "{problems:?}");
}

/// Index just past the parenthesis that closes the one at `open`, skipping
/// string literals.
fn close_paren(code: &str, open: usize) -> usize {
    let bytes = code.as_bytes();
    assert_eq!(bytes[open], b'(');
    let mut depth = 0usize;
    let mut in_string = false;
    let mut i = open;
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
        } else if c == b'(' {
            depth += 1;
        } else if c == b')' {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        }
        i += 1;
    }
    panic!("unbalanced parentheses from byte {open}");
}

/// An owner edits its magazines inline, outside its drain interrupt, only
/// with IRQs and FIQs both masked (review of #3537, Critical). VMware
/// delivers the GIC's interrupts as FIQs, so a wait loop that tests DAIF.I
/// alone can serve its mailbox while a FIQ's hit or slow-path free edits the
/// same magazines, or spins on the magazine lock the service holds.
/// - `KernelEnv::masked` treats either DAIF.I or DAIF.F as masked.
/// - `KernelEnv::quiet` runs its closure under `arch_without_interrupts`
///   (which sets I and F) and names the CPU inside it.
/// - Each `serve_mailbox` call in `magazine.rs`, apart from the drain
///   interrupt's (taken with DAIF.I and DAIF.F set), is inside an `env.quiet(`.
#[test]
fn inline_mailbox_service_runs_with_irqs_and_fiqs_masked() {
    let kmem = strip_comments(&repo_text(KMEM));
    let magazine = strip_comments(&repo_text(MAGAZINE));
    let mut problems = Vec::new();
    // The predicate is `owner::daif_holds_drain_off`, whose four cases (I
    // alone, F alone, both, neither) the host test
    // `tools/kmem-host-tests/tests/slab_owner_drain.rs` checks; here the
    // kernel's env must return that function's answer on the DAIF it read.
    match one_function(&kmem, KMEM, "masked", "daif") {
        Ok((_, body)) => {
            let body = norm(body);
            let decision = body.trim_end_matches('}').trim_end().rsplit(';').next().unwrap_or("").trim().to_string();
            if decision != "super::magazine::owner::daif_holds_drain_off(daif)" {
                problems.push(format!(
                    "KernelEnv::masked does not return `owner::daif_holds_drain_off(daif)` on the DAIF it read: `{decision}`"
                ));
            }
        }
        Err(problem) => problems.push(problem),
    }
    match one_function(&magazine, MAGAZINE, "daif_holds_drain_off", "daif") {
        Ok((sig, _)) if norm(sig).starts_with("fn daif_holds_drain_off(daif: u64) -> bool") => {}
        Ok((sig, _)) => problems.push(format!("owner::daif_holds_drain_off is not a pure function of DAIF: `{}`", norm(sig))),
        Err(problem) => problems.push(problem),
    }
    match one_function(&kmem, KMEM, "quiet", "named_cpu") {
        Ok((_, body)) => {
            if !norm(body).contains("crate::arch_without_interrupts(|| f(named_cpu()))") {
                problems.push("KernelEnv::quiet does not name the CPU inside arch_without_interrupts".into());
            }
        }
        Err(problem) => problems.push(problem),
    }
    let exempt: Vec<(usize, usize)> = ["serve_mailbox", "serve_mailbox_observed", "drain_interrupt"]
        .iter()
        .flat_map(|name| functions(&magazine, name))
        .map(|(sig, body)| {
            let start = sig.as_ptr() as usize - magazine.as_ptr() as usize;
            (start, start + sig.len() + body.len())
        })
        .collect();
    let quiet: Vec<(usize, usize)> = magazine
        .match_indices("env.quiet(")
        .map(|(at, needle)| (at, close_paren(&magazine, at + needle.len() - 1)))
        .collect();
    let mut served = 0;
    for (at, _) in magazine.match_indices(".serve_mailbox(") {
        served += 1;
        let inside = |ranges: &[(usize, usize)]| ranges.iter().any(|&(from, to)| from < at && at < to);
        if !inside(&exempt) && !inside(&quiet) {
            let line = magazine[..at].lines().count();
            problems.push(format!("{MAGAZINE}:{line} serves a mailbox outside `env.quiet(`"));
        }
    }
    if served == 0 {
        problems.push(format!("{MAGAZINE} never calls serve_mailbox"));
    }
    report(problems);
}

/// The statements at the top level of a function body `{ ... }`, each with
/// its attributes, whitespace collapsed, split at `;` outside any brace,
/// parenthesis, bracket or string. A statement that ends in a block with no
/// `;` (an `if`, a `match`) runs into the next one.
fn top_level_statements(body: &str) -> Vec<String> {
    let inner = body.trim().strip_prefix('{').and_then(|b| b.strip_suffix('}')).unwrap_or(body);
    let bytes = inner.as_bytes();
    let mut statements = Vec::new();
    let (mut depth, mut start, mut in_string, mut i) = (0i32, 0usize, false, 0usize);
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
        } else {
            match c {
                b'"' => in_string = true,
                b'{' | b'(' | b'[' => depth += 1,
                b'}' | b')' | b']' => depth -= 1,
                b';' if depth == 0 => {
                    statements.push(norm(&inner[start..i]));
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    let rest = norm(&inner[start..]);
    if !rest.is_empty() {
        statements.push(rest);
    }
    statements
}

/// Review of #3537 (Critical): the drain SGI's handler serves the kernel's
/// own caches in each ARM64 image. `kmem::drain_interrupt` is compiled for each
/// ARM64 image (its only attribute is the architecture), and among its
/// top-level statements is a bare `KMEM.drain_interrupt(cpu, &mut KernelEnv)`,
/// with no attribute and no condition: before it only the CPU's name and the
/// profile count. The `boot_tests` fixture call after it does not stand in for
/// it, because the kernel oracle's acknowledgement comes from the fixture's
/// mailbox: with the `KMEM` call removed, that oracle and the host tests
/// (which call `Kmem::drain_interrupt` directly) still pass. And
/// `dispatch_irq_action`'s SGI arm sends `SGI_SLAB_DRAIN` to that wrapper,
/// outside any attribute.
#[test]
fn the_drain_sgi_serves_the_kernels_own_caches_in_every_image() {
    let kmem = strip_comments(&repo_text(KMEM));
    let exception = strip_comments(&repo_text(EXCEPTION));
    let mut problems = Vec::new();
    match one_function(&kmem, KMEM, "drain_interrupt", "named_cpu") {
        Ok((sig, body)) => {
            let at = sig.as_ptr() as usize - kmem.as_ptr() as usize;
            let item_start = kmem[..at].rfind(['}', ';']).map_or(0, |end| end + 1);
            let preamble = norm(&kmem[item_start..at]);
            if preamble != "#[cfg(target_arch = \"aarch64\")] pub" {
                problems.push(format!("kmem::drain_interrupt is not compiled into each ARM64 image: `{preamble} fn`"));
            }
            let call = "KMEM.drain_interrupt(cpu, &mut KernelEnv)";
            let before_allowed = [
                "let Some(cpu) = named_cpu() else { return }",
                "#[cfg(feature = \"profile\")] crate::profile::slab_count(crate::profile::WORK_SLAB_DRAIN_SERVE)",
            ];
            let statements = top_level_statements(body);
            match statements.iter().position(|statement| statement == call) {
                Some(index) => {
                    for statement in &statements[..index] {
                        if !before_allowed.contains(&statement.as_str()) {
                            problems.push(format!(
                                "kmem::drain_interrupt runs `{statement}` before `{call}`, which can skip it"
                            ));
                        }
                    }
                }
                None => problems.push(format!(
                    "kmem::drain_interrupt has no unconditional top-level `{call}`: {statements:?}"
                )),
            }
        }
        Err(problem) => problems.push(problem),
    }
    match one_function(&exception, EXCEPTION, "dispatch_irq_action", "irq_id") {
        Ok((_, body)) => {
            let body = norm(body);
            for needle in [
                "handle_uart_interrupt(); } 0..=15 => { if irq_id == constants::SGI_WAKE {",
                "} else if irq_id == constants::SGI_SLAB_DRAIN { crate::memory::kmem::drain_interrupt(); }",
            ] {
                if !body.contains(needle) {
                    problems.push(format!("dispatch_irq_action's SGI arm does not hold `{needle}`"));
                }
            }
        }
        Err(problem) => problems.push(problem),
    }
    report(problems);
}
