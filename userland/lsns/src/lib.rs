//! lsns(8): list the namespaces of the system's processes, and those that
//! only a mount or a child namespace keeps.
//!
//! `/proc/PID/ns/TYPE` names each namespace of a process by its inode number
//! (namespaces(7)), and an `nsfs` mount in `/proc/self/mountinfo` names one
//! that a mount keeps. ioctl_ns(2) gives the owner and the parent. The layout
//! and the messages are util-linux 2.41.5's, observed as a black box.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use bu_proc::Proc;
use bu_table::{Column, Format, Table, Tree};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::ExitCode,
};

const NAME: &str = "lsns";

const TYPES: [&str; 8] = ["cgroup", "ipc", "mnt", "net", "pid", "time", "user", "uts"];

/// Every column with what it shows.
const COLUMNS: [(Column, &str); 13] = [
    (Column::number("NS", 10), "namespace identifier (inode number)"),
    (Column { least: 5, ..Column::text("TYPE") }, "kind of namespace"),
    (Column::text("PATH"), "path to the namespace"),
    (Column::number("NPROCS", 5), "number of processes in the namespace"),
    (Column::number("PID", 5), "lowest PID in the namespace"),
    (Column::number("PPID", 5), "PPID of the PID"),
    (Column::text("COMMAND"), "command line of the PID"),
    (Column::number("UID", 0), "UID of the PID"),
    (Column::text("USER"), "username of the PID"),
    (Column { right: true, ..Column::text("NETNSID") }, "namespace ID as used by network subsystem"),
    (Column::text("NSFS"), "nsfs mountpoint (usually used network subsystem)"),
    (Column::number("PNS", 10), "parent namespace identifier (inode number)"),
    (Column::number("ONS", 10), "owner namespace identifier (inode number)"),
];
const DEFAULT: &[&str] = &["NS", "TYPE", "NPROCS", "PID", "USER", "COMMAND"];
const NETWORK: &[&str] = &["NS", "TYPE", "NPROCS", "PID", "USER", "NETNSID", "NSFS", "COMMAND"];
/// The columns for the processes of one namespace.
const PROCESSES: &[&str] = &["PID", "PPID", "USER", "COMMAND"];

const OPTIONS: &[Spec] = &[
    Spec::new("json", Some('J'), Flag),
    Spec::new("list", Some('l'), Flag),
    Spec::new("output", Some('o'), Required),
    Spec::new("output-all", None, Flag),
    Spec::new("persistent", Some('P'), Flag),
    Spec::new("task", Some('p'), Required),
    Spec::new("filter", Some('Q'), Required),
    Spec::new("raw", Some('r'), Flag),
    Spec::new("notruncate", Some('u'), Flag),
    Spec::new("noheadings", Some('n'), Flag),
    Spec::new("nowrap", Some('W'), Flag),
    Spec::new("type", Some('t'), Required),
    Spec::new("tree", Some('T'), Optional),
    Spec::new("list-columns", Some('H'), Flag),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
];

const HELP: &str = "
Usage:
 lsns [options] [NAMESPACE]

List the system's namespaces, or the processes in one of them.

Options:
 -J, --json            print JSON
 -l, --list            print a plain list, without a tree
 -n, --noheadings      leave out the headings
 -o, --output LIST     choose the columns, or add some with +LIST
     --output-all      print every column
 -P, --persistent      only the namespaces without a process
 -p, --task PID        only the namespaces of this process
 -Q, --filter EXPR     only the rows that match an expression
 -r, --raw             print the values without alignment
 -u, --notruncate      accepted, since no column is ever cut short
 -W, --nowrap          keep each row on one line
 -t, --type TYPE       only this type: mnt, net, ipc, user, pid, uts,
                         cgroup, or time (may be repeated)
 -T, --tree[=RELATION] draw a tree by owner (the default), parent, or process

 -H, --list-columns    list the columns
 -h, --help            show this help
 -V, --version         show the version

See lsns(8).
";

/// What the kernel knows about a namespace: zero for no number.
#[derive(Clone, Copy, Default)]
pub struct Relations {
    pub parent: u64,
    pub owner: u64,
    /// The user who created the user namespace it belongs to.
    pub uid: Option<u32>,
}

impl Relations {
    fn above(self, relation: Relation) -> u64 {
        if relation == Relation::Parent { self.parent } else { self.owner }
    }
}

