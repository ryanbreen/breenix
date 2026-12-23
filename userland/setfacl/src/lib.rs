//! setfacl(1): change the access control lists of files.
//!
//! Commands (-m, -M, -x, -X, --set, --set-file, -b, -k) apply in order to the
//! files that follow them; a command after a file starts a new list. A result
//! that the permission bits can hold is written with chmod, so it works where
//! the filesystem keeps no ACL; any other result is the ACL attribute, which
//! such a filesystem refuses.
#![forbid(unsafe_code)]
use bu_acl::{long_entry, parse_spec, short_text, Acl, SpecEntry, SpecError, GROUP_OBJ, MASK, OTHER, UNDEFINED, USER_OBJ};
use bu_opt::{Arg, Spec};
use bu_sys::acl::Held;
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const NAME: &str = "setfacl";
const USAGE: &str = "Usage: setfacl [-bkndRLP] { -m|-M|-x|-X ... } file ...";

#[derive(Clone)]
enum Command {
    Modify(Vec<SpecEntry>),
    Remove(Vec<SpecEntry>),
    Set(Vec<SpecEntry>),
    RemoveAll,
    RemoveDefault,
}

#[derive(Default)]
struct Flags {
    default: bool,
    no_mask: bool,
    force_mask: bool,
    test: bool,
    recursive: bool,
    logical: bool,
    physical: bool,
}

/// Why the arguments end the run, with its status.
struct Stop(u8);

pub struct Io<'a> {
    pub input: &'a mut dyn BufRead,
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
}

struct Run<'a, 'b> {
    io: &'a mut Io<'b>,
    flags: Flags,
    status: u8,
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<OsString> = argv.skip(1).collect();
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    let mut io = Io { input: &mut io::stdin().lock(), out: &mut out, err: &mut io::stderr() };
    let status = run(&args, &mut io);
    let _ = io.out.flush();
    ExitCode::from(status)
}

