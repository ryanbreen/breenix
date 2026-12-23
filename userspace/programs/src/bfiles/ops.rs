//! The file manager's operations: copy, move, duplicate, Move to Trash, Put Back and Empty
//! Trash. `run` does one on the calling thread, reporting progress and asking before it
//! overwrites an item, through a [`Control`]; [`Job`] runs one on a thread of its own, so a
//! long copy runs beside the window's loop, and can be cancelled.
//!
//! A copy is made at a private name in the destination folder (a hidden `.bfiles-` name no other
//! program knows) and given its own name once it is whole, by a rename that refuses to replace
//! anything; if an item took the name meanwhile, the question is asked then. So no other program
//! sees or saves into a half-made copy, and a cancelled or failed copy removes only its private
//! item; the items already finished stay.
//!
//! An item the user agreed to replace stays until its replacement is whole. If it, or anything
//! in it, changed since the question, the question is asked again. Otherwise it is renamed to a
//! private name, the replacement takes its name, and only then is it removed, entry by entry
//! while each is still as it was. If the replacement cannot take the name, the old item gets it
//! back; whatever of it cannot be removed or get its name back is kept, and reported. A cancel
//! is honoured until the old item is renamed, also while a large folder is read again to see
//! whether it changed; from that rename on, the replacement is finished.
//!
//! Folders are compared by identity, not by how their paths are spelled, since a link can give
//! one folder two paths. An item that is itself a link is only ever the link.
//!
//! Moves within one file system are renames, which refuse to replace anything too. A move across
//! file systems (to or from the family share) copies, flushes the copy to its disk, gives it its
//! name, and then removes from the original only the entries it copied that are still as they
//! were and whose copies are still the ones it made, and each folder only once it is empty; what
//! stays is reported, and the copy is kept.

use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use super::trash::{split_ext, Trash};

/// What to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    Copy { sources: Vec<PathBuf>, into: PathBuf },
    Move { sources: Vec<PathBuf>, into: PathBuf },
    /// Copies beside the originals, named "NAME copy".
    Duplicate { sources: Vec<PathBuf> },
    /// `now` is the local time, for the Trash's records.
    Trash { sources: Vec<PathBuf>, trash: Trash, now: i64 },
    /// Items in the Trash back where they came from.
    PutBack { items: Vec<PathBuf>, trash: Trash },
    EmptyTrash { trash: Trash },
}

impl Op {
    /// The progress panel's title.
    pub fn title(&self) -> String {
        let count = |n: usize| if n == 1 { "1 item".to_string() } else { format!("{n} items") };
        let named = |p: &Path| format!("\u{201c}{}\u{201d}", p.file_name().map_or_else(|| p.to_string_lossy(), |n| n.to_string_lossy()));
        let what = |s: &[PathBuf]| if s.len() == 1 { named(&s[0]) } else { count(s.len()) };
        match self {
            Op::Copy { sources, into } => format!("Copying {} to {}", what(sources), named(into)),
            Op::Move { sources, into } => format!("Moving {} to {}", what(sources), named(into)),
            Op::Duplicate { sources } => format!("Duplicating {}", what(sources)),
            Op::Trash { sources, .. } => format!("Moving {} to the Trash", what(sources)),
            Op::PutBack { items, .. } => format!("Putting back {}", what(items)),
            Op::EmptyTrash { .. } => "Emptying the Trash".to_string(),
        }
    }
}

/// The answer to "an item with this name is already there".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Replace,
    KeepBoth,
    Skip,
    Stop,
}

/// How far an operation has got.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub bytes: u64,
    pub total_bytes: u64,
    pub items: usize,
    pub total_items: usize,
    /// The name of the item being worked on.
    pub current: String,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        if self.total_bytes > 0 {
            (self.bytes as f64 / self.total_bytes as f64).min(1.0) as f32
        } else if self.total_items > 0 {
            (self.items as f32 / self.total_items as f32).min(1.0)
        } else {
            0.0
        }
    }
}

/// What an operation did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Where each finished item is now.
    pub done: Vec<PathBuf>,
    pub skipped: usize,
    /// One line for each item that failed.
    pub errors: Vec<String>,
    pub cancelled: bool,
}

/// How an operation reports and asks.
pub trait Control {
    fn progress(&mut self, progress: &Progress);
    /// An item named `name` is already in `folder`.
    fn ask(&mut self, name: &str, folder: &Path) -> Answer;
    fn cancelled(&self) -> bool;
}

enum Fail {
    Cancelled,
    /// The user chose to skip the item.
    Skipped,
    Io(io::Error),
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Fail::Io(e)
    }
}

const CHUNK: usize = 256 * 1024;
/// A large file is flushed each time this much more of it is written, so that no one flush to
/// the share has to finish a whole film within the share's time limit for a request.
const FLUSH_EVERY: u64 = 64 * 1024 * 1024;
/// EXDEV: a rename across file systems.
const CROSS_DEVICE: i32 = 18;

