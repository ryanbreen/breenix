//! E2.10a (docs/plans/e2-sleepable-contexts.md §4.4, §4.5 and §8
//! "E2.10a-f: preemptible syscalls by class"): the syscall class table and
//! what a converted class may reach.
//!
//! * TSS: `gdt::set_tss_rsp0` and `per_cpu::update_tss_rsp0` are reached
//!   only from dispatch, AP start-up and boot, or after the exit's interrupt
//!   mask, and not from `rust_syscall_handler`. A preemptible syscall can
//!   migrate between loading this CPU's TSS pointer and its write, which would
//!   leave the old CPU's RSP0 on this thread's stack (§4.5). Red before
//!   E2.10a: the handler wrote RSP0 on its return and on the sigreturn arm.
//! * TABLE: `syscall/class.rs` classes every `SyscallNumber` with one of the
//!   §4.4 groups a-f, and the converted groups are exactly class a's arms.
//! * ARMS: every `SyscallNumber` arm of the x86 and ARM64 dispatchers has a
//!   class, and getrandom, which blocks until the pool is ready, is not in
//!   class a. Arms with no `SyscallNumber` (the numbered dispatch) stay braked.
//! * MODULES: the handlers a converted arm reaches live in modules that name
//!   no raw spin lock (`sync_lock_types_structure`'s allowlist) and read
//!   per-CPU state only inside an interrupt-masked section; the per-CPU
//!   census over the §4.5 directories is an allowlist that only shrinks.
//!
//! TABLE, ARMS and MODULES guard the table this PR adds; they are red before
//! it because `syscall/class.rs` does not exist there.
//!
//! Run: scripts/run-structure-tests.sh syscall_class_structure

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn source(relative: &str) -> String {
    let path = repo_root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|_| panic!("read {}", path.display()))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Rust source with comments and string and char literals blanked; offsets
/// kept.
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
                blank(&mut out, i, end);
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

/// The matching close of the bracket at `open`.
fn matching(code: &str, open: usize) -> usize {
    let (o, c) = match code.as_bytes()[open] {
        b'{' => (b'{', b'}'),
        b'(' => (b'(', b')'),
        b'[' => (b'[', b']'),
        other => panic!("not a bracket: {}", other as char),
    };
    let mut depth = 0usize;
    for (i, &b) in code.as_bytes()[open..].iter().enumerate() {
        if b == o {
            depth += 1;
        } else if b == c {
            depth -= 1;
            if depth == 0 {
                return open + i;
            }
        }
    }
    panic!("unbalanced bracket at {open}");
}

/// The body of the first `fn name` in `code`, braces included.
fn fn_body<'a>(code: &'a str, name: &str) -> &'a str {
    fn_body_opt(code, name).unwrap_or_else(|| panic!("no fn {name}"))
}

fn fn_body_opt<'a>(code: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("fn {name}");
    let mut from = 0;
    while let Some(off) = code[from..].find(&needle) {
        let at = from + off;
        from = at + needle.len();
        let next = code[from..].chars().next();
        if next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let open = at + code[at..].find('{')?;
        return Some(&code[open..=matching(code, open)]);
    }
    None
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Each `SyscallNumber::Name` in `code`.
fn variants_named(code: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let needle = "SyscallNumber::";
    let mut from = 0;
    while let Some(off) = code[from..].find(needle) {
        let at = from + off + needle.len();
        let len = code[at..].find(|c: char| !is_ident(c)).unwrap_or(code.len() - at);
        let name = &code[at..at + len];
        if name.starts_with(|c: char| c.is_ascii_uppercase()) {
            out.insert(name.to_string());
        }
        from = at;
    }
    out
}

/// The variants of `enum SyscallNumber` in `syscall/mod.rs`.
fn enum_variants() -> BTreeSet<String> {
    let code = code_only(&source("kernel/src/syscall/mod.rs"));
    let at = code.find("pub enum SyscallNumber").expect("enum SyscallNumber");
    let open = at + code[at..].find('{').unwrap();
    let body = &code[open + 1..matching(&code, open)];
    body.split(',')
        .map(|item| {
            // Drop attributes such as #[cfg(...)].
            let mut item = item.trim();
            while item.starts_with("#[") {
                let close = matching(item, 1);
                item = item[close + 1..].trim();
            }
            item.to_string()
        })
        .filter(|item| !item.is_empty())
        .collect()
}

