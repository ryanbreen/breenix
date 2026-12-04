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
//! * TABLE: `syscall/class.rs` gives each `SyscallNumber` one of the
//!   §4.4 groups a-f, and the converted groups are exactly class a's arms.
//! * ARMS: each `SyscallNumber` arm of the x86 and ARM64 dispatchers has a
//!   class, and getrandom, which blocks until the pool is ready, is not in
//!   class a. Arms with no `SyscallNumber` (the numbered dispatch) stay braked.
//! * MODULES: the handlers a converted arm reaches live in modules that name
//!   no raw spin lock (`sync_lock_types_structure`'s allowlist) and read
//!   per-CPU state only inside an interrupt-masked section; the per-CPU
//!   census over the §4.5 directories is an allowlist that only shrinks.
//! * REACH: the functions class a's arms reach with interrupts enabled, in
//!   any directory and at any call depth, read per-CPU state only inside a
//!   masked section. Red with `task::thread::current_thread_cpu_split_ns`'s
//!   mask removed, as it was before E2.10a.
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

/// Unpinned per-CPU reads that only pick a counter shard, by file, type and
/// method, and why a stale CPU there is harmless. Only a `let cpu = <accessor>;`
/// read inside these methods is exempt; any other unpinned read in the file,
/// these methods included, still counts.
const SHARD_INDEX_READS: &[(&str, &str, &str, &str)] = &[(
    "fs/vfs/path_cache.rs",
    "Counter",
    "increment",
    "the CPU indexes COUNTERS for one Relaxed fetch_add, and Counter::total, the only reader, sums \
     every CPU's shard: a migration between the read and the add moves the unit to another shard \
     and leaves every total exact (#3445, ce88b60c3)",
)];

/// The offsets of `ty::name`'s bodies in `code`.
fn method_bodies(code: &str, ty: &str, name: &str) -> Vec<(usize, usize)> {
    impl_blocks(code, ty)
        .into_iter()
        .flat_map(|(o, c)| fn_bodies(&code[..c], name).into_iter().filter(move |&(b, _)| b > o))
        .collect()
}

/// The unpinned reads of the file at `rel`, less the shard-index reads
/// (`let cpu = <accessor>;`) inside its `SHARD_INDEX_READS` methods. Any other
/// read in those methods still counts.
fn census_reads(rel: &str, code: &str) -> Vec<usize> {
    let exempt: Vec<_> = SHARD_INDEX_READS
        .iter()
        .filter(|(file, ..)| *file == rel)
        .flat_map(|(_, ty, name, _)| method_bodies(code, ty, name))
        .collect();
    unpinned_reads(code)
        .into_iter()
        .filter(|&at| !(exempt.iter().any(|&(o, c)| o < at && at < c) && is_shard_index_read(code, at)))
        .collect()
}

fn per_cpu_census() -> BTreeSet<String> {
    let root = repo_root().join("kernel/src");
    let mut files = Vec::new();
    for dir in CENSUS_DIRS {
        rust_files(&root.join(dir), &mut files);
    }
    files
        .into_iter()
        .map(|path| path.strip_prefix(&root).unwrap().to_string_lossy().into_owned())
        .filter(|rel| !census_reads(rel, &code_only(&fs::read_to_string(root.join(rel)).unwrap())).is_empty())
        .collect()
}