fn help(out: &mut dyn Write) -> io::Result<()> {
    write!(
        out,
        "{} -- set file access control lists
{USAGE}
  -m, --modify=acl        modify the current ACL(s) of file(s)
  -M, --modify-file=file  read ACL entries to modify from file
  -x, --remove=acl        remove entries from the ACL(s) of file(s)
  -X, --remove-file=file  read ACL entries to remove from file
  -b, --remove-all        remove all extended ACL entries
  -k, --remove-default    remove the default ACL
      --set=acl           set the ACL of file(s), replacing the current ACL
      --set-file=file     read ACL entries to set from file
      --mask              do recalculate the effective rights mask
  -n, --no-mask           don't recalculate the effective rights mask
  -d, --default           operations apply to the default ACL
  -R, --recursive         recurse into subdirectories
  -L, --logical           logical walk, follow symbolic links
  -P, --physical          physical walk, do not follow symbolic links
      --restore=file      restore ACLs (inverse of `getfacl -R')
      --test              test mode (ACLs are not modified)
  -v, --version           print version and exit
  -h, --help              this help text

See setfacl(1).
",
        bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION"))
    )
}

const TABLE: [Spec; 18] = [
    Spec::new("modify", Some('m'), Arg::Required),
    Spec::new("modify-file", Some('M'), Arg::Required),
    Spec::new("remove", Some('x'), Arg::Required),
    Spec::new("remove-file", Some('X'), Arg::Required),
    Spec::new("remove-all", Some('b'), Arg::Flag),
    Spec::new("remove-default", Some('k'), Arg::Flag),
    Spec::new("set", None, Arg::Required),
    Spec::new("set-file", None, Arg::Required),
    Spec::new("mask", None, Arg::Flag),
    Spec::new("no-mask", Some('n'), Arg::Flag),
    Spec::new("default", Some('d'), Arg::Flag),
    Spec::new("recursive", Some('R'), Arg::Flag),
    Spec::new("logical", Some('L'), Arg::Flag),
    Spec::new("physical", Some('P'), Arg::Flag),
    Spec::new("restore", None, Arg::Required),
    Spec::new("test", None, Arg::Flag),
    Spec::new("version", Some('v'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
];

const SHORT: &[(char, &str)] = &[
    ('m', "modify"),
    ('M', "modify-file"),
    ('x', "remove"),
    ('X', "remove-file"),
    ('b', "remove-all"),
    ('k', "remove-default"),
    ('n', "no-mask"),
    ('d', "default"),
    ('R', "recursive"),
    ('L', "logical"),
    ('P', "physical"),
    ('v', "version"),
    ('h', "help"),
];

fn usage(err: &mut dyn Write) -> u8 {
    let _ = writeln!(err, "{USAGE}\nTry `{NAME} --help' for more information.");
    2
}

pub fn run(args: &[OsString], io: &mut Io<'_>) -> u8 {
    let mut run = Run { io, flags: Flags::default(), status: 0 };
    match run.arguments(args) {
        Ok(()) => run.status,
        Err(Stop(status)) => status,
    }
}

impl Run<'_, '_> {
    fn arguments(&mut self, args: &[OsString]) -> Result<(), Stop> {
        let mut commands: Vec<Command> = Vec::new();
        let mut after_file = false;
        let mut files = 0usize;
        let mut restore: Option<OsString> = None;
        let mut words = args.iter();
        let mut options_end = false;
        while let Some(word) = words.next() {
            let bytes = word.as_bytes();
            if options_end || bytes == b"-" || !bytes.starts_with(b"-") {
                if commands.is_empty() || restore.is_some() {
                    return Err(Stop(usage(self.io.err)));
                }
                files += 1;
                after_file = true;
                if bytes == b"-" {
                    self.stdin_files(&commands)?;
                } else {
                    self.operand(Path::new(word), &commands);
                }
                continue;
            }
            if bytes == b"--" {
                options_end = true;
                continue;
            }
            // Each option of the word, with the value it takes.
            let mut found: Vec<(&'static str, Option<OsString>)> = Vec::new();
            if let Some(body) = bytes.strip_prefix(b"--") {
                let Ok((name, arg)) = bu_opt::long_option(&TABLE, body) else {
                    return Err(Stop(usage(self.io.err)));
                };
                let attached = body.iter().position(|&b| b == b'=').map(|at| OsString::from_vec(body[at + 1..].to_vec()));
                let value = match (arg, attached) {
                    (Arg::Flag, Some(_)) => return Err(Stop(usage(self.io.err))),
                    (Arg::Required, None) => Some(words.next().ok_or_else(|| Stop(usage(self.io.err)))?.clone()),
                    (_, attached) => attached,
                };
                found.push((name, value));
            } else {
                let mut cluster = &bytes[1..];
                while let Some((&byte, rest)) = cluster.split_first() {
                    let Some(&(_, name)) = SHORT.iter().find(|(c, _)| *c as u32 == u32::from(byte)) else {
                        return Err(Stop(usage(self.io.err)));
                    };
                    cluster = rest;
                    if matches!(name, "modify" | "modify-file" | "remove" | "remove-file") {
                        let value = if cluster.is_empty() {
                            words.next().ok_or_else(|| Stop(usage(self.io.err)))?.clone()
                        } else {
                            OsString::from_vec(cluster.to_vec())
                        };
                        found.push((name, Some(value)));
                        break;
                    }
                    found.push((name, None));
                }
            }
            for (name, value) in found {
                let command = match name {
                    "modify" | "remove" | "set" => {
                        let value = value.unwrap_or_default();
                        let with_perms = name != "remove";
                        let entries = parse_spec(value.as_bytes(), with_perms, !self.flags.default)
                            .map_err(|e| self.spec_error(name, e))?;
                        Some(match name {
                            "modify" => Command::Modify(entries),
                            "remove" => Command::Remove(entries),
                            _ => Command::Set(entries),
                        })
                    }
                    "modify-file" | "remove-file" | "set-file" => {
                        let value = value.unwrap_or_default();
                        let entries = self.spec_file(&value, name != "remove-file")?;
                        Some(match name {
                            "modify-file" => Command::Modify(entries),
                            "remove-file" => Command::Remove(entries),
                            _ => Command::Set(entries),
                        })
                    }
                    "remove-all" => Some(Command::RemoveAll),
                    "remove-default" => Some(Command::RemoveDefault),
                    _ => {
                        match name {
                            "mask" => self.flags.force_mask = true,
                            "no-mask" => self.flags.no_mask = true,
                            "default" => self.flags.default = true,
                            "recursive" => self.flags.recursive = true,
                            "logical" => (self.flags.logical, self.flags.physical) = (true, false),
                            "physical" => (self.flags.logical, self.flags.physical) = (false, true),
                            "test" => self.flags.test = true,
                            "restore" => restore = value,
                            "version" => {
                                let _ = writeln!(self.io.out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                                return Err(Stop(0));
                            }
                            _ => {
                                let _ = help(self.io.out);
                                return Err(Stop(0));
                            }
                        }
                        None
                    }
                };
                if let Some(command) = command {
                    if after_file {
                        commands.clear();
                        after_file = false;
                    }
                    commands.push(command);
                }
            }
        }
        if let Some(file) = restore {
            if files > 0 {
                return Err(Stop(usage(self.io.err)));
            }
            return self.restore(&file);
        }
        if files == 0 {
            return Err(Stop(usage(self.io.err)));
        }
        Ok(())
    }

    fn spec_error(&mut self, name: &str, e: SpecError) -> Stop {
        let option = SHORT.iter().find(|(_, n)| *n == name).map_or_else(|| format!("--{name}"), |(c, _)| format!("-{c}"));
        match e {
            SpecError::Near(at) => {
                let _ = writeln!(self.io.err, "{NAME}: Option {option}: Invalid argument near character {at}");
            }
            SpecError::Incomplete => {
                let _ = writeln!(self.io.err, "{NAME}: Option {option} incomplete");
            }
        }
        Stop(2)
    }

    /// -M, -X, and --set-file: one entry a line, `#` starting a comment, as
    /// getfacl writes them; `-` is the standard input.
    fn spec_file(&mut self, file: &OsStr, with_perms: bool) -> Result<Vec<SpecEntry>, Stop> {
        let text = if file == "-" {
            let mut text = Vec::new();
            self.io.input.read_to_end(&mut text).map(|_| text)
        } else {
            fs::read(file)
        };
        let text = text.map_err(|e| {
            self.report(Path::new(file), &e);
            Stop(2)
        })?;
        let mut entries = Vec::new();
        for (n, line) in text.split(|&b| b == b'\n').enumerate() {
            let line = line.split(|&b| b == b'#').next().unwrap_or_default().trim_ascii();
            if line.is_empty() {
                continue;
            }
            match parse_spec(line, with_perms, !self.flags.default) {
                Ok(read) => entries.extend(read),
                Err(_) => {
                    let _ = self.io.err.write_all(format!("{NAME}: Invalid argument in line {} of file ", n + 1).as_bytes());
                    let _ = self.io.err.write_all(file.as_bytes());
                    let _ = self.io.err.write_all(b"\n");
                    return Err(Stop(2));
                }
            }
        }
        Ok(entries)
    }

    fn stdin_files(&mut self, commands: &[Command]) -> Result<(), Stop> {
        let mut names = Vec::new();
        if let Err(e) = self.io.input.read_to_end(&mut names) {
            self.report(Path::new("-"), &e);
            return Ok(());
        }
        for name in names.split(|&b| b == b'\n').filter(|n| !n.is_empty()) {
            self.operand(Path::new(OsStr::from_bytes(name)), commands);
        }
        Ok(())
    }

    fn report(&mut self, path: &Path, e: &io::Error) {
        self.fail(path, &bu_diag::file_error(e));
    }

    fn fail(&mut self, path: &Path, message: &str) {
        let _ = self.io.err.write_all(format!("{NAME}: ").as_bytes());
        let _ = self.io.err.write_all(path.as_os_str().as_bytes());
        let _ = writeln!(self.io.err, ": {message}");
        self.status = 1;
    }

    /// A command-line file: a link is followed unless -P is given, when it
    /// is passed over.
    fn operand(&mut self, path: &Path, commands: &[Command]) {
        let link = match fs::symlink_metadata(path) {
            Ok(meta) => meta.file_type().is_symlink(),
            Err(e) => return self.report(path, &e),
        };
        if link && self.flags.physical {
            return;
        }
        let meta = match fs::metadata(path) {
            Ok(meta) => meta,
            Err(e) => return self.report(path, &e),
        };
        self.apply(path, commands);
        if self.flags.recursive && meta.is_dir() && (!link || self.flags.logical) {
            let mut seen = HashSet::from([(meta.dev(), meta.ino())]);
            self.walk(path, commands, &mut seen);
        }
    }

    fn walk(&mut self, dir: &Path, commands: &[Command], seen: &mut HashSet<(u64, u64)>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) => return self.report(dir, &e),
        };
        for entry in entries.flatten() {
            let path = child(dir, &entry.file_name());
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) if meta.file_type().is_symlink() && !self.flags.logical => continue,
                Ok(meta) if meta.file_type().is_symlink() => fs::metadata(&path),
                other => other,
            };
            let meta = match meta {
                Ok(meta) => meta,
                Err(e) => {
                    self.report(&path, &e);
                    continue;
                }
            };
            self.apply(&path, commands);
            if meta.is_dir() && seen.insert((meta.dev(), meta.ino())) {
                self.walk(&path, commands, seen);
            }
        }
    }

    /// The file as it stands, with the access ACL its mode gives when it
    /// keeps none.
    fn current(&mut self, target: &dyn Target, path: &Path) -> Option<Old> {
        let read = || -> io::Result<Old> {
            let status = target.status()?;
            let access = read(target, false)?;
            let default = if status.directory { read(target, true)? } else { None };
            Ok(Old {
                stored: access.is_some(),
                access: access.unwrap_or_else(|| Acl::from_mode(status.mode)),
                default: default.unwrap_or_default(),
                status,
            })
        };
        read().map_err(|e| self.report(path, &e)).ok()
    }

    fn apply(&mut self, path: &Path, commands: &[Command]) {
        let target = Named { path, follow: !self.flags.physical };
        let Some(old) = self.current(&target, path) else { return };
        let (access, default) = edit(&old.access, &old.default, old.status.directory, commands, &self.flags);
        self.write(&target, path, &old, &New { access, default, ..New::default() });
    }

    /// Check the new ACLs, then print them for --test, or write what
    /// changed. A write that fails is reported, and what was written before
    /// it is put back.
    fn write(&mut self, target: &dyn Target, path: &Path, old: &Old, new: &New) {
        for (acl, kind) in [(&new.access, "access"), (&new.default, "default")] {
            if kind == "default" && acl.0.is_empty() {
                continue;
            }
            if let Err((problem, at)) = acl.check() {
                let message = format!("Malformed {kind} ACL `{}': {} at entry {}", entries_text(acl), problem.text(), at + 1);
                return self.fail(path, &message);
            }
        }
        let access_changed = new.access != old.access;
        let default_changed = new.default != old.default;
        if self.flags.test {
            let text = |changed: bool, acl: &Acl, prefix| if changed { short_text(acl, prefix, false) } else { "*".to_owned() };
            let mut line = path.as_os_str().as_bytes().to_vec();
            line.extend_from_slice(format!(": {},{}\n", text(access_changed, &new.access, ""), text(default_changed, &new.default, "d:")).as_bytes());
            let _ = self.io.out.write_all(&line);
            return;
        }
        if default_changed && !new.default.0.is_empty() && !old.status.directory {
            return self.fail(path, "Only directories can have default ACLs");
        }
        let mut done = Done::default();
        if let Err(e) = change(target, old, new, &mut done) {
            self.report(path, &e);
            for message in put_back(target, old, &done) {
                self.fail(path, &message);
            }
        }
    }

    /// --restore: the blocks `getfacl -R` writes, each a `# file:` line, the
    /// owner, group, and flags comments, and the entries.
    fn restore(&mut self, file: &OsStr) -> Result<(), Stop> {
        let text = if file == "-" {
            let mut text = Vec::new();
            self.io.input.read_to_end(&mut text).map(|_| text)
        } else {
            fs::read(file)
        };
        let text = match text {
            Ok(text) => text,
            Err(e) => {
                self.report(Path::new(file), &e);
                return Err(Stop(2));
            }
        };
        let mut block: Option<Block> = None;
        for (n, line) in text.split(|&b| b == b'\n').enumerate() {
            let line = line.trim_ascii();
            if line.is_empty() {
                if let Some(block) = block.take() {
                    self.restore_block(block);
                }
                continue;
            }
            if let Some(comment) = line.strip_prefix(b"#") {
                let comment = comment.trim_ascii();
                let field = |key: &[u8]| comment.strip_prefix(key).map(|v| v.trim_ascii().to_vec());
                if let Some(name) = field(b"file:") {
                    if let Some(block) = block.take() {
                        self.restore_block(block);
                    }
                    block = Some(Block { path: PathBuf::from(OsString::from_vec(unescape_path(&name))), ..Block::default() });
                } else if let Some(b) = block.as_mut() {
                    if let Some(owner) = field(b"owner:") {
                        b.owner = Some(owner);
                    } else if let Some(group) = field(b"group:") {
                        b.group = Some(group);
                    } else if let Some(flags) = field(b"flags:") {
                        b.flags = flags_mode(&flags);
                    }
                }
                continue;
            }
            let Some(b) = block.as_mut() else { continue };
            let entry = line.split(|&b| b == b'#').next().unwrap_or_default().trim_ascii();
            match parse_spec(entry, true, true) {
                Ok(entries) => b.entries.extend(entries),
                Err(_) => {
                    let _ = self.io.err.write_all(format!("{NAME}: ").as_bytes());
                    let _ = self.io.err.write_all(file.as_bytes());
                    let _ = writeln!(self.io.err, ": Invalid argument in line {}", n + 1);
                    self.status = 1;
                    return Ok(());
                }
            }
        }
        if let Some(block) = block.take() {
            self.restore_block(block);
        }
        Ok(())
    }

    /// One file's block. The file is looked up once, and every read, write,
    /// and undo goes to the file found then, which must be a directory when
    /// the name is one only a directory has. Under -P a path with a link in
    /// it is passed over, as a link operand is.
    fn restore_block(&mut self, block: Block) {
        let path = block.path.as_path();
        let name = path.as_os_str().as_bytes();
        let directory = name.ends_with(b"/") || name.ends_with(b"/.");
        let held = if self.flags.physical {
            open_physical(path, directory)
        } else {
            Held::open(&bu_sys::Entry { parent: None, name: path }, true, directory).map(Some)
        };
        match held {
            Ok(Some(held)) => self.restore_to(&held, &block),
            Ok(None) => {}
            Err(e) => self.report(path, &e),
        }
    }

    fn restore_to(&mut self, target: &dyn Target, block: &Block) {
        let path = block.path.as_path();
        let Some(old) = self.current(target, path) else { return };
        let mut new = New { special: Some(block.flags), ..New::default() };
        for e in &block.entries {
            let acl = if e.default { &mut new.default } else { &mut new.access };
            acl.put(e.tag, e.id, e.perm.map_or(0, |p| p.bits));
        }
        if new.access.0.is_empty() {
            new.access = old.access.clone();
        }
        new.uid = block.owner.as_deref().and_then(|o| bu_acl::lookup(bu_acl::USER, o));
        new.gid = block.group.as_deref().and_then(|g| bu_acl::lookup(bu_acl::GROUP, g));
        self.write(target, path, &old, &new);
    }
}

