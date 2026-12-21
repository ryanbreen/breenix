//! The journal of an account edit, and the recovery of an edit whose writer
//! stopped before the end.
//!
//! # The invariant
//!
//! The recovery copies are deleted only after a restore or a commit has been
//! verified by reading the published files back. Every other outcome keeps
//! every copy, takes no destructive step, and fails with a message that names
//! the journal directory. That holds for any error, for an unknown state of the
//! writer, and for unexpected file content. Recovery may refuse. It may never
//! guess. (claim-lint:ok: normative rule; userland/crates/bu-shadow/src/commands/tests.rs)
//!
//! # The states
//!
//! A writer keeps its journal in a private directory under etc. It holds
//! `.pwd.lock` from before it creates that directory until after it removes it.
//! The holder of that lock therefore knows that the writer of any such directory
//! has stopped, and `reclaim` is the only code that ends a journal.
//!
//! The directory has exactly one state file. It is the first file there and the
//! last, and one rename takes it from each state to the next:
//!
//! | State file | Meaning | Recovery |
//! |---|---|---|
//! | `editing` | The writer had not replaced a database. | Check that each copy is the same as its database, and rename the file to `settled`. |
//! | `publishing` | The writer may have replaced a database. The file lists the saved files. | Put the originals back, verify them, and rename the file to `settled`. |
//! | `settled` | A commit, a restore, or that check was verified. | Delete the copies, and this file last. |
//!
//! A saved file gets its name when it is whole, so recovery has no use for a copy
//! that is cut short. A directory that is not empty and has no state file, or
//! that lacks any other file that its state implies, is a refusal.
use crate::store::MAX_DATABASE;
use crate::{replace_set, Result};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Runs before each file operation, and again after one that changes a
/// directory. Tests use it to stop the writer or to return an I/O error.
pub type Hook<'a> = &'a mut dyn FnMut(&'static str) -> io::Result<()>;

/// The hook outside the tests.
pub fn no_hook(_: &'static str) -> io::Result<()> {
    Ok(())
}

fn failure(e: io::Error) -> String {
    e.to_string()
}

/// Each is a link to the PID file of the writer that holds it.
const LOCKS: [&str; 4] = ["passwd.lock", "shadow.lock", "group.lock", "gshadow.lock"];
const PRIVATE: &str = ".account-edit-";
const ORIGINAL: &str = "original-";
const REPLACEMENT: &str = "replacement-";
/// A saved file that is not whole yet.
const PARTIAL: &str = "saving";
const PID: &str = "pid";
const EDITING: &str = "editing";
const PENDING: &str = "publishing";
const SETTLED: &str = "settled";

const TABLES: [(&str, u32); 4] = [
    ("shadow", 0o600),
    ("gshadow", 0o600),
    ("group", 0o644),
    ("passwd", 0o644),
];

/// The private directory of this process.
fn own(root: &Path) -> PathBuf {
    root.join("etc")
        .join(format!("{PRIVATE}{}", std::process::id()))
}

/// The copy of a database from before the set.
fn original(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{ORIGINAL}{name}"))
}

/// The new contents of a database that the set replaces.
fn replacement(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{REPLACEMENT}{name}"))
}

fn lookup(path: &Path, hook: Hook) -> Result<Option<fs::Metadata>> {
    match hook("look up").and_then(|()| fs::symlink_metadata(path)) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(failure(e)),
    }
}

fn list(dir: &Path, hook: Hook) -> Result<Vec<OsString>> {
    hook("list")
        .and_then(|()| fs::read_dir(dir))
        .and_then(|entries| entries.map(|e| e.map(|e| e.file_name())).collect())
        .map_err(failure)
}

fn sync(path: &Path, hook: Hook) -> Result<()> {
    hook("sync")
        .and_then(|()| File::open(path)?.sync_all())
        .map_err(failure)
}

/// Remove a file that may be absent.
fn unlink(path: &Path, hook: Hook) -> Result<()> {
    match hook("unlink").and_then(|()| fs::remove_file(path)) {
        Ok(()) => hook("unlink").map_err(failure),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(failure(e)),
    }
}

/// A saved copy. Its directory is open to its owner only, so this does not check
/// who owns it: a set-user-ID command creates files in the group of its caller.
fn copy(path: &Path, hook: Hook) -> Result<Option<Vec<u8>>> {
    match lookup(path, hook)? {
        None => Ok(None),
        Some(m) if m.is_file() && m.len() <= MAX_DATABASE => hook("read")
            .and_then(|()| fs::read(path))
            .map(Some)
            .map_err(failure),
        Some(_) => Err("a saved copy is not a file of at most 1 MiB".into()),
    }
}