/// Why the shard-index exemption `ty::name` in `code` (the file `file`, comments
/// and literals blanked) no longer holds; empty while it does.
fn shard_index_violations(file: &str, code: &str, ty: &str, name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bodies = method_bodies(code, ty, name);
    if bodies.is_empty() {
        return vec![format!("{file}: no {ty}::{name}")];
    }
    let reads: usize = bodies
        .iter()
        .map(|&(o, c)| unpinned_reads(code).into_iter().filter(|&at| o < at && at < c).count())
        .sum();
    if reads == 0 {
        out.push(format!("{file}: {ty}::{name} has no unpinned per-CPU read (remove the exemption)"));
    }
    // Exactly one CPU-id read across the method's cfg variants, pinned or
    // not, and it is a shard-index read (`let cpu = <path>::<accessor>;`).
    let accessors: Vec<usize> = bodies.iter().flat_map(|&(o, c)| per_cpu_accessors_in(code, o, c)).collect();
    if accessors.len() != 1 || !accessors.iter().all(|&at| is_shard_index_read(code, at)) {
        out.push(format!(
            "{file}: {ty}::{name} has {} CPU-id reads; it may have one, as `let cpu = <accessor>;`",
            accessors.len()
        ));
    }
    for &(o, c) in &bodies {
        let body = &code[o..c];
        let words = body.split(|ch: char| !is_ident(ch)).filter(|word| *word == "cpu").count();
        if !(body.matches(".fetch_add(").count() == 1
            && body.matches("COUNTERS[cpu]").count() == 1
            && words == body.matches("let cpu").count() + 1)
        {
            out.push(format!("{file}: {ty}::{name} uses its CPU for more than one shard add:\n{body}"));
        }
        // Straight-line: the statements are `let cpu` bindings and the one add
        // (no block, so no condition or early return skips the add), and `cpu`
        // appears once outside them, as that add's shard index.
        let inner = &body[1..body.len() - 1];
        let straight = !inner.contains('{')
            && inner.split(';').map(strip_attributes).filter(|s| !s.is_empty()).all(|stmt| {
                stmt.starts_with("let cpu ") || (stmt.starts_with("COUNTERS[cpu]") && stmt.contains(".fetch_add("))
            });
        if !straight {
            out.push(format!("{file}: {ty}::{name} is not `let cpu` statements and one shard add:\n{body}"));
        }
    }
    // No reader looks at one shard: the array's other uses are
    // whole-array iterations.
    let indexed = code.matches("COUNTERS[").count();
    if indexed != bodies.len() {
        out.push(format!("{file}: COUNTERS is indexed outside {ty}::{name}"));
    }
    let named = code
        .match_indices("COUNTERS")
        .filter(|&(at, _)| !code[..at].ends_with(is_ident) && !code[at + 8..].starts_with(is_ident))
        .count();
    // The static, each increment variant's add, and total's iteration.
    if named != 1 + bodies.len() + 1 {
        out.push(format!("{file}: COUNTERS is named {named} times; only its static, {ty}::{name} and {ty}::total may"));
    }
    let total = method_bodies(code, ty, "total");
    let whole = total.len() == 1 && {
        let body = &code[total[0].0..total[0].1];
        body.matches("COUNTERS.iter()").count() == 1
            && iterator_chain(body, "COUNTERS.iter()").is_some_and(|chain| {
                chain.last().is_some_and(|m| m == "fold" || m == "sum")
                    && chain.iter().all(|m| WHOLE_ARRAY_ADAPTERS.contains(&m.as_str()))
            })
    };
    if !whole {
        out.push(format!("{file}: {ty}::total must sum every shard (COUNTERS.iter() then only map, fold or sum)"));
    }
    out
}

/// The iterator methods `total`'s chain after `COUNTERS.iter()` may use. Each
/// visits the shards it is given, so the chain cannot use `take`, `skip`,
/// `step_by`, `nth`, `first`, `last` or `filter` to drop a shard.
const WHOLE_ARRAY_ADAPTERS: &[&str] = &["map", "fold", "sum"];

/// The method names chained onto `head` in `body` (`head.a(..).b(..)` gives
/// `[a, b]`); no chain when `body` does not contain `head`.
fn iterator_chain(body: &str, head: &str) -> Option<Vec<String>> {
    let mut at = body.find(head)? + head.len();
    let mut chain = Vec::new();
    loop {
        let rest = body[at..].trim_start();
        let Some(rest) = rest.strip_prefix('.') else { break };
        let len = rest.find(|c: char| !is_ident(c)).unwrap_or(rest.len());
        chain.push(rest[..len].to_string());
        let after = rest[len..].trim_start();
        if len == 0 || !after.starts_with('(') {
            break;
        }
        at = matching(body, body.len() - after.len()) + 1;
    }
    Some(chain)
}

/// `stmt` trimmed, with its leading `#[..]` attributes removed.
fn strip_attributes(stmt: &str) -> &str {
    let mut stmt = stmt.trim();
    while stmt.starts_with("#[") {
        stmt = stmt[matching(stmt, 1) + 1..].trim_start();
    }
    stmt
}