/// What a file has, before a change.
struct Old {
    status: Status,
    access: Acl,
    /// Whether the access ACL is a stored one, not only the mode's.
    stored: bool,
    default: Acl,
}

/// What a change gives a file. Only a restore gives an owner, a group, or
/// special bits.
#[derive(Default)]
struct New {
    uid: Option<u32>,
    gid: Option<u32>,
    access: Acl,
    default: Acl,
    special: Option<u32>,
}

/// The parts of a change that were written.
#[derive(Default)]
struct Done {
    owner: bool,
    default: bool,
    access: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Status {
    /// The permission and special bits.
    mode: u32,
    uid: u32,
    gid: u32,
    directory: bool,
}

impl From<fs::Metadata> for Status {
    fn from(meta: fs::Metadata) -> Status {
        Status { mode: meta.mode() & 0o7777, uid: meta.uid(), gid: meta.gid(), directory: meta.is_dir() }
    }
}

/// Where the owner, mode, and ACL calls go.
trait Target {
    fn status(&self) -> io::Result<Status>;
    fn get(&self, default: bool) -> io::Result<Option<Vec<u8>>>;
    fn set(&self, default: bool, value: &[u8]) -> io::Result<()>;
    fn remove(&self, default: bool) -> io::Result<()>;
    fn chown(&self, uid: Option<u32>, gid: Option<u32>) -> io::Result<()>;
    fn set_mode(&self, mode: u32) -> io::Result<()>;
}

/// A file by name, for the commands on operands.
struct Named<'a> {
    path: &'a Path,
    follow: bool,
}

