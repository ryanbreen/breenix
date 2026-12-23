//! Byte-string paths for the browser: joining and splitting, the path bar's parts, what a
//! typed path means (`~`, relative, `.` and `..`), and Tab completion. These functions read no
//! disk; completion works from a folder listing the browser already holds.

use alloc::vec::Vec;

use super::model::{hidden, Entry};

/// `dir` and `name` joined by one slash.
pub fn join(dir: &[u8], name: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(dir.len() + name.len() + 1);
    out.extend_from_slice(dir);
    if !out.ends_with(b"/") {
        out.push(b'/');
    }
    out.extend_from_slice(name);
    out
}

/// The folder holding `path` and its last part: `/a/b` is (`/a`, `b`), `/a` is (`/`, `a`),
/// and `/` is (`/`, ``).
pub fn split(path: &[u8]) -> (&[u8], &[u8]) {
    let path = trim(path);
    match path.iter().rposition(|&b| b == b'/') {
        Some(0) => (&path[..1], &path[1..]),
        Some(i) => (&path[..i], &path[i + 1..]),
        None => (b"", path),
    }
}

/// The folder holding `path`; the root has no parent.
pub fn parent(path: &[u8]) -> Option<&[u8]> {
    let path = trim(path);
    if path == b"/" || path.is_empty() {
        return None;
    }
    Some(split(path).0)
}

/// `path` without a trailing slash, except the root itself.
pub(crate) fn trim(path: &[u8]) -> &[u8] {
    let mut end = path.len();
    while end > 1 && path[end - 1] == b'/' {
        end -= 1;
    }
    &path[..end]
}

/// The path bar's parts of an absolute path, each with the folder it names: `/home/gus` is
/// `[("/", "/"), ("home", "/home"), ("gus", "/home/gus")]`.
pub fn parts(path: &[u8]) -> Vec<(&[u8], &[u8])> {
    let path = trim(path);
    let mut out: Vec<(&[u8], &[u8])> = alloc::vec![(b"/", b"/")];
    let mut start = 1;
    for (i, &b) in path.iter().enumerate().skip(1) {
        if b == b'/' {
            if i > start {
                out.push((&path[start..i], &path[..i]));
            }
            start = i + 1;
        }
    }
    if path.len() > start {
        out.push((&path[start..], path));
    }
    out
}

/// Whether `path` is `folder` or lies inside it.
pub fn within(path: &[u8], folder: &[u8]) -> bool {
    let (path, folder) = (trim(path), trim(folder));
    folder == b"/" || path == folder || (path.starts_with(folder) && path.get(folder.len()) == Some(&b'/'))
}

/// What `typed` names, as an absolute path without `.`, `..` or doubled slashes: `~` and
/// `~/...` start at `home`, a path without a leading slash starts at `cwd`, and `..` above
/// the root stays at the root.
pub fn resolve(typed: &[u8], cwd: &[u8], home: &[u8]) -> Vec<u8> {
    let full = if typed == b"~" || typed.starts_with(b"~/") {
        join(home, typed[1..].strip_prefix(b"/").unwrap_or(b""))
    } else if typed.starts_with(b"/") {
        typed.to_vec()
    } else {
        join(cwd, typed)
    };
    let mut parts: Vec<&[u8]> = Vec::new();
    for part in full.split(|&b| b == b'/') {
        match part {
            b"" | b"." => {}
            b".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let mut out = Vec::with_capacity(full.len());
    for part in &parts {
        out.push(b'/');
        out.extend_from_slice(part);
    }
    if out.is_empty() {
        out.push(b'/');
    }
    out
}

/// Typed text split for completion: the folder its last part is in (resolved) and that
/// partial last name. `~/Doc` is (`home`, `Doc`); `src/` is (`cwd/src`, ``).
pub fn completion_folder(typed: &[u8], cwd: &[u8], home: &[u8]) -> (Vec<u8>, Vec<u8>) {
    if typed == b"~" {
        return (resolve(b"~", cwd, home), Vec::new());
    }
    match typed.iter().rposition(|&b| b == b'/') {
        Some(i) => {
            let dir = if i == 0 { &b"/"[..] } else { &typed[..i] };
            (resolve(dir, cwd, home), typed[i + 1..].to_vec())
        }
        None => (resolve(b".", cwd, home), typed.to_vec()),
    }
}

/// What Tab does to the typed text in a listed folder.
#[derive(Debug, PartialEq, Eq)]
pub struct Completion {
    /// The text with its last part completed as far as the matches agree; a single folder
    /// match gains its slash.
    pub text: Vec<u8>,
    /// The names that match (folders end in a slash), in the listing's order.
    pub choices: Vec<Vec<u8>>,
}

/// Complete `typed`'s last part against `entries`, the listing of the folder it is in.
/// Matching ignores ASCII case; names starting with a dot match only when the partial name
/// does, or when `show_hidden` is on.
pub fn complete(typed: &[u8], entries: &[Entry], show_hidden: bool) -> Completion {
    if typed == b"~" {
        return Completion { text: b"~/".to_vec(), choices: Vec::new() };
    }
    let cut = typed.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1);
    let (head, partial) = typed.split_at(cut);
    let matches: Vec<&Entry> = entries
        .iter()
        .filter(|e| show_hidden || partial.first() == Some(&b'.') || !hidden(&e.name))
        .filter(|e| e.name.len() >= partial.len() && e.name[..partial.len()].eq_ignore_ascii_case(partial))
        .collect();
    let choices: Vec<Vec<u8>> = matches
        .iter()
        .map(|e| if e.is_dir { join_slash(&e.name) } else { e.name.clone() })
        .collect();
    let mut text = typed.to_vec();
    if let Some(first) = matches.first() {
        let mut common = first.name.len();
        for e in &matches[1..] {
            common = common.min(
                first.name.iter().zip(&e.name).take_while(|(a, b)| a.eq_ignore_ascii_case(b)).count(),
            );
        }
        // The typed part keeps its own case unless one name decides it.
        if matches.len() == 1 || common > partial.len() {
            text = head.to_vec();
            text.extend_from_slice(&first.name[..common]);
            if matches.len() == 1 && first.is_dir {
                text.push(b'/');
            }
        }
    }
    Completion { text, choices }
}

fn join_slash(name: &[u8]) -> Vec<u8> {
    let mut v = name.to_vec();
    v.push(b'/');
    v
}
