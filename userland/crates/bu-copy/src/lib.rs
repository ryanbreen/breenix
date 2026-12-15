//! One engine per invocation. Pass final destination names (including the
//! basename when targeting a directory). As with bu-walk, callers must keep
//! the trees stable against concurrent renames during path-based operations.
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
    Move,
    Install {
        mode: u32,
        owner: Option<u32>,
        group: Option<u32>,
    },
}
#[derive(Clone, Debug)]
pub struct Options {
    pub operation: Operation,
    pub recursive: bool,
    pub follow: Follow,
    pub preserve: Preserve,
    pub sparse: Sparse,
    pub backup: Backup,
    pub overwrite: Overwrite,
    pub update: bool,
    /// For cp, unlink and recreate only if opening the destination fails.
    /// For mv, -f selects Overwrite::Replace instead of Interactive.
    pub force: bool,
}
impl Default for Options {
    fn default() -> Self {
        Self {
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
type Prompt<'a> = dyn FnMut(&Path) -> io::Result<bool> + 'a;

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
        self.operand(src, dst, &mut confirm, false)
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
                let quote = |p: &Path| bu_quote::Style::ShellAlways.quote(&p.to_string_lossy());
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
                && opts.operation == Operation::Copy
                && (m.is_file() || (!opts.recursive && stream(m)))
                && first.is_none()
                && matches!(opts.backup, Backup::None);
            let resolved = if through {
                Some(fs::metadata(dst)?)
            } else {
                None
            };
            let dest = resolved.as_ref().unwrap_or(target);
            if dest.is_dir() != m.is_dir() {
                return Err(invalid("directory and non-directory operands"));
            }
            if id(dest) == id(m) || id(target) == id(&fs::symlink_metadata(src)?) {
                return Err(invalid("source and destination are the same file"));
            }
            if opts.operation == Operation::Copy
                && (m.is_file() || (!opts.recursive && stream(m)))
                && !dest.is_file()
                && !stream(dest)
                && matches!(opts.backup, Backup::None)
            {
                return Err(io::ErrorKind::Unsupported.into());
            }
            if (opts.update
                && !m.is_dir()
                && first.is_none()
                && (m.mtime(), m.mtime_nsec()) <= (dest.mtime(), dest.mtime_nsec()))
                || (opts.overwrite == Overwrite::Interactive && !confirm(dst)?)
            {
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
        let exists = old.is_some() && backup.is_none();
        let result = if moving {
            self.move_file(src, dst, m, cross, first.as_deref())
        } else {
            self.leaf(src, dst, m, exists, first.as_deref())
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
            let is_stream = if out.is_symlink() && !m.is_symlink() {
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
        Ok(Outcome::Done { backup })
    }

    fn leaf(
        &self,
        src: &Path,
        dst: &Path,
        m: &Metadata,
        exists: bool,
        first: Option<&Path>,
    ) -> io::Result<()> {
        let replace = first.is_some()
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
        } else if self.options.recursive && !m.is_file() {
            if exists {
                fs::remove_file(dst)?;
            }
            let permissions = if self.options.preserve.mode {
                0o600
            } else {
                m.mode() & 0o777
            };
            bu_sys::make_node(dst, (m.mode() & 0o170000) | permissions, m.rdev())?;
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
                    .mode(if self.options.preserve.mode || replace {
                        0o600
                    } else {
                        m.mode() & 0o777
                    })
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
                // Only implicit preservation can tolerate unprivileged EPERM.
                if e.raw_os_error() != Some(1)
                    || matches!(self.options.operation, Operation::Install { .. })
                    || bu_sys::user_ids().1 == 0
                {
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