/// A namespace by its number, with its type and what the kernel knows of it.
pub type Known = (u64, &'static str, Relations);

/// What the command asks of the kernel about an open namespace file.
pub trait Kernel {
    /// The namespace at `path`, then the owners and parents above it, as far
    /// up as the caller may see. Empty when it does not open.
    fn chain(&mut self, path: &Path, kind: &'static str) -> Vec<Known>;
    /// The number the network namespace has here, `unassigned`, or nothing.
    fn network_id(&mut self, path: &Path) -> String;
}

struct System;

impl Kernel for System {
    fn chain(&mut self, path: &Path, kind: &'static str) -> Vec<Known> {
        use bu_sys::namespace;
        // A process can end, and another user's namespace may not open. The
        // row then shows no relation.
        let Ok(file) = File::open(path) else { return Vec::new() };
        let inode = |file: &File| file.metadata().map_or(0, |status| status.ino());
        let mut chain: Vec<Known> = Vec::new();
        let mut next = vec![(file, kind)];
        while let Some((file, kind)) = next.pop() {
            let id = inode(&file);
            if chain.iter().any(|known| known.0 == id) {
                continue;
            }
            let owner = namespace::owner(&file).ok();
            let parent = if matches!(kind, "user" | "pid") { namespace::parent(&file).ok() } else { None };
            let user = if kind == "user" { Some(&file) } else { owner.as_ref() };
            let relations = Relations {
                parent: parent.as_ref().map_or(0, inode),
                owner: owner.as_ref().map_or(0, inode),
                uid: user.and_then(|user| namespace::owner_uid(user).ok()),
            };
            chain.push((id, kind, relations));
            next.extend(owner.map(|file| (file, "user")));
            next.extend(parent.map(|file| (file, kind)));
        }
        chain
    }
    fn network_id(&mut self, path: &Path) -> String {
        match File::open(path).and_then(|file| bu_sys::namespace::network_id(&file)) {
            Ok(Some(id)) => id.to_string(),
            Ok(None) => "unassigned".into(),
            Err(_) => String::new(),
        }
    }
}

struct Process {
    pid: u32,
    parent: u32,
    uid: Option<u32>,
    command: Vec<u8>,
    /// Its namespaces: type and number.
    spaces: Vec<(&'static str, u64)>,
}

struct Namespace {
    id: u64,
    kind: &'static str,
    count: usize,
    /// The process with the lowest PID, as an index.
    process: Option<usize>,
    /// Where nsfs is mounted for it.
    mounts: Vec<PathBuf>,
    relations: Relations,
}

/// The number in `TYPE:[NUMBER]`, the form of a link in /proc/PID/ns and of
/// the root of an nsfs mount.
fn identity(text: &[u8]) -> Option<(&'static str, u64)> {
    let (kind, id) = std::str::from_utf8(text).ok()?.split_once(":[")?;
    Some((TYPES.into_iter().find(|known| *known == kind)?, id.strip_suffix(']')?.parse().ok()?))
}

fn processes(proc: &Proc) -> io::Result<Vec<Process>> {
    let mut found = Vec::new();
    for stat in proc.select(|_| true)? {
        let pid = stat.pid;
        let spaces: Vec<_> = TYPES
            .iter()
            .filter_map(|kind| proc.read_link(format!("{pid}/ns/{kind}")).ok())
            .filter_map(|link| identity(link.as_os_str().as_bytes()))
            .collect();
        // Another user's process hides its namespaces.
        if spaces.is_empty() {
            continue;
        }
        let words = proc.cmdline(pid).unwrap_or_default();
        let command = if words.is_empty() { stat.comm } else { words.join(&b' ') };
        let uid = proc.status(pid).ok().and_then(|fields| {
            let ids = String::from_utf8_lossy(fields.get(b"Uid".as_slice())?).into_owned();
            // Real, effective, saved, and filesystem user.
            ids.split_whitespace().nth(1)?.parse().ok()
        });
        found.push(Process { pid, parent: stat.ppid, uid, command, spaces });
    }
    found.sort_by_key(|process| process.pid);
    Ok(found)
}

/// Every namespace of a process or of an nsfs mount, and those above them, by
/// number.
fn namespaces(root: &Path, processes: &[Process], kernel: &mut dyn Kernel) -> BTreeMap<u64, Namespace> {
    let mut found = BTreeMap::new();
    let new = |id, kind| Namespace { id, kind, count: 0, process: None, mounts: Vec::new(), relations: Relations::default() };
    for (i, process) in processes.iter().enumerate() {
        for &(kind, id) in &process.spaces {
            let space = found.entry(id).or_insert_with(|| new(id, kind));
            space.count += 1;
            // The processes come in order of their PIDs.
            space.process.get_or_insert(i);
        }
    }
    // Without a mount table, only the namespaces of processes are known.
    let table = std::fs::read(root.join("proc/self/mountinfo")).unwrap_or_default();
    for mount in bu_mount::parse(&table, true).unwrap_or_default() {
        if mount.kind == "nsfs" {
            if let Some((kind, id)) = identity(mount.root.as_bytes()) {
                found.entry(id).or_insert_with(|| new(id, kind)).mounts.push(mount.target.into());
            }
        }
    }
    let mut above = Vec::new();
    for space in found.values_mut() {
        if let Some(path) = space.path(root, processes).or_else(|| space.mounts.first().cloned()) {
            let mut chain = kernel.chain(&path, space.kind).into_iter();
            space.relations = chain.next().map_or_else(Relations::default, |known| known.2);
            above.extend(chain);
        }
    }
    // A child keeps its parent and its owner, even with no process in them.
    for (id, kind, relations) in above {
        found.entry(id).or_insert_with(|| Namespace { relations, ..new(id, kind) });
    }
    found
}

impl Namespace {
    fn path(&self, root: &Path, processes: &[Process]) -> Option<PathBuf> {
        self.process.map(|i| path(root, &processes[i], self.kind))
    }
}

fn path(root: &Path, process: &Process, kind: &str) -> PathBuf {
    root.join(format!("proc/{}/ns/{kind}", process.pid))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Relation {
    Owner,
    Parent,
    Process,
}

#[derive(Default)]
struct Options<'a> {
    format: Format,
    list: bool,
    no_headings: bool,
    columns: Option<&'a [u8]>,
    all_columns: bool,
    persistent: bool,
    task: Option<i64>,
    filter: Option<&'a [u8]>,
    one_line: bool,
    kinds: Vec<&'static str>,
    tree: Option<Relation>,
    space: Option<u64>,
}

/// A message to print, or None to fail in silence.
type Failure = Option<String>;

fn quoted(text: &OsStr) -> String {
    format!("'{}'", String::from_utf8_lossy(text.as_bytes()))
}

impl<'a> Options<'a> {
    fn parse(parsed: &'a bu_opt::Parsed<'a>) -> Result<Self, Failure> {
        let mut given = Self::default();
        for option in &parsed.options {
            let value = option.value.unwrap_or_default();
            match option.name {
                "json" | "raw" => {
                    let format = if option.name == "json" { Format::Json } else { Format::Raw };
                    if given.format != Format::Table && given.format != format {
                        return Err(Some("mutually exclusive arguments: --json --raw".into()));
                    }
                    given.format = format;
                }
                "list" => given.list = true,
                "noheadings" => given.no_headings = true,
                "output" => given.columns = Some(value.as_bytes()),
                "output-all" => given.all_columns = true,
                "persistent" => given.persistent = true,
                "task" => {
                    let pid = value.to_str().and_then(|text| text.trim_start().parse().ok());
                    given.task = Some(pid.ok_or_else(|| format!("invalid PID argument: {}", quoted(value)))?);
                }
                "filter" => given.filter = Some(value.as_bytes()),
                "nowrap" => given.one_line = true,
                "type" => {
                    let kind = TYPES.into_iter().find(|kind| *kind == value);
                    let unknown = || format!("unknown namespace type: {}", String::from_utf8_lossy(value.as_bytes()));
                    given.kinds.push(kind.ok_or_else(unknown)?);
                }
                "tree" => {
                    given.tree = Some(match option.value.map(OsStr::as_bytes) {
                        None | Some(b"owner") => Relation::Owner,
                        Some(b"parent") => Relation::Parent,
                        Some(b"process") => Relation::Process,
                        Some(other) => {
                            return Err(Some(format!("unknown tree type: {}", String::from_utf8_lossy(other))));
                        }
                    });
                }
                _ => {}
            }
        }
        if let Some(operand) = parsed.operands.first() {
            if given.task.is_some() {
                return Err(Some("--task is mutually exclusive with <namespace>".into()));
            }
            let id = operand.to_str().and_then(|text| text.parse().ok());
            given.space = Some(id.ok_or_else(|| format!("invalid namespace argument: {}", quoted(operand)))?);
        }
        Ok(given)
    }

    fn columns(&self) -> Result<Vec<Column>, Failure> {
        let find = |word: &[u8]| {
            let known = |(column, _): &&(Column, &str)| column.name.as_bytes().eq_ignore_ascii_case(word);
            COLUMNS.iter().find(known).map(|(column, _)| *column)
        };
        if self.all_columns {
            return Ok(COLUMNS.iter().map(|(column, _)| *column).collect());
        }
        let default = match self.space {
            Some(_) => PROCESSES,
            None if self.kinds.contains(&"net") => NETWORK,
            None => DEFAULT,
        };
        let mut columns: Vec<_> = default.iter().filter_map(|name| find(name.as_bytes())).collect();
        if let Some(list) = self.columns {
            let extra = list.strip_prefix(b"+");
            if extra.is_none() {
                columns.clear();
            }
            columns.extend(bu_table::list(extra.unwrap_or(list), find)?);
        }
        Ok(columns)
    }
}

/// One line of the listing: a namespace, and one of its processes.
struct Line<'a> {
    space: &'a Namespace,
    process: Option<&'a Process>,
}

struct Listing<'a> {
    root: &'a Path,
    names: bu_proc::Names,
    one_line: bool,
}

impl Listing<'_> {
    fn cell(&self, line: &Line<'_>, column: &str, kernel: &mut dyn Kernel) -> Vec<u8> {
        let Line { space, process } = line;
        let uid = match process {
            Some(process) => process.uid,
            None => space.relations.uid,
        };
        let number = |value: Option<u32>| value.map(|value| value.to_string()).unwrap_or_default();
        match column {
            "NS" => space.id.to_string(),
            "TYPE" => space.kind.into(),
            "NPROCS" => space.count.to_string(),
            "PID" => number(process.map(|process| process.pid)),
            "PPID" => number(process.map(|process| process.parent)),
            "UID" => number(uid),
            "PNS" => space.relations.parent.to_string(),
            "ONS" => space.relations.owner.to_string(),
            "PATH" => {
                return process
                    .map(|process| path(self.root, process, space.kind).into_os_string().into_encoded_bytes())
                    .unwrap_or_default();
            }
            "COMMAND" => return process.map(|process| process.command.clone()).unwrap_or_default(),
            "USER" => {
                return uid
                    .map(|uid| self.names.get(uid).unwrap_or_else(|| uid.to_string().into_bytes()))
                    .unwrap_or_default();
            }
            "NETNSID" => match process.filter(|_| space.kind == "net") {
                Some(process) => kernel.network_id(&path(self.root, process, space.kind)),
                None => String::new(),
            },
            _ => {
                let mounts: Vec<_> = space.mounts.iter().map(|path| path.as_os_str().as_bytes()).collect();
                return mounts.join(if self.one_line { &b","[..] } else { b"\n" });
            }
        }
        .into_bytes()
    }
}