fn published(root: &Path, name: &str, mode: u32, hook: Hook) -> Result<Option<Vec<u8>>> {
    hook("read").map_err(failure)?;
    read(root, name, mode)
}

const INCOMPLETE: &str = "the saved files are not those that the account journal lists";

struct Table {
    name: &'static str,
    mode: u32,
    now: Option<Vec<u8>>,
    original: Option<Vec<u8>>,
    replacement: Option<Vec<u8>>,
}

/// Read the databases and both copies of each.
fn survey(root: &Path, dir: &Path, hook: Hook) -> Result<Vec<Table>> {
    let mut tables = Vec::new();
    for (name, mode) in TABLES {
        tables.push(Table {
            name,
            mode,
            now: published(root, name, mode, hook)?,
            original: copy(&original(dir, name), hook)?,
            replacement: copy(&replacement(dir, name), hook)?,
        });
    }
    Ok(tables)
}

/// What `publishing` says: the name and the length of each saved file.
fn listing(tables: &[Table]) -> Vec<u8> {
    let mut text = String::new();
    for t in tables {
        for (kind, bytes) in [(ORIGINAL, &t.original), (REPLACEMENT, &t.replacement)] {
            if let Some(bytes) = bytes {
                text += &format!("{kind}{} {}\n", t.name, bytes.len());
            }
        }
    }
    text.into_bytes()
}

/// The same as `survey`, for a set that may be published in part. It has each
/// saved file that the state file lists, and no other.
fn pending(root: &Path, dir: &Path, hook: Hook) -> Result<Vec<Table>> {
    let tables = survey(root, dir, hook)?;
    if copy(&dir.join(PENDING), hook)? != Some(listing(&tables)) {
        return Err(INCOMPLETE.into());
    }
    Ok(tables)
}

/// Create the private directory of this process, and take the four database
/// locks. The caller holds .pwd.lock, and calls `reclaim` before it lets go.
pub fn open(root: &Path, hook: Hook) -> Result<PathBuf> {
    let (etc, dir) = (root.join("etc"), own(root));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dir)
        .map_err(failure)?;
    create(&dir.join(EDITING), b"", hook)?;
    sync(&dir, hook)?;
    let marker = dir.join(PID);
    create(
        &marker,
        format!("{}\n", std::process::id()).as_bytes(),
        hook,
    )?;
    for name in LOCKS {
        fs::hard_link(&marker, etc.join(name)).map_err(|e| {
            if e.kind() == io::ErrorKind::AlreadyExists {
                "password file busy".to_owned()
            } else {
                format!("cannot acquire {name}: {e}")
            }
        })?;
    }
    Ok(dir)
}

fn create(path: &Path, bytes: &[u8], hook: Hook) -> Result<()> {
    hook("create").map_err(failure)?;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(failure)?;
    f.write_all(bytes)
        .and_then(|()| f.sync_all())
        .map_err(failure)
}

/// Write a file under another name, and rename it when it is whole.
fn save(dir: &Path, path: &Path, bytes: &[u8], hook: Hook) -> Result<()> {
    let partial = dir.join(PARTIAL);
    create(&partial, bytes, hook)?;
    rename(&partial, path, hook)
}

fn rename(from: &Path, to: &Path, hook: Hook) -> Result<()> {
    hook("rename")
        .and_then(|()| fs::rename(from, to))
        .and_then(|()| hook("rename"))
        .map_err(failure)
}

/// Save the databases and the new contents before the first rename of a set.
/// The copies are on the disk before the new contents are, and those before
/// `publishing`. That file and the directory are there before a database changes.
pub fn begin(root: &Path, writes: &[(&str, u32, Vec<u8>, Vec<u8>)], hook: Hook) -> Result<()> {
    let dir = own(root);
    let mut tables = Vec::new();
    for (name, mode) in TABLES {
        let now = published(root, name, mode, hook)?;
        let new = writes.iter().find(|w| w.0 == name).map(|w| w.2.clone());
        if now.is_none() && (name != "gshadow" || new.is_some()) {
            return Err(format!("missing {name}"));
        }
        tables.push(Table {
            name,
            mode,
            original: now.clone(),
            now,
            replacement: new,
        });
    }
    for t in &tables {
        if let Some(bytes) = &t.original {
            save(&dir, &original(&dir, t.name), bytes, hook)?
        }
    }
    sync(&dir, hook)?;
    for t in &tables {
        if let Some(bytes) = &t.replacement {
            save(&dir, &replacement(&dir, t.name), bytes, hook)?
        }
    }
    save(&dir, &dir.join(EDITING), &listing(&tables), hook)?;
    sync(&dir, hook)?;
    rename(&dir.join(EDITING), &dir.join(PENDING), hook)?;
    sync(&dir, hook)?;
    sync(&root.join("etc"), hook)
}

