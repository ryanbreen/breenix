//! What a service sees of the files: one table with a row for each folder or file that a setting is about, by its real
//! path.
//!
//! A path is followed through its links once, inside the root that the service will have, so that two names of one
//! folder are one row. All mounts are made from that table, the outer folders first, so that a folder that is bound
//! into an empty file system is there. Then every mount that the service can reach becomes read-only as the closest row
//! around it says, and the same table is held against what the kernel shows. What is not in force ends the service.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::{Error, ErrorKind};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use super::child::{mount, EINVAL, ENOTDIR, MS_BIND, MS_NODEV, MS_NOSUID, MS_RDONLY, MS_REC, MS_REMOUNT, NOTHING};
use super::folder::{parts, LINKS};

/// What is in the place of a folder or a file.
pub enum What {
    /// The folder or file itself.
    Same,
    /// Another one, held open since before the first mount, and its path.
    Bind(std::fs::File, String),
    /// A new file system without files.
    Empty,
    /// A folder that nobody can look into, or a file with nothing in it.
    Nothing,
}

struct Row {
    what: What,
    read_only: bool,
    /// Without the folder or file there is no row.
    optional: bool,
    key: String,
}

pub struct View {
    root: PathBuf,
    rows: BTreeMap<PathBuf, Row>,
    /// For a folder and for a file.
    nothing: [std::fs::File; 2],
    /// The kernel binds files, and has read-only parts of /dev, /proc, and /sys.
    binds: bool,
}

type Told<T> = Result<T, String>;

fn open(path: &str) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().read(true).custom_flags(libbreenix::fs::O_PATH as i32).open(path)
}

/// Which folder or file it is.
fn id(file: &std::fs::File) -> Option<(u64, u64)> {
    file.metadata().map(|there| (there.dev(), there.ino())).ok()
}

fn is_folder(file: &std::fs::File) -> bool {
    file.metadata().is_ok_and(|there| there.is_dir())
}

/// Bind what was opened as `path`, whatever is mounted there by now.
fn bind(file: &std::fs::File, path: &str, to: &str, flags: u64) -> std::io::Result<()> {
    match mount(&format!("/proc/self/fd/{}", file.as_raw_fd()), to, "", MS_BIND | flags, "") {
        // The kernel takes what is in /dev, /proc, and /sys by its path only.
        Err(why) if why.raw_os_error() == Some(EINVAL) && open(path).is_ok_and(|now| id(&now).is_some() && id(&now) == id(file)) => mount(path, to, "", MS_BIND | flags, ""),
        bound => bound,
    }
}

/// Where a path leads inside `root`. What is missing on the way has no links.
fn real(root: &Path, path: &Path) -> std::io::Result<PathBuf> {
    let mut at = root.to_path_buf();
    let mut left: Vec<OsString> = parts(path).collect();
    let mut links = 0;
    while let Some(part) = left.pop() {
        if part == ".." {
            if at != root { at.pop(); }
            continue;
        }
        let next = at.join(&part);
        match std::fs::symlink_metadata(&next) {
            Ok(there) if there.is_symlink() => {
                links += 1;
                if links > LINKS { return Err(Error::from_raw_os_error(40)); }
                let target = std::fs::read_link(&next)?;
                if target.is_absolute() { at = root.to_path_buf(); }
                left.extend(parts(&target));
            }
            Err(why) if ![ErrorKind::NotFound, ErrorKind::NotADirectory].contains(&why.kind()) => return Err(why),
            _ => at = next,
        }
    }
    Ok(at)
}

impl View {
    /// To be called in the mount namespace of the service, as folders of another one cannot be bound.
    pub fn new(root: &str, binds: bool) -> Told<Self> {
        let root = std::fs::canonicalize(root).map_err(|why| format!("RootDirectory={root}: {why}"))?;
        let nothing = |path: &str| open(path).map_err(|why| format!("{path}: {why}"));
        Ok(Self { root, rows: BTreeMap::new(), nothing: [nothing(NOTHING[0])?, nothing(NOTHING[1])?], binds })
    }