// ---------------------------------------------------------------- the table

const CLASS: &str = "kernel/src/syscall/class.rs";

/// The class table's arms: variant to group letter, from `fn group`.
fn table() -> BTreeMap<String, char> {
    let code = code_only(&source(CLASS));
    let body = fn_body(&code, "group");
    let open = body.find("match").map(|m| m + body[m..].find('{').unwrap()).expect("fn group matches");
    let arms = &body[open + 1..matching(body, open)];
    assert!(
        !arms.split("=>").any(|lhs| lhs.split(['|', ',']).any(|alt| alt.trim() == "_")),
        "the class table has a wildcard arm: every variant must be classed by name"
    );
    let mut out = BTreeMap::new();
    let mut rest = arms;
    while let Some(arrow) = rest.find("=>") {
        let lhs = &rest[..arrow];
        let after = &rest[arrow + 2..];
        let group_at = after.find("Group::").expect("an arm's group") + "Group::".len();
        let letter = after[group_at..].chars().next().unwrap();
        for alternative in lhs.split('|') {
            let mut alternative = alternative.trim();
            while alternative.starts_with("#[") {
                let close = matching(alternative, 1);
                alternative = alternative[close + 1..].trim();
            }
            let name = alternative.trim_start_matches("SyscallNumber::").trim();
            assert!(name.chars().all(is_ident) && !name.is_empty(), "unexpected arm pattern `{alternative}`");
            assert!(out.insert(name.to_string(), letter).is_none(), "{name} is classed twice");
        }
        let end = after[group_at..].find(',').map_or(after.len(), |n| group_at + n + 1);
        rest = &after[end..];
    }
    out
}

/// The converted groups, from `CONVERTED`.
fn converted_groups() -> BTreeSet<char> {
    let code = code_only(&source(CLASS));
    let at = code.find("const CONVERTED").expect("const CONVERTED");
    let open = at + code[at..].find("= &[").unwrap() + 3;
    code[open + 1..matching(&code, open)]
        .split(',')
        .filter_map(|item| item.trim().strip_prefix("Group::").and_then(|g| g.chars().next()))
        .collect()
}

/// Class a, the arms E2.10a converts (§4.4 a: getpid, gettid, getppid, the
/// clock and time reads, and uname).
const CLASS_A: &[&str] =
    &["ClockGetRes", "ClockGetTime", "GetPid", "GetTid", "GetTime", "Getppid", "Gettimeofday", "Time", "Uname"];

#[test]
fn the_table_classes_every_variant_and_converts_exactly_class_a() {
    let table = table();
    let variants = enum_variants();
    let classed: BTreeSet<String> = table.keys().cloned().collect();
    assert_eq!(classed, variants, "the class table and `enum SyscallNumber` differ");
    for letter in table.values() {
        assert!(('A'..='F').contains(letter), "group {letter} is not one of the design's a-f");
    }
    assert_eq!(converted_groups(), BTreeSet::from(['A']), "E2.10a converts class a, and only it");
    let converted: BTreeSet<&str> =
        table.iter().filter(|(_, g)| converted_groups().contains(g)).map(|(v, _)| v.as_str()).collect();
    assert_eq!(converted, CLASS_A.iter().copied().collect(), "the converted set is class a's arms");
}

#[test]
fn an_unnumbered_syscall_stays_braked_and_conversion_follows_the_table() {
    let code = code_only(&source(CLASS));
    let of = fn_body(&code, "of");
    let none = of.find("None").expect("`of` classes a number with no SyscallNumber");
    assert!(
        of[none..].trim_start_matches("None").trim_start().starts_with("=>")
            && of[none..].split(',').next().unwrap().contains("SyscallClass::Braked"),
        "a number with no SyscallNumber (the numbered dispatch) must stay braked: {of}"
    );
    assert!(of.contains("CONVERTED"), "`of` must decide from CONVERTED, not a list of its own: {of}");
}

// ----------------------------------------------------------------- the arms