/// Keep the published set, if the databases read back as intended. Before this
/// returns, the loss of the writer leads to the original files.
pub fn commit(root: &Path, hook: Hook) -> Result<()> {
    let dir = own(root);
    for t in pending(root, &dir, hook)? {
        if t.now != t.replacement.or(t.original) {
            return Err(format!("{} is not as it was written", t.name));
        }
    }
    settle(&dir, PENDING, hook)
}

/// Only for a commit, a restore, or a check that was just verified. One rename
/// decides it.
fn settle(dir: &Path, state: &str, hook: Hook) -> Result<()> {
    rename(&dir.join(state), &dir.join(SETTLED), hook)
}

/// Whether the four lock files are still links to the PID file. If one is not,
/// someone removed it, or another program has that lock and the staged files.
fn holds_locks(dir: &Path, hook: Hook) -> Result<bool> {
    let marker = lookup(&dir.join(PID), hook)?;
    Ok(marker.is_some_and(|m| m.nlink() == 1 + LOCKS.len() as u64))
}

const UNLOCKED: &str = "a lock file of a lost edit is missing";

/// Put back the databases that a lost writer replaced. Anything that this does
/// not account for is a refusal, before the first change.
fn restore(root: &Path, dir: &Path, hook: Hook) -> Result<()> {
    let mut writes = Vec::new();
    for t in pending(root, dir, hook)? {
        if t.now == t.original {
            continue;
        }
        match (t.now, t.original, t.replacement) {
            (Some(now), Some(original), Some(new)) if now == new => {
                writes.push((t.name, t.mode, original, now))
            }
            _ => return Err(format!("{} changed after a lost edit", t.name)),
        }
    }
    if !holds_locks(dir, hook)? {
        return Err(UNLOCKED.into());
    }
    scratch(root, hook)?;
    replace_set(root, &writes, &mut || hook("publish").map_err(failure))?;
    for t in pending(root, dir, hook)? {
        if t.now != t.original {
            return Err(format!("{} is not as it was restored", t.name));
        }
        if t.now.is_some() {
            // An administrator, or an earlier attempt, may have put it back.
            sync(&root.join("etc").join(t.name), hook)?;
        }
    }
    sync(&root.join("etc"), hook)?;
    settle(dir, PENDING, hook)
}

/// `editing` says that the writer had not replaced a database. It makes
/// the copies in the order of `TABLES`, and the new contents after them. So each
/// table up to the last copy must be the same as its copy, and with new contents
/// that is the last table. A refusal comes before the first change.
fn unused(root: &Path, dir: &Path, names: &[OsString], hook: Hook) -> Result<()> {
    let locked = holds_locks(dir, hook)?;
    // Any other file came after the locks.
    if !locked && names.iter().any(|name| name != EDITING && name != PID) {
        return Err(UNLOCKED.into());
    }
    let any = |kind: &str| {
        let mut names = names.iter().map(|name| name.as_encoded_bytes());
        names.any(|name| name.starts_with(kind.as_bytes()))
    };
    let list = copy(&dir.join(EDITING), hook)?.ok_or(STATELESS)?;
    if any(ORIGINAL) || any(REPLACEMENT) || !list.is_empty() {
        let tables = survey(root, dir, hook)?;
        if !list.is_empty() && list != listing(&tables) {
            return Err(INCOMPLETE.into());
        }
        let saved = if any(REPLACEMENT) {
            tables.len()
        } else {
            let last = tables.iter().rposition(|t| t.original.is_some());
            last.map_or(0, |last| last + 1)
        };
        for t in &tables[..saved] {
            if t.original.is_none() && t.now.is_some() {
                return Err(format!("the saved copy of {} is missing", t.name));
            }
            if t.now != t.original {
                return Err(format!("{} is not the same as its saved copy", t.name));
            }
        }
    }
    if locked {
        scratch(root, hook)?;
    }
    settle(dir, EDITING, hook)
}