#[cfg(test)]
thread_local! {
    static FORCE_CROSS_DEVICE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static BEFORE_RENAME: std::cell::RefCell<Option<BeforeRename>> = const { std::cell::RefCell::new(None) };
}

/// Given a rename's old and new names; an error is the rename's result.
#[cfg(test)]
pub type BeforeRename = Box<dyn FnMut(&Path, &Path) -> io::Result<()>>;

/// Host tests only: run `f` before each rename on this thread, to act as another writer or as
/// a share that went away between two of an operation's steps.
#[cfg(test)]
pub fn before_rename(f: Option<BeforeRename>) {
    BEFORE_RENAME.with(|b| *b.borrow_mut() = f);
}

/// Host tests only: make `rename` on this thread fail as one across file systems, so the
/// copy-then-remove paths run on one host file system.
#[cfg(test)]
pub fn force_cross_device(on: bool) {
    FORCE_CROSS_DEVICE.with(|f| f.set(on));
}

/// Rename `from` to `to`, failing with `AlreadyExists` if anything is at `to`.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    // Two names in one folder are on one file system.
    #[cfg(test)]
    if FORCE_CROSS_DEVICE.with(std::cell::Cell::get) && from.parent() != to.parent() {
        return Err(io::Error::from_raw_os_error(CROSS_DEVICE));
    }
    #[cfg(test)]
    BEFORE_RENAME.with(|b| b.borrow_mut().as_mut().map_or(Ok(()), |f| f(from, to)))?;
    rename_no_replace(from, to)
}

/// renameat2(2) with RENAME_NOREPLACE: the file system checks and renames in one step.
#[cfg(target_os = "breenix")]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    use libbreenix::syscall::{nr, raw};
    const AT_FDCWD: u64 = -100i64 as u64;
    const RENAME_NOREPLACE: u64 = 1;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both strings end in a null and outlive the call, which only reads them.
    let result = unsafe {
        raw::syscall5(nr::RENAMEAT2, AT_FDCWD, from.as_ptr() as u64, AT_FDCWD, to.as_ptr() as u64, RENAME_NOREPLACE)
    } as i64;
    if result < 0 { Err(io::Error::from_raw_os_error(-result as i32)) } else { Ok(()) }
}

/// The host tests' stand-in, a check and then a rename; those tests write from one thread.
#[cfg(not(target_os = "breenix"))]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    if to.symlink_metadata().is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

/// A name for a copy being made in `folder`, random so that no other program has it.
fn private_name(folder: &Path) -> PathBuf {
    let n = std::collections::hash_map::RandomState::new().build_hasher().finish();
    folder.join(format!(".bfiles-{n:016x}"))
}

/// `root` with `rest` below it; `root` itself for an empty `rest`, since joining one would add
/// a slash, and a link named with a slash is followed.
fn below(root: &Path, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() { root.to_path_buf() } else { root.join(rest) }
}

fn identity(m: &fs::Metadata) -> (u64, u64) {
    (m.dev(), m.ino())
}

/// Whether `p`'s file system says there is no item at it.
fn is_gone(p: &Path) -> bool {
    p.symlink_metadata().is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}

/// Whether two paths lead to one folder.
fn same_folder(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.metadata(), b.metadata()), (Ok(a), Ok(b)) if identity(&a) == identity(&b))
}

