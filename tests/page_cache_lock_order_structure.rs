//! The page cache's lock order (docs/plans/e3-page-cache.md section 15, E3-7):
//!
//! - a file's I/O lock (`io`) is the outermost lock of `read`, `write` and
//!   truncation: those paths take it before any filesystem lock, and no path
//!   that holds PROCESS_MANAGER (which stands for `as.mapping` until E2.8)
//!   takes it;
//! - a fill runs with no map lock (`tree_lock`), PROCESS_MANAGER or LRU
//!   lock held, and a filler does not take `io`, so a reader that waits on a
//!   fill holding `io` holds no lock the fill needs.
//!
//! The checks read the source with comments and string literals removed.
//! claim-lint:ok: the two checks in tests/page_cache_lock_order_structure.rs enforce these lines.
use std::{fs, path::PathBuf};

fn root() -> PathBuf {
    let source = PathBuf::from(file!());
    let source = if source.is_absolute() { source } else { std::env::current_dir().unwrap().join(source) };
    source.parent().unwrap().parent().unwrap().to_path_buf()
}

/// `source` with comments and the contents of string and character
/// literals blanked, so that braces in them do not count.
fn code(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'/' if bytes.get(at + 1) == Some(&b'/') => {
                while at < bytes.len() && bytes[at] != b'\n' {
                    out.push(' ');
                    at += 1;
                }
            }
            b'"' => {
                out.push('"');
                at += 1;
                while at < bytes.len() && bytes[at] != b'"' {
                    if bytes[at] == b'\\' {
                        out.push(' ');
                        at += 1;
                    }
                    out.push(if bytes.get(at) == Some(&b'\n') { '\n' } else { ' ' });
                    at += 1;
                }
                out.push('"');
                at += 1;
            }
            b'\'' if bytes.get(at + 2) == Some(&b'\'') => {
                out.push_str("' '");
                at += 3;
            }
            byte => {
                out.push(byte as char);
                at += 1;
            }
        }
    }
    out
}

