//! `syscall/again.rs`: which system calls are made again when the kernel had no
//! memory for them.
//!
//! * TABLE: `named` answers for each `SyscallNumber` by name, with no wildcard, and
//!   `numbered` with `ONCE` for each call that the dispatchers know by its number
//!   alone. A new call fails here until someone has looked at what it changes.
//! * CHANGES: a call that has changed something is not made again. Red before: an
//!   O_DIRECT write whose bytes were in the file answered ENOMEM and was made again, so
//!   that an append wrote twice, and an exclusive open on a filesystem of a program
//!   found the file that its first try had made.
//!
//! * NUMBERS: the calls of `syscall/numbers.rs` have the numbers, for both architectures,
//!   by which `scripts/metal/linux-calls.rs` makes them on Linux. One that is wrong
//!   answers ENOSYS, or does what another call does.
//!
//! Run: scripts/run-structure-tests.sh syscall_again_structure

use std::collections::BTreeSet;

/// The file, without its comments.
fn source(relative: &str) -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("read {}", path.display()));
    text.lines().map(|line| line.split("//").next().unwrap()).collect::<Vec<_>>().join("\n")
}

/// From the first `start` to the line that closes it, which is indented as it is.
fn block<'a>(text: &'a str, start: &str) -> &'a str {
    let at = text.find(start).unwrap_or_else(|| panic!("no `{start}`"));
    let line = text[..at].rfind('\n').map_or(0, |end| end + 1);
    let indent = text[line..].len() - text[line..].trim_start_matches(' ').len();
    let rest = &text[at..];
    let end = [format!("\n{}}}", " ".repeat(indent)), format!("\n{}]", " ".repeat(indent))]
        .iter()
        .filter_map(|close| rest.find(close.as_str()))
        .min()
        .unwrap_or_else(|| panic!("`{start}` has no end"));
    &rest[..end]
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).filter(|word| !word.is_empty())
}

/// The calls named in `text` by their numbers' constants, and those that are only a
/// number in a pattern or a list.
fn numbers(text: &str) -> BTreeSet<String> {
    let mut found: BTreeSet<String> = words(text)
        .filter(|word| {
            word.ends_with("_SYSCALL_NUMBER") || matches!(*word, "CLONE3" | "SYS_WINDOW" | "SYS_GPU" | "SYS_TEST_CONTROL")
        })
        .map(String::from)
        .collect();
    for line in text.lines() {
        let pattern = match line.split_once("syscall_num == ") {
            Some((_, number)) => number,
            None => line,
        };
        // `410..=412` are answered with ENOSYS.
        let pattern = pattern.split("=>").next().unwrap();
        for part in pattern.split(['|', ',']).map(str::trim) {
            if part.parse::<u64>().is_ok() && (line.contains("=>") || line.trim().trim_end_matches(',') == part) {
                found.insert(part.to_string());
            }
        }
    }
    found
}

const X86: &str = "kernel/src/syscall/handler.rs";
const ARM64: &str = "kernel/src/arch_impl/aarch64/syscall_entry.rs";

#[test]
fn every_call_has_an_answer() {
    let again = source("kernel/src/syscall/again.rs");
    let named = block(&again, "pub const fn named(");
    assert!(!named.contains("_ =>"), "a new call would get an answer that nobody chose");
    let calls = source("kernel/src/syscall/mod.rs");
    let variants = block(&calls, "pub enum SyscallNumber {");
    for variant in variants.lines().skip(1).filter(|line| !line.trim().starts_with("#[")).flat_map(words) {
        assert!(words(named).any(|word| word == variant), "{variant} has no answer");
    }

    let mut known = numbers(block(&calls, "pub fn dispatch_numbered("));
    for file in ["mqueue", "sysv"] {
        known.extend(numbers(block(&source(&format!("kernel/src/syscall/{file}.rs")), "pub fn dispatch(")));
    }
    for dispatcher in [X86, ARM64] {
        let text = source(dispatcher);
        known.extend(text.lines().filter(|line| line.contains("None if syscall_num == ")).flat_map(numbers));
    }
    // The older calls of x86-64, each `const NAME: u64 = NUMBER;`.
    let older = source("kernel/src/syscall/older.rs");
    let older = older.lines().filter_map(|line| line.strip_prefix("const ")?.strip_suffix(';')?.split_once(": u64 = "));
    known.extend(older.map(|(_, number)| number.to_string()));
    assert!(known.len() > 100 && known.contains("128") && known.contains("78"), "{known:?}");
    let (repeated, once) = (numbers(block(&again, "pub const fn numbered(")), numbers(block(&again, "pub const ONCE:")));
    assert_eq!(repeated.intersection(&once).collect::<Vec<_>>(), Vec::<&String>::new(), "two answers");
    let answered: BTreeSet<_> = repeated.union(&once).cloned().collect();
    assert_eq!(known.difference(&answered).collect::<Vec<_>>(), Vec::<&String>::new(), "calls without an answer");
    assert_eq!(answered.difference(&known).collect::<Vec<_>>(), Vec::<&String>::new(), "answers without a call");
}

