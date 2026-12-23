//! Which processes belong to a desktop session, from the process table.
//!
//! bdm marks itself a child subreaper, so a session process whose parent exits is
//! handed to bdm rather than to init. A session's process therefore stays a
//! descendant of bdm, however it detached (a new session, a double fork), and
//! the session is exactly bdm's descendants. A process the user started some other
//! way, over SSH for example, is not one of them and is left alone. bdm signals
//! the session's login-session tag as well (`session.rs`), which also reaches a
//! process forked between two looks at the table; this scan still covers a
//! leader that could not take the tag.

/// The process and parent IDs in one `/proc/<pid>/stat` line: `pid (comm) state
/// ppid ...`. The command name may hold spaces and parentheses, so the fields
/// after it are found from its last `)`.
pub fn parse_stat(line: &str) -> Option<(u64, u64)> {
    let open = line.find(" (")?;
    let pid = line[..open].parse().ok()?;
    let close = line.rfind(')')?;
    let mut rest = line.get(close + 1..)?.split_ascii_whitespace();
    let _state = rest.next()?;
    let ppid = rest.next()?.parse().ok()?;
    Some((pid, ppid))
}

/// The processes whose chain of parents reaches `root`, in table order, `root`
/// itself excluded.
pub fn descendants(table: &[(u64, u64)], root: u64) -> Vec<u64> {
    let mut found = vec![root];
    loop {
        let before = found.len();
        for &(pid, ppid) in table {
            if pid != root && found.contains(&ppid) && !found.contains(&pid) {
                found.push(pid);
            }
        }
        if found.len() == before {
            break;
        }
    }
    found.remove(0);
    found.sort_unstable_by_key(|pid| table.iter().position(|(p, _)| p == pid));
    found
}
