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
//! to any of them from `user_target.rs`.
use std::{collections::BTreeSet, fs, path::PathBuf};

fn root() -> PathBuf {
    let source = PathBuf::from(file!());
    let source = if source.is_absolute() { source } else { std::env::current_dir().unwrap().join(source) };
    source.parent().unwrap().parent().unwrap().to_path_buf()
}

/// `source` without line comments.
fn code(source: &str) -> String {
    source.lines().map(|line| line.split("//").next().unwrap_or("")).collect::<Vec<_>>().join("\n")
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
        let Some(open) = source[start..].find(['{', ';']).map(|at| start + at) else { break };
        if source.as_bytes()[open] == b';' {
            continue;
        }
        let mut depth = 0usize;
        let mut close = None;
        for (at, byte) in source[open..].bytes().enumerate() {
            match byte {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + at + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        found.push((name, &source[start..close.expect("unbalanced braces")]));
    }
    found
}

#[test]
fn a_direct_read_never_waits_for_a_fork_copy_under_the_mapping_lock() {
    let root = root();
    let tables = code(&fs::read_to_string(root.join("kernel/src/memory/process_memory.rs")).unwrap());
    let target = code(&fs::read_to_string(root.join("kernel/src/memory/user_target.rs")).unwrap());

    let methods = functions(&tables);
    let mut waiting: BTreeSet<String> = BTreeSet::new();
    loop {
        let before = waiting.len();
        for (name, body) in &methods {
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
        waiting.contains("get_page_info") && waiting.contains("translate_page"),
        "the scan no longer finds ProcessPageTable's waiting readers: {waiting:?}"
    );

    let called: Vec<&String> = waiting.iter().filter(|name| target.contains(&format!(".{name}("))).collect();
    assert!(
        called.is_empty(),
        "user_target.rs holds the mapping lock and calls readers that wait for a fork copy: {called:?}"
    );
    assert!(
        target.contains(".leaf_under_mapping_lock("),
        "user_target.rs resolves frames with the lookup valid under the mapping lock"
    );
    let (_, lookup) = methods
        .iter()
        .find(|(name, _)| name == "leaf_under_mapping_lock")
        .expect("ProcessPageTable::leaf_under_mapping_lock");
    assert!(!waiting.contains("leaf_under_mapping_lock"), "the mapping-lock lookup waits for a fork copy: {lookup}");
}
