//! E2.8 (docs/plans/e2-sleepable-contexts.md §5.1 and the E2.8 section): page
//! faults and signal-frame writes leave PROCESS_MANAGER.
//!
//! - The fault paths in `interrupts.rs`, `arch_impl/aarch64/exception.rs`,
//!   `memory/anon_map.rs` and `memory/file_map.rs`, with the same-file
//!   functions they call, name neither PROCESS_MANAGER nor its acquisitions
//!   (`manager()`, `try_manager`, `poll_manager`, `with_process_manager`)
//!   nor `find_process_by_cr3*`.
//! - No E2.8 fault path sleeps: no path calls `park::wait` or takes the mapping
//!   lock with a sleeping acquisition, and each architecture's fault paths
//!   take it through the bounded `fault_mapping` try.
//! - A signal frame is written only after PROCESS_MANAGER is released: the
//!   frame writers take no `Process`, reach no PROCESS_MANAGER acquisition,
//!   and each caller drops its process-manager guard before it writes.
//!
//! Host-side only: a text read of the tree.
//! Run: `cargo test --test fault_lock_order_structure`.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

fn repo_text(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|_| panic!("read {relative}"))
}

/// The source with comments, string and character literals blanked to
/// spaces, so a name in prose does not count. Lengths and offsets are kept.
fn code_only(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                out[i] = b' ';
                i += 1;
            }
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let mut depth = 0usize;
            while i < bytes.len() {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    depth += 1;
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    depth -= 1;
                    out[i] = b' ';
                    out[i + 1] = b' ';
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if bytes[i] != b'\n' {
                        out[i] = b' ';
                    }
                    i += 1;
                }
            }
        } else if b == b'"' {
            // A raw string's opening `r#"` is handled by the quote alone,
            // which is enough for this tree's few raw strings.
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
            i += 1;
        } else if b == b'\''
            && bytes.get(i + 2) == Some(&b'\'')
            || (b == b'\'' && bytes.get(i + 1) == Some(&b'\\') && bytes.get(i + 3) == Some(&b'\''))
        {
            let end = if bytes.get(i + 1) == Some(&b'\\') { i + 3 } else { i + 2 };
            for slot in out.iter_mut().take(end).skip(i + 1) {
                *slot = b' ';
            }
            i = end + 1;
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).expect("blanking keeps UTF-8 boundaries")
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The bodies of each `fn name` in `code` (several under different cfgs).
fn fn_bodies<'a>(code: &'a str, name: &str) -> Vec<&'a str> {
    let needle = format!("fn {name}");
    let bytes = code.as_bytes();
    let mut bodies = Vec::new();
    let mut from = 0;
    while let Some(at) = code[from..].find(&needle) {
        let start = from + at;
        from = start + needle.len();
        if start > 0 && is_ident(bytes[start - 1]) {
            continue;
        }
        let after = start + needle.len();
        if bytes.get(after).is_some_and(|&b| is_ident(b)) {
            continue;
        }
        // The body opens at the first `{` past the signature, which may
        // carry generic bounds but no braces before the body.
        let Some(open) = code[after..].find(['{', ';']).map(|o| after + o) else {
            continue;
        };
        if bytes[open] == b';' {
            continue;
        }
        let mut depth = 0usize;
        let mut end = open;
        for (offset, &b) in bytes[open..].iter().enumerate() {
            match b {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + offset;
                        break;
                    }
                }
                _ => {}
            }
        }
        bodies.push(&code[start..=end]);
    }
    bodies
}

/// The names of the functions defined in `code`.
fn defined_fns(code: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let bytes = code.as_bytes();
    let mut from = 0;
    while let Some(at) = code[from..].find("fn ") {
        let start = from + at;
        from = start + 3;
        if start > 0 && is_ident(bytes[start - 1]) {
            continue;
        }
        let name: String = code[start + 3..].chars().take_while(|&c| c.is_ascii_alphanumeric() || c == '_').collect();
        if !name.is_empty() {
            names.insert(name);
        }
    }
    names
}

/// `roots` with each same-file function they call, transitively: a call is
/// a defined function's name followed by `(` that is not itself a definition
/// and not a method of another type (`x.name(` counts, `Other::name(` does
/// not unless the root's file defines `name` and the path is `Self` or a
/// bare call).
fn closure<'a>(code: &'a str, roots: &[&str]) -> Vec<(String, &'a str)> {
    let defined = defined_fns(code);
    let mut seen = BTreeSet::new();
    let mut queue: Vec<String> = roots.iter().map(|r| r.to_string()).collect();
    let mut out = Vec::new();
    while let Some(name) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let bodies = fn_bodies(code, &name);
        assert!(!bodies.is_empty(), "fault path function `{name}` not found");
        for body in bodies {
            let bytes = body.as_bytes();
            for callee in &defined {
                let mut from = 0;
                while let Some(at) = body[from..].find(callee.as_str()) {
                    let start = from + at;
                    from = start + callee.len();
                    if start > 0 && is_ident(bytes[start - 1]) {
                        continue;
                    }
                    let end = start + callee.len();
                    if bytes.get(end) != Some(&b'(') {
                        continue;
                    }
                    if body[..start].ends_with("fn ") {
                        continue;
                    }
                    // `crate::other::name(` is another file's function.
                    if body[..start].ends_with("::") && !body[..start].ends_with("Self::") {
                        continue;
                    }
                    queue.push(callee.clone());
                }
            }
            out.push((name.clone(), body));
        }
    }
    out
}

