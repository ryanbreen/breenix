//! The file manager's operations: copy, move, duplicate, Move to Trash, Put Back and Empty
//! Trash. `run` does one on the calling thread, reporting progress and asking before it
//! overwrites an item, through a [`Control`]; [`Job`] runs one on a thread of its own, so a
//! long copy runs beside the window's loop, and can be cancelled.
//!
//! A cancelled or failed copy removes only the paths it made for the item it was part way
//! through, so a file another program created at the same name meanwhile stays
//! (tests/bfiles_ops.rs checks both); the items already finished stay. Moves within one file
//! system are renames. A move across file systems (to or from the family share) copies, then,
//! once the copy is whole, removes from the original only the entries it copied that are still
//! as they were and whose copies are still the ones it made, and each folder only once it is
//! empty; what stays is reported, and the copy is kept.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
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
    Io(io::Error),
}

impl From<io::Error> for Fail {
    fn from(e: io::Error) -> Self {
        Fail::Io(e)
    }
}

const CHUNK: usize = 256 * 1024;
/// EXDEV: a rename across file systems.
const CROSS_DEVICE: i32 = 18;

#[cfg(test)]
thread_local! {
    static FORCE_CROSS_DEVICE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Host tests only: make `rename` on this thread fail as one across file systems, so the
/// copy-then-remove paths run on one host file system.
#[cfg(test)]
pub fn force_cross_device(on: bool) {
    FORCE_CROSS_DEVICE.with(|f| f.set(on));
}

fn rename(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(test)]
    if FORCE_CROSS_DEVICE.with(std::cell::Cell::get) {
        return Err(io::Error::from_raw_os_error(CROSS_DEVICE));
    }
    fs::rename(from, to)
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
        let now = Stamp::of(m);
        if self.dir { (now.dev, now.ino, now.dir) == (self.dev, self.ino, true) } else { now == *self }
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
    /// Each path the copy created, in the order it created them.
    made: Vec<PathBuf>,
    /// Each source copied whole, with its copy; a folder after its contents.
    read: Vec<Pair>,
}