impl Target for Named<'_> {
    fn status(&self) -> io::Result<Status> {
        if self.follow { fs::metadata(self.path) } else { fs::symlink_metadata(self.path) }.map(Status::from)
    }
    fn get(&self, default: bool) -> io::Result<Option<Vec<u8>>> {
        bu_sys::acl::get(self.path, default, self.follow)
    }
    fn set(&self, default: bool, value: &[u8]) -> io::Result<()> {
        bu_sys::acl::set(self.path, default, self.follow, value)
    }
    fn remove(&self, default: bool) -> io::Result<()> {
        bu_sys::acl::remove(self.path, default, self.follow)
    }
    fn chown(&self, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
        if self.follow {
            std::os::unix::fs::chown(self.path, uid, gid)
        } else {
            std::os::unix::fs::lchown(self.path, uid, gid)
        }
    }
    fn set_mode(&self, mode: u32) -> io::Result<()> {
        fs::set_permissions(self.path, fs::Permissions::from_mode(mode))
    }
}

/// The file a restore's block found.
impl Target for Held {
    fn status(&self) -> io::Result<Status> {
        self.metadata().map(Status::from)
    }
    fn get(&self, default: bool) -> io::Result<Option<Vec<u8>>> {
        self.get(default)
    }
    fn set(&self, default: bool, value: &[u8]) -> io::Result<()> {
        self.set(default, value)
    }
    fn remove(&self, default: bool) -> io::Result<()> {
        self.remove(default)
    }
    fn chown(&self, uid: Option<u32>, gid: Option<u32>) -> io::Result<()> {
        self.chown(uid, gid)
    }
    fn set_mode(&self, mode: u32) -> io::Result<()> {
        self.set_mode(mode)
    }
}