/// The `SyscallNumber` arms the dispatchers name, per architecture.
fn dispatched() -> [(&'static str, BTreeSet<String>); 2] {
    let x86 = code_only(&source("kernel/src/syscall/handler.rs"));
    let arm = code_only(&source("kernel/src/arch_impl/aarch64/syscall_entry.rs"));
    let mut arm_arms = variants_named(fn_body(&arm, "handle_el0_syscall"));
    arm_arms.extend(variants_named(fn_body(&arm, "dispatch_syscall_enum")));
    [("x86", variants_named(fn_body(&x86, "rust_syscall_handler"))), ("ARM64", arm_arms)]
}

#[test]
fn every_dispatch_arm_has_a_class_and_getrandom_is_not_class_a() {
    let table = table();
    for (arch, arms) in dispatched() {
        assert!(arms.len() > 100, "{arch}: found only {} dispatch arms; the scan is broken", arms.len());
        let missing: Vec<_> = arms.iter().filter(|v| !table.contains_key(*v)).collect();
        assert!(missing.is_empty(), "{arch} dispatch arms with no class: {missing:?}");
    }
    assert_eq!(table.get("GetRandom"), Some(&'C'), "getrandom blocks until the pool is ready: class c (§4.4)");
}

// -------------------------------------------------------------- the modules

/// The modules converted arms reach (relative to `kernel/src`).
const CONVERTED_MODULES: &[&str] =
    &["arch_impl/aarch64/syscall_entry.rs", "syscall/clocks.rs", "syscall/leaf.rs", "syscall/time.rs"];

/// The text of each arm for `variant` in `body`: from its pattern to the next
/// arm's.
fn arm_texts<'a>(body: &'a str, variant: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    for prefix in ["Some(SyscallNumber::", "SyscallNumber::"] {
        let needle = format!("{prefix}{variant}");
        let mut from = 0;
        while let Some(off) = body[from..].find(&needle) {
            let at = from + off;
            from = at + needle.len();
            if body[from..].starts_with(is_ident) {
                continue;
            }
            let Some(arrow) = body[from..].find("=>") else { continue };
            let pattern_end = from + arrow;
            if body[from..pattern_end].contains(['{', ';']) {
                continue;
            }
            let start = pattern_end + 2;
            let next = body[start..].find("SyscallNumber::").map_or(body.len(), |n| start + n);
            out.push(&body[start..next]);
        }
        if !out.is_empty() {
            break;
        }
    }
    out
}

/// Module paths an arm's expression names: `super::m::`, `crate::syscall::m::`.
fn modules_named(expr: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for prefix in ["super::", "crate::syscall::"] {
        let mut from = 0;
        while let Some(off) = expr[from..].find(prefix) {
            let at = from + off + prefix.len();
            from = at;
            if from > prefix.len() && expr[..at - prefix.len()].ends_with(is_ident) {
                continue;
            }
            let len = expr[at..].find(|c: char| !is_ident(c)).unwrap_or(expr.len() - at);
            // A module is a lower-case path segment; `super::SyscallResult::Ok` is a type.
            if expr[at + len..].starts_with("::") && expr[at..].starts_with(|c: char| c.is_ascii_lowercase()) {
                out.insert(format!("syscall/{}.rs", &expr[at..at + len]));
            }
        }
    }
    out
}

/// Local functions an arm's expression calls: `sys_name(`.
fn local_calls(expr: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(off) = expr[from..].find("sys_") {
        let at = from + off;
        from = at + 4;
        if at > 0 && (expr[..at].ends_with(is_ident) || expr[..at].ends_with("::")) {
            continue;
        }
        let len = expr[at..].find(|c: char| !is_ident(c)).unwrap_or(expr.len() - at);
        if expr[at + len..].trim_start().starts_with('(') {
            out.push(expr[at..at + len].to_string());
        }
    }
    out
}

/// The modules each converted arm reaches, on both architectures.
fn converted_reach() -> BTreeMap<String, BTreeSet<String>> {
    let x86 = code_only(&source("kernel/src/syscall/handler.rs"));
    let arm = code_only(&source("kernel/src/arch_impl/aarch64/syscall_entry.rs"));
    let x86_body = fn_body(&x86, "rust_syscall_handler");
    let arm_body = fn_body(&arm, "dispatch_syscall_enum");
    let mut reach = BTreeMap::new();
    for variant in CLASS_A {
        let mut modules = BTreeSet::new();
        for (arch, body, file, code) in
            [("x86", x86_body, "syscall/handler.rs", &x86), ("ARM64", arm_body, "arch_impl/aarch64/syscall_entry.rs", &arm)]
        {
            let arms = arm_texts(body, variant);
            assert!(!arms.is_empty(), "{arch}: no dispatch arm for {variant}");
            for expr in arms {
                modules.extend(modules_named(expr));
                for local in local_calls(expr) {
                    let wrapper = fn_body(code, &local);
                    modules.insert(file.to_string());
                    modules.extend(modules_named(wrapper));
                }
            }
        }
        reach.insert(variant.to_string(), modules);
    }
    reach
}