/// A fault path: a file and the functions that resolve faults in it.
struct FaultPath {
    file: &'static str,
    roots: &'static [&'static str],
    /// Whether this file's paths take the mapping lock themselves, rather
    /// than being handed a held one by an architecture's handler.
    takes_mapping_lock: bool,
}

const FAULT_PATHS: &[FaultPath] = &[
    FaultPath {
        file: "kernel/src/interrupts.rs",
        roots: &["handle_cow_fault", "file_mapping_fault", "handle_stack_growth"],
        takes_mapping_lock: true,
    },
    FaultPath {
        file: "kernel/src/arch_impl/aarch64/exception.rs",
        roots: &[
            "file_mapping_fault",
            "handle_stack_growth_arm64",
            "handle_cow_fault_arm64",
            "el0_fault_raced_mapping",
        ],
        takes_mapping_lock: true,
    },
    FaultPath {
        file: "kernel/src/memory/anon_map.rs",
        roots: &["handle_fault"],
        takes_mapping_lock: false,
    },
    FaultPath {
        file: "kernel/src/memory/file_map.rs",
        roots: &["handle_fault", "resolve_page"],
        takes_mapping_lock: false,
    },
];

/// Names a fault path may not contain.
const PROCESS_MANAGER_NAMES: &[&str] = &[
    "PROCESS_MANAGER",
    "ProcessManager",
    "process::manager(",
    "try_manager(",
    "poll_manager(",
    "with_process_manager(",
    "manager_for_address_space(",
    "find_process_by_cr3",
    "fault_manager(",
];

/// Calls through which a fault path could sleep.
const SLEEPING_NAMES: &[&str] = &["park::wait", ".read()", ".write()", "lock_interruptible("];

fn violations(path: &FaultPath, names: &[&str]) -> Vec<String> {
    let code = code_only(&repo_text(path.file));
    let mut found = Vec::new();
    for (function, body) in closure(&code, path.roots) {
        for name in names {
            if body.contains(name) {
                found.push(format!("{}: `{function}` names `{name}`", path.file));
            }
        }
    }
    found
}

#[test]
fn fault_paths_do_not_name_the_process_manager() {
    let found: Vec<String> = FAULT_PATHS.iter().flat_map(|p| violations(p, PROCESS_MANAGER_NAMES)).collect();
    assert!(found.is_empty(), "fault paths still reach PROCESS_MANAGER:\n{}", found.join("\n"));
}

#[test]
fn fault_paths_do_not_sleep() {
    let found: Vec<String> = FAULT_PATHS.iter().flat_map(|p| violations(p, SLEEPING_NAMES)).collect();
    assert!(found.is_empty(), "fault paths may sleep:\n{}", found.join("\n"));
}

#[test]
fn each_architecture_takes_the_mapping_lock_with_the_bounded_try() {
    for path in FAULT_PATHS.iter().filter(|p| p.takes_mapping_lock) {
        let code = code_only(&repo_text(path.file));
        let bodies = closure(&code, path.roots);
        for root in path.roots {
            let reaches = bodies.iter().any(|(function, body)| {
                (function == root || closure(&code, &[root]).iter().any(|(f, _)| f == function))
                    && body.contains("fault_mapping(")
            });
            assert!(reaches, "{}: `{root}` does not take the mapping lock through `fault_mapping`", path.file);
        }
        // The bounded try is the whole wait: a lock that stays busy refaults
        // (the plan's bounded retry, then a refault), so the architecture's
        // wrapper around the core's try does not loop on it.
        let wrappers = fn_bodies(&code, "fault_mapping");
        assert!(!wrappers.is_empty(), "{}: no `fault_mapping` wrapper", path.file);
        for wrapper in wrappers {
            for word in ["loop", "while", "for"] {
                let looping = wrapper
                    .match_indices(word)
                    .any(|(at, _)| {
                        let bytes = wrapper.as_bytes();
                        (at == 0 || !is_ident(bytes[at - 1]))
                            && bytes.get(at + word.len()).is_some_and(|&b| !is_ident(b))
                    });
                assert!(!looping, "{}: `fault_mapping` loops (`{word}`) around the bounded try", path.file);
            }
        }
    }
}