/// Delete a settled journal.
fn discard(root: &Path, dir: &Path, hook: Hook) -> Result<()> {
    let etc = root.join("etc");
    sync(dir, hook)?;
    if let Some(owner) = lookup(&dir.join(PID), hook)? {
        for name in LOCKS {
            let path = etc.join(name);
            let held = lookup(&path, hook)?;
            if held.is_some_and(|m| (m.dev(), m.ino()) == (owner.dev(), owner.ino())) {
                unlink(&path, hook)?
            }
        }
        sync(&etc, hook)?;
    }
    for name in list(dir, hook)? {
        let path = dir.join(&name);
        if name == SETTLED {
            continue;
        }
        // An editor can leave a directory.
        if lookup(&path, hook)?.is_some_and(|m| m.is_dir()) {
            hook("unlink")
                .and_then(|()| fs::remove_dir_all(&path))
                .map_err(failure)?
        } else {
            unlink(&path, hook)?
        }
    }
    sync(dir, hook)?;
    unlink(&dir.join(SETTLED), hook)?;
    remove_empty(dir, hook)
}

fn remove_empty(dir: &Path, hook: Hook) -> Result<()> {
    match hook("unlink").and_then(|()| fs::remove_dir(dir)) {
        Ok(()) => Ok(()),
        // BreenFS refuses a directory that another process has open, such as a
        // listing of /etc. It stays empty, and a later writer removes it.
        Err(e) if e.kind() == io::ErrorKind::ResourceBusy && list(dir, hook)?.is_empty() => Ok(()),
        Err(e) => Err(failure(e)),
    }
}

const STATELESS: &str = "the account journal does not have one state file";

/// The directory listing gives the state. A lookup that misses a file cannot
/// turn one state into another.
fn recover(root: &Path, dir: &Path, hook: Hook) -> Result<()> {
    if !lookup(dir, hook)?.is_some_and(|m| m.is_dir()) {
        return Err("the account journal is not a directory".into());
    }
    let names = list(dir, hook)?;
    if names.is_empty() {
        return remove_empty(dir, hook);
    }
    match [EDITING, PENDING, SETTLED].map(|state| names.iter().any(|name| name == state)) {
        [true, false, false] => unused(root, dir, &names, hook)?,
        [false, true, false] => restore(root, dir, hook)?,
        [false, false, true] => {}
        _ => return Err(STATELESS.into()),
    }
    discard(root, dir, hook)
}

/// Under .pwd.lock, end the journal of each writer that stopped. `Lock` calls
/// this before its holder reads a database. After an error the caller must not
/// edit one. A later call starts again from the state on the disk.
pub fn reclaim(root: &Path, hook: Hook) -> Result<()> {
    let etc = root.join("etc");
    let context = |dir: &Path, e| {
        let dir = dir.as_os_str();
        match dir.to_str() {
            Some(dir) => format!("{e}; the account journal is in {dir}"),
            None => {
                let dir = dir.as_encoded_bytes().escape_ascii();
                format!("{e}; the account journal is in {dir}")
            }
        }
    };
    let names = list(&etc, hook).map_err(|e| context(&etc.join(format!("{PRIVATE}*")), e))?;
    for name in names {
        // Another spelling of a number is not a name that a writer uses.
        let ours = name
            .to_str()
            .and_then(|n| n.strip_prefix(PRIVATE))
            .is_some_and(|pid| pid.parse::<u32>().is_ok_and(|n| n.to_string() == pid));
        if ours {
            let dir = etc.join(name);
            recover(root, &dir, hook).map_err(|e| context(&dir, e))?;
        }
    }
    Ok(())
}

/// Under .pwd.lock, remove the staged files of a lost writer.
pub fn scratch(root: &Path, hook: Hook) -> Result<()> {
    for (name, _) in TABLES {
        unlink(&root.join("etc").join(format!("{name}+")), hook)?
    }
    Ok(())
}

/// The bytes of a file under etc, if it exists with this mode and a safe owner.
pub fn read(root: &Path, name: &str, mode: u32) -> Result<Option<Vec<u8>>> {
    let path = root.join("etc").join(name);
    let m = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failure(e)),
    };
    let uid = bu_sys::user_ids().1;
    let exact = m.is_file()
        && m.uid() == uid
        && (uid != 0 || m.gid() == 0)
        && m.nlink() == 1
        && m.mode() & 0o7777 == mode;
    if !exact && !crate::store::readable_secret(name, mode, &m, uid) {
        return Err(format!(
            "unsafe {name} ownership, type, link count, or mode"
        ));
    }
    let file = File::open(path).map_err(failure)?;
    let opened = file.metadata().map_err(failure)?;
    if (m.dev(), m.ino()) != (opened.dev(), opened.ino()) {
        return Err("account database changed".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_DATABASE + 1)
        .read_to_end(&mut bytes)
        .map_err(failure)?;
    if bytes.len() as u64 > MAX_DATABASE {
        return Err(format!("{name} exceeds 1 MiB"));
    }
    Ok(Some(bytes))
}
