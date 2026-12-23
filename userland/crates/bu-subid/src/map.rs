//! newuidmap(1) and newgidmap(1), one program under two names.
//!
//! Both are installed set-user-ID root, so that a caller without privilege
//! can write the ID map of a user namespace it made (user_namespaces(7)).
//! They trust nothing the caller controls:
//!
//! - The target is one descriptor of /proc/PID, opened once. The owner is
//!   read from that descriptor, and the map and setgroups files are opened
//!   relative to it, so a process that ends, or another that takes its ID,
//!   cannot be mistaken for the one that was checked.
//! - The caller's real user and group IDs, those of its account, and the
//!   owner of the target must all agree.
//! - An ID range is granted only when it is the caller's own ID alone, or
//!   when the ranges that /etc/subuid or /etc/subgid give the caller cover
//!   all of it.
//! - Whatever cannot be read or established is refused, and every range is
//!   checked before the first write.
use bu_privilege::{Accounts, User};
use bu_sys::Entry;
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path,
    process::ExitCode,
};

/// Which of the two maps a command writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    User,
    Group,
}

impl Kind {
    fn command(self) -> &'static str {
        match self {
            Self::User => "newuidmap",
            Self::Group => "newgidmap",
        }
    }
    /// The ID's name in messages.
    fn id(self) -> &'static str {
        match self {
            Self::User => "uid",
            Self::Group => "gid",
        }
    }
    /// The file of subordinate IDs.
    fn ranges(self) -> &'static str {
        match self {
            Self::User => "/etc/subuid",
            Self::Group => "/etc/subgid",
        }
    }
    /// The map's name under /proc/PID.
    fn file(self) -> &'static str {
        match self {
            Self::User => "uid_map",
            Self::Group => "gid_map",
        }
    }
    /// The reference's usage line, kept byte for byte with its last space.
    fn usage(self) -> String {
        let (command, id) = (self.command(), self.id());
        format!("usage: {command} <pid> <{id}> <lower{id}> <count> [ <{id}> <lower{id}> <count> ] ... \n")
    }
    fn help(self) -> String {
        let (command, id, file) = (self.command(), self.id(), self.ranges());
        let kind = match self {
            Self::User => "user",
            Self::Group => "group",
        };
        format!(
            "Usage: {command} PID {upper} LOWER{upper} COUNT [{upper} LOWER{upper} COUNT]...
Set the {kind} ID map of a process's user namespace.

Each set of three maps COUNT IDs, from {upper} on inside the namespace, to
the IDs from LOWER{upper} on outside it. The outer IDs must be your own ID
alone, or lie in the ranges that {file} gives you. The process must be yours.

  --help     show this help and exit
  --version  show the version and exit
",
            upper = id.to_uppercase(),
        )
    }
}

/// The IDs of one user, and of the group that goes with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ids {
    pub uid: u32,
    pub gid: u32,
}

/// What the commands ask of the system.
pub trait System {
    type Target: Target;
    /// The real IDs of the caller.
    fn caller(&mut self) -> io::Result<Ids>;
    fn account(&mut self, uid: u32) -> Option<User>;
    /// The contents of /etc/subuid or /etc/subgid.
    fn ranges(&mut self, kind: Kind) -> io::Result<Vec<u8>>;
    fn open(&mut self, pid: u32) -> io::Result<Self::Target>;
}

/// One process, held for the whole run.
pub trait Target {
    fn owner(&self) -> io::Result<Ids>;
    /// What /proc/PID/setgroups holds.
    fn setgroups(&self) -> io::Result<Vec<u8>>;
    /// Write one of the process's files in a single write(2).
    fn write(&self, name: &str, text: &[u8]) -> io::Result<()>;
}

/// The open directory /proc/PID.
struct Process(File);

/// statfs(2) PROC_SUPER_MAGIC.
const PROC_MAGIC: u64 = 0x9fa0;
/// The files under /proc/PID that these commands read are a few bytes long.
const SMALL: u64 = 64;

impl Process {
    fn open(pid: u32) -> io::Result<Self> {
        let path = format!("/proc/{pid}");
        let directory = Entry { parent: None, name: Path::new(&path) }.open_directory()?;
        // A standard descriptor that the caller closed would put messages in
        // the files opened here.
        if directory.as_raw_fd() <= 2 {
            return Err(io::Error::other("a standard descriptor is closed"));
        }
        if bu_sys::namespace::filesystem_type(directory.as_fd())? != PROC_MAGIC {
            return Err(io::Error::other("/proc is not a process file system"));
        }
        Ok(Self(directory))
    }
    fn entry<'a>(&'a self, name: &'a str) -> Entry<'a> {
        Entry { parent: Some(&self.0), name: Path::new(name) }
    }
}