impl Copied {
    /// Remove what the copy made, newest first. A folder something else was put in stays.
    fn undo(&self) {
        for p in self.made.iter().rev() {
            let _ = match p.symlink_metadata() {
                Ok(m) if m.is_dir() => fs::remove_dir(p),
                Ok(_) => fs::remove_file(p),
                Err(_) => Ok(()),
            };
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
            let is_dir = src.symlink_metadata().is_ok_and(|m| m.is_dir());
            let same_folder = src.parent() == Some(into);
            if mode == Mode::Move && same_folder {
                self.outcome.done.push(src.clone());
                self.skip_over(src);
                continue;
            }
            if into.starts_with(src) {
                let verb = if mode == Mode::Move { "moved" } else { "copied" };
                self.outcome.errors.push(format!("\u{201c}{}\u{201d} can\u{2019}t be {verb} into itself.", name.to_string_lossy()));
                self.skip_over(src);
                continue;
            }
            let mut dst = into.join(name);
            if mode == Mode::Duplicate || (mode == Mode::Copy && same_folder) {
                dst = free_name(into, name.as_bytes(), "copy", is_dir);
            } else if dst.symlink_metadata().is_ok() {
                match self.control.ask(&name.to_string_lossy(), into) {
                    Answer::Replace => {
                        if let Err(e) = remove_any(&dst) {
                            self.fail(&dst, &e);
                            self.skip_over(src);
                            continue;
                        }
                    }
                    Answer::KeepBoth => dst = free_name(into, name.as_bytes(), "", is_dir),
                    Answer::Skip => {
                        self.outcome.skipped += 1;
                        self.skip_over(src);
                        continue;
                    }
                    Answer::Stop => {
                        self.outcome.cancelled = true;
                        break;
                    }
                }
            }
            if mode == Mode::Move {
                match rename(src, &dst) {
                    Ok(()) => {
                        self.skip_over(src);
                        self.outcome.done.push(dst);
                        continue;
                    }
                    Err(e) if e.raw_os_error() == Some(CROSS_DEVICE) => {}
                    Err(e) => {
                        self.fail(src, &e);
                        self.skip_over(src);
                        continue;
                    }
                }
            }
            let mut copied = Copied::default();
            match self.copy_tree(src, &dst, &mut copied) {
                Ok(()) => {
                    if mode == Mode::Move {
                        if let Err((kept, why)) = copied.remove_sources() {
                            self.outcome.errors.push(format!(
                                "\u{201c}{}\u{201d} was copied, but {} stayed where it was ({why}).",
                                name_of(src),
                                item_count(kept)
                            ));
                        }
                    }
                    self.outcome.done.push(dst);
                }
                Err(fail) => {
                    // What this copy made of the item is partial.
                    copied.undo();
                    match fail {
                        Fail::Cancelled => {
                            self.outcome.cancelled = true;
                            break;
                        }
                        Fail::Io(e) => self.fail(src, &e),
                    }
                }
            }
        }
        self.report();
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
            fs::create_dir(dst)?;
            copied.made.push(dst.to_path_buf());
            let created = dst.symlink_metadata()?;
            let mut names: Vec<_> = fs::read_dir(src)?.map(|e| e.map(|e| e.file_name())).collect::<Result<_, _>>()?;
            names.sort();
            for n in names {
                self.copy_tree(&src.join(&n), &dst.join(&n), copied)?;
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
        let mut to = fs::OpenOptions::new().write(true).create_new(true).open(dst)?;
        copied.made.push(dst.to_path_buf());
        let created = dst.symlink_metadata()?;
        let mut buf = vec![0u8; CHUNK];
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
            self.progress.bytes += n as u64;
            self.report();
        }
        to.flush()?;
        let _ = to.set_permissions(fs::Permissions::from_mode(meta.permissions().mode() & 0o7777));
        if let Ok(t) = meta.modified() {
            let _ = to.set_modified(t);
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
            match rename(src, &item) {
                Ok(()) => {
                    self.skip_over(&item);
                    self.outcome.done.push(item);
                    continue;
                }
                Err(e) if e.raw_os_error() == Some(CROSS_DEVICE) => {}
                Err(e) => {
                    let _ = fs::remove_file(&info);
                    self.fail(src, &e);
                    self.skip_over(src);
                    continue;
                }
            }
            // From another file system (the share): copy into the Trash, then remove what was
            // copied. If some of the original stays (the share went away part way, or someone
            // changed or added a file), the whole copy and its record stay in the Trash too,
            // since the original may already have lost the rest.
            let mut copied = Copied::default();
            match self.copy_tree(src, &item, &mut copied) {
                Ok(()) => {
                    if let Err((kept, why)) = copied.remove_sources() {
                        self.outcome.errors.push(format!(
                            "\u{201c}{}\u{201d} was copied to the Trash, but {} stayed where it was ({why}).",
                            name_of(src),
                            item_count(kept)
                        ));
                    }
                    self.outcome.done.push(item);
                }
                Err(fail) => {
                    copied.undo();
                    let _ = fs::remove_file(&info);
                    match fail {
                        Fail::Cancelled => {
                            self.outcome.cancelled = true;
                            break;
                        }
                        Fail::Io(e) => self.fail(src, &e),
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
            let is_dir = item.symlink_metadata().is_ok_and(|m| m.is_dir());
            let mut dst = original.clone();
            if dst.symlink_metadata().is_ok() {
                let name = original.file_name().unwrap_or_default();
                match self.control.ask(&name.to_string_lossy(), &folder) {
                    Answer::Replace => {
                        if let Err(e) = remove_any(&dst) {
                            self.fail(&dst, &e);
                            self.skip_over(item);
                            continue;
                        }
                    }
                    Answer::KeepBoth => dst = free_name(&folder, name.as_bytes(), "", is_dir),
                    Answer::Skip => {
                        self.outcome.skipped += 1;
                        self.skip_over(item);
                        continue;
                    }
                    Answer::Stop => {
                        self.outcome.cancelled = true;
                        break;
                    }
                }
            }
            let moved = match rename(item, &dst) {
                Ok(()) => {
                    self.skip_over(&dst);
                    Ok(())
                }
                Err(e) if e.raw_os_error() == Some(CROSS_DEVICE) => {
                    let mut copied = Copied::default();
                    match self.copy_tree(item, &dst, &mut copied) {
                        // What stays in the Trash keeps its record.
                        Ok(()) => copied.remove_sources().map_err(|(kept, why)| {
                            Fail::Io(io::Error::other(format!("put back, but {} stayed in the Trash ({why})", item_count(kept))))
                        }),
                        Err(f) => {
                            copied.undo();
                            Err(f)
                        }
                    }
                }
                Err(e) => Err(Fail::Io(e)),
            };
            match moved {
                Ok(()) => {
                    let _ = fs::remove_file(trash.info_for(item));
                    self.outcome.done.push(dst);
                }
                Err(Fail::Cancelled) => {
                    self.outcome.cancelled = true;
                    break;
                }
                Err(Fail::Io(e)) => self.fail(item, &e),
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