/// The entries `NAME = NUMBER, NUMBER;` of the table in `text`.
fn table(text: &str) -> Vec<(String, u64, u64)> {
    let entries = block(text, "\nnumbers! {").split([';', '{']).filter_map(|entry| {
        let (name, numbers) = entry.trim().split_once(" = ")?;
        let (first, second) = numbers.split_once(", ")?;
        Some((name.to_string(), first.parse().ok()?, second.parse().ok()?))
    });
    entries.collect()
}

#[test]
fn both_architectures_have_the_numbers_of_linux() {
    let made = table(&source("scripts/metal/linux-calls.rs"));
    let known = table(&source("kernel/src/syscall/numbers.rs"));
    assert!(known.len() >= 20, "{known:?}");
    for (name, x86_64, aarch64) in known {
        let name = name.strip_suffix("_SYSCALL_NUMBER").expect("a name of a number");
        assert!(made.contains(&(name.to_string(), aarch64, x86_64)), "{name}: {x86_64} and {aarch64}");
    }
}

/// The place of `what` in `text`, of which there is one after `from`.
fn after<'a>(text: &'a str, from: &str, what: &str) -> usize {
    let start = text.find(from).unwrap_or_else(|| panic!("no `{from}`"));
    start + text[start..].find(what).unwrap_or_else(|| panic!("no `{what}` after `{from}`"))
}

#[test]
fn a_write_that_is_in_the_file_answers_with_its_bytes() {
    let handlers = source("kernel/src/syscall/handlers.rs");
    for writer in ["fn write_entered_file(", "fn write_positional_file("] {
        let body = block(&handlers, writer);
        let written = after(body, writer, "Ok(written) =>");
        let failed = after(body, "Ok(written) =>", "Err(error) =>");
        assert!(!body[written..failed].contains('?'), "{writer} can fail after it wrote");
    }
    // The end of the whole call can fail (`synced`), and is no reason to make it again.
    let synced = source("kernel/src/syscall/synced.rs");
    assert!(synced.contains("direct_io::settle_written(") && !synced.contains("direct_io::settle("));
    let again = source("kernel/src/syscall/again.rs");
    let waits = after(&again, "fn named(", "Read | Write | Readv | Writev | Pread64 | Pwrite64 => Answer::WaitsInside");
    let repeats = block(&again, "fn may_repeat(");
    assert!(waits > 0 && !repeats.contains("WaitsInside"), "a call that moves data is made again");
}

#[test]
fn a_name_is_made_once() {
    let ufs = source("kernel/src/fs/ufs/file.rs");
    let open = &ufs[after(&ufs, "impl UfsFile {", "path::create(") - 600..];
    assert!(open.find("only_once()").unwrap() < open.find("path::create(").unwrap());

    // The others say so if they may have begun when they refuse.
    let fs = source("kernel/src/syscall/fs.rs");
    let create = block(&fs, "fn sys_open_create(");
    let begins = create.find("before_change(").unwrap();
    let made = create.find("fs.create_open(").unwrap();
    assert!(begins < made && made < create.find("only_once()").unwrap());
    for change in ["node, 0, !cred", ".unlink_file(", "fs.remove("] {
        assert!(fs.contains(change), "no {change}");
        for (at, _) in fs.match_indices(change) {
            let before = &fs[at.saturating_sub(700)..at];
            assert!(before.contains("before_change("), "{change} at {at} can be made again after a change");
        }
    }
}