    /// Hold a folder or a file of the system for a row. None if it is missing and may be.
    pub fn source(&self, key: &str, path: &str, optional: bool) -> Told<Option<What>> {
        match open(path) {
            Ok(file) if !self.binds && !is_folder(&file) => Err(format!("{key}{path}: this kernel binds only folders")),
            Ok(file) => Ok(Some(What::Bind(file, path.into()))),
            Err(why) if optional && why.kind() == ErrorKind::NotFound => Ok(None),
            Err(why) => Err(format!("{key}{path}: {why}")),
        }
    }

    fn real(&self, key: &str, path: &str) -> Told<PathBuf> {
        real(&self.root, Path::new(path)).map_err(|why| format!("{key} {path}: {why}"))
    }

    /// What the unit itself says of a folder. Of two rules for one folder the stricter one holds.
    pub fn set(&mut self, key: &str, path: &str, what: What, read_only: bool, optional: bool) -> Told<()> {
        let at = self.real(key, path)?;
        if at == Path::new("/") && !matches!(what, What::Same) { return Err(format!("{key} {path}: nothing else can be the root folder itself")); }
        let Some(row) = self.rows.get_mut(&at) else {
            self.rows.insert(at, Row { what, read_only, optional, key: key.into() });
            return Ok(());
        };
        row.read_only |= read_only;
        row.optional &= optional;
        match (&row.what, &what) {
            (_, What::Same) | (What::Empty, What::Empty) | (What::Nothing, What::Nothing) => {}
            (What::Same, _) => (row.what, row.key) = (what, key.into()),
            (What::Bind(old, _), What::Bind(new, _)) if id(old) == id(new) => {}
            _ => return Err(format!("{} and {key} want two different things at {}", row.key, at.display())),
        }
        Ok(())
    }

    /// What a setting without paths says of something that is there. What the unit itself says goes before it.
    pub fn add(&mut self, key: &str, path: &str, what: What, read_only: bool, optional: bool) -> Told<()> {
        let at = self.real(key, path)?;
        // The other rows can be about something in a folder that is still to be bound.
        if matches!(what, What::Empty) && !std::fs::symlink_metadata(&at).is_ok_and(|there| there.is_dir()) { return Ok(()); }
        match self.rows.get_mut(&at) {
            None => { self.rows.insert(at, Row { what, read_only, optional, key: key.into() }); }
            Some(row) if matches!(row.what, What::Same) && !matches!(what, What::Same) => {
                row.read_only |= matches!(what, What::Nothing);
                (row.what, row.key) = (what, key.into());
            }
            Some(_) => {}
        }
        Ok(())
    }

    /// The closest row around a path, with its folder.
    fn around(&self, path: &Path) -> Option<(&Path, &Row)> {
        path.ancestors().find_map(|folder| self.rows.get_key_value(folder)).map(|(folder, row)| (folder.as_path(), row))
    }

    /// Whether a kernel without these binds refuses `why` for it, so that the program runs without the rule.
    fn is_beyond(&self, path: &Path, why: &Error) -> bool {
        !self.binds && why.raw_os_error() == Some(EINVAL) && ["dev", "proc", "sys"].iter().any(|own| path.starts_with(self.root.join(own)))
    }

