//! A direct read's frame lookups (`kernel/src/memory/user_target.rs`) run
//! with the address space's mapping lock held shared. A fork takes its copy
//! claim (`memory::fork_copy`) before it asks for that lock exclusive, and
//! keeps the claim while it waits. So a holder of the mapping lock that waits
//! for the claim to end waits for itself: the reader spins at a raised
//! preemption depth and the fork waits for the lock with no end (PR #3615 review).
//!
//! The check finds the `ProcessPageTable` methods in
//! `kernel/src/memory/process_memory.rs` that wait for a fork's copy, either
//! itself (`await_copy`) or through another such method, and refuses a call
//! to any of them from `user_target.rs` and from the older mapping-lock
//! holders the same review named: the ARM64 copy-on-write fault, madvise's
//! range check and mincore; then the x86 copy-on-write fault and the sites
//! issue #3616 lists (the futex shared key, the anonymous fault's checks, the
//! shm fault and populate, madvise populate and mprotect).
use std::{collections::BTreeSet, fs, path::PathBuf};

fn root() -> PathBuf {
    let source = PathBuf::from(file!());
    let source = if source.is_absolute() { source } else { std::env::current_dir().unwrap().join(source) };
    source.parent().unwrap().parent().unwrap().to_path_buf()
}

/// The file at `path` under the repository root, without line comments.
fn code(path: &str) -> String {
    let source = fs::read_to_string(root().join(path)).unwrap();
    source.lines().map(|line| line.split("//").next().unwrap_or("")).collect::<Vec<_>>().join("\n")
}

/// The text of the function whose `fn` keyword is at `start`, through its
/// body's closing brace. A declaration without a body has no text.
fn span(source: &str, start: usize) -> Option<&str> {
    let open = start + source[start..].find(['{', ';'])?;
    if source.as_bytes()[open] == b';' {
        return None;
    }
    let mut depth = 0usize;
    for (at, byte) in source[open..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&source[start..open + at + 1]);
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced braces")
}

/// Each function in `source` as (name, text from `fn` to its body's closing brace).
fn functions(source: &str) -> Vec<(String, &str)> {
    let mut found = Vec::new();
    let mut search = 0;
    while let Some(offset) = source[search..].find("fn ") {
        let start = search + offset;
        search = start + 3;
        if start > 0 && (source.as_bytes()[start - 1].is_ascii_alphanumeric() || source.as_bytes()[start - 1] == b'_') {
            continue;
        }
        let name: String = source[search..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        if let Some(text) = span(source, start) {
            found.push((name, text));
        }
    }
    found
}

/// The one function named `name` in `source`.
fn function<'a>(source: &'a str, name: &str) -> &'a str {
    let pattern = format!("fn {name}(");
    let mut starts = source.match_indices(&pattern).map(|(at, _)| at);
    let start = starts.next().unwrap_or_else(|| panic!("no fn {name}"));
    assert!(starts.next().is_none(), "more than one fn {name}");
    span(source, start).unwrap_or_else(|| panic!("fn {name} has no body"))
}

/// The `ProcessPageTable` methods that wait for a fork's copy, directly or
/// through another such method.
fn waiting_readers(methods: &[(String, &str)]) -> BTreeSet<String> {
    let mut waiting: BTreeSet<String> = BTreeSet::new();
    loop {
        let before = waiting.len();
        for (name, body) in methods {
            if name == "await_copy" || waiting.contains(name) {
                continue;
            }
            let waits = body.contains("self.await_copy()")
                || waiting.iter().any(|other| body.contains(&format!("self.{other}(")));
            if waits {
                waiting.insert(name.clone());
            }
        }
        if waiting.len() == before {
            break;
        }
    }
    assert!(
        waiting.contains("get_page_info") && waiting.contains("translate_page") && waiting.contains("translate"),
        "the scan no longer finds ProcessPageTable's waiting readers: {waiting:?}"
    );
    assert!(!waiting.contains("leaf_under_mapping_lock"), "the mapping-lock lookup waits for a fork copy");
    waiting
}

/// The waiting readers `text` calls.
fn waits_in<'a>(waiting: &'a BTreeSet<String>, text: &str) -> Vec<&'a String> {
    waiting.iter().filter(|name| text.contains(&format!(".{name}("))).collect()
}

#[test]
fn a_direct_read_never_waits_for_a_fork_copy_under_the_mapping_lock() {
    let tables = code("kernel/src/memory/process_memory.rs");
    let target = code("kernel/src/memory/user_target.rs");
    let waiting = waiting_readers(&functions(&tables));

    let called = waits_in(&waiting, &target);
    assert!(
        called.is_empty(),
        "user_target.rs holds the mapping lock and calls readers that wait for a fork copy: {called:?}"
    );
    assert!(
        target.contains(".leaf_under_mapping_lock("),
        "user_target.rs resolves frames with the lookup valid under the mapping lock"
    );
}

