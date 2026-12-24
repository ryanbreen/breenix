//! K78 and K49 (docs/users/login.md): each way a process starts from
//! another carries the parent's login-session tag and execution domain, and
//! spawn refuses a dying parent as fork does.
//!
//! * FORK: `Process::try_fork_child`, which each fork and clone builds its
//!   child with, copies `persona` and `login_tag` from the parent.
//! * SPAWN: each `spawn_process` (one per architecture) captures both into
//!   its `SpawnInherit`, after refusing a parent whose `group_end_status` is
//!   set, and `finish_build` stores both on the new row.
//!
//! A creation path that dropped the tag would let a session's process leave
//! it, and a spawn by a parent already passed by a kill-by-tag walk would
//! start a child the walk does not visit. Red before this lane: neither field
//! exists.
//!
//! Run: scripts/run-structure-tests.sh login_tag_structure

use std::fs;
use std::path::PathBuf;

fn source(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    fs::read_to_string(&path).unwrap_or_else(|_| panic!("read {}", path.display()))
}

/// The text of the function that starts at the first line containing
/// `signature` after `from`, through its closing brace at the same indent.
fn body<'a>(text: &'a str, signature: &str, from: usize) -> Option<(&'a str, usize)> {
    let start = from + text[from..].find(signature)?;
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let indent = &text[line_start..start];
    let indent = &indent[..indent.len() - indent.trim_start().len()];
    let close = format!("\n{indent}}}\n");
    let end = start + text[start..].find(&close)? + close.len();
    Some((&text[start..end], end))
}

#[test]
fn fork_child_copies_tag_and_persona() {
    let text = source("kernel/src/process/process.rs");
    let (fork, _) = body(&text, "pub fn try_fork_child(\n", 0).expect("Process::try_fork_child");
    for copy in ["child.persona = parent.persona;", "child.login_tag = parent.login_tag;"] {
        assert!(fork.contains(copy), "try_fork_child does not do `{copy}`");
    }
}

#[test]
fn every_spawn_inherits_tag_and_persona_and_refuses_a_dying_parent() {
    let text = source("kernel/src/process/manager.rs");
    let mut from = 0;
    let mut spawns = 0;
    while let Some((spawn, end)) = body(&text, "pub fn spawn_process<'a>(", from) {
        spawns += 1;
        let refuse = spawn.find("parent.group_end_status.is_some()");
        let persona = spawn.find("persona: parent.persona,");
        let tag = spawn.find("login_tag: parent.login_tag,");
        assert!(persona.is_some() && tag.is_some(), "spawn_process #{spawns} does not capture both fields");
        assert!(
            refuse.is_some_and(|r| r < persona.unwrap() && r < tag.unwrap()),
            "spawn_process #{spawns} does not refuse a dying parent before capturing what it inherits"
        );
        from = end;
    }
    assert_eq!(spawns, 2, "expected one spawn_process per architecture");
    let (finish, _) = body(&text, "fn finish_build(", 0).expect("finish_build");
    for store in ["process.persona = inherit.persona;", "process.login_tag = inherit.login_tag;"] {
        assert!(finish.contains(store), "finish_build does not do `{store}`");
    }
}