#[test]
fn the_fault_try_never_parks() {
    let code = code_only(&repo_text("kernel/src/memory/address_space_core.rs"));
    // Both fault entries (kernel-mode and user-mode) are the one bounded try.
    for entry in ["fault_mapping", "fault_mapping_or_yield"] {
        let bodies = fn_bodies(&code, entry);
        assert_eq!(bodies.len(), 1, "one {entry}");
        assert!(bodies[0].contains("fault_try("), "{entry} goes through fault_try");
    }
    let bodies = fn_bodies(&code, "fault_try");
    assert_eq!(bodies.len(), 1, "one fault_try");
    let body = bodies[0];
    assert!(body.contains("try_read"), "fault_try takes the lock with a try_read");
    for name in SLEEPING_NAMES.iter().chain(["park(", ".read("].iter()) {
        assert!(!body.contains(name), "fault_try calls `{name}`");
    }
    assert!(body.contains("FAULT_LOCK_TRIES"), "fault_try's tries are bounded");
}

/// The functions that write a signal frame to user memory, by file.
const FRAME_WRITERS: &[(&str, &[&str])] = &[("kernel/src/signal/delivery.rs", &["install_planned_frame"])];

/// The return paths that deliver a caught signal, and so write frames.
const FRAME_CALLERS: &[(&str, &str)] = &[
    ("kernel/src/syscall/handler.rs", "deliver_signals_on_syscall_return"),
    ("kernel/src/interrupts/context_switch.rs", "deliver_signals_on_user_return"),
    ("kernel/src/arch_impl/aarch64/context_switch.rs", "check_and_deliver_signals_for_current_thread_arm64"),
    ("kernel/src/arch_impl/aarch64/syscall_entry.rs", "deliver_signals_aarch64"),
];

#[test]
fn frame_writers_take_no_process_and_reach_no_process_manager() {
    for (file, writers) in FRAME_WRITERS {
        let code = code_only(&repo_text(file));
        for writer in *writers {
            for (function, body) in closure(&code, &[writer]) {
                let signature = &body[..body.find('{').unwrap()];
                assert!(
                    !signature.contains("Process"),
                    "{file}: frame writer `{function}` takes a process row"
                );
                for name in PROCESS_MANAGER_NAMES
                    .iter()
                    .chain(["prepare_write(", "write_user_memory(", ".page_table"].iter())
                {
                    assert!(!body.contains(name), "{file}: frame writer `{function}` names `{name}`");
                }
            }
        }
    }
    // No other path writes a frame through the process row's table.
    let delivery = code_only(&repo_text("kernel/src/signal/delivery.rs"));
    for name in ["write_signal_stack", "RowTarget", "anon_map::prepare_write"] {
        assert!(!delivery.contains(name), "signal delivery still has `{name}`");
    }
}

/// The guard variable bound by a process-manager acquisition in `body`.
fn pm_guards(body: &str) -> Vec<(usize, String)> {
    let mut guards = Vec::new();
    for acquisition in ["process::manager()", "try_manager()", "poll_manager()"] {
        let mut from = 0;
        while let Some(at) = body[from..].find(acquisition) {
            let start = from + at;
            from = start + acquisition.len();
            let line_start = body[..start].rfind('\n').map_or(0, |n| n + 1);
            let line = &body[line_start..start];
            if let Some(let_at) = line.find("let ") {
                let binding = line[let_at + 4..].trim_start_matches("mut ").trim();
                let name: String = binding.chars().take_while(|&c| c.is_ascii_alphanumeric() || c == '_').collect();
                if !name.is_empty() {
                    guards.push((start, name));
                }
            }
        }
    }
    guards
}

#[test]
fn every_frame_write_follows_the_process_manager_release() {
    for (file, caller) in FRAME_CALLERS {
        let code = code_only(&repo_text(file));
        let bodies = fn_bodies(&code, caller);
        assert!(!bodies.is_empty(), "{file}: `{caller}` not found");
        let mut writes = 0;
        for body in bodies {
            let guards = pm_guards(body);
            let mut from = 0;
            while let Some(at) = body[from..].find("install_planned_frame(") {
                let call = from + at;
                from = call + 1;
                writes += 1;
                for (acquired, guard) in guards.iter().filter(|(a, _)| *a < call) {
                    let released = body[*acquired..call].contains(&format!("drop({guard})"));
                    assert!(
                        released,
                        "{file}: `{caller}` writes a frame with `{guard}` (PROCESS_MANAGER) still held"
                    );
                }
            }
        }
        assert!(writes > 0, "{file}: `{caller}` writes no frame through `install_planned_frame`");
    }
}

#[test]
fn the_scanner_sees_a_violation() {
    let code = code_only(
        "fn a() { b(); }\nfn b() { let g = crate::process::manager(); // poll_manager()\n }\nfn c() { poll_manager(); }",
    );
    let bodies = closure(&code, &["a"]);
    assert_eq!(bodies.len(), 2, "a reaches b, not c");
    assert!(bodies.iter().any(|(_, body)| body.contains("process::manager(")));
    assert!(!bodies.iter().any(|(_, body)| body.contains("poll_manager(")), "comments are blanked");
    let guards = pm_guards("fn x() {\n let mut guard = crate::process::try_manager();\n install_planned_frame(); }");
    assert_eq!(guards.len(), 1);
    assert_eq!(guards[0].1, "guard");
}