/// The file a path names, found with no link followed: each name is looked
/// up in the directory the one before it opened, so a link put in the place
/// of a directory on the way cannot redirect the lookup. `None` when one of
/// the names is a link.
fn open_physical(path: &Path, directory: bool) -> io::Result<Option<Held>> {
    let mut parent: Option<fs::File> = None;
    let mut names = path.components().peekable();
    while let Some(name) = names.next() {
        let entry = bu_sys::Entry { parent: parent.as_ref(), name: Path::new(name.as_os_str()) };
        if entry.status()?.is_symlink() {
            return Ok(None);
        }
        if names.peek().is_none() {
            return Held::open(&entry, false, directory).map(Some);
        }
        parent = Some(entry.pin_directory_nofollow()?);
    }
    // An empty name, as the lookup of one answers.
    Err(io::Error::from_raw_os_error(2))
}

/// The ACLs the commands make of a file's. `X` grants execute to a
/// directory or to a file some entry may already execute. The mask of each
/// ACL a command touched is recalculated as the union of the entries it
/// limits, unless a command named the mask (without --mask) or -n is given,
/// when a mask is only added, as the owning group's, where named entries
/// need one. A default ACL takes the base entries it lacks from the access
/// ACL.
fn edit(access: &Acl, default: &Acl, directory: bool, commands: &[Command], flags: &Flags) -> (Acl, Acl) {
    let executable = directory || access.0.iter().any(|e| e.tag != MASK && e.perm & 1 != 0);
    let (mut new_access, mut new_default) = (access.clone(), default.clone());
    // Per ACL: whether a command touched it, and whether it named a mask.
    let mut touched = [false; 2];
    let mut mask_given = [false; 2];
    let which = |e: &SpecEntry| usize::from(e.default || flags.default);
    for command in commands {
        match command {
            Command::Modify(entries) | Command::Set(entries) => {
                if let Command::Set(_) = command {
                    if entries.iter().any(|e| which(e) == 0) {
                        new_access = Acl::default();
                    }
                    if entries.iter().any(|e| which(e) == 1) {
                        new_default = Acl::default();
                    }
                }
                for e in entries {
                    let acl = if which(e) == 1 { &mut new_default } else { &mut new_access };
                    acl.put(e.tag, e.id, e.perm.map_or(0, |p| p.resolve(executable)));
                    touched[which(e)] = true;
                    mask_given[which(e)] |= e.tag == MASK;
                }
            }
            Command::Remove(entries) => {
                for e in entries {
                    let acl = if which(e) == 1 { &mut new_default } else { &mut new_access };
                    acl.remove(e.tag, e.id);
                    touched[which(e)] = true;
                    mask_given[which(e)] |= e.tag == MASK;
                }
            }
            Command::RemoveAll => {
                new_access.0.retain(|e| matches!(e.tag, USER_OBJ | GROUP_OBJ | OTHER));
                new_default = Acl::default();
            }
            Command::RemoveDefault => new_default = Acl::default(),
        }
    }
    if touched[1] && !new_default.0.is_empty() {
        for tag in [USER_OBJ, GROUP_OBJ, OTHER] {
            if new_default.get(tag, UNDEFINED).is_none() {
                if let Some(e) = new_access.get(tag, UNDEFINED) {
                    new_default.put(tag, UNDEFINED, e.perm);
                }
            }
        }
    }
    for (i, acl) in [&mut new_access, &mut new_default].into_iter().enumerate() {
        if !touched[i] || (mask_given[i] && !flags.force_mask) {
            continue;
        }
        if flags.no_mask && !flags.force_mask {
            if acl.has_named() && acl.mask().is_none() {
                let group = acl.get(GROUP_OBJ, UNDEFINED).map_or(0, |e| e.perm);
                acl.put(MASK, UNDEFINED, group);
            }
        } else if acl.has_named() || acl.mask().is_some() {
            let union = acl.group_class();
            acl.put(MASK, UNDEFINED, union);
        }
    }
    (new_access, new_default)
}

