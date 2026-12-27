//! Nothing drawn is lost: a drawing that a save replaces goes into a folder "Gus Kit Versions"
//! beside it first, unless it is this window's own last save, and a file that came or changed
//! since the save looked is not replaced. The program never removes a version.
use super::no_replace::rename_no_replace;
use libbreenix::atomic_file::Operations;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const FOLDER: &str = "Gus Kit Versions";
/// The folder of the home folder with one's own templates (`super::shelf`).
pub const TEMPLATES: &str = "Gus Kit Templates";
/// A name's longest form in bytes, on Breenix's file systems, a share, and a Mac.
const NAME_MAX: usize = 255;
/// Room for what a save's temporary file adds to the name.
const TEMP_ROOM: usize = 48;

/// Whether `dir` is a folder of versions.
pub fn is_folder(dir: &Path) -> bool { dir.file_name().is_some_and(|n| n == FOLDER) }

/// Where the drawing at `path` goes when it is replaced. A version that is itself replaced stays
/// in its folder, and a template goes to the folder of versions beside that of the templates.
fn beside(path: &Path) -> PathBuf {
    let dir = directory(path);
    if is_folder(dir) { return dir.into(); }
    let dir = if dir.file_name().is_some_and(|n| n == TEMPLATES) { directory(dir) } else { dir };
    dir.join(FOLDER)
}
/// `text` without what a share or a Mac refuses in a name.
fn allowed(text: &str) -> String { text.replace(|c: char| c.is_control() || "\\/:*?\"<>|".contains(c), "-") }
/// The file's name for what somebody calls `name`; `None` if that has nothing to go by.
pub fn file_name(name: &str, ending: &str) -> Option<String> {
    let name = name.trim();
    let name = name.get(name.len().saturating_sub(ending.len())..).filter(|end| !ending.is_empty() && end.eq_ignore_ascii_case(ending)).map_or(name, |end| &name[..name.len() - end.len()]);
    // A dot in front would hide it, and one at the end is none on a share.
    let name = allowed(name.trim_matches(|c: char| c == '.' || c.is_whitespace()));
    (!name.is_empty()).then(|| fitted(&name, ending))
}

fn directory(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

/// A file name's stem, and its ending with the dot.
fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') { Some(dot) if dot > 0 => name.split_at(dot), _ => (name, "") }
}

/// `stem` cut to leave room for the rest of a name, and `rest`.
fn fitted(stem: &str, rest: &str) -> String {
    let mut end = stem.len().min(NAME_MAX.saturating_sub(rest.len()));
    while !stem.is_char_boundary(end) { end -= 1; }
    format!("{}{rest}", &stem[..end])
}

/// The names to try for a drawing beside the taken `name`: "cat 2.gus", then "cat 3.gus". After
/// "cat 2.gus" comes "cat 3.gus" too.
pub fn next_names(name: &str) -> impl Iterator<Item = String> + '_ {
    let (stem, ending) = split(name);
    let (stem, first) = match stem.rsplit_once(' ') {
        Some((base, n)) if !base.is_empty() && n.len() <= 3 && n.bytes().all(|b| b.is_ascii_digit()) && !n.starts_with('0') =>
            n.parse().map_or((stem, 2), |n: u64| (base, n + 1)),
        _ => (stem, 2),
    };
    (first.max(2)..).map(move |n| fitted(stem, &format!(" {n}{ending}")))
}

/// The names to try for the version of `name` made at `when`: "cat (Dec 25, 7.32.10 PM).gus", then
/// the same with a number. A share or a Mac refuses none of them.
pub fn version_names(name: &str, when: &str) -> impl Iterator<Item = String> {
    let (stem, ending) = split(name);
    // The version of a version has one date.
    let stem = stem.rfind(" (").filter(|&at| dated(&stem[at + 2..])).map_or(stem, |at| &stem[..at]);
    let (stem, ending, when) = (allowed(stem), allowed(ending), allowed(when));
    (1u64..).map(move |n| {
        let number = if n == 1 { String::new() } else { format!(" {n}") };
        fitted(&stem, &format!(" ({when}){number}{ending}"))
    })
}