impl Target for Process {
    fn owner(&self) -> io::Result<Ids> {
        let status = self.0.metadata()?;
        Ok(Ids { uid: status.uid(), gid: status.gid() })
    }
    fn setgroups(&self) -> io::Result<Vec<u8>> {
        let mut text = Vec::new();
        self.entry("setgroups").open_read_nofollow()?.take(SMALL).read_to_end(&mut text)?;
        Ok(text)
    }
    fn write(&self, name: &str, text: &[u8]) -> io::Result<()> {
        // The kernel takes a map in one write, or not at all.
        let written = self.entry(name).open_write_nofollow()?.write(text)?;
        if written != text.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(())
    }
}

struct Running;
impl System for Running {
    type Target = Process;
    fn caller(&mut self) -> io::Result<Ids> {
        let [uid, ..] = bu_sys::privilege::ids(false)?;
        let [gid, ..] = bu_sys::privilege::ids(true)?;
        Ok(Ids { uid, gid })
    }
    fn account(&mut self, uid: u32) -> Option<User> {
        bu_privilege::System.user_by_id(uid)
    }
    fn ranges(&mut self, kind: Kind) -> io::Result<Vec<u8>> {
        std::fs::read(kind.ranges())
    }
    fn open(&mut self, pid: u32) -> io::Result<Process> {
        Process::open(pid)
    }
}

/// `count` IDs from `outer` on, seen as `inner` and up in the namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range {
    inner: u64,
    outer: u64,
    count: u64,
}

/// The last number is no ID: it is -1 in 32 bits.
const LAST: u64 = u32::MAX as u64;

impl Range {
    /// None when a side reaches past the last ID.
    fn new(inner: u64, outer: u64, count: u64) -> Option<Self> {
        let fits = |first: u64| first.checked_add(count).is_some_and(|end| end <= LAST);
        (count > 0 && fits(inner) && fits(outer)).then_some(Self { inner, outer, count })
    }
    fn end(&self) -> u64 {
        self.outer + self.count
    }
}

/// Why the command stops. A usage error prints the usage line as well.
enum Stop {
    Usage(Option<String>),
    Refused(String),
}

fn refused(what: &str, error: &io::Error) -> Stop {
    Stop::Refused(format!("{what}: {}", bu_diag::file_error(error)))
}

/// A process ID: decimal digits alone, so that no other name under /proc, and
/// no path, is taken for one.
fn process_id(text: &[u8]) -> Option<u32> {
    if !text.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let pid: i32 = std::str::from_utf8(text).ok()?.parse().ok()?;
    u32::try_from(pid).ok().filter(|&pid| pid > 0)
}

fn requested(args: &[OsString]) -> Result<Vec<Range>, Stop> {
    let sets = args.len().div_ceil(3);
    if args.is_empty() {
        return Err(Stop::Usage(None));
    }
    if args.len() != sets * 3 {
        return Err(Stop::Usage(Some(format!("ranges: {sets} is wrong for argc: {}", args.len()))));
    }
    let mut numbers = Vec::new();
    for arg in args {
        let text = arg.as_bytes().trim_ascii_start();
        // A number below zero, or too large for 64 bits, is past the last ID.
        let digits = text.strip_prefix(b"-").unwrap_or(text);
        let number = match crate::number(text) {
            Some(number) => number,
            None if !digits.is_empty() && digits.iter().all(u8::is_ascii_digit) && !digits.starts_with(b"0") => u64::MAX,
            None => return Err(Stop::Usage(None)),
        };
        numbers.push(number);
    }
    // The reference names subuid for both commands.
    let set = |set: &[u64]| Range::new(set[0], set[1], set[2]);
    let ranges: Option<Vec<Range>> = numbers.chunks(3).map(set).collect();
    ranges.ok_or_else(|| Stop::Usage(Some("subuid overflow detected.".into())))
}

/// Whether the granted ranges, first ID and count, together hold every ID of
/// `range`.
fn covered(range: &Range, granted: &[(u64, u64)]) -> bool {
    let mut next = range.outer;
    while next < range.end() {
        // The furthest end among the ranges that hold the next ID.
        let holds = |&&(first, count): &&(u64, u64)| first <= next && next - first < count;
        let Some(end) = granted.iter().filter(holds).map(|&(first, count)| first.saturating_add(count)).max() else {
            return false;
        };
        next = end;
    }
    true
}

