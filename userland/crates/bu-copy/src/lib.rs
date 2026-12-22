//! One engine per invocation. Pass final destination names (including the
//! basename when targeting a directory). As with bu-walk, callers must keep
//! the trees stable against concurrent renames during path-based operations.
#![forbid(unsafe_code)]
mod backup;
mod tree;
pub use backup::Backup;
pub use bu_walk::Follow;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{
        self as unix, DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt,
    },
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Default, Debug)]
pub struct Preserve {
    pub mode: bool,
    pub ownership: bool,
    pub timestamps: bool,
    pub links: bool,
}
impl Preserve {
    pub const BASIC: Self = Self {
        mode: true,
        ownership: true,
        timestamps: true,
        links: false,
    };
    pub const ALL: Self = Self {
        links: true,
        ..Self::BASIC
    };
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Sparse {
    #[default]
    Auto,
    Always,
    Never,
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Overwrite {
    #[default]
    Replace,
    NoClobber,
    Interactive,
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Operation {
    #[default]
    Copy,
    HardLink,
    SymbolicLink,
    AttributesOnly,
    Move,
    Install {
        mode: u32,
        owner: Option<u32>,
        group: Option<u32>,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Copy,
    Rename,
    CrossDevice,
    Parent,
}
#[derive(Clone, Debug)]
pub struct Options {
    /// Compare contents and requested attributes before installing.
    pub compare: bool,
    pub rename_only: bool,
    pub remove_destination: bool,
    pub one_file_system: bool,
    pub copy_contents: bool,
    pub report: Option<Report>,
    pub parents: bool,
    pub operation: Operation,
    pub recursive: bool,
    pub follow: Follow,
    pub preserve: Preserve,
    pub sparse: Sparse,
    pub backup: Backup,
    pub overwrite: Overwrite,
    pub update: bool,
    /// For cp, unlink and recreate only if opening the destination fails.
    /// For mv, -f also suppresses the protected destination prompt.
    pub force: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            compare: false,
            rename_only: false,
            remove_destination: false,
            one_file_system: false,
            copy_contents: false,
            report: None,
            parents: false,
            operation: Operation::Copy,
            recursive: false,
            follow: Follow::Logical,
            preserve: Preserve::default(),
            sparse: Sparse::Auto,
            backup: Backup::None,
            overwrite: Overwrite::Replace,
            update: false,
            force: false,
        }
    }
}
impl Options {
    pub fn recursive() -> Self {
        Self {
            recursive: true,
            follow: Follow::Physical,
            ..Self::default()
        }
    }
    pub fn moving() -> Self {
        Self {
            operation: Operation::Move,
            preserve: Preserve::ALL,
            ..Self::recursive()
        }
    }
    pub fn install() -> Self {
        Self {
            operation: Operation::Install {
                mode: 0o755,
                owner: None,
                group: None,
            },
            ..Self::default()
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Skipped,
    Done { backup: Option<PathBuf> },
}

type Id = (u64, u64);
type Entry = (Id, std::ffi::OsString);
fn entry(path: &Path) -> io::Result<Entry> {
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    Ok((id(&fs::metadata(tree::parent(path))?), name.to_owned()))
}
fn id(m: &Metadata) -> Id {
    (m.dev(), m.ino())
}
fn stream(m: &Metadata) -> bool {
    let kind = m.file_type();
    kind.is_char_device() || kind.is_block_device() || kind.is_fifo()
}
fn lookup(p: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(p) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
fn directory_conflict(src: &Path, dst: &Path, source_directory: bool) -> io::Error {
    let (from, to) = if source_directory {
        ("directory", "non-directory")
    } else {
        ("non-directory", "directory")
    };
    io::Error::new(
        if source_directory {
            io::ErrorKind::NotADirectory
        } else {
            io::ErrorKind::IsADirectory
        },
        format!(
            "cannot overwrite {to} {} with {from} {}",
            bu_quote::diagnostic(dst),
            bu_quote::diagnostic(src)
        ),
    )
}

/// Install created the file, but could not give it the requested owner or group.
#[derive(Debug)]
pub struct OwnershipError(pub io::Error);
impl std::fmt::Display for OwnershipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for OwnershipError {}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_owned())
}

pub struct Engine {
    options: Options,
    // Distinct names can share an inode or point to the same referent.
    destinations: HashSet<Entry>,
    // A later operand can name the same source inode. Check that the first
    // destination still names the inode we created before linking to it.
    links: HashMap<Id, (PathBuf, Id)>,
}
type Report = fn(&Path, &Path, Option<&Path>, Action);
type Prompt<'a> = dyn FnMut(&Path) -> io::Result<bool> + 'a;

fn identical(src: &Path, dst: &Path, len: u64) -> io::Result<bool> {
    let (mut a, mut b) = (File::open(src)?, File::open(dst)?);
    let mut left = len;
    let (mut x, mut y) = ([0; 8192], [0; 8192]);
    while left != 0 {
        let n = left.min(x.len() as u64) as usize;
        a.read_exact(&mut x[..n])?;
        b.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
        left -= n as u64;
    }
    Ok(true)
}

impl Engine {
    pub fn new(options: Options) -> Self {
        Self {
            options,
            destinations: HashSet::new(),
            links: HashMap::new(),
        }
    }

    pub fn run(
        &mut self,
        src: &Path,
        dst: &Path,
        mut confirm: impl FnMut(&Path) -> io::Result<bool>,
    ) -> io::Result<Outcome> {
        if !self.options.parents {
            return self.operand(src, dst, &mut confirm, false);
        }
        let mut dirs = Vec::new();
        for (from, to) in src.ancestors().skip(1).zip(dst.ancestors().skip(1)) {
            // The preceding directory must exist for a later ".." to resolve.
            // Never apply source metadata to the destination's parent.
            if from.ends_with("..") {
                continue;
            }
            if from.file_name().is_none() {
                break;
            }
            let meta = fs::metadata(from)?;
            if !meta.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            dirs.push((from, to, meta));
        }
        // Keep new parents accessible until their children are in place.
        // Apply source timestamps last, including on existing parents.
        let mut restore = Vec::new();
        let result = (|| {
            for (from, to, meta) in dirs.iter().rev() {
                let mode = if to.is_dir() {
                    None
                } else {
                    let bits = meta.mode() & 0o1777;
                    fs::DirBuilder::new()
                        .mode(if self.options.preserve.mode {
                            0o700
                        } else {
                            bits | 0o700
                        })
                        .create(to)?;
                    if let Some(report) = self.options.report {
                        report(from, to, None, Action::Parent)
                    }
                    Some((fs::metadata(to)?.mode() | 0o1000) & bits)
                };
                restore.push((to, meta, mode));
            }
            self.operand(src, dst, &mut confirm, false)
        })();
        for (to, meta, mode) in restore.into_iter().rev() {
            if let Some(bits) = mode.filter(|_| !self.options.preserve.mode) {
                fs::set_permissions(to, fs::Permissions::from_mode(bits))?;
            }
            self.attributes(to, meta)?;
        }
        result
    }

    /// Use when the caller already knows rename would cross devices.
    pub fn cross_device(
        &mut self,
        src: &Path,
        dst: &Path,
        mut confirm: impl FnMut(&Path) -> io::Result<bool>,
    ) -> io::Result<Outcome> {
        if self.options.operation != Operation::Move {
            return Err(invalid("expected move options"));
        }
        self.operand(src, dst, &mut confirm, true)
    }

    fn operand(
        &mut self,
        src: &Path,
        dst: &Path,
        confirm: &mut Prompt<'_>,
        cross: bool,
    ) -> io::Result<Outcome> {
        let moving = self.options.operation == Operation::Move;
        let meta = if moving || self.options.follow == Follow::Physical {
            fs::symlink_metadata(src)?
        } else {
            fs::metadata(src)?
        };
        if meta.is_dir() {
            if !self.options.recursive {
                return Err(io::ErrorKind::IsADirectory.into());
            }
            tree::check_destination(&meta, dst)?;
            if !moving {
                self.tree(src, dst, Some(confirm))?;
                return Ok(Outcome::Done { backup: None });
            }
        }
        self.replace(src, dst, &meta, confirm, cross, Some(entry(dst)?))
    }

    fn replace(
        &mut self,
        src: &Path,
        dst: &Path,
        m: &Metadata,
        confirm: &mut Prompt<'_>,
        cross: bool,
        operand: Option<Entry>,
    ) -> io::Result<Outcome> {
        let opts = &self.options;
        let moving = opts.operation == Operation::Move;
        let old = lookup(dst)?;
        let validate_link = || -> io::Result<()> {
            if opts.operation == Operation::SymbolicLink
                && src.is_relative()
                && id(&fs::metadata(tree::parent(dst))?) != id(&fs::metadata(".")?)
            {
                return Err(invalid(&format!(
                    "{}: can make relative symbolic links only in current directory",
                    bu_quote::diagnostic(dst)
                )));
            }
            Ok(())
        };
        if old.is_none() {
            validate_link()?
        }
        let mut first = if opts.preserve.links {
            match self.links.get(&id(m)) {
                Some((p, expected)) if lookup(p)?.as_ref().map(id) == Some(*expected) => {
                    Some(p.clone())
                }
                _ => None,
            }
        } else {
            None
        };
        let mut backup = None;
        if let Some(target) = &old {
            if opts.overwrite == Overwrite::NoClobber {
                return Ok(Outcome::Skipped);
            }
            let refuse = || {
                let quote = |p: &Path| bu_quote::diagnostic(p);
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "will not overwrite just-created {} with {}",
                        quote(dst),
                        quote(src)
                    ),
                )
            };
            // Check the entry before following a possibly dangling link, and
            // before prompting, backing up or staging a hard-linked payload.
            if !matches!(opts.backup, Backup::Numbered)
                && operand
                    .as_ref()
                    .is_some_and(|key| self.destinations.contains(key))
            {
                return Err(refuse());
            }
            let through = target.is_symlink()
                && !opts.remove_destination
                && matches!(opts.operation, Operation::Copy | Operation::AttributesOnly)
                && (m.is_file() || (!opts.recursive && stream(m)))
                && first.is_none()
                && matches!(opts.backup, Backup::None);
            let resolved = if through {
                Some(fs::metadata(dst)?)
            } else {
                None
            };
            let dest = resolved.as_ref().unwrap_or(target);
            if let Operation::Install { mode, owner, group } = opts.operation {
                if opts.compare
                    && m.is_file()
                    && dest.is_file()
                    && m.len() == dest.len()
                    && mode == dest.mode() & 0o7777
                    && dest.uid() == owner.unwrap_or_else(|| bu_sys::user_ids().1)
                    && dest.gid() == group.unwrap_or_else(bu_sys::effective_gid)
                    && identical(src, dst, m.len()).unwrap_or(false)
                {
                    return Ok(Outcome::Skipped);
                }
            }
            if dest.is_dir() != m.is_dir() {
                return Err(directory_conflict(src, dst, m.is_dir()));
            }
            // Replacing the referent with its own link loses the payload.
            // A backup moves that payload aside before publication.
            if m.is_symlink()
                && matches!(opts.backup, Backup::None)
                && fs::metadata(src).is_ok_and(|referent| id(&referent) == id(target))
                // Another hard link only helps if the symlink uses that other entry.
                && !(moving && target.nlink() > 1 && entry(&fs::canonicalize(src)?)? != entry(dst)?)
            {
                if opts.operation == Operation::HardLink {
                    return Ok(Outcome::Skipped);
                }
                return Err(invalid("source and destination are the same file"));
            }
            let source = fs::symlink_metadata(src)?;
            if opts.operation == Operation::HardLink && id(target) == id(m) {
                return Ok(Outcome::Skipped);
            }
            // Unlinking a distinct hard link leaves the source name intact.
            // Never apply this exception to a followed symlink or a path alias.
            let split_link = (opts.remove_destination
                || (moving && !matches!(opts.backup, Backup::None))
                || matches!(opts.operation, Operation::Install { .. }))
                && source.is_file()
                && source.nlink() > 1
                && id(&source) == id(target)
                && entry(src)? != entry(dst)?;
            if !split_link && (id(dest) == id(m) || id(target) == id(&source)) {
                return Err(invalid("source and destination are the same file"));
            }
            if opts.operation == Operation::Copy
                && !opts.remove_destination
                && (m.is_file() || (!opts.recursive && stream(m)))
                && !dest.is_file()
                && !stream(dest)
                && matches!(opts.backup, Backup::None)
            {
                return Err(io::ErrorKind::Unsupported.into());
            }
            if opts.update
                && !m.is_dir()
                && first.is_none()
                && (m.mtime(), m.mtime_nsec()) <= (dest.mtime(), dest.mtime_nsec())
            {
                return Ok(Outcome::Skipped);
            }
            validate_link()?;
            let protected = moving
                && opts.overwrite == Overwrite::Replace
                && !opts.force
                && !target.is_symlink()
                && bu_sys::isatty_fd(0)
                && bu_sys::check_access(dst.as_os_str().as_encoded_bytes(), bu_sys::Access::WRITE)
                    .is_err();
            if (opts.overwrite == Overwrite::Interactive || protected) && !confirm(dst)? {
                return Ok(Outcome::Skipped);
            }
            if !moving
                && self
                    .links
                    .get(&id(m))
                    .is_some_and(|(_, out)| *out == id(target))
                && first.is_some()
            {
                return Ok(Outcome::Skipped);
            }
            backup = opts.backup.name(dst)?;
            if let Some(path) = &backup {
                if let Some(b) = lookup(path)? {
                    if self.destinations.contains(&entry(path)?)
                        || id(&b) == id(m)
                        || id(&b) == id(target)
                        || id(&b) == id(&fs::symlink_metadata(src)?)
                    {
                        return Err(invalid("backup would overwrite an operand"));
                    }
                }
                // A staged hard link must follow its first output through
                // the backup rename. The destination name will be vacant.
                if let Some(previous) = &first {
                    if entry(previous)? == entry(dst)? {
                        first = Some(path.clone());
                    }
                }
                fs::rename(dst, path)?;
            }
        }
        let result = if moving {
            self.move_file(src, dst, m, cross, first.as_deref())
        } else {
            let existing = old.as_ref().filter(|_| backup.is_none());
            self.leaf(src, dst, m, existing, first.as_deref())
                .map(|()| false)
        };
        let remove_source = result.or_else(|e| {
            if let Some(path) = &backup {
                fs::rename(path, dst)?
            }
            Err(e)
        })?;
        // Publication can succeed even if removing the source later fails.
        let out = fs::symlink_metadata(dst)?;
        if let Some(key) = operand {
            let is_stream =
                if out.is_symlink() && !m.is_symlink() && self.options.operation == Operation::Copy
                {
                    stream(&fs::metadata(dst)?)
                } else {
                    stream(&out)
                };
            if !is_stream || moving || self.options.recursive {
                self.destinations.insert(key);
            }
        }
        if remove_source {
            if m.is_dir() {
                fs::remove_dir_all(src)?
            } else {
                fs::remove_file(src)?
            }
        }
        if self.options.preserve.links
            && !m.is_dir()
            && first.is_none()
            && (!out.is_symlink() || m.is_symlink())
        {
            self.links.insert(id(m), (dst.to_owned(), id(&out)));
        }
        if let Some(report) = self.options.report {
            report(
                src,
                dst,
                backup.as_deref(),
                if remove_source {
                    Action::CrossDevice
                } else if moving {
                    Action::Rename
                } else {
                    Action::Copy
                },
            );
        }
        Ok(Outcome::Done { backup })
    }

    fn leaf(
        &self,
        src: &Path,
        dst: &Path,
        m: &Metadata,
        existing: Option<&Metadata>,
        first: Option<&Path>,
    ) -> io::Result<()> {
        let exists = existing.is_some();
        let operation = self.options.operation;
        if matches!(operation, Operation::HardLink | Operation::SymbolicLink) {
            if exists {
                if !self.options.force
                    && !self.options.remove_destination
                    && self.options.overwrite != Overwrite::Interactive
                {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                fs::remove_file(dst)?;
            }
            return if operation == Operation::SymbolicLink {
                unix::symlink(src, dst)
            } else if !m.is_symlink() && src.is_symlink() {
                fs::hard_link(fs::canonicalize(src)?, dst)
            } else {
                fs::hard_link(src, dst)
            };
        }
        if operation == Operation::AttributesOnly && m.is_file() {
            if exists && self.options.remove_destination {
                fs::remove_file(dst)?
            }
            if !exists || self.options.remove_destination {
                OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(m.mode() & 0o777)
                    .open(dst)?;
            }
            return self.attributes(dst, m);
        }
        let replace = self.options.remove_destination
            || (self.options.preserve.links
                && existing.is_some_and(|target| target.is_file() && target.nlink() > 1))
            || first.is_some()
            || m.is_symlink()
            || matches!(self.options.operation, Operation::Install { .. });
        if let Some(path) = first {
            if exists {
                fs::remove_file(dst)?
            }
            return fs::hard_link(path, dst);
        }
        if m.is_symlink() {
            let link = fs::read_link(src)?;
            if exists {
                fs::remove_file(dst)?
            }
            unix::symlink(link, dst)?;
        } else if self.options.recursive && !self.options.copy_contents && !m.is_file() {
            if exists {
                fs::remove_file(dst)?;
            }
            let permissions = if self.options.preserve.mode {
                0o600
            } else {
                m.mode() & 0o777
            };
            bu_sys::make_node(dst, (m.mode() & bu_sys::S_IFMT) | permissions, m.rdev())?;
        } else {
            if !m.is_file() && !stream(m) {
                return Err(io::ErrorKind::Unsupported.into());
            }
            let mut input = File::open(src)?;
            if exists && replace {
                fs::remove_file(dst)?
            }
            let create = || {
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(
                        if self.options.preserve.mode
                            || matches!(operation, Operation::Install { .. })
                        {
                            0o600
                        } else {
                            m.mode() & 0o777
                        },
                    )
                    .open(dst)
            };
            let mut output = if exists && !replace {
                match OpenOptions::new().write(true).open(dst) {
                    Ok(mut file) => {
                        let target = file.metadata()?;
                        if id(&target) == id(m) {
                            return Err(invalid("invalid destination"));
                        }
                        if stream(&target) {
                            return transfer(&mut input, &mut file, false);
                        }
                        if !target.is_file() {
                            return Err(invalid("invalid destination"));
                        }
                        file.set_len(0)?;
                        file
                    }
                    Err(_) if self.options.force => {
                        fs::remove_file(dst)?;
                        create()?
                    }
                    Err(e) => return Err(e),
                }
            } else {
                create()?
            };
            let holes = m.is_file()
                && match self.options.sparse {
                    Sparse::Auto => m.blocks().saturating_mul(512) < m.len(),
                    Sparse::Always => true,
                    Sparse::Never => false,
                };
            transfer(&mut input, &mut output, holes)?;
        }
        self.attributes(dst, m)
    }

    fn attributes(&self, dst: &Path, m: &Metadata) -> io::Result<()> {
        let p = self.options.preserve;
        let (owner, group, mut mode) = match self.options.operation {
            Operation::Install { mode, owner, group } => (owner, group, Some(mode)),
            _ => (
                p.ownership.then(|| m.uid()),
                p.ownership.then(|| m.gid()),
                p.mode.then(|| m.mode() & 0o7777),
            ),
        };
        if owner.is_some() || group.is_some() {
            let change = if m.is_symlink() {
                unix::lchown(dst, owner, group)
            } else {
                unix::chown(dst, owner, group)
            };
            if let Err(e) = change {
                if matches!(self.options.operation, Operation::Install { .. }) {
                    return Err(io::Error::new(e.kind(), OwnershipError(e)));
                }
                // Only implicit preservation can tolerate unprivileged EPERM.
                if e.raw_os_error() != Some(bu_sys::errno::EPERM) || bu_sys::user_ids().1 == 0 {
                    return Err(e);
                }
                mode = mode.map(|bits| bits & !0o6000);
            }
        }
        // Changing ownership can clear set-ID bits.
        if let Some(bits) = mode.filter(|_| !m.is_symlink()) {
            fs::set_permissions(dst, fs::Permissions::from_mode(bits))?;
        }
        if p.timestamps {
            bu_sys::set_file_times(
                dst,
                (m.atime(), m.atime_nsec()),
                (m.mtime(), m.mtime_nsec()),
                m.is_symlink(),
            )?;
        }
        Ok(())
    }
}

// Until SEEK_HOLE is available, only seek over verified zero blocks. A seek
// beyond EOF does not extend a file, so explicitly size a trailing hole.
fn transfer(input: &mut File, output: &mut File, holes: bool) -> io::Result<()> {
    let mut buffer = [0; 65536];
    let mut length = 0;
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        length += count as u64;
        let bytes = &buffer[..count];
        if !holes {
            output.write_all(bytes)?;
            continue;
        }
        let mut start = 0;
        for (index, block) in bytes.chunks(4096).enumerate() {
            if block.iter().all(|b| *b == 0) {
                let end = index * 4096;
                output.write_all(&bytes[start..end])?;
                output.seek(SeekFrom::Current(block.len() as i64))?;
                start = end + block.len();
            }
        }
        output.write_all(&bytes[start..])?;
    }
    if holes {
        output.set_len(length)?
    }
    Ok(())
}
