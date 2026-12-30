//! E2.8 (docs/plans/e2-sleepable-contexts.md §5.1 and the E2.8 section): page
//! faults and signal-frame writes leave PROCESS_MANAGER.
//!
//! - The fault paths in `interrupts.rs`, `arch_impl/aarch64/exception.rs`,
//!   `memory/anon_map.rs` and `memory/file_map.rs`, with the same-file
//!   functions they call, name neither PROCESS_MANAGER nor its acquisitions
//!   (`manager()`, `try_manager`, `poll_manager`, `with_process_manager`)
//!   nor `find_process_by_cr3*`.
//! - The fault paths sleep only in `AddressSpaceCore::resolve_fault` (E2.9):
//!   no handler or lookup calls `park::wait` or takes the mapping lock with a
//!   sleeping acquisition, and each architecture's fault paths reach the lock
//!   through `memory::fault::resolve`. (E2.8's version pinned the bounded
//!   `fault_mapping` try, which E2.9 keeps for atomic faults only.)
//! - A signal frame is written only after PROCESS_MANAGER is released: the
//!   frame writers (found by the user-memory write they reach, not by name)
//!   take no `Process`, reach no PROCESS_MANAGER acquisition, and no caller
//!   calls one while a process-manager guard's block is open and undropped.
//!
//! Check-first or guard. Against the parent tree (c815da40d) these fail on
//! the property: the PROCESS_MANAGER names, the bounded try, and both frame
//! checks, which name the parent's own writers (`deliver_pending_signals`,
//! `deliver_caught_signal_on_syscall_return`) called with `manager_guard`
//! held. `fault_paths_sleep_only_through_resolve_fault` passes on the parent, whose fault paths
//! did not sleep either: it is a guard. `the_fault_try_never_parks` reads a
//! file the parent does not have: it is a guard of the core's try, whose
//! behaviour `tools/pagetable-host-tests` drives.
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
        roots: &["handle_cow_fault", "file_mapping_fault", "handle_stack_growth", "copy_fault_raced_mapping"],
        takes_mapping_lock: true,
    },
    FaultPath {
        file: "kernel/src/arch_impl/aarch64/exception.rs",
        roots: &[
            "file_mapping_fault",
            "handle_stack_growth_arm64",
            "handle_cow_fault_arm64",
            "fault_raced_mapping",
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
fn fault_paths_sleep_only_through_resolve_fault() {
    // E2.9 lets a fault park, in `AddressSpaceCore::resolve_fault` alone: the
    // handlers and the lookups they run under the mapping lock do not.
    let found: Vec<String> = FAULT_PATHS.iter().flat_map(|p| violations(p, SLEEPING_NAMES)).collect();
    assert!(found.is_empty(), "fault paths may sleep outside resolve_fault:\n{}", found.join("\n"));
}

#[test]
fn each_architecture_takes_the_mapping_lock_through_resolve_fault() {
    for path in FAULT_PATHS.iter().filter(|p| p.takes_mapping_lock) {
        let code = code_only(&repo_text(path.file));
        for root in path.roots {
            let reaches = closure(&code, &[root])
                .iter()
                .any(|(_, body)| body.contains("memory::fault::resolve(") || body.contains("memory::fault::mapping_fault("));
            assert!(reaches, "{}: `{root}` does not resolve through `memory::fault`", path.file);
            assert!(
                !closure(&code, &[root]).iter().any(|(_, body)| body.contains("fault_mapping(")),
                "{}: `{root}` takes the mapping lock itself",
                path.file
            );
        }
    }
    let binding = code_only(&repo_text("kernel/src/memory/fault.rs"));
    let resolve = fn_bodies(&binding, "resolve");
    assert_eq!(resolve.len(), 1, "one memory::fault::resolve");
    assert!(resolve[0].contains(".resolve_fault("), "memory::fault::resolve goes through resolve_fault");
    let mapping = fn_bodies(&binding, "mapping_fault");
    assert_eq!(mapping.len(), 1, "one memory::fault::mapping_fault");
    // It also reads pages, and that read's wait for memory is in the core.
    assert!(mapping[0].contains(".resolve_fault_then("), "mapping_fault goes through resolve_fault_then");
    let core = code_only(&repo_text("kernel/src/memory/address_space_core.rs"));
    for entry in ["resolve_fault", "resolve_fault_then"] {
        let bodies = fn_bodies(&core, entry);
        assert_eq!(bodies.len(), 1, "one {entry}");
        assert!(bodies[0].contains("self.resolve_within("), "{entry} goes through resolve_within");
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

/// The file whose functions write signal frames to user memory.
const DELIVERY: &str = "kernel/src/signal/delivery.rs";

/// Calls that write user memory. A frame writer is a function of `DELIVERY`
/// whose same-file closure reaches one, whatever it is named, so the parent
/// tree's writers (`deliver_pending_signals`, `RowTarget`,
/// `write_signal_stack`) count as well as this tree's.
const USER_WRITES: &[&str] = &["write_user_bytes_nofault(", "write_user_memory(", "prepare_write(", "copy_to_user("];

/// The return paths that deliver a caught signal, and so write frames.
const FRAME_CALLERS: &[(&str, &str)] = &[
    ("kernel/src/syscall/handler.rs", "deliver_signals_on_syscall_return"),
    // E2.9: the interrupt returns write no frame; the return-to-user
    // continuation does (`signal::user_work`), and on ARM64 it runs the
    // syscall return's writer below.
    ("kernel/src/signal/user_work.rs", "deliver_x86"),
    ("kernel/src/arch_impl/aarch64/syscall_entry.rs", "deliver_signals_aarch64"),
];

/// The functions of `code` that reach a user-memory write in their closure.
fn frame_writers(code: &str) -> BTreeSet<String> {
    defined_fns(code)
        .into_iter()
        .filter(|name| !fn_bodies(code, name).is_empty())
        .filter(|name| closure(code, &[name]).iter().any(|(_, body)| USER_WRITES.iter().any(|w| body.contains(w))))
        .collect()
}

/// The offsets in `body` of calls to `DELIVERY`'s function `name`: through
/// a `delivery::` path or bare, not another type's method or function.
fn calls(body: &str, name: &str) -> Vec<usize> {
    let bytes = body.as_bytes();
    body.match_indices(name)
        .map(|(at, _)| at)
        .filter(|&at| (at == 0 || !is_ident(bytes[at - 1])) && bytes.get(at + name.len()) == Some(&b'('))
        .filter(|&at| !body[..at].ends_with("fn "))
        .filter(|&at| {
            let before = &body[..at];
            before.ends_with("delivery::") || !(before.ends_with("::") || before.ends_with('.'))
        })
        .collect()
}

/// Whether the block open at `from` is still open at `to`.
fn open_through(body: &str, from: usize, to: usize) -> bool {
    let mut depth = 0i64;
    for &b in body[from..to].as_bytes() {
        match b {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

/// The process-manager guards of `body` still held at `at`: bound before it,
/// in a block still open there, with no `drop` of them in such a block.
fn guards_held_at(body: &str, at: usize) -> Vec<String> {
    pm_guards(body)
        .into_iter()
        .filter(|(acquired, _)| *acquired < at && open_through(body, *acquired, at))
        .filter(|(acquired, guard)| {
            let drop_call = format!("drop({guard})");
            !body[*acquired..at]
                .match_indices(&drop_call)
                .any(|(offset, _)| open_through(body, acquired + offset, at))
        })
        .map(|(_, guard)| guard)
        .collect()
}

#[test]
fn frame_writers_take_no_process_and_reach_no_process_manager() {
    let code = code_only(&repo_text(DELIVERY));
    let writers = frame_writers(&code);
    assert!(!writers.is_empty(), "{DELIVERY}: no function writes user memory");
    let mut found = Vec::new();
    for writer in &writers {
        for (function, body) in closure(&code, &[writer]) {
            let signature = &body[..body.find('{').unwrap()];
            if signature.contains("Process") {
                found.push(format!("frame writer `{writer}`: `{function}` takes a process row"));
            }
            for name in PROCESS_MANAGER_NAMES.iter().chain([".page_table"].iter()) {
                if body.contains(name) {
                    found.push(format!("frame writer `{writer}`: `{function}` names `{name}`"));
                }
            }
        }
    }
    found.sort();
    found.dedup();
    assert!(found.is_empty(), "{DELIVERY}: frame writers reach a process row or PROCESS_MANAGER:\n{}", found.join("\n"));
}

#[test]
fn every_frame_write_follows_the_process_manager_release() {
    let writers = frame_writers(&code_only(&repo_text(DELIVERY)));
    let mut found = Vec::new();
    for (file, caller) in FRAME_CALLERS {
        let code = code_only(&repo_text(file));
        let bodies = fn_bodies(&code, caller);
        assert!(!bodies.is_empty(), "{file}: `{caller}` not found");
        let mut writes = 0;
        for body in bodies {
            for writer in &writers {
                for call in calls(body, writer) {
                    writes += 1;
                    for guard in guards_held_at(body, call) {
                        found.push(format!("{file}: `{caller}` calls frame writer `{writer}` with `{guard}` held"));
                    }
                }
            }
        }
        assert!(writes > 0, "{file}: `{caller}` reaches no frame writer");
    }
    assert!(found.is_empty(), "signal frames written under PROCESS_MANAGER:\n{}", found.join("\n"));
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

    // A frame writer is found by what it reaches, not by its name.
    let delivery = code_only(
        "fn plan() { pick(); }\nfn pick() {}\nfn put() { via(); }\nfn via() { t.write_user_memory(a, b); }",
    );
    assert_eq!(frame_writers(&delivery), BTreeSet::from(["put".to_string(), "via".to_string()]));

    // A drop in a branch that leaves does not release the guard at a later
    // call; a drop in the enclosing block does, and a guard whose block
    // closed is not held.
    let body = "fn r() {\n let mut g = crate::process::try_manager();\n if x { drop(g); exit(); }\n put();\n}";
    assert_eq!(guards_held_at(body, body.find("put(").unwrap()), vec!["g".to_string()]);
    let body = "fn r() {\n let mut g = crate::process::try_manager();\n plan();\n drop(g);\n put();\n}";
    assert!(guards_held_at(body, body.find("put(").unwrap()).is_empty());
    let body = "fn r() {\n { let g = crate::process::poll_manager(); plan(); }\n put();\n}";
    assert!(guards_held_at(body, body.find("put(").unwrap()).is_empty());
}