/// The rows' parents under one relation.
fn parents(lines: &[Line<'_>], relation: Relation) -> Vec<Option<usize>> {
    lines
        .iter()
        .map(|line| match relation {
            Relation::Process => {
                let parent = line.process?.parent;
                lines.iter().rposition(|other| other.process.is_some_and(|process| process.pid == parent))
            }
            _ => lines.iter().position(|other| other.space.id == line.space.relations.above(relation)),
        })
        .collect()
}

fn list(given: &Options<'_>, root: &Path, kernel: &mut dyn Kernel, out: &mut dyn Write) -> Result<(), Failure> {
    let columns = given.columns()?;
    let filter = match given.filter.filter(|text| !text.is_empty()) {
        None => None,
        Some(text) => Some(filter(text)?),
    };
    // A kernel without namespaces has no such directory.
    let own = root.join("proc/self/ns");
    std::fs::metadata(&own).map_err(|e| format!("{}: {}", own.display(), bu_diag::file_error(&e)))?;
    let proc = Proc::new(root);
    let processes = processes(&proc).map_err(|e| format!("/proc: {}", bu_diag::file_error(&e)))?;
    let spaces = namespaces(root, &processes, kernel);
    let mut lines: Vec<Line<'_>>;
    // The tree, and the column that shows it.
    let (relation, shown) = match given.tree {
        Some(Relation::Owner) => (Relation::Owner, "NS"),
        Some(Relation::Parent) => (Relation::Parent, "NS"),
        Some(Relation::Process) | None => (Relation::Process, "COMMAND"),
    };
    let mut drawn = given.tree.is_some() || !(given.list || given.all_columns);
    let of_kind = |space: &Namespace| given.kinds.is_empty() || given.kinds.contains(&space.kind);
    if let Some(id) = given.space {
        let space = spaces.get(&id).filter(|space| of_kind(space)).ok_or_else(|| format!("not found namespace: {id}"))?;
        let inside = processes.iter().filter(|process| process.spaces.contains(&(space.kind, id)));
        lines = inside.map(|process| Line { space, process: Some(process) }).collect();
        drawn = drawn && given.tree.is_none();
    } else {
        let held = |space: &Namespace| match given.task {
            None | Some(0) => true,
            Some(pid) => processes
                .iter()
                .any(|process| i64::from(process.pid) == pid && process.spaces.contains(&(space.kind, space.id))),
        };
        let wanted = |space: &Namespace| of_kind(space) && held(space) && !(given.persistent && space.count > 0);
        let mut ids: Vec<u64> = spaces.values().filter(|space| wanted(space)).map(|space| space.id).collect();
        if relation != Relation::Process {
            // Show what the chosen namespaces hang from.
            let mut next = 0;
            while let Some(id) = ids.get(next) {
                let above = spaces[id].relations.above(relation);
                if spaces.get(&above).is_some_and(of_kind) && !ids.contains(&above) {
                    ids.push(above);
                }
                next += 1;
            }
            ids.sort_unstable();
        }
        let line = |id: &u64| {
            let space = &spaces[id];
            Line { space, process: space.process.map(|i| &processes[i]) }
        };
        lines = ids.iter().map(line).collect();
    }
    let listing = Listing { root, names: proc.names(false), one_line: given.one_line };
    if let Some(filter) = filter {
        let kernel = std::cell::RefCell::new(&mut *kernel);
        let mut failed = false;
        lines.retain(|line| {
            let get = |column: &str| listing.cell(line, column, &mut **kernel.borrow_mut());
            filter.test(&get).unwrap_or_else(|_| {
                failed = true;
                false
            })
        });
        if failed {
            return Err(Some("failed to apply filter".into()));
        }
    }
    let tree = columns.iter().position(|column| column.name == shown).filter(|_| drawn).map(|column| Tree {
        column,
        parents: parents(&lines, relation),
        ascii: bu_table::ascii_only(),
    });
    let mut rows = Vec::with_capacity(lines.len());
    for line in &lines {
        rows.push(columns.iter().map(|column| listing.cell(line, column.name, kernel)).collect());
    }
    let table = Table { name: "namespaces", columns, rows, tree };
    table
        .print(out, given.format, !given.no_headings)
        .map_err(|e| Some(format!("write error: {}", bu_diag::file_error(&e))))
}

fn filter(text: &[u8]) -> Result<bu_filter::Filter, Failure> {
    let unknown = "unknown column: ";
    let column = |word: &[u8]| {
        let known = COLUMNS.iter().find(|(column, _)| column.name.as_bytes().eq_ignore_ascii_case(word));
        known
            .map(|(column, _)| (column.name.to_owned(), column.kind == bu_table::Kind::Number))
            .ok_or_else(|| io::Error::other(format!("{unknown}{}", String::from_utf8_lossy(word))))
    };
    bu_filter::parse(text, &column).map_err(|e| {
        let reason = e.to_string();
        Some(if reason.starts_with(unknown) {
            format!("{reason}\n{NAME}: failed to initialize filter")
        } else {
            format!("failed to parse \"{}\": {reason}", String::from_utf8_lossy(text))
        })
    })
}

/// Run lsns with `args`, its arguments after its name, on the system whose
/// proc filesystem is under `root`.
pub fn run(args: &[OsString], root: &Path, kernel: &mut dyn Kernel, out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let parsed = match bu_opt::parse_native(OPTIONS, args, false, |_| false) {
        Ok(parsed) => parsed,
        Err(reason) => {
            let _ = writeln!(err, "{NAME}: {}\nTry '{NAME} --help' for more information.", reason.to_string_lossy());
            return 1;
        }
    };
    let asked = |name: &str| parsed.options.iter().any(|option| option.name == name);
    if asked("help") {
        let _ = out.write_all(HELP.as_bytes());
        return 0;
    }
    if asked("version") {
        let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
        return 0;
    }
    let result = Options::parse(&parsed).and_then(|given| {
        if asked("list-columns") {
            for (column, about) in COLUMNS {
                let kind = if column.kind == bu_table::Kind::Number { "<integer>" } else { "<string>" };
                let _ = writeln!(out, "{:>7} {kind:<9} {about}", column.name);
            }
            return Ok(());
        }
        list(&given, root, kernel, out)
    });
    match result {
        Ok(()) => 0,
        Err(message) => {
            if let Some(message) = message {
                let _ = writeln!(err, "{NAME}: {message}");
            }
            1
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    run(&args, Path::new("/"), &mut System, &mut bu_sys::Stdout, &mut io::stderr().lock()).into()
}

#[cfg(test)]
mod tests;