#[derive(Default)]
struct Block {
    path: PathBuf,
    owner: Option<Vec<u8>>,
    group: Option<Vec<u8>>,
    flags: u32,
    entries: Vec<SpecEntry>,
}

/// The `# flags:` comment: set-user-ID, set-group-ID, and sticky.
fn flags_mode(flags: &[u8]) -> u32 {
    let at = |i: usize, ch: u8| flags.get(i) == Some(&ch);
    (if at(0, b's') { 0o4000 } else { 0 }) | (if at(1, b's') { 0o2000 } else { 0 }) | (if at(2, b't') { 0o1000 } else { 0 })
}

fn unescape_path(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        match text.get(i + 1..i + 4) {
            Some(d) if text[i] == b'\\' && d.iter().all(|b| (b'0'..=b'7').contains(b)) => {
                out.push(d.iter().fold(0u8, |n, b| n.wrapping_mul(8) + (b - b'0')));
                i += 4;
            }
            _ => {
                out.push(text[i]);
                i += 1;
            }
        }
    }
    out
}

fn entries_text(acl: &Acl) -> String {
    acl.0.iter().map(|e| long_entry(e, false)).collect::<Vec<_>>().join(",")
}

/// The stored ACL, `None` where there is none or the filesystem keeps none.
fn read(target: &dyn Target, default: bool) -> io::Result<Option<Acl>> {
    match target.get(default) {
        Ok(Some(bytes)) => Acl::decode(&bytes).map(Some).ok_or_else(|| io::Error::from_raw_os_error(22)),
        Ok(None) => Ok(None),
        Err(e) if unsupported(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Write what differs. The owner and group go first, since a change of them
/// can clear the special bits. The default ACL goes before the access ACL,
/// since it grants and takes nothing on the directory itself. The special
/// bits go last, once the ACLs are in place: the mode's group bits hold an
/// extended ACL's mask, so writing them before an ACL that is then refused
/// would leave the owning group the mask's rights.
fn change(target: &dyn Target, old: &Old, new: &New, done: &mut Done) -> io::Result<()> {
    let mut mode = old.status.mode;
    if new.uid.is_some_and(|u| u != old.status.uid) || new.gid.is_some_and(|g| g != old.status.gid) {
        target.chown(new.uid, new.gid)?;
        done.owner = true;
        mode = target.status()?.mode;
    }
    if new.default != old.default {
        store_default(target, &new.default)?;
        done.default = true;
    }
    if new.access != old.access {
        if new.access.is_minimal() {
            // One the mode can hold is written with chmod, keeping the
            // special bits, after dropping any stored ACL.
            if old.stored {
                target.remove(false)?;
                done.access = true;
            }
            target.set_mode((mode & 0o7000) | new.access.mode_bits())?;
        } else {
            target.set(false, &new.access.encode())?;
        }
        done.access = true;
    }
    if let Some(special) = new.special {
        let now = target.status()?.mode;
        let mode = special | (now & 0o777);
        if mode != now {
            target.set_mode(mode)?;
        }
    }
    Ok(())
}

fn store_default(target: &dyn Target, acl: &Acl) -> io::Result<()> {
    if acl.0.is_empty() {
        target.remove(true)
    } else {
        target.set(true, &acl.encode())
    }
}

/// Undo what `change` wrote before it failed, and say what could not be
/// undone.
fn put_back(target: &dyn Target, old: &Old, done: &Done) -> Vec<String> {
    let mut failures = Vec::new();
    let mut failed = |what: String, e: io::Error| failures.push(format!("Cannot put back the {what}: {}", bu_diag::file_error(&e)));
    let mut mode = old.status.mode;
    if done.owner {
        let (uid, gid) = (old.status.uid, old.status.gid);
        if let Err(e) = target.chown(Some(uid), Some(gid)) {
            // The special bits are not for another owner or group.
            let bits = if mode & 0o7000 == 0 { "" } else { ", or the special bits" };
            failed(format!("owner {uid} and group {gid}{bits}"), e);
            mode &= 0o777;
        }
    }
    if done.default {
        if let Err(e) = store_default(target, &old.default) {
            let what = if old.default.0.is_empty() { "absence of a default ACL".to_owned() } else { format!("default ACL `{}'", entries_text(&old.default)) };
            failed(what, e);
        }
    }
    let access = || {
        if done.access && old.stored {
            target.set(false, &old.access.encode())?;
        } else if done.access {
            match target.remove(false) {
                Err(e) if !unsupported(&e) => return Err(e),
                _ => {}
            }
        }
        // The special bits, and the whole mode of a file that kept no ACL.
        if done.access || done.owner {
            target.set_mode(mode)?;
        }
        Ok(())
    };
    if let Err(e) = access() {
        failed(format!("access ACL `{}' and mode {:04o}", entries_text(&old.access), old.status.mode), e);
    }
    failures
}

fn unsupported(e: &io::Error) -> bool {
    // EOPNOTSUPP is 95 on Linux and Breenix, and 45 (ENOTSUP or EOPNOTSUPP)
    // on macOS and FreeBSD.
    let code = if cfg!(any(target_os = "linux", target_os = "breenix")) { 95 } else { 45 };
    e.raw_os_error() == Some(code)
}

fn child(dir: &Path, name: &OsStr) -> PathBuf {
    let mut bytes = dir.as_os_str().as_bytes().to_vec();
    if bytes.last() != Some(&b'/') {
        bytes.push(b'/');
    }
    bytes.extend_from_slice(name.as_bytes());
    PathBuf::from(OsString::from_vec(bytes))
}

#[cfg(test)]
mod tests;