/// Each function in `source` (already passed through `code`): its name and
/// its text, from `fn` to the closing brace of its body. Nested functions
/// are listed on their own and also lie inside their parent's text.
fn functions(source: &str) -> Vec<(String, &str)> {
    let mut found = Vec::new();
    let mut search = 0;
    while let Some(offset) = source[search..].find("fn ") {
        let start = search + offset;
        search = start + 3;
        if start > 0 && source.as_bytes()[start - 1].is_ascii_alphanumeric() {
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

/// The guards `body` binds with `let`, as (offset, name): bindings whose
/// value is a lock's guard (`.lock()`, `.try_lock()`, `.read()`,
/// `.write()` on a lock) or PROCESS_MANAGER (`manager()`).
fn guards(body: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut search = 0;
    while let Some(offset) = body[search..].find("let ") {
        let at = search + offset;
        search = at + 4;
        let rest = body[search..].trim_start_matches("mut ");
        let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        if name.is_empty() {
            continue;
        }
        let after = &rest[name.len()..];
        let Some(value) = after.trim_start().strip_prefix('=') else { continue };
        if value.starts_with('=') {
            continue;
        }
        let Some(end) = value.find(';') else { continue };
        let value = value[..end].trim_end();
        if [".lock()", ".try_lock()", "manager()", ".lock_interruptible()?"].iter().any(|tail| value.ends_with(tail)) {
            found.push((at, name));
        }
    }
    found
}

/// Whether the guard bound at `from` is released before `to`: dropped by
/// name, or its block closed.
fn released(body: &str, from: usize, to: usize, name: &str) -> bool {
    if body[from..to].contains(&format!("drop({name})")) {
        return true;
    }
    let mut depth = 0i64;
    for byte in body[from..to].bytes() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth < 0 {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Whether the lock taken at `at` is certainly released before `io`: it is
/// bound by `let` inside a block that closes before `io`, and the rest of
/// that block uses the binding only through `.`, so the guard cannot be
/// moved out of the block. Anything else (an unscoped lock, a block that
/// yields or moves its guard, a lock not bound by `let`) counts as held.
fn released_before(body: &str, at: usize, io: usize) -> bool {
    let bytes = body.as_bytes();
    let mut depth = 0usize;
    let Some(open) = (0..at).rev().find(|&index| match bytes[index] {
        b'}' => {
            depth += 1;
            false
        }
        b'{' if depth == 0 => true,
        b'{' => {
            depth -= 1;
            false
        }
        _ => false,
    }) else {
        return false;
    };
    let mut depth = 0usize;
    let Some(close) = (at..io).find(|&index| match bytes[index] {
        b'{' => {
            depth += 1;
            false
        }
        b'}' if depth == 0 => true,
        b'}' => {
            depth -= 1;
            false
        }
        _ => false,
    }) else {
        return false;
    };
    let statement = body[open + 1..at].rsplit([';', '{', '}']).next().unwrap_or("").trim_start();
    let Some(binding) = statement.strip_prefix("let ") else { return false };
    let name: String =
        binding.trim_start_matches("mut ").chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
    if name.is_empty() {
        return false;
    }
    let ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let uses = body[at..close].match_indices(name.as_str()).map(|(offset, _)| at + offset);
    for use_at in uses {
        let end = use_at + name.len();
        if ident(bytes[use_at - 1]) || ident(bytes[end]) {
            continue;
        }
        if !body[end..close].trim_start().starts_with('.') {
            return false;
        }
    }
    true
}

/// The I/O-ordering rule's own fixtures: a peek scoped to a block may come
/// before the I/O lock; a lock still bound, or a block that hands its guard
/// out, may not.
#[test]
fn a_lock_before_io_counts_as_released_only_when_its_block_drops_it() {
    let check = |source: &str| {
        let body = code(source);
        released_before(&body, body.find(".lock()").unwrap(), body.find("io_exclusive()").unwrap())
    };
    assert!(check("fn f() { let peek = { let live = a.lock(); live.queue.peek() }; let _io = m.io_exclusive(); }"));
    assert!(!check("fn f() { let live = a.lock(); let _io = m.io_exclusive(); }"));
    assert!(!check("fn f() { let held = { let live = a.lock(); live }; let _io = m.io_exclusive(); }"));
    assert!(!check("fn f() { let held = { let live = a.lock(); keep(live) }; let _io = m.io_exclusive(); }"));
    assert!(!check("fn f() { let held = { a.lock() }; let _io = m.io_exclusive(); }"));
    assert!(!check("fn f() { { let live = a.lock(); let _io = m.io_exclusive(); } }"));
}

/// For each call of `needle` in `body`, assert that the guards bound before
/// it are released and that it lies outside `with_lru(` closures.
fn assert_called_unlocked(function: &str, body: &str, needle: &str) {
    let mut search = 0;
    while let Some(offset) = body[search..].find(needle) {
        let call = search + offset;
        search = call + needle.len();
        for (at, name) in guards(body).into_iter().filter(|(at, _)| *at < call) {
            assert!(
                released(body, at, call, &name),
                "{function} calls {needle} holding the guard `{name}`"
            );
        }
        if let Some(lru) = body[..call].rfind("with_lru(") {
            let open = body[lru..call].matches('(').count();
            let close = body[lru..call].matches(')').count();
            assert!(open <= close, "{function} calls {needle} inside a with_lru closure");
        }
    }
}

fn kernel_sources() -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut stack = vec![root().join("kernel/src")];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                found.push((path.clone(), code(&fs::read_to_string(&path).unwrap())));
            }
        }
    }
    found
}

/// The functions that take a file's I/O lock: the cached read takes it
/// shared, and BreenFS's write and truncation exclusive, each before the
/// filesystem's locks, and they do not hold or take PROCESS_MANAGER.
#[test]
fn io_is_the_outermost_lock_and_is_never_taken_under_process_manager() {
    let file_map = code(&fs::read_to_string(root().join("kernel/src/memory/file_map.rs")).unwrap());
    let takers: Vec<String> = functions(&file_map)
        .into_iter()
        .filter(|(_, body)| body.contains("state.io."))
        .map(|(name, _)| name)
        .collect();
    let mut expected = vec!["io_exclusive", "io_parks", "io_shared"];
    let mut takers_sorted = takers.clone();
    takers_sorted.sort();
    expected.sort();
    assert_eq!(takers_sorted, expected, "the functions that reach the I/O lock itself");

    let mut callers = Vec::new();
    for (path, source) in kernel_sources() {
        for (name, body) in functions(&source) {
            if !(body.contains("io_shared()") || body.contains("io_exclusive()")) || name.starts_with("io_") {
                continue;
            }
            if body[3..].contains("fn ") {
                continue;
            }
            let relative = path.strip_prefix(root()).unwrap().display().to_string();
            assert!(
                !body.contains("manager()") && !body.contains("PROCESS_MANAGER"),
                "{relative} {name} takes the I/O lock and PROCESS_MANAGER"
            );
            let io = body.find("io_shared()").or(body.find("io_exclusive()")).unwrap();
            for first_lock in [".lock()", "lock_interruptible()", "admit_data(", "admit(", "mutation_lock(", "passes("] {
                for (at, _) in body.match_indices(first_lock).filter(|(at, _)| *at < io) {
                    assert!(
                        released_before(body, at, io),
                        "{relative} {name} takes a lock ({first_lock}) before the I/O lock and may hold it there"
                    );
                }
            }
            callers.push(format!("{relative} {name}"));
        }
    }
    callers.sort();
    assert_eq!(
        callers,
        [
            "kernel/src/fs/breenfs/overlay.rs write_deferred_birth",
            "kernel/src/fs/breenfs/vfs.rs resize",
            "kernel/src/fs/breenfs/vfs.rs write",
            "kernel/src/memory/file_map.rs read_cached",
        ],
        "the paths that take a file's I/O lock"
    );
}

/// A fill runs with no map lock, PROCESS_MANAGER or LRU lock held, and the
/// fills (population's, the readahead worker's and the read's, through
/// `fill_claimed`, and BreenFS's own) do not take the I/O lock.
#[test]
fn a_fill_holds_no_cache_or_vm_lock_and_never_takes_io() {
    let file_map = code(&fs::read_to_string(root().join("kernel/src/memory/file_map.rs")).unwrap());
    let mut calls = 0;
    for (name, body) in functions(&file_map) {
        if body[3..].contains("fn ") || !body.contains("filesystem.fill(") {
            continue;
        }
        calls += 1;
        assert_called_unlocked(&name, body, "filesystem.fill(");
        assert!(!body.contains("io_shared()") && !body.contains("io_exclusive()"), "{name} fills holding the I/O lock");
    }
    assert!(calls > 0, "no function in file_map.rs calls FileSystem::fill");
    for (name, body) in functions(&file_map) {
        if ["fill_claimed", "readahead_pass", "merge_batch", "await_windows"].contains(&name.as_str()) {
            assert!(!body.contains("io_shared()") && !body.contains("io_exclusive()"), "{name} takes the I/O lock");
        }
    }
    let breenfs = code(&fs::read_to_string(root().join("kernel/src/fs/breenfs/vfs.rs")).unwrap());
    let fills: Vec<_> = functions(&breenfs).into_iter().filter(|(name, _)| name == "fill").collect();
    assert!(!fills.is_empty(), "BreenFS has no fill");
    for (_, body) in fills {
        assert!(!body.contains("io_shared()") && !body.contains("io_exclusive()"), "BreenFS's fill takes the I/O lock");
    }
    let fill_op = breenfs.find("impl<W: Wait + 'static> PassOp<W> for FillOp<'_>").expect("BreenFS's FillOp");
    let fill_op_end = fill_op + breenfs[fill_op..].find("\n}\n").unwrap();
    assert!(!breenfs[fill_op..fill_op_end].contains("io_"), "BreenFS's fill passes take the I/O lock");
}