/// Offsets in `code[from..to]` of `PER_CPU_READS` accessors, masked or not.
fn per_cpu_accessors_in(code: &str, from: usize, to: usize) -> Vec<usize> {
    let mut out = Vec::new();
    for accessor in PER_CPU_READS {
        for (off, _) in code[from..to].match_indices(accessor) {
            let at = from + off;
            if !code[..at].ends_with(is_ident) && !code[..at].trim_end().ends_with("fn") {
                out.push(at);
            }
        }
    }
    out
}

/// Whether the per-CPU read at `at` is the whole initializer of a
/// `let cpu = <path>::<accessor>;` statement, so its value goes only to the
/// `cpu` binding.
fn is_shard_index_read(code: &str, at: usize) -> bool {
    let start = code[..at].rfind([';', '{', '}']).map_or(0, |n| n + 1);
    let Some(end) = code[at..].find(';').map(|n| at + n) else { return false };
    let Some(init) = strip_attributes(&code[start..end]).strip_prefix("let cpu =") else { return false };
    let init = init.trim();
    PER_CPU_READS.iter().any(|accessor| {
        init.strip_suffix(accessor)
            .is_some_and(|path| path.is_empty() || (path.ends_with("::") && path.chars().all(|c| is_ident(c) || c == ':')))
    })
}

/// Each shard-index exemption still has its unpinned read, and the method
/// still only adds to the CPU's shard.
#[test]
fn shard_index_reads_are_exact_and_still_shard_only() {
    for (file, ty, name, _) in SHARD_INDEX_READS {
        let code = code_only(&source(&format!("kernel/src/{file}")));
        let violations = shard_index_violations(file, &code, ty, name);
        assert!(violations.is_empty(), "{}", violations.join("\n"));
    }
}

/// `kernel/src/fs/vfs/path_cache.rs` with `from` replaced by `to` once, comments
/// and literals blanked.
fn path_cache_with(from: &str, to: &str) -> String {
    let src = source("kernel/src/fs/vfs/path_cache.rs");
    assert_eq!(src.matches(from).count(), 1, "the mutation anchor {from:?} is not unique in path_cache.rs");
    code_only(&src.replacen(from, to, 1))
}

/// #3531 review: a second, unpinned CPU read in `Counter::increment` that
/// returns before the add on CPUs other than 0. Both reads sat inside the
/// exempt method, so the census and the shard check accepted it.
#[test]
fn shard_index_check_rejects_a_second_cpu_read_in_increment() {
    let code = path_cache_with(
        "        COUNTERS[cpu].0[self as usize].fetch_add(1, Ordering::Relaxed);",
        "        if crate::task::scheduler::current_cpu() != 0 {\n            return;\n        }\n        \
         COUNTERS[cpu].0[self as usize].fetch_add(1, Ordering::Relaxed);",
    );
    let violations = shard_index_violations("fs/vfs/path_cache.rs", &code, "Counter", "increment");
    assert!(!violations.is_empty(), "the shard check accepts a second CPU read that drops increments");
    assert!(
        !census_reads("fs/vfs/path_cache.rs", &code).is_empty(),
        "the per-CPU census exempts a second CPU read in Counter::increment"
    );
}