/// Whether `folder` is `item` or somewhere inside it, by whatever path. A link has no inside.
fn is_within(folder: &Path, item: &Path) -> io::Result<bool> {
    if folder.starts_with(item) {
        return Ok(true);
    }
    let item = match item.symlink_metadata() {
        Ok(m) if m.is_dir() => identity(&m),
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    for above in fs::canonicalize(folder)?.ancestors() {
        if identity(&above.symlink_metadata()?) == item {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Refuse to replace the item at `there` with `src` if that would remove `src` too: it is that
/// item, or is inside it.
fn check_outside(src: &Path, there: &Path) -> io::Result<()> {
    let parent = |p: &Path| p.parent().unwrap_or(Path::new("/")).to_path_buf();
    let same = src == there || (src.file_name() == there.file_name() && same_folder(&parent(src), &parent(there)));
    if same || is_within(&parent(src), there)? {
        return Err(io::Error::other("it is inside the item it would replace"));
    }
    Ok(())
}

/// Put `folder`'s names on its disk. A file system that refuses to flush folders
/// (EINVAL or EOPNOTSUPP) is taken as done.
fn flush_folder(folder: &Path) -> io::Result<()> {
    const EINVAL: i32 = 22;
    const EOPNOTSUPP: i32 = 95;
    match fs::File::open(folder)?.sync_all() {
        Err(e) if matches!(e.raw_os_error(), Some(EINVAL | EOPNOTSUPP)) => Ok(()),
        r => r,
    }
}

/// Do `op`, reporting to and asking `control`.
pub fn run(op: &Op, control: &mut dyn Control) -> Outcome {
    let mut r = Runner { control, progress: Progress::default(), outcome: Outcome::default() };
    match op {
        Op::Copy { sources, into } => r.transfer(sources, into, Mode::Copy),
        Op::Move { sources, into } => r.transfer(sources, into, Mode::Move),
        Op::Duplicate { sources } => {
            for s in sources {
                if r.stopped() {
                    break;
                }
                let into = s.parent().unwrap_or(Path::new("/")).to_path_buf();
                r.transfer(std::slice::from_ref(s), &into, Mode::Duplicate);
            }
        }
        Op::Trash { sources, trash, now } => r.trash(sources, trash, *now),
        Op::PutBack { items, trash } => r.put_back(items, trash),
        Op::EmptyTrash { trash } => r.empty(trash),
    }
    r.outcome
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Copy,
    Move,
    Duplicate,
}

struct Runner<'a> {
    control: &'a mut dyn Control,
    progress: Progress,
    outcome: Outcome,
}

fn name_of(p: &Path) -> String {
    p.file_name().map_or_else(|| p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

/// The bytes and items under `p`, not following links.
fn measure(p: &Path) -> (u64, usize) {
    let Ok(meta) = p.symlink_metadata() else { return (0, 1) };
    if !meta.is_dir() {
        return (if meta.is_file() { meta.len() } else { 0 }, 1);
    }
    let mut total = (0, 1);
    if let Ok(entries) = fs::read_dir(p) {
        for e in entries.flatten() {
            let (b, n) = measure(&e.path());
            total.0 += b;
            total.1 += n;
        }
    }
    total
}

/// Remove a file, link or whole folder.
pub fn remove_any(p: &Path) -> io::Result<()> {
    let meta = p.symlink_metadata()?;
    if meta.is_dir() { fs::remove_dir_all(p) } else { fs::remove_file(p) }
}

/// What identifies a copied source: a file replaced since, or one whose size or modification
/// time changed, is not the one copied. A folder is matched by identity alone, since adding an
/// entry changes its size and time; removing it fails while it holds anything.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    dev: u64,
    ino: u64,
    dir: bool,
    len: u64,
    mtime: (i64, i64),
}

impl Stamp {
    fn of(m: &fs::Metadata) -> Self {
        Stamp { dev: m.dev(), ino: m.ino(), dir: m.is_dir(), len: m.len(), mtime: (m.mtime(), m.mtime_nsec()) }
    }

    fn still(&self, m: &fs::Metadata) -> bool {
        self.same(&Stamp::of(m))
    }

    fn same(&self, now: &Stamp) -> bool {
        if self.dir { (now.dev, now.ino, now.dir) == (self.dev, self.ino, true) } else { now == self }
    }
}

/// An item as it was when the user was asked about it: each entry's path below it, the item
/// itself (an empty path) first and each folder before its contents.
struct Seen(Vec<(PathBuf, Stamp)>);

impl Seen {
    /// Reads the whole item, which can take long, so a cancel stops it at the next entry.
    fn of(item: &Path, control: &dyn Control) -> Result<Self, Fail> {
        fn add(item: &Path, rest: PathBuf, seen: &mut Vec<(PathBuf, Stamp)>, control: &dyn Control) -> Result<(), Fail> {
            if control.cancelled() {
                return Err(Fail::Cancelled);
            }
            let path = below(item, &rest);
            let meta = path.symlink_metadata()?;
            seen.push((rest.clone(), Stamp::of(&meta)));
            if meta.is_dir() {
                let mut names: Vec<_> = fs::read_dir(&path)?.map(|e| e.map(|e| e.file_name())).collect::<Result<_, _>>()?;
                names.sort();
                for n in names {
                    add(item, rest.join(n), seen, control)?;
                }
            }
            Ok(())
        }
        let mut seen = Vec::new();
        add(item, PathBuf::new(), &mut seen, control)?;
        Ok(Seen(seen))
    }

    /// Whether the item at `item` is this one, with the same entries, each as it was. One that
    /// cannot be read is not; the only failure is a cancel.
    fn still(&self, item: &Path, control: &dyn Control) -> Result<bool, Fail> {
        match Seen::of(item, control) {
            Ok(now) => Ok(now.0.len() == self.0.len() && self.0.iter().zip(&now.0).all(|((a, was), (b, is))| a == b && was.same(is))),
            Err(Fail::Io(_)) => Ok(false),
            Err(f) => Err(f),
        }
    }

    /// Whether the item itself, last at `from`, is at `path` now. The share may number an item
    /// anew when the answer to its rename was lost, so with `from` empty one of the same kind,
    /// size and modification time is it too.
    fn moved_to(&self, from: &Path, path: &Path) -> bool {
        let was = self.0[0].1;
        path.symlink_metadata().is_ok_and(|m| {
            identity(&m) == (was.dev, was.ino) || (is_gone(from) && Stamp { ino: was.ino, ..Stamp::of(&m) } == was)
        })
    }

    /// Remove the item, now at `item`, but only what was seen and is still as it was. On
    /// failure, why the first entry stayed; the folders holding it stay too.
    fn remove(&self, item: &Path) -> io::Result<()> {
        let mut first = Ok(());
        for (rest, stamp) in self.0.iter().rev() {
            let path = below(item, rest);
            let removed = match path.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => Err(e),
                Ok(m) if !stamp.still(&m) => Err(io::Error::other(format!("{} changed meanwhile", name_of(&path)))),
                Ok(m) if m.is_dir() => fs::remove_dir(&path),
                Ok(_) => fs::remove_file(&path),
            };
            first = first.and(removed);
        }
        first
    }
}

/// One source copied whole: the source as it was before its copy began, and its copy as it was
/// once finished, so removing the source can check that the copy is still the one made.
struct Pair {
    src: PathBuf,
    src_stamp: Stamp,
    dst: PathBuf,
    dst_stamp: Stamp,
}

/// What one item's copy made and read.
#[derive(Default)]
struct Copied {
    /// Flush each file and folder made, because the originals are to be removed.
    flush: bool,
    /// Each path the copy created, in the order it created them.
    made: Vec<PathBuf>,
    /// Each source copied whole, with its copy; a folder after its contents.
    read: Vec<Pair>,
}

impl Copied {
    /// Remove what the copy made, newest first. A folder something else was put in stays.
    fn undo(&self) {
        // A finished folder has its original's permissions, which may refuse removals in it.
        for p in &self.made {
            if p.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                let _ = fs::set_permissions(p, fs::Permissions::from_mode(0o700));
            }
        }
        for p in self.made.iter().rev() {
            let _ = match p.symlink_metadata() {
                Ok(m) if m.is_dir() => fs::remove_dir(p),
                Ok(_) => fs::remove_file(p),
                Err(_) => Ok(()),
            };
        }
    }

    /// The copy made at `from` is at `to` now.
    fn renamed(&mut self, from: &Path, to: &Path) {
        for pair in &mut self.read {
            if let Ok(rest) = pair.dst.strip_prefix(from) {
                pair.dst = below(to, rest);
            }
        }
    }

    /// Remove the sources the copy read, each only while it is still as it was copied and its
    /// copy is still the one made (another writer may have replaced, changed or removed the
    /// copy meanwhile, which would leave the source the last one), and each folder only once it
    /// is empty. Anything added since, or changed, stays, and so do the folders holding it. On
    /// failure, how many stayed and why the first did.
    fn remove_sources(&self) -> Result<(), (usize, String)> {
        let mut kept = 0;
        let mut first = None;
        for Pair { src: p, src_stamp, dst, dst_stamp } in &self.read {
            let copy_whole = dst.symlink_metadata().is_ok_and(|m| dst_stamp.still(&m));
            let removed = match p.symlink_metadata() {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => Err(e),
                Ok(m) if !src_stamp.still(&m) => Err(io::Error::other("changed after it was copied")),
                Ok(_) if !copy_whole => Err(io::Error::other("its copy was replaced or changed")),
                Ok(m) if m.is_dir() => fs::remove_dir(p),
                Ok(_) => fs::remove_file(p),
            };
            if let Err(e) = removed {
                kept += 1;
                first.get_or_insert_with(|| format!("{}: {e}", name_of(p)));
            }
        }
        first.map_or(Ok(()), |why| Err((kept, why)))
    }
}

/// Where an item is to go.
struct Place {
    dst: PathBuf,
    /// The item at `dst` that the user agreed to replace. If another one is there, or this one
    /// has changed, the user is asked again.
    replace: Option<Seen>,
}

/// An item the user agreed to replace, moved to a private name until its replacement has its
/// place.
struct Replaced {
    at: PathBuf,
    seen: Seen,
}

/// Where an item went.
struct Delivered {
    at: PathBuf,
    /// How many items of the original stayed where they were, and why the first did.
    stayed: Option<(usize, String)>,
}

/// "1 item" or "N items".
fn item_count(n: usize) -> String {
    if n == 1 { "1 item".to_string() } else { format!("{n} items") }
}

/// A name not yet used in `folder` for a copy of `name`: "NAME copy", "NAME copy 2", ...
/// with `word` "copy", or "NAME 2", "NAME 3", ... without. A file keeps its extension last.
pub fn free_name(folder: &Path, name: &[u8], word: &str, is_dir: bool) -> PathBuf {
    let (stem, ext) = if is_dir { (name, &b""[..]) } else { split_ext(name) };
    for n in 1u32.. {
        let mut out = stem.to_vec();
        match (word.is_empty(), n) {
            (true, 1) => continue,
            (true, n) => out.extend_from_slice(format!(" {n}").as_bytes()),
            (false, 1) => out.extend_from_slice(format!(" {word}").as_bytes()),
            (false, n) => out.extend_from_slice(format!(" {word} {n}").as_bytes()),
        }
        out.extend_from_slice(ext);
        let p = folder.join(std::ffi::OsStr::from_bytes(&out));
        if p.symlink_metadata().is_err() {
            return p;
        }
    }
    unreachable!()
}

impl Runner<'_> {
    fn stopped(&self) -> bool {
        self.outcome.cancelled || self.control.cancelled()
    }

    fn report(&mut self) {
        self.control.progress(&self.progress);
    }

    fn fail(&mut self, what: &Path, e: &io::Error) {
        self.outcome.errors.push(format!("{}: {}", name_of(what), e));
    }

    /// Count what the sources hold, for the bar.
    fn count(&mut self, sources: &[PathBuf]) {
        for s in sources {
            let (b, n) = measure(s);
            self.progress.total_bytes += b;
            self.progress.total_items += n;
        }
        self.report();
    }

    fn transfer(&mut self, sources: &[PathBuf], into: &Path, mode: Mode) {
        self.count(sources);
        for src in sources {
            if self.stopped() {
                self.outcome.cancelled = true;
                break;
            }
            let Some(name) = src.file_name() else { continue };
            self.progress.current = name.to_string_lossy().into_owned();
            let in_place = src.parent().is_some_and(|p| same_folder(p, into));
            if mode == Mode::Move && in_place {
                self.outcome.done.push(into.join(name));
                self.skip_over(src);
                continue;
            }
            match is_within(into, src) {
                Ok(false) => {}
                inside => {
                    let verb = if mode == Mode::Move { "moved" } else { "copied" };
                    match inside {
                        Err(e) => self.fail(src, &e),
                        Ok(_) => self.outcome.errors.push(format!("\u{201c}{}\u{201d} can\u{2019}t be {verb} into itself.", name.to_string_lossy())),
                    }
                    self.skip_over(src);
                    continue;
                }
            }
            let wanted = if mode == Mode::Duplicate || (mode == Mode::Copy && in_place) {
                free_name(into, name.as_bytes(), "copy", src.symlink_metadata().is_ok_and(|m| m.is_dir()))
            } else {
                into.join(name)
            };
            match self.deliver(src, &wanted, mode == Mode::Move, true) {
                Ok(Delivered { at, stayed }) => {
                    if let Some((kept, why)) = stayed {
                        self.outcome.errors.push(format!(
                            "\u{201c}{}\u{201d} was copied, but {} stayed where it was ({why}).",
                            name_of(src),
                            item_count(kept)
                        ));
                    }
                    self.outcome.done.push(at);
                }
                Err(f) => {
                    if self.failed(src, f) {
                        break;
                    }
                }
            }
        }
        self.report();
    }

    /// Note why `src` was not delivered. Whether to stop there.
    fn failed(&mut self, src: &Path, why: Fail) -> bool {
        match why {
            Fail::Cancelled => self.outcome.cancelled = true,
            Fail::Skipped => self.outcome.skipped += 1,
            Fail::Io(e) => self.fail(src, &e),
        }
        self.outcome.cancelled
    }

    /// Put `src` at `wanted`: a copy, or the item itself when `moving`. If the name is taken, by
    /// now or by the time a copy is whole, ask, or fail unless `asks`.
    fn deliver(&mut self, src: &Path, wanted: &Path, moving: bool, asks: bool) -> Result<Delivered, Fail> {
        let mut place = Place { dst: wanted.to_path_buf(), replace: None };
        // Ask about an item that is there already before a long copy rather than after it.
        if asks && wanted.symlink_metadata().is_ok() {
            match self.ask_about(src, wanted) {
                Ok(p) => place = p,
                Err(f) => {
                    self.skip_over(src);
                    return Err(f);
                }
            }
        }
        if moving {
            match self.put(src, src, wanted, &mut place, asks) {
                Ok(old) => {
                    self.skip_over(&place.dst);
                    self.finish_replacing(old, &place.dst);
                    return Ok(Delivered { at: place.dst, stayed: None });
                }
                Err(Fail::Io(e)) if e.raw_os_error() == Some(CROSS_DEVICE) => {}
                Err(f) => {
                    self.skip_over(src);
                    return Err(f);
                }
            }
        }
        let folder = wanted.parent().unwrap_or(Path::new("/"));
        let private = private_name(folder);
        let mut copied = Copied { flush: moving, ..Copied::default() };
        let published = match self.copy_tree(src, &private, &mut copied) {
            Ok(()) if self.control.cancelled() => Err(Fail::Cancelled),
            Ok(()) => self.put(&private, src, wanted, &mut place, asks),
            Err(f) => Err(f),
        };
        let old = match published {
            Ok(old) => old,
            Err(f) => {
                copied.undo();
                return Err(f);
            }
        };
        copied.renamed(&private, &place.dst);
        self.report();
        let flushed = if moving { flush_folder(folder) } else { Ok(()) };
        let stayed = match flushed {
            Err(e) => {
                if let Some(old) = old {
                    self.give_name_back(&old.at, &place.dst, Some(&e));
                }
                Some((copied.read.len(), format!("the copy could not be flushed: {e}")))
            }
            Ok(()) => {
                self.finish_replacing(old, &place.dst);
                if moving { copied.remove_sources().err() } else { None }
            }
        };
        Ok(Delivered { at: place.dst, stayed })
    }

    /// Rename `from`, which is `src` or its finished copy, to its place without replacing
    /// anything the user has not agreed to replace. Returns the item it replaced, which is
    /// still whole, for `finish_replacing`; on failure that item has its name back.
    fn put(&mut self, from: &Path, src: &Path, wanted: &Path, place: &mut Place, asks: bool) -> Result<Option<Replaced>, Fail> {
        loop {
            match rename_new(from, &place.dst) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && asks => {}
                r => return Ok(r.map(|()| None)?),
            }
            let agreed = match place.replace.take() {
                Some(seen) if seen.still(&place.dst, &*self.control)? => Some(seen),
                _ => None,
            };
            let Some(seen) = agreed else {
                *place = self.ask_about(src, wanted)?;
                continue;
            };
            check_outside(src, &place.dst)?;
            let at = self.move_aside(&seen, &place.dst)?;
            match rename_new(from, &place.dst) {
                Ok(()) => return Ok(Some(Replaced { at, seen })),
                Err(e) => {
                    self.give_name_back(&at, &place.dst, None);
                    // Another writer took the name in between: ask about that item.
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        return Err(e.into());
                    }
                }
            }
        }
    }

    /// Rename the item at `dst`, which is `seen`, to a private name beside it, and return that
    /// name. A cancel before the rename leaves the item where it is.
    fn move_aside(&mut self, seen: &Seen, dst: &Path) -> Result<PathBuf, Fail> {
        loop {
            if self.control.cancelled() {
                return Err(Fail::Cancelled);
            }
            let at = private_name(dst.parent().unwrap_or(Path::new("/")));
            let Err(e) = rename_new(dst, &at) else { return Ok(at) };
            // A share can lose the answer to a rename it made. Anything else at the private
            // name belongs to another program: leave it, and take a new name.
            let mut why = format!("the item already there could not be replaced: {e}");
            if seen.moved_to(dst, &at) {
                self.give_name_back(&at, dst, None);
            } else if is_gone(dst) && at.symlink_metadata().is_ok() {
                why += &format!("; it may now be \u{201c}{}\u{201d}", name_of(&at));
            } else if e.kind() == io::ErrorKind::AlreadyExists {
                continue;
            }
            return Err(io::Error::new(e.kind(), why).into());
        }
    }

    /// Remove the item that was at `dst`, now that its replacement is there. What of it changed
    /// since the user agreed, or cannot be removed, is kept beside it.
    fn finish_replacing(&mut self, old: Option<Replaced>, dst: &Path) {
        let Some(Replaced { at, seen }) = old else { return };
        if let Err(e) = seen.remove(&at) {
            self.give_name_back(&at, dst, Some(&e));
        }
    }

    /// Rename what was at `dst`, now at the private name `at`, back to it, or to a free name
    /// beside it if `dst` is taken; `why` it was not removed. Unless it has its own name again,
    /// say where it is.
    fn give_name_back(&mut self, at: &Path, dst: &Path, why: Option<&io::Error>) {
        let folder = dst.parent().unwrap_or(Path::new("/"));
        let is_dir = at.symlink_metadata().is_ok_and(|m| m.is_dir());
        let mut to = dst.to_path_buf();
        let renamed = loop {
            match rename_new(at, &to) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    to = free_name(folder, dst.file_name().unwrap_or_default().as_bytes(), "", is_dir);
                }
                r => break r,
            }
        };
        let (now, why) = match &renamed {
            Ok(()) if to == dst => return,
            Ok(()) => (name_of(&to), why),
            Err(e) => (name_of(at), Some(why.unwrap_or(e))),
        };
        let why = why.map_or_else(String::new, |e| format!(" ({e})"));
        self.outcome.errors.push(format!("The \u{201c}{}\u{201d} that was already there is now \u{201c}{now}\u{201d}{why}.", name_of(dst)));
    }

    /// An item is at `wanted`, where `src` is to go: ask what to do.
    fn ask_about(&mut self, src: &Path, wanted: &Path) -> Result<Place, Fail> {
        // As it is before the question, so a change made while it waits is noticed.
        let there = match Seen::of(wanted, &*self.control) {
            Err(Fail::Io(e)) => Err(e),
            r => Ok(r?),
        };
        let folder = wanted.parent().unwrap_or(Path::new("/"));
        let name = wanted.file_name().unwrap_or_default();
        match self.control.ask(&name.to_string_lossy(), folder) {
            Answer::Replace => {
                check_outside(src, wanted)?;
                let replace = match there {
                    Ok(seen) => Some(seen),
                    // Something went meanwhile: ask again if an item is still there.
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(e) => return Err(io::Error::new(e.kind(), format!("the item already there could not be read: {e}")).into()),
                };
                Ok(Place { dst: wanted.to_path_buf(), replace })
            }
            Answer::KeepBoth => {
                let is_dir = src.symlink_metadata().is_ok_and(|m| m.is_dir());
                Ok(Place { dst: free_name(folder, name.as_bytes(), "", is_dir), replace: None })
            }
            Answer::Skip => Err(Fail::Skipped),
            Answer::Stop => Err(Fail::Cancelled),
        }
    }

    /// Count an item as handled without copying it.
    fn skip_over(&mut self, p: &Path) {
        let (b, n) = measure(p);
        self.progress.bytes += b;
        self.progress.items += n;
        self.report();
    }

    /// Copy `src` to `dst`, which must not exist yet, noting in `copied` each path made and
    /// each source copied whole.
    fn copy_tree(&mut self, src: &Path, dst: &Path, copied: &mut Copied) -> Result<(), Fail> {
        if self.control.cancelled() {
            return Err(Fail::Cancelled);
        }
        let meta = src.symlink_metadata()?;
        // What was made at `dst`, read as soon as it exists.
        let created = if meta.file_type().is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
            copied.made.push(dst.to_path_buf());
            dst.symlink_metadata()?
        } else if meta.is_dir() {
            // Open to its owner alone until it is whole.
            fs::DirBuilder::new().mode(0o700).create(dst)?;
            copied.made.push(dst.to_path_buf());
            let created = dst.symlink_metadata()?;
            let mut names: Vec<_> = fs::read_dir(src)?.map(|e| e.map(|e| e.file_name())).collect::<Result<_, _>>()?;
            names.sort();
            for n in names {
                self.copy_tree(&src.join(&n), &dst.join(&n), copied)?;
            }
            if copied.flush {
                flush_folder(dst)?;
            }
            let _ = fs::set_permissions(dst, fs::Permissions::from_mode(meta.permissions().mode() & 0o7777));
            created
        } else {
            self.copy_file(src, dst, &meta, copied)?
        };
        // The copy as finished, read by path as the check before removal reads it, so both see
        // the same file system's view of its times. If something else is at `dst` now (another
        // writer replaced the copy while it was being made), the stamp is the one made, which
        // the check will not find, so the source stays.
        let now = dst.symlink_metadata()?;
        let dst_stamp = if (now.dev(), now.ino()) == (created.dev(), created.ino()) { Stamp::of(&now) } else { Stamp::of(&created) };
        copied.read.push(Pair { src: src.to_path_buf(), src_stamp: Stamp::of(&meta), dst: dst.to_path_buf(), dst_stamp });
        self.progress.items += 1;
        self.report();
        Ok(())
    }

    /// Copy one file; returns what was made at `dst`, read as soon as it was created.
    fn copy_file(&mut self, src: &Path, dst: &Path, meta: &fs::Metadata, copied: &mut Copied) -> Result<fs::Metadata, Fail> {
        let mut from = fs::File::open(src)?;
        let mut to = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dst)?;
        copied.made.push(dst.to_path_buf());
        let created = dst.symlink_metadata()?;
        let mut buf = vec![0u8; CHUNK];
        let mut unflushed = 0;
        loop {
            if self.control.cancelled() {
                return Err(Fail::Cancelled);
            }
            let n = match from.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            to.write_all(&buf[..n])?;
            unflushed += n as u64;
            if copied.flush && unflushed >= FLUSH_EVERY {
                to.sync_data()?;
                unflushed = 0;
            }
            self.progress.bytes += n as u64;
            self.report();
        }
        to.flush()?;
        let _ = to.set_permissions(fs::Permissions::from_mode(meta.permissions().mode() & 0o7777));
        if let Ok(t) = meta.modified() {
            let _ = to.set_modified(t);
        }
        if copied.flush {
            to.sync_all()?;
        }
        Ok(created)
    }

    fn trash(&mut self, sources: &[PathBuf], trash: &Trash, now: i64) {
        self.count(sources);
        for src in sources {
            if self.stopped() {
                self.outcome.cancelled = true;
                break;
            }
            self.progress.current = name_of(src);
            if trash.holds(src) || src == &trash.files {
                self.skip_over(src);
                continue;
            }
            let (item, info) = match trash.reserve(src, now) {
                Ok(v) => v,
                Err(e) => {
                    self.fail(src, &e);
                    self.skip_over(src);
                    continue;
                }
            };
            // From another file system (the share) this copies into the Trash, then removes what
            // was copied. If some of the original stays (the share went away part way, or
            // someone changed or added a file), the whole copy and its record stay in the Trash
            // too, since the original may already have lost the rest.
            match self.deliver(src, &item, true, false) {
                Ok(Delivered { at, stayed }) => {
                    if let Some((kept, why)) = stayed {
                        self.outcome.errors.push(format!(
                            "\u{201c}{}\u{201d} was copied to the Trash, but {} stayed where it was ({why}).",
                            name_of(src),
                            item_count(kept)
                        ));
                    }
                    self.outcome.done.push(at);
                }
                Err(f) => {
                    let _ = fs::remove_file(&info);
                    if self.failed(src, f) {
                        break;
                    }
                }
            }
        }
        self.report();
    }

    fn put_back(&mut self, items: &[PathBuf], trash: &Trash) {
        self.count(items);
        for item in items {
            if self.stopped() {
                self.outcome.cancelled = true;
                break;
            }
            self.progress.current = name_of(item);
            let original = match trash.original(item) {
                Ok(p) => p,
                Err(e) => {
                    self.fail(item, &e);
                    self.skip_over(item);
                    continue;
                }
            };
            let Some(folder) = original.parent().map(Path::to_path_buf) else { continue };
            if let Err(e) = fs::create_dir_all(&folder) {
                self.fail(item, &e);
                self.skip_over(item);
                continue;
            }
            match self.deliver(item, &original, true, true) {
                // What stays in the Trash keeps its record.
                Ok(Delivered { stayed: Some((kept, why)), .. }) => {
                    self.fail(item, &io::Error::other(format!("put back, but {} stayed in the Trash ({why})", item_count(kept))));
                }
                Ok(Delivered { at, stayed: None }) => {
                    let _ = fs::remove_file(trash.info_for(item));
                    self.outcome.done.push(at);
                }
                Err(f) => {
                    if self.failed(item, f) {
                        break;
                    }
                }
            }
        }
        self.report();
    }

    fn empty(&mut self, trash: &Trash) {
        let items: Vec<PathBuf> = fs::read_dir(&trash.files).map_or_else(|_| Vec::new(), |d| d.flatten().map(|e| e.path()).collect());
        self.progress.total_items = items.len();
        self.report();
        for item in items {
            if self.stopped() {
                self.outcome.cancelled = true;
                break;
            }
            self.progress.current = name_of(&item);
            match remove_any(&item) {
                Ok(()) => {
                    let _ = fs::remove_file(trash.info_for(&item));
                }
                Err(e) => self.fail(&item, &e),
            }
            self.progress.items += 1;
            self.report();
        }
        // Records whose items are gone.
        if let Ok(d) = fs::read_dir(&trash.info) {
            for e in d.flatten() {
                let name = e.file_name();
                let Some(stem) = name.as_bytes().strip_suffix(b".trashinfo") else { continue };
                if trash.files.join(std::ffi::OsStr::from_bytes(stem)).symlink_metadata().is_err() {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
    }
}

/// What a running [`Job`] sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Progress(Progress),
    /// An item with this name is already in that folder: `Job::answer` says what to do.
    Ask { name: String, folder: PathBuf },
    Done(Outcome),
}

/// An operation on a thread of its own.
pub struct Job {
    events: Receiver<Event>,
    answers: Sender<Answer>,
    cancel: Arc<AtomicBool>,
}

struct Remote {
    events: Sender<Event>,
    answers: Receiver<Answer>,
    cancel: Arc<AtomicBool>,
    /// The last progress sent, so a copy of many small chunks does not flood the window.
    sent: Option<(u64, usize)>,
}

impl Control for Remote {
    fn progress(&mut self, p: &Progress) {
        let step = (p.total_bytes / 200).max(CHUNK as u64);
        let due = match self.sent {
            Some((b, i)) => p.items != i || p.bytes >= b + step || p.bytes == p.total_bytes,
            None => true,
        };
        if due {
            self.sent = Some((p.bytes, p.items));
            let _ = self.events.send(Event::Progress(p.clone()));
        }
    }
    fn ask(&mut self, name: &str, folder: &Path) -> Answer {
        if self.events.send(Event::Ask { name: name.to_string(), folder: folder.to_path_buf() }).is_err() {
            return Answer::Stop;
        }
        self.answers.recv().unwrap_or(Answer::Stop)
    }
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

impl Job {
    pub fn start(op: Op) -> io::Result<Self> {
        let (events, rx) = channel();
        let (answers, answer_rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let mut remote = Remote { events, answers: answer_rx, cancel: cancel.clone(), sent: None };
        std::thread::Builder::new().name("file-operation".into()).spawn(move || {
            let outcome = run(&op, &mut remote);
            let _ = remote.events.send(Event::Done(outcome));
        })?;
        Ok(Self { events: rx, answers, cancel })
    }

    /// What the job has sent since the last call.
    pub fn poll(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }

    pub fn answer(&self, answer: Answer) {
        let _ = self.answers.send(answer);
    }

    /// Stop at the next chunk; a question waiting is answered Stop.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        let _ = self.answers.send(Answer::Stop);
    }
}