/// Whether `text`, after its bracket, is what `version_names` adds: "Dec 25, 7.32.10 PM)".
fn dated(text: &str) -> bool {
    let mut words = text.split(' ');
    words.next().is_some_and(|month| month.len() == 3 && month.bytes().all(|b| b.is_ascii_alphabetic()))
        && words.next().and_then(|day| day.strip_suffix(',')).is_some_and(|day| day.parse::<u8>().is_ok())
        && words.next().is_some_and(|time| time.bytes().filter(|b| *b == b'.').count() == 2)
        && text.contains(')')
}

/// A file's size and the time it was last written, which a rename keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat { size: u64, modified: (i64, i64) }
impl Stat {
    pub fn of(path: &Path) -> io::Result<Self> {
        let m = fs::metadata(path)?;
        Ok(Self { size: m.len(), modified: (m.mtime(), m.mtime_nsec()) })
    }
    pub fn seen(self) -> Seen { Seen::File(self) }
}

/// The file a save may replace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    /// The file whose bytes have this SHA-256.
    Bytes([u8; 32]),
    /// The file that had this size and time.
    File(Stat),
    /// The file a folder's listing showed, by its size and the second it was written.
    Listed { size: u64, modified: Option<i64> },
}
impl Seen {
    fn matches(&self, path: &Path, stat: Stat) -> io::Result<bool> {
        Ok(match self {
            Self::Bytes(digest) => libbreenix::crypto::sha256::sha256(&fs::read(path)?) == *digest,
            Self::File(seen) => stat == *seen,
            Self::Listed { size, modified } => stat.size == *size && modified.is_none_or(|at| at == stat.modified.0),
        })
    }
}

/// Puts a finished temporary file at its name. A file there that is not the `seen` one stays, and
/// `taken` says so. The seen one moves to its versions folder first if `keep`; else it moves aside
/// under a version's name in its own folder, and goes once the new file is there.
pub struct Publish<O> {
    inner: O,
    seen: Option<Seen>,
    pub keep: bool,
    when: String,
    /// The replaced file that no version is kept of.
    aside: Option<PathBuf>,
    pub taken: bool,
}
impl<O: Operations> Publish<O> {
    pub fn new(inner: O, seen: Option<Seen>, when: String) -> Self {
        Self { inner, seen, keep: true, when, aside: None, taken: false }
    }