/// #3531 review: `Counter::total` summing only the first shard. The check
/// asked only for `COUNTERS.iter()` in the body.
#[test]
fn shard_index_check_rejects_a_total_that_drops_shards() {
    let code = path_cache_with("COUNTERS.iter().fold(", "COUNTERS.iter().take(1).fold(");
    let violations = shard_index_violations("fs/vfs/path_cache.rs", &code, "Counter", "increment");
    assert!(!violations.is_empty(), "the shard check accepts a total that reads one shard");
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

// -------------------------------------------------- the preemptible reach

/// Calls whose argument runs with interrupts masked, besides
/// `without_interrupts`: `with_scheduler_lock` runs its closure inside
/// `without_interrupts` on both architectures (`task/scheduler.rs`), and
/// `with_scheduler` runs its closure under it.
const SCHEDULER_MASKING_CALLS: &[&str] = &["with_scheduler_lock(", "with_scheduler("];

/// `masked_spans` plus the argument spans of `SCHEDULER_MASKING_CALLS`.
fn reach_masked_spans(code: &str) -> Vec<(usize, usize)> {
    let mut spans = masked_spans(code);
    for needle in SCHEDULER_MASKING_CALLS {
        let mut from = 0;
        while let Some(off) = code[from..].find(needle) {
            let at = from + off;
            let open = at + needle.len() - 1;
            from = open + 1;
            if code[..at].ends_with(is_ident) || code[..at].trim_end().ends_with("fn") {
                continue;
            }
            spans.push((open, matching(code, open)));
        }
    }
    spans
}

/// Offsets in `code[from..to]` of per-CPU accessors (`PER_CPU_READS` and
/// `task::thread`'s `current_cpu_thread()`) outside the spans in `spans`.
fn unpinned_in(code: &str, from: usize, to: usize, spans: &[(usize, usize)]) -> Vec<usize> {
    let mut out = Vec::new();
    for accessor in PER_CPU_READS.iter().chain(["current_cpu_thread()"].iter()) {
        let mut at_from = from;
        while let Some(off) = code[at_from..to].find(accessor) {
            let at = at_from + off;
            at_from = at + accessor.len();
            if code[..at].ends_with(is_ident) || code[..at].trim_end().ends_with("fn") {
                continue;
            }
            if !spans.iter().any(|&(open, close)| open < at && at < close) {
                out.push(at);
            }
        }
    }
    out
}

/// A call in source: its path segments, its name, and whether it is a method
/// call (`.name(`).
struct Call {
    at: usize,
    path: Vec<String>,
    name: String,
    method: bool,
}

const NOT_CALLS: &[&str] = &["if", "while", "match", "for", "return", "loop", "in", "as", "let", "move", "unsafe"];

/// The calls in `code[from..to]`: `name(`, `a::b::name(` and `.name(`.
fn calls_in(code: &str, from: usize, to: usize) -> Vec<Call> {
    let mut out = Vec::new();
    for (i, b) in code.as_bytes()[from..to].iter().enumerate() {
        if *b != b'(' {
            continue;
        }
        let paren = from + i;
        let start = code[..paren].rfind(|c: char| !is_ident(c)).map_or(0, |n| n + 1);
        let name = &code[start..paren];
        if name.is_empty()
            || name.starts_with(|c: char| c.is_ascii_uppercase() || c.is_ascii_digit())
            || NOT_CALLS.contains(&name)
            || code[..start].trim_end().ends_with("fn")
        {
            continue;
        }
        let method = code[..start].ends_with('.');
        let mut path = Vec::new();
        let mut cursor = start;
        while code[..cursor].ends_with("::") {
            let seg_end = cursor - 2;
            let seg_start = code[..seg_end].rfind(|c: char| !is_ident(c)).map_or(0, |n| n + 1);
            if seg_start == seg_end {
                break;
            }
            path.insert(0, code[seg_start..seg_end].to_string());
            cursor = seg_start;
        }
        out.push(Call { at: paren, path, name: name.to_string(), method });
    }
    out
}

/// The module path (from the crate root) of `file`, relative to `kernel/src`.
fn module_of(file: &str) -> Vec<String> {
    let stem = file.trim_end_matches(".rs");
    let mut segs: Vec<String> = stem.split('/').map(str::to_string).collect();
    if matches!(segs.last().map(String::as_str), Some("mod" | "lib")) {
        segs.pop();
    }
    segs
}

/// The file (relative to `kernel/src`) that holds module `module`.
fn module_file(module: &[String]) -> Option<String> {
    let src = repo_root().join("kernel/src");
    if module.is_empty() {
        return Some("lib.rs".to_string());
    }
    let joined = module.join("/");
    [format!("{joined}.rs"), format!("{joined}/mod.rs")].into_iter().find(|f| src.join(f).is_file())
}

/// The file a call made in `file` names, before the function is looked up in
/// it. Type segments (`Scheduler::current_cpu_id`) stay in the module found so
/// far; a module imported with `use` is looked up as a child, a sibling, then
/// a crate-root module.
fn resolve_call(file: &str, call: &Call) -> Option<String> {
    if call.method || call.path.is_empty() {
        return Some(file.to_string());
    }
    let current = module_of(file);
    let mut segs = call.path.iter().peekable();
    let mut module = match segs.peek().map(|s| s.as_str()) {
        Some("crate") => {
            segs.next();
            Vec::new()
        }
        Some("self") => {
            segs.next();
            current.clone()
        }
        Some("super") => {
            let mut module = current.clone();
            while segs.peek().is_some_and(|s| *s == "super") {
                segs.next();
                module.pop();
            }
            module
        }
        Some(seg) if seg.starts_with(|c: char| c.is_ascii_lowercase()) => {
            let seg = seg.to_string();
            segs.next();
            let parent = current[..current.len().saturating_sub(1)].to_vec();
            let candidates = [[current.clone(), vec![seg.clone()]].concat(), [parent, vec![seg.clone()]].concat(), vec![seg]];
            candidates.into_iter().find(|m| module_file(m).is_some())?
        }
        _ => current.clone(),
    };
    for seg in segs {
        if !seg.starts_with(|c: char| c.is_ascii_lowercase()) {
            break;
        }
        let next = [module.clone(), vec![seg.clone()]].concat();
        if module_file(&next).is_none() {
            break;
        }
        module = next;
    }
    module_file(&module)
}

/// The bodies of `fn name` in `code` (one per cfg variant), as offset ranges.
fn fn_bodies(code: &str, name: &str) -> Vec<(usize, usize)> {
    let needle = format!("fn {name}");
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(off) = code[from..].find(&needle) {
        let at = from + off;
        from = at + needle.len();
        if code[from..].starts_with(is_ident) || code[..at].ends_with(is_ident) {
            continue;
        }
        let Some(open) = code[at..].find(['{', ';']).map(|n| at + n) else { continue };
        if code.as_bytes()[open] == b'{' {
            out.push((open, matching(code, open)));
        }
    }
    out
}

/// The body ranges of `impl` blocks for `ty` in `code` (`impl Ty`,
/// `impl<..> Ty<..>`, `impl Trait for Ty`).
fn impl_blocks(code: &str, ty: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(off) = code[from..].find("impl") {
        let at = from + off;
        from = at + 4;
        if code[..at].ends_with(is_ident) || code[from..].starts_with(is_ident) {
            continue;
        }
        let Some(open) = code[from..].find(['{', ';']).map(|n| from + n) else { continue };
        if code.as_bytes()[open] != b'{' {
            continue;
        }
        let header = &code[from..open];
        let target = header.rsplit(" for ").next().unwrap_or(header).trim_start();
        let target = target.trim_start_matches(|c: char| c == '<' || c == '>').trim_start();
        let target = if header.trim_start().starts_with('<') {
            // Skip the impl's own generics: `impl<T> Ty<T>`.
            let close = header.find('>').map_or(0, |n| n + 1);
            header[close..].rsplit(" for ").next().unwrap_or("").trim_start()
        } else {
            target
        };
        if target.starts_with(ty) && !target[ty.len()..].starts_with(is_ident) {
            out.push((open, matching(code, open)));
        }
    }
    out
}

/// A function reached from class a's arms: its file, name, the type whose
/// `impl` holds it (for `Type::name(`), and who called it.
struct Reached {
    file: String,
    name: String,
    ty: Option<String>,
    caller: String,
}

impl Reached {
    fn key(&self) -> String {
        match &self.ty {
            Some(ty) => format!("{}::{ty}::{}", self.file, self.name),
            None => format!("{}::{}", self.file, self.name),
        }
    }
}

/// Functions a converted syscall reaches with interrupts enabled (each with
/// its first caller), and the unmasked per-CPU reads in each: from each
/// class-a arm of both dispatchers, the calls at unmasked sites, followed
/// into the files under `kernel/src` they name. A call inside a masked span
/// is not followed, because what it reaches runs pinned to this CPU.
fn preemptible_reach() -> (BTreeMap<String, String>, BTreeMap<String, usize>) {
    let mut codes: BTreeMap<String, String> = BTreeMap::new();
    let mut code_of = |file: &str| -> String {
        codes.entry(file.to_string()).or_insert_with(|| code_only(&source(&format!("kernel/src/{file}")))).clone()
    };
    let target_of = |file: &str, call: Call, caller: String| -> Option<Reached> {
        let ty = call.path.last().filter(|s| s.starts_with(|c: char| c.is_ascii_uppercase())).cloned();
        let ty = ty.filter(|t| t != "Self");
        Some(Reached { file: resolve_call(file, &call)?, name: call.name, ty, caller })
    };
    let mut queue: Vec<Reached> = Vec::new();
    for (file, dispatcher) in
        [("syscall/handler.rs", "rust_syscall_handler"), ("arch_impl/aarch64/syscall_entry.rs", "dispatch_syscall_enum")]
    {
        let code = code_of(file);
        let body = fn_body(&code, dispatcher);
        let base = body.as_ptr() as usize - code.as_ptr() as usize;
        for variant in CLASS_A {
            for expr in arm_texts(body, variant) {
                let from = base + (expr.as_ptr() as usize - body.as_ptr() as usize);
                for call in calls_in(&code, from, from + expr.len()) {
                    queue.extend(target_of(file, call, format!("{file}::{dispatcher} {variant}")));
                }
            }
        }
    }
    let mut reached = BTreeMap::new();
    let mut reads = BTreeMap::new();
    while let Some(next) = queue.pop() {
        let key = next.key();
        if reached.contains_key(&key) {
            continue;
        }
        reached.insert(key.clone(), next.caller.clone());
        if next.name.ends_with("without_interrupts")
            || SCHEDULER_MASKING_CALLS.contains(&format!("{}(", next.name).as_str())
            || NOT_FOLLOWED.iter().any(|(entry, _)| *entry == key)
        {
            continue;
        }
        let code = code_of(&next.file);
        let spans = reach_masked_spans(&code);
        let bodies = match &next.ty {
            Some(ty) => impl_blocks(&code, ty)
                .into_iter()
                .flat_map(|(o, c)| fn_bodies(&code[..c], &next.name).into_iter().filter(move |&(b, _)| b > o))
                .collect(),
            None => fn_bodies(&code, &next.name),
        };
        for (open, close) in bodies {
            let unpinned = unpinned_in(&code, open, close, &spans).len();
            if unpinned > 0 {
                *reads.entry(key.clone()).or_insert(0) += unpinned;
            }
            for call in calls_in(&code, open + 1, close) {
                if spans.iter().any(|&(o, c)| o < call.at && call.at < c) {
                    continue;
                }
                queue.extend(target_of(&next.file, call, key.clone()));
            }
        }
    }
    (reached, reads)
}

/// The call chain from a class-a arm to `key`.
fn chain(reached: &BTreeMap<String, String>, key: &str) -> String {
    let mut out = vec![key.to_string()];
    let mut at = key;
    while let Some(caller) = reached.get(at) {
        out.push(caller.clone());
        at = caller;
    }
    out.join(" <- ")
}

/// Functions the scan reaches but does not enter, and why. The masking
/// primitives (`*without_interrupts`, `SCHEDULER_MASKING_CALLS`) are not
/// entered either: each masks before it reads anything, in `asm!` the scan
/// cannot see.
const NOT_FOLLOWED: &[(&str, &str)] = &[
    (
        "process/mod.rs::manager",
        "masks DAIF with msr daifset (ARM64) or takes preempt_disable (x86) before its first per-CPU read",
    ),
    (
        "arch_impl/aarch64/user_space_probe.rs::syscall_point",
        "the kernel test's probe, compiled only with feature boot_tests; a stale read there can fail only that test",
    ),
];

/// Functions on class a's preemptible path that read per-CPU state with
/// interrupts enabled, and why each read is safe there. 0 entries at this
/// head.
const PREEMPTIBLE_PER_CPU_READS: &[(&str, &str)] = &[];

/// The preemptible path of a converted syscall reads per-CPU state only
/// inside a masked section (§4.5), however many calls deep and in whatever
/// directory. Red when `task::thread::current_thread_cpu_split_ns` reads
/// `current_cpu_thread()` unmasked, as before E2.10a: a preemptible
/// `clock_gettime(CLOCK_THREAD_CPUTIME_ID)` could migrate between the
/// per-CPU read and its use and charge another thread's CPU time.
#[test]
fn class_a_preemptible_path_reads_per_cpu_state_only_masked() {
    let (reached, reads) = preemptible_reach();
    assert!(
        reached.contains_key("task/thread.rs::current_thread_cpu_split_ns"),
        "the scan did not reach the thread CPU-time clock; it is broken:\n  {:?}",
        reached.keys()
    );
    let allowed: BTreeMap<&str, &str> = PREEMPTIBLE_PER_CPU_READS.iter().copied().collect();
    let new: Vec<_> =
        reads.keys().filter(|f| !allowed.contains_key(f.as_str())).map(|f| chain(&reached, f)).collect();
    let unreached: Vec<_> = NOT_FOLLOWED.iter().filter(|(f, _)| !reached.contains_key(*f)).collect();
    assert!(unreached.is_empty(), "boundaries class a no longer reaches (remove them):\n  {unreached:?}");
    let stale: Vec<_> = allowed.keys().filter(|f| !reads.contains_key(**f)).collect();
    assert!(new.is_empty(), "class a reads per-CPU state with interrupts enabled in:\n  {}", new.join("\n  "));
    assert!(stale.is_empty(), "allowlisted functions with no unmasked per-CPU read (remove them):\n  {stale:?}");
}

// ------------------------------------------------- the profiler's tally mask

/// ARM64's IRQ-mask accounting hooks. `opened` runs after each masking DAIF
/// write, `restoring` before each DAIF restore (it calls `opened` when the
/// restore keeps IRQs masked), and `ExceptionStretch::begin` at exception entry.
const MASK_HOOKS: &[&str] = &[
    "arch_impl/aarch64/irq_mask_account.rs::opened",
    "arch_impl/aarch64/irq_mask_account.rs::restoring",
    "arch_impl/aarch64/irq_mask_account.rs::ExceptionStretch::begin",
];

/// The functions reachable from `file::name` through calls the scan resolves
/// (each with its first caller), entering masked sections too, and each call
/// made inside that reach to a `MASK_HOOKS` entry, as its call chain.
fn hook_reach(file: &str, name: &str) -> (BTreeMap<String, String>, Vec<String>) {
    let mut codes: BTreeMap<String, String> = BTreeMap::new();
    let mut queue = vec![Reached { file: file.to_string(), name: name.to_string(), ty: None, caller: "start".into() }];
    let mut reached = BTreeMap::new();
    let mut reentries = Vec::new();
    while let Some(next) = queue.pop() {
        let key = next.key();
        if reached.contains_key(&key) {
            continue;
        }
        reached.insert(key.clone(), next.caller.clone());
        let code = codes
            .entry(next.file.clone())
            .or_insert_with(|| code_only(&source(&format!("kernel/src/{}", next.file))))
            .clone();
        let bodies: Vec<(usize, usize)> = match &next.ty {
            Some(ty) => impl_blocks(&code, ty)
                .into_iter()
                .flat_map(|(o, c)| fn_bodies(&code[..c], &next.name).into_iter().filter(move |&(b, _)| b > o))
                .collect(),
            None => fn_bodies(&code, &next.name),
        };
        for (open, close) in bodies {
            for call in calls_in(&code, open + 1, close) {
                let ty = call.path.last().filter(|s| s.starts_with(|c: char| c.is_ascii_uppercase())).cloned();
                let ty = ty.filter(|t| t != "Self");
                let Some(target_file) = resolve_call(&next.file, &call) else { continue };
                let target = Reached { file: target_file, name: call.name, ty, caller: key.clone() };
                if MASK_HOOKS.contains(&target.key().as_str()) {
                    reentries.push(format!("{} <- {}", target.key(), chain(&reached, &key)));
                }
                queue.push(target);
            }
        }
    }
    (reached, reentries)
}

/// The IRQ-mask accounting hook counts each stretch it opens
/// (`profile::tally(TALLY_IRQ_MASK)` under feature `profile`). Red at #3531's
/// 2b50c510c: `profile::tally_add` masked through `arch_without_interrupts`,
/// whose ARM64 mask calls `opened` again, so the hook recursed without bound
/// on its first call, the profiler's `TABLES` IrqSpinLock mask included.
#[test]
fn irq_mask_hook_tally_does_not_reenter_mask_accounting() {
    let (reached, reentries) = hook_reach("arch_impl/aarch64/irq_mask_account.rs", "opened");
    assert!(
        reached.contains_key("profile/mod.rs::tally_add"),
        "the scan did not reach profile::tally_add from the hook; it is broken:\n  {:?}",
        reached.keys()
    );
    assert!(
        reentries.is_empty(),
        "irq_mask_account::opened reaches a mask-accounting hook again:\n  {}",
        reentries.join("\n  ")
    );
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