#[test]
fn older_mapping_lock_holders_never_wait_for_a_fork_copy() {
    let tables = code("kernel/src/memory/process_memory.rs");
    let waiting = waiting_readers(&functions(&tables));
    assert!(
        waiting.contains("next_mapped_page") && !waiting.contains("next_mapped_page_under_mapping_lock"),
        "the mapping-lock walk waits for a fork copy, or the scan no longer finds the waiting walk: {waiting:?}"
    );

    // Each site holds the mapping lock where it reads the tables, and names
    // the call its lookup goes through, so the check cannot pass by a rename.
    // The first three are #3617's; the rest are the x86 copy-on-write fault
    // (#3617 review) and the point lookups #3616 lists.
    let sites = [
        ("the ARM64 copy-on-write fault", "kernel/src/arch_impl/aarch64/exception.rs", "handle_cow_fault_arm64", ".resolve_cow_write("),
        ("madvise's range check", "kernel/src/syscall/memory_advice.rs", "covered", ".leaf_under_mapping_lock("),
        ("mincore", "kernel/src/syscall/memory_advice.rs", "sys_mincore", ".leaf_under_mapping_lock("),
        ("the x86 copy-on-write fault", "kernel/src/interrupts.rs", "resolve_cow_write", ".leaf_under_mapping_lock("),
        ("the futex shared-word key", "kernel/src/syscall/futex.rs", "futex_place", ".leaf_under_mapping_lock("),
        ("the anonymous fault's install check", "kernel/src/memory/anon_map.rs", "mapped", ".leaf_under_mapping_lock("),
        ("the anonymous fault's reservation check", "kernel/src/memory/anon_map.rs", "reserved_page_absent", "reserved_and_absent("),
        ("the reservation check", "kernel/src/memory/anon_map.rs", "reserved_and_absent", ".leaf_under_mapping_lock("),
        ("the shm fault", "kernel/src/ipc/shmem/fault.rs", "resolve_page", ".leaf_under_mapping_lock("),
        ("shm populate", "kernel/src/ipc/shmem.rs", "populate_page", ".leaf_under_mapping_lock("),
        ("shm mprotect", "kernel/src/ipc/shmem.rs", "protect_page", ".leaf_under_mapping_lock("),
        ("madvise populate", "kernel/src/syscall/memory_advice.rs", "populate_page", ".leaf_under_mapping_lock("),
        ("madvise's discard", "kernel/src/syscall/memory_advice.rs", "dontneed_pass", ".leaf_under_mapping_lock("),
        ("mprotect", "kernel/src/syscall/mmap.rs", "sys_mprotect", ".next_mapped_page_under_mapping_lock("),
        ("mprotect's file part", "kernel/src/memory/file_map.rs", "protect_prepare", ".next_mapped_page_under_mapping_lock("),
        ("mprotect's file commit", "kernel/src/memory/file_map.rs", "protect_commit", ".next_mapped_page_under_mapping_lock("),
    ];
    for (site, path, name, lookup) in sites {
        let source = code(path);
        let body = function(&source, name);
        let called = waits_in(&waiting, body);
        assert!(
            called.is_empty(),
            "{site} holds the mapping lock and calls readers that wait for a fork copy: {called:?}"
        );
        assert!(body.contains(lookup), "{site} no longer reads the tables through {lookup}");
    }
}

/// `ProcessPageTable`'s fork-copy checks are `fork_copy::CopyChecked`'s
/// default bodies, which `tools/pagetable-host-tests` drives on a host table.
/// The kernel's table supplies only its root; an inherent method of either
/// name would take precedence over the trait's and leave the host checks
/// driving code the kernel does not run.
#[test]
fn the_table_runs_the_copy_checks_the_host_checks_drive() {
    let tables = code("kernel/src/memory/process_memory.rs");
    let start = tables
        .find("impl CopyChecked for ProcessPageTable")
        .expect("ProcessPageTable no longer implements fork_copy::CopyChecked");
    let implementation = span(&tables, start).expect("the CopyChecked impl has no body");
    let supplied: Vec<String> = functions(implementation).into_iter().map(|(name, _)| name).collect();
    assert_eq!(supplied, ["copy_root"], "ProcessPageTable overrides CopyChecked's checks");
    for (name, _) in functions(&tables) {
        assert!(
            name != "assert_not_copying" && name != "await_copy",
            "process_memory.rs defines its own {name}, which shadows CopyChecked's"
        );
    }
    let checks = code("kernel/src/memory/fork_copy.rs");
    let trait_start = checks.find("trait CopyChecked").expect("fork_copy::CopyChecked is gone");
    let defaults = span(&checks, trait_start).expect("CopyChecked has no body");
    assert!(function(defaults, "assert_not_copying").contains("assert_no_copy("));
    assert!(function(defaults, "await_copy").contains("wait_for_copy("));
}