#[test]
fn converted_arms_reach_only_the_converted_modules() {
    for (variant, modules) in converted_reach() {
        for module in &modules {
            assert!(
                CONVERTED_MODULES.contains(&module.as_str()),
                "{variant} reaches {module}, which is not a converted module"
            );
        }
    }
}

/// `sync_lock_types_structure`'s raw spin lock allowlist.
fn raw_lock_allowlist() -> BTreeSet<String> {
    let code = source("tests/sync_lock_types_structure.rs");
    let at = code.find("const ALLOWLIST: &[&str] = &[").expect("the raw lock allowlist");
    let open = at + code[at..].find("= &[").unwrap() + 3;
    code[open + 1..matching(&code, open)]
        .split(',')
        .map(|item| item.trim().trim_matches('"').to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

#[test]
fn converted_modules_name_no_raw_spin_lock() {
    let raw = raw_lock_allowlist();
    assert!(raw.len() > 50, "the raw lock allowlist did not parse");
    for module in CONVERTED_MODULES {
        assert!(!raw.contains(*module), "{module} names a raw spin lock (on the raw lock allowlist)");
    }
}

/// Per-CPU accessors (§4.5): a read of this CPU's data that a preemption
/// point could leave stale.
const PER_CPU_READS: &[&str] = &[
    "cpu_id()",
    "current_cpu()",
    "current_cpu_id()",
    "current_thread_ptr()",
    "per_cpu::current_thread()",
    "per_cpu_aarch64::current_thread()",
    "current_thread_id_lock_free()",
];

/// The argument spans of `without_interrupts(..)` calls in `code`: per-CPU
/// reads there cannot migrate.
fn masked_spans(code: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let needle = "without_interrupts(";
    let mut from = 0;
    while let Some(off) = code[from..].find(needle) {
        let open = from + off + needle.len() - 1;
        from = open + 1;
        spans.push((open, matching(code, open)));
    }
    spans
}

/// Offsets in `code` of per-CPU reads outside an interrupt-masked section.
fn unpinned_reads(code: &str) -> Vec<usize> {
    let spans = masked_spans(code);
    let mut out = Vec::new();
    for accessor in PER_CPU_READS {
        let mut from = 0;
        while let Some(off) = code[from..].find(accessor) {
            let at = from + off;
            from = at + accessor.len();
            if at > 0 && code[..at].ends_with(is_ident) {
                continue;
            }
            if code[..at].trim_end().ends_with("fn") {
                continue;
            }
            if !spans.iter().any(|&(open, close)| open < at && at < close) {
                out.push(at);
            }
        }
    }
    out
}

/// §4.5's directories outside `task`, `arch_impl` and the interrupt handlers.
const CENSUS_DIRS: &[&str] = &["syscall", "fs", "ipc", "net", "socket", "memory", "process", "block"];

/// Files in the census directories with a per-CPU read outside an
/// interrupt-masked section. Each converted class removes its modules'
/// entries; the list only shrinks.
const PER_CPU_ALLOWLIST: &[&str] = &[
    "fs/breenfs/node_cache.rs",
    "memory/address_space.rs",
    "memory/fault.rs",
    "memory/fork_copy.rs",
    "memory/heap.rs",
    "memory/kernel_stack.rs",
    "memory/kmem.rs",
    "memory/process_memory.rs",
    "memory/tlb.rs",
    "process/mod.rs",
    "socket/object.rs",
    "syscall/affinity.rs",
    "syscall/futex.rs",
    "syscall/handler.rs",
    "syscall/handlers.rs",
    "syscall/memory_common.rs",
    "syscall/multiplex.rs",
    "syscall/signal.rs",
    "syscall/userptr.rs",
];

fn per_cpu_census() -> BTreeSet<String> {
    let root = repo_root().join("kernel/src");
    let mut files = Vec::new();
    for dir in CENSUS_DIRS {
        rust_files(&root.join(dir), &mut files);
    }
    files
        .into_iter()
        .filter(|path| !unpinned_reads(&code_only(&fs::read_to_string(path).unwrap())).is_empty())
        .map(|path| path.strip_prefix(&root).unwrap().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn per_cpu_reads_stay_on_the_shrinking_allowlist() {
    let found = per_cpu_census();
    let allowed: BTreeSet<String> = PER_CPU_ALLOWLIST.iter().map(|s| s.to_string()).collect();
    let new: Vec<_> = found.difference(&allowed).collect();
    let stale: Vec<_> = allowed.difference(&found).collect();
    assert!(new.is_empty(), "unpinned per-CPU reads in files not on the allowlist:\n  {new:?}");
    assert!(stale.is_empty(), "allowlisted files with no unpinned per-CPU read (remove them):\n  {stale:?}");
    for module in CONVERTED_MODULES {
        assert!(!allowed.contains(*module), "{module} is converted but on the per-CPU allowlist");
    }
}

/// The ARM64 wrappers a converted arm calls (`syscall_entry.rs` is outside
/// the census directories) read per-CPU state only inside a masked section.
#[test]
fn converted_arm64_wrappers_have_no_unpinned_per_cpu_read() {
    let arm = code_only(&source("kernel/src/arch_impl/aarch64/syscall_entry.rs"));
    let body = fn_body(&arm, "dispatch_syscall_enum");
    for variant in CLASS_A {
        for expr in arm_texts(body, variant) {
            for local in local_calls(expr) {
                let wrapper = fn_body(&arm, &local);
                assert!(unpinned_reads(wrapper).is_empty(), "{variant}: {local} reads per-CPU state unpinned");
            }
        }
    }
}

// -------------------------------------------------------------- TSS.RSP0

const TSS_WRITERS: &[&str] = &["set_tss_rsp0(", "update_tss_rsp0("];

/// Files that write TSS.RSP0 and why each may: dispatch, AP start-up, boot,
/// and the IRQ return's user work after its interrupt mask.
const TSS_WRITE_SITES: &[&str] = &[
    "arch_impl/x86_64/ap_start.rs",
    "interrupts/context_switch.rs",
    "main.rs",
    "signal/user_work.rs",
    "task/scheduler.rs",
    "task/scheduler/rq.rs",
    "test_userspace.rs",
];

fn tss_write_offsets(code: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for writer in TSS_WRITERS {
        let mut from = 0;
        while let Some(off) = code[from..].find(writer) {
            let at = from + off;
            from = at + writer.len();
            if (at > 0 && code[..at].ends_with(is_ident)) || code[..at].trim_end().ends_with("fn") {
                continue;
            }
            out.push(at);
        }
    }
    out
}

#[test]
fn the_syscall_return_does_not_write_tss_rsp0() {
    let handler = code_only(&source("kernel/src/syscall/handler.rs"));
    let body = fn_body(&handler, "rust_syscall_handler");
    let writes = tss_write_offsets(body);
    assert!(
        writes.is_empty(),
        "rust_syscall_handler writes TSS.RSP0 {} times: a preemptible syscall may migrate between \
         reading this CPU's TSS pointer and the write (§4.5); dispatch sets RSP0 for the thread it runs",
        writes.len()
    );
}

#[test]
fn tss_rsp0_is_written_only_by_dispatch_ap_start_boot_or_after_the_exit_mask() {
    let root = repo_root().join("kernel/src");
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    let mut found = BTreeSet::new();
    for path in files {
        let code = code_only(&fs::read_to_string(&path).unwrap());
        if !tss_write_offsets(&code).is_empty() {
            found.insert(path.strip_prefix(&root).unwrap().to_string_lossy().into_owned());
        }
    }
    let allowed: BTreeSet<String> = TSS_WRITE_SITES.iter().map(|s| s.to_string()).collect();
    assert_eq!(found, allowed, "the files that write TSS.RSP0 changed");
    // The IRQ return's user work writes RSP0 after it masks interrupts for the IRETQ.
    let work = code_only(&source("kernel/src/signal/user_work.rs"));
    for at in tss_write_offsets(&work) {
        let before = &work[..at];
        let mask = before.rfind("arch_disable_interrupts()").expect("user_work masks before its RSP0 write");
        let enable = before.rfind("arch_enable_interrupts()").unwrap_or(0);
        assert!(mask > enable, "user_work writes RSP0 with interrupts enabled");
    }
}