    /// Move the old drawing away and return where it is, or `None` if no file is there any more.
    pub fn move_old(&mut self, path: &Path) -> io::Result<Option<PathBuf>> {
        let Some(seen) = self.seen.take() else { return Ok(None) };
        let stat = match Stat::of(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            stat => stat?,
        };
        if !seen.matches(path, stat)? { return Err(self.refuse()); }
        let folder = if self.keep { beside(path) } else { directory(path).into() };
        let what = if self.keep { format!("kept in {FOLDER}") } else { "moved aside".into() };
        let kept = |e: io::Error| io::Error::new(e.kind(), format!("the drawing there could not be {what}: {e}"));
        if self.keep {
            match fs::create_dir(&folder) {
                Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(kept(e)),
                _ => {}
            }
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        for name in version_names(&name, &self.when) {
            let version = folder.join(name);
            match rename_no_replace(path, &version) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                moved => moved.map_err(kept)?,
            }
            // Another machine's save can land between the look and the move: it was not agreed to.
            // A file that is not kept has to hold what was seen, whatever its size and time say.
            let same = Stat::of(&version).and_then(|moved| Ok(moved == stat && (self.keep || seen.matches(&version, moved)?)));
            match same {
                Ok(true) => {}
                Ok(false) => { put_back(&version, path)?; return Err(self.refuse()); }
                Err(e) => { put_back(&version, path)?; return Err(kept(e)); }
            }
            if let Err(e) = self.inner.sync_dir(&folder) { put_back(&version, path)?; return Err(kept(e)); }
            return Ok(Some(version));
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn refuse(&mut self) -> io::Error { self.taken = true; io::ErrorKind::AlreadyExists.into() }
}

/// Give the old drawing its name back after a save that did not go on. If it cannot have it, the
/// error says where the drawing is.
fn put_back(version: &Path, path: &Path) -> io::Result<()> {
    match rename_no_replace(version, path) {
        // Another file has the name, and the old drawing is safe where it is.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(io::Error::new(e.kind(), format!("{e}. The drawing that was there is now {}", version.display()))),
        Ok(()) => Ok(()),
    }
}

impl<O: Operations> Operations for Publish<O> {
    type File = O::File;
    fn create_temp(&mut self, dest: &Path) -> io::Result<(PathBuf, Self::File)> {
        let name = dest.file_name().unwrap_or_default().to_string_lossy();
        let mut end = name.len().min(NAME_MAX - TEMP_ROOM);
        while !name.is_char_boundary(end) { end -= 1; }
        if end == name.len() { self.inner.create_temp(dest) } else { self.inner.create_temp(&dest.with_file_name(&name[..end])) }
    }
    fn write(&mut self, file: &mut Self::File, bytes: &[u8]) -> io::Result<usize> { self.inner.write(file, bytes) }
    fn sync_file(&mut self, file: &Self::File) -> io::Result<()> { self.inner.sync_file(file) }
    fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        let old = self.move_old(to)?;
        match rename_no_replace(from, to) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(self.refuse()),
            Err(e) => { if let Some(old) = old { put_back(&old, to)?; } Err(e) }
            Ok(()) => { if !self.keep { self.aside = old; } Ok(()) }
        }
    }
    fn sync_dir(&mut self, dir: &Path) -> io::Result<()> {
        self.inner.sync_dir(dir)?;
        // The drawing is saved. An old one that cannot go stays under its version's name.
        if let Some(old) = self.aside.take() { let _ = fs::remove_file(old); }
        Ok(())
    }
    fn remove_temp(&mut self, path: &Path) -> io::Result<()> { self.inner.remove_temp(path) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_count_up_keep_one_date_and_hold_nothing_a_share_or_a_mac_refuses() {
        let next = |name: &str| next_names(name).take(2).collect::<Vec<_>>();
        assert_eq!(next("first gus kit.gus"), ["first gus kit 2.gus", "first gus kit 3.gus"]);
        assert_eq!(next("cat 2.gus"), ["cat 3.gus", "cat 4.gus"]);
        assert_eq!(next("party 2026.gus")[0], "party 2026 2.gus", "a year is not a count");
        let when = "Dec 25, 7.32.10 PM";
        let versions = |name: &str| version_names(name, when).take(2).collect::<Vec<_>>();
        let first = versions("first gus kit.gus");
        assert_eq!(first, ["first gus kit (Dec 25, 7.32.10 PM).gus", "first gus kit (Dec 25, 7.32.10 PM) 2.gus"]);
        assert_eq!(version_names(&first[1], "Dec 26, 9.00.00 AM").next().unwrap(), "first gus kit (Dec 26, 9.00.00 AM).gus");
        assert_eq!(versions("a:b*c?\u{7}.gus")[0], "a-b-c-- (Dec 25, 7.32.10 PM).gus");
        assert_eq!(versions("sky (blue).gus")[0], "sky (blue) (Dec 25, 7.32.10 PM).gus");
        for name in [versions(&format!("{}.gus", "\u{e9}".repeat(125))), next(&format!("{}.gus", "x".repeat(251)))].concat() {
            assert!((250..=255).contains(&name.len()) && name.ends_with(".gus"), "{} bytes", name.len());
        }
    }
}