/// The spellings of the user in the first field of a subuid(5) line. A login
/// name made of digits alone would claim another user's lines, so such an
/// account is known by its number only.
fn owned(text: &[u8], user: &User) -> Vec<(u64, u64)> {
    let id = user.uid.to_string();
    let name = user.name.as_bytes();
    if name.iter().all(u8::is_ascii_digit) {
        return crate::ranges(text, &[id.as_bytes()]);
    }
    crate::ranges(text, &[id.as_bytes(), name])
}

/// Bar the namespace from setgroups(2). A caller that maps its own group
/// alone has no group IDs to give away, and without this it could leave a
/// group that is there to deny it access (user_namespaces(7)).
fn deny_setgroups(target: &impl Target) -> Result<(), Stop> {
    let policy = target.setgroups().map_err(|e| refused("couldn't open process setgroups", &e))?;
    if policy.trim_ascii_end() == b"deny" {
        return Ok(());
    }
    target.write("setgroups", b"deny").map_err(|e| refused("failed to setgroups deny", &e))
}

fn set(kind: Kind, args: &[OsString], system: &mut impl System) -> Result<(), Stop> {
    let (pid, args) = args.split_first().ok_or(Stop::Usage(None))?;
    let pid = process_id(pid.as_bytes()).ok_or(Stop::Usage(None))?;
    let target = system.open(pid).map_err(|e| {
        Stop::Usage(Some(format!("Could not open proc directory for target {pid}: {}", bu_diag::file_error(&e))))
    })?;
    let caller = system.caller().map_err(|e| refused("cannot read the caller's IDs", &e))?;
    let account = system.account(caller.uid).filter(|account| account.uid == caller.uid);
    let account = account.ok_or_else(|| Stop::Refused("Cannot determine your user name.".into()))?;
    let owner = target.owner().map_err(|e| refused("cannot read the owner of the target process", &e))?;
    if owner != caller || account.gid != caller.gid {
        return Err(Stop::Refused(format!(
            "Target process is owned by a different user: uid:{} pw_uid:{} st_uid:{}, gid:{} pw_gid:{} st_gid:{}",
            caller.uid, account.uid, owner.uid, caller.gid, account.gid, owner.gid
        )));
    }
    let ranges = requested(args)?;
    let own = match kind {
        Kind::User => caller.uid,
        Kind::Group => caller.gid,
    };
    let is_own = |range: &Range| range.outer == u64::from(own) && range.count == 1;
    // The file matters only for ranges past the caller's own ID.
    let granted = if ranges.iter().all(is_own) {
        Vec::new()
    } else {
        let text = system.ranges(kind).map_err(|e| refused(&format!("cannot read {}", kind.ranges()), &e))?;
        owned(&text, &account)
    };
    let mut from_file = false;
    let mut map = String::new();
    for range in &ranges {
        let listed = covered(range, &granted);
        if !listed && !is_own(range) {
            let Range { inner, outer, count } = range;
            return Err(Stop::Refused(format!(
                "{} range [{inner}-{}) -> [{outer}-{}) not allowed",
                kind.id(),
                inner + count,
                outer + count
            )));
        }
        from_file |= listed;
        map.push_str(&format!("{} {} {}\n", range.inner, range.outer, range.count));
    }
    if kind == Kind::Group && !from_file {
        deny_setgroups(&target)?;
    }
    target.write(kind.file(), map.as_bytes()).map_err(|e| refused(&format!("write to {} failed", kind.file()), &e))
}

/// Run one command, and return its exit status.
pub fn run(
    kind: Kind,
    version: &str,
    args: &[OsString],
    system: &mut impl System,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let command = kind.command();
    let written = match args {
        [arg] if arg == "--help" => out.write_all(kind.help().as_bytes()),
        [arg] if arg == "--version" => writeln!(out, "{}", bu_diag::version_line(command, version)),
        _ => {
            let Err(stop) = set(kind, args, system) else { return 0 };
            let _ = match stop {
                Stop::Usage(None) => err.write_all(kind.usage().as_bytes()),
                Stop::Usage(Some(reason)) => write!(err, "{command}: {reason}\n{}", kind.usage()),
                Stop::Refused(reason) => writeln!(err, "{command}: {reason}"),
            };
            return 1;
        }
    };
    written.is_err().into()
}

pub fn main(kind: Kind, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let mut err = io::LineWriter::new(io::stderr().lock());
    let status = run(kind, version, &args, &mut Running, &mut io::stdout().lock(), &mut err);
    if io::stdout().flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