    /// Make it so. `cannot` hears of settings that a kernel without these binds cannot give.
    pub fn mount(mut self, cannot: &mut dyn FnMut(&str)) -> Told<()> {
        // Their order has each folder before what is in it.
        for path in self.rows.keys().cloned().collect::<Vec<_>>() {
            if !self.mount_one(&path, cannot)? { self.rows.remove(&path); }
        }
        let wrong = |why: Error| format!("the mounts: {why}");
        let mut open = Vec::new();
        for (path, flags) in Mounts::read().map_err(wrong)?.reachable() {
            let Some((_, row)) = self.around(&path).filter(|(_, row)| row.read_only && flags & MS_RDONLY == 0) else { continue };
            match mount("none", &name(&path)?, "", MS_REMOUNT | MS_BIND | MS_RDONLY | flags, "") {
                Ok(()) => {}
                Err(why) if self.is_beyond(&path, &why) => {
                    cannot(&row.key);
                    open.push(path);
                }
                Err(why) if why.raw_os_error() == Some(EINVAL) => return Err(format!("{} {}: what is mounted there cannot be read-only here", row.key, path.display())),
                Err(why) => return Err(format!("{} {}: {why}", row.key, path.display())),
            }
        }
        let now = Mounts::read().map_err(wrong)?.reachable();
        for (path, row) in &self.rows {
            if path != Path::new("/") && !now.contains_key(path) { return Err(format!("{} is not in force at {}", row.key, path.display())); }
        }
        let strict = |path: &Path| self.around(path).is_some_and(|(_, row)| row.read_only);
        match now.iter().find(|(path, flags)| *flags & MS_RDONLY == 0 && strict(path) && !open.contains(path)) {
            Some((path, _)) => Err(format!("{} can still be written", path.display())),
            None => Ok(()),
        }
    }

    /// Mount what a row says. False if the row needs none.
    fn mount_one(&self, path: &Path, cannot: &mut dyn FnMut(&str)) -> Told<bool> {
        let Some(row) = self.rows.get(path) else { return Ok(false) };
        let wrong = |why: &dyn std::fmt::Display| format!("{} {}: {why}", row.key, path.display());
        let above = path.parent().and_then(|parent| self.around(parent));
        if let Some((hidden, _)) = above.filter(|(_, above)| matches!(above.what, What::Nothing)) {
            return match row.what {
                What::Bind(..) | What::Empty if row.optional => Ok(false),
                What::Bind(..) | What::Empty => Err(wrong(&format!("the unit must not see {}, where this would be", hidden.display()))),
                What::Same if !row.read_only => { cannot(&row.key); Ok(false) }
                _ => Ok(false),
            };
        }
        // What was mounted before can have links of its own.
        let inside = path.strip_prefix(&self.root).unwrap_or(path);
        if real(&self.root, inside).map_err(|why| wrong(&why))? != path { return Err(wrong(&"a link in what is mounted there leads to another folder")); }
        let differs = above.is_some_and(|(_, above)| above.read_only) != row.read_only;
        let is_dir = match std::fs::symlink_metadata(path) {
            Ok(there) => there.is_dir(),
            Err(why) => match &row.what {
                What::Bind(file, _) if !is_folder(file) => { make_file(path).map_err(|why| wrong(&why))?; false }
                What::Bind(..) | What::Empty => { std::fs::create_dir_all(path).map_err(|why| wrong(&why))?; true }
                _ if row.optional => return Ok(false),
                _ => return Err(wrong(&why)),
            },
        };
        let to = name(path)?;
        let done = match &row.what {
            // Its row holds for the root, which is a mount already.
            What::Same if path == Path::new("/") => Ok(()),
            What::Same if !differs => return Ok(false),
            What::Same | What::Nothing if !is_dir && !self.binds => { cannot(&row.key); return Ok(false); }
            What::Same => mount(&to, &to, "", MS_BIND | if is_dir { MS_REC } else { 0 }, ""),
            What::Bind(file, _) if is_folder(file) != is_dir => return Err(wrong(&if is_dir { "a file cannot be bound onto a folder" } else { "a folder cannot be bound onto a file" })),
            What::Bind(file, path) => bind(file, path, &to, if is_dir { MS_REC } else { 0 }),
            What::Empty if !is_dir => Err(Error::from_raw_os_error(ENOTDIR)),
            What::Empty => mount("tmpfs", &to, "tmpfs", MS_NOSUID | MS_NODEV, "mode=0755"),
            What::Nothing => bind(&self.nothing[usize::from(!is_dir)], NOTHING[usize::from(!is_dir)], &to, 0),
        };
        match done {
            Err(why) if matches!(row.what, What::Same | What::Nothing) && self.is_beyond(path, &why) => { cannot(&row.key); Ok(false) }
            done => done.map(|()| true).map_err(|why| wrong(&why)),
        }
    }
}

