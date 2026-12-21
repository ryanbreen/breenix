//! Up-arrow decoding, history browsing, the history file, and `history` in JavaScript.
use libbsh::history::{self, Browse, History, FILE_NAME, LIMIT};
use libbsh::history_js;
use libbsh::keys::{decode, Key};
use std::fs;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

fn keys(input: &[u8]) -> Vec<Key> {
    let mut bytes = input.iter().copied();
    let mut next = || bytes.next();
    let mut keys = Vec::new();
    loop {
        match decode(&mut next) {
            Key::Eof => return keys,
            key => keys.push(key),
        }
    }
}

/// A fresh home directory for one test.
fn home(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("bsh-history-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir(&dir).unwrap();
    dir
}

fn file_entries(home: &std::path::Path) -> Vec<Vec<u8>> {
    history::parse(&fs::read(home.join(FILE_NAME)).unwrap())
}

#[test]
fn up_arrives_as_csi_or_ss3() {
    // Normal and application cursor mode (DECCKM), each followed by a typed x.
    assert_eq!(keys(b"\x1b[Ax\x1bOAx"), [Key::Up, Key::Char(b'x'), Key::Up, Key::Char(b'x')]);
    assert_eq!(keys(b"\x1bOB\x1bOC\x1bOD\x1bOH\x1bOF"), [Key::Down, Key::Right, Key::Left, Key::Home, Key::End]);
    // A modified arrow and an unknown sequence are consumed whole, not typed.
    assert_eq!(keys(b"\x1b[1;5A\x1b[200~x"), [Key::Up, Key::Unknown, Key::Char(b'x')]);
}

#[test]
fn up_and_down_step_through_entries_and_back_to_the_edited_line() {
    let entries = [b"one".to_vec(), b"two".to_vec()];
    let mut browse = Browse::default();
    assert_eq!(browse.up(&entries, b"draft"), Some(b"two".to_vec()));
    assert_eq!(browse.up(&entries, b"two"), Some(b"one".to_vec()));
    assert_eq!(browse.up(&entries, b"one"), None, "Up stops at the oldest entry");
    assert_eq!(browse.down(&entries), Some(b"two".to_vec()));
    assert_eq!(browse.down(&entries), Some(b"draft".to_vec()), "Down past the newest restores the line");
    assert_eq!(browse.down(&entries), None);
    assert_eq!(Browse::default().up(&[], b"draft"), None);
}

#[test]
fn entries_are_appended_as_entered_and_shared_by_sessions() {
    let dir = home("append");
    let mut first = History::open(&dir);
    let mut second = History::open(&dir);
    first.add(b"echo one");
    second.add(b"echo two");
    first.add(b"echo two");
    first.add(b"echo two");
    let mode = fs::metadata(dir.join(FILE_NAME)).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(file_entries(&dir), [&b"echo one"[..], b"echo two", b"echo two"]);
    // A line break and bytes that are not UTF-8 stay one entry, unchanged.
    let odd = b"printf 'a\\\\n'\nnext \xff\xfe\r".to_vec();
    first.add(&odd);
    let text = fs::read(dir.join(FILE_NAME)).unwrap();
    assert_eq!(text.split(|&b| b == b'\n').filter(|l| !l.is_empty()).count(), 4);
    assert_eq!(History::open(&dir).entries().last(), Some(&odd));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_file_keeps_the_newest_limit_entries() {
    let dir = home("trim");
    let old: Vec<u8> = (0..LIMIT + 5).flat_map(|i| history::escape(format!("cmd {i}").as_bytes())).collect();
    fs::write(dir.join(FILE_NAME), old).unwrap();
    let mut session = History::open(&dir);
    assert_eq!(session.entries().len(), LIMIT);
    assert_eq!(session.entries()[0], b"cmd 5");
    session.add(b"newest");
    let kept = file_entries(&dir);
    assert_eq!(kept.len(), LIMIT);
    assert_eq!((kept[0].as_slice(), kept[LIMIT - 1].as_slice()), (&b"cmd 6"[..], &b"newest"[..]));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_trim_replaces_the_file_without_emptying_it() {
    let dir = home("replace");
    let path = dir.join(FILE_NAME);
    let old: Vec<u8> = (0..LIMIT).flat_map(|i| history::escape(format!("cmd {i}").as_bytes())).collect();
    fs::write(&path, &old).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    // A reader of the file as it was, open across the trim.
    let mut live = fs::File::open(&path).unwrap();
    let mut session = History::open(&dir);
    session.add(b"newest");
    let mut seen = Vec::new();
    live.read_to_end(&mut seen).unwrap();
    let mut whole = old.clone();
    whole.extend_from_slice(b"newest\n");
    assert!(seen == whole, "the file was emptied or rewritten in place");
    let kept = file_entries(&dir);
    assert_eq!(kept.len(), LIMIT);
    assert_eq!((kept[0].as_slice(), kept[LIMIT - 1].as_slice()), (&b"cmd 1"[..], &b"newest"[..]));
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    let names: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, [FILE_NAME], "no temporary file is left");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_bad_history_file_gives_an_empty_history() {
    let dir = home("bad");
    fs::create_dir(dir.join(FILE_NAME)).unwrap();
    let mut session = History::open(&dir);
    session.add(b"echo still runs");
    assert_eq!(session.entries(), [b"echo still runs".to_vec()]);
    assert!(fs::metadata(dir.join(FILE_NAME)).unwrap().is_dir());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn history_object_reads_the_editor_list() {
    let dir = home("object");
    history_js::with(|h| *h = History::open(&dir));
    for line in [&b"echo one"[..], b"ls /tmp", b"echo \xff"] {
        history_js::with(|h| {
            h.add(line);
            h.finish();
        });
    }
    // The running line does not see itself.
    history_js::with(|h| h.add(b"history.get(-1)"));
    let mut ctx = breenish_js::Context::new();
    history_js::register(&mut ctx);
    let mut eval = |code: &str| {
        let value = ctx.eval(code).unwrap();
        ctx.format_value(value)
    };
    assert_eq!(eval("history.length"), "3");
    assert_eq!(eval("history.get(-1)"), "'echo \u{e0ff}'");
    assert_eq!(eval("history.get(0)"), "'echo one'");
    assert_eq!(eval("[history.get(3), history.get(-4), history.get(0.5)]"), "[undefined, undefined, undefined]");
    assert_eq!(eval("history.entries()"), "['echo one', 'ls /tmp', 'echo \u{e0ff}']");
    assert_eq!(eval("history.search('echo')"), "['echo \u{e0ff}', 'echo one']");
    assert_eq!(eval("typeof clear"), "'undefined'", "methods add no bare globals");
    assert_eq!(eval("history.clear(); history.length"), "0");
    assert!(fs::read(dir.join(FILE_NAME)).unwrap().is_empty());
    fs::remove_dir_all(dir).unwrap();
}