/// An empty file to bind another one onto, with the folders around it.
fn make_file(path: &Path) -> std::io::Result<()> {
    if let Some(around) = path.parent() { std::fs::create_dir_all(around)?; }
    match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
        Err(why) if why.kind() != ErrorKind::AlreadyExists => Err(why),
        _ => Ok(()),
    }
}

fn name(path: &Path) -> Told<String> {
    path.to_str().map(String::from).ok_or_else(|| format!("{}: not UTF-8", path.display()))
}

struct Mount {
    id: u32,
    parent: u32,
    point: PathBuf,
    flags: u64,
}

/// All mounts of this process, by /proc/PID/mountinfo of proc(5).
struct Mounts(Vec<Mount>);

impl Mounts {
    fn read() -> std::io::Result<Self> {
        let table = std::fs::read("/proc/self/mountinfo")?;
        let mut all = Vec::new();
        for line in table.split(|&byte| byte == b'\n').filter(|line| !line.is_empty()) {
            let words: Vec<&[u8]> = line.split(|&byte| byte == b' ').collect();
            let number = |at: usize| words.get(at).and_then(|word| std::str::from_utf8(word).ok()?.parse().ok());
            let (Some(id), Some(parent), Some(point), Some(options)) = (number(0), number(1), words.get(4), words.get(5)) else {
                return Err(Error::other("a line of mountinfo that says nothing"));
            };
            let flags = options.split(|&byte| byte == b',').map(|option| match option {
                b"ro" => MS_RDONLY, b"nosuid" => MS_NOSUID, b"nodev" => MS_NODEV, b"noexec" => 8, b"noatime" => 0x400, b"nodiratime" => 0x800, b"relatime" => 0x20_0000, _ => 0,
            }).fold(0, |all, flag| all | flag);
            all.push(Mount { id, parent, point: PathBuf::from(OsString::from_vec(plain(point))), flags });
        }
        Ok(Self(all))
    }

    /// The mount that a path is on.
    fn at(&self, path: &Path) -> Option<&Mount> {
        let mut now = self.0.iter().find(|mount| mount.point == Path::new("/") && !self.0.iter().any(|other| other.id == mount.parent && other.id != mount.id))?;
        // On the way down the first mount point counts. Another mount on the same folder is a child of the one below it.
        for _ in 0..self.0.len() {
            let next = self.0.iter().filter(|mount| mount.parent == now.id && mount.id != now.id && path.starts_with(&mount.point));
            let Some(next) = next.min_by_key(|mount| mount.point.as_os_str().as_bytes().len()) else { break };
            now = next;
        }
        Some(now)
    }

    /// The mounts that nothing covers, by their folders, with their flags.
    fn reachable(&self) -> BTreeMap<PathBuf, u64> {
        self.0.iter().filter(|mount| self.at(&mount.point).is_some_and(|there| there.id == mount.id)).map(|mount| (mount.point.clone(), mount.flags)).collect()
    }
}

/// A path of mountinfo, in which some bytes are three octal digits after a backslash.
fn plain(word: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut left = word;
    while let [first, rest @ ..] = left {
        let digits = rest.get(..3).filter(|digits| *first == b'\\' && digits.iter().all(|digit| (b'0'..=b'7').contains(digit)));
        match digits {
            Some(digits) => { out.push(digits.iter().fold(0u8, |all, digit| all.wrapping_mul(8) + (digit - b'0'))); left = &rest[3..]; }
            None => { out.push(*first); left = rest; }
        }
    }
    out
}
