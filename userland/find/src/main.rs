//! A find expression is compiled once, then evaluated in traversal order.
//! Global traversal controls apply even inside a short-circuited expression.
mod action;
mod output;
mod parse;
// Stage 2 removes this boundary when the command's formatter accepts bytes.
fn legacy_text(value: std::ffi::OsString) -> String {
    value
        .into_string()
        .unwrap_or_else(|s| s.to_string_lossy().into_owned())
}

use action::Exec;
use bu_bytes::ByteSlice;
use bu_diag::Diagnostics;
use bu_regex::Regex;
use bu_time::{Timestamp, Zone};
use bu_walk::Follow;
use std::{
    collections::HashSet,
    env,
    ffi::{OsStr, OsString},
    fs::{self, Metadata},
    io::{self, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::ExitCode,
    time::SystemTime,
};
use std::{fs::File, os::fd::AsFd, rc::Rc};

const DIAG: Diagnostics = Diagnostics("find");
const HELP: &str = "Usage: find [-H|-L|-P] [-O0..3] [PATH...] [EXPRESSION]
Visit each starting point (default .) and its descendants. Print matches
unless an output, execution or deletion action is present.
 -H follow starting links, -L follow all links, -P keep links
 -depth -maxdepth N -mindepth N -xdev -daystart -follow -files0-from FILE
 -name GLOB -path GLOB -lname GLOB -regex RE (prefix i to ignore case)
 -regextype TYPE -type LIST -xtype LIST -empty -size N[bcwkMG]
 -perm MODE -user NAME -group NAME -uid N -gid N -nouser -nogroup
 -inum N -links N -samefile FILE -readable -writable -executable -fstype TYPE
 -[acm]time N -[acm]min N -newer FILE -newerXY REFERENCE -used N
 Prefix numeric tests with + for more or - for less.
 -print -print0 -printf FORMAT -ls (insert f for file output)
 -exec CMD ... ;  -exec CMD ... {} +  -execdir -ok -okdir
 -delete -prune -quit -true -false
 Combine tests with ( ), !, -a (implicit), -o and comma, in descending precedence.
 --help displays this summary and --version prints the version.
";
type Result<T> = std::result::Result<T, String>;
struct Plan {
    walk: bu_walk::Options,
    min: usize,
    max: usize,
    depth: bool,
    ignore_race: bool,
    level: u8,
    zone: Zone,
    now: Timestamp,
    daystart: bool,
    roots: Vec<PathBuf>,
    implicit: bool,
}
impl Plan {
    fn follow(&self, depth: usize) -> bool {
        self.walk.follow == Follow::Logical || depth == 0 && self.walk.follow == Follow::Arguments
    }
}
struct State<'a> {
    plan: &'a Plan,
    origin: io::Result<File>,
    out: &'a mut dyn Write,
    failed: bool,
    quit: bool,
    prune: bool,
}
impl State<'_> {
    fn origin(&self) -> io::Result<&File> {
        self.origin
            .as_ref()
            .map_err(|err| io::Error::new(err.kind(), err.to_string()))
    }

    fn error(&mut self, path: &Path, error: io::Error) {
        self.failed = true;
        DIAG.error(
            format!(
                "{}: {}",
                path.to_str().map_or_else(
                    || format!("‘{}’", path.as_os_str().as_bytes().diagnostic()),
                    |s| bu_quote::Style::Locale.quote(s)
                ),
                bu_diag::file_error(&error)
            ),
            1,
        );
    }
}
struct Entry<'a> {
    path: &'a Path,
    parent: &'a Rc<File>,
    leaf: &'a Path,
    identity: (u64, u64),
    root: &'a Path,
    depth: usize,
    meta: Metadata,
    follow: bool,
}
impl Entry<'_> {
    fn at(&self) -> bu_sys::Entry<'_> {
        bu_sys::Entry {
            parent: Some(self.parent),
            name: self.leaf,
        }
    }
    // Metadata and access operations use the pinned working directory.
    fn relative(&self) -> bu_sys::Entry<'_> {
        bu_sys::Entry {
            parent: None,
            name: self.leaf,
        }
    }
    fn directory(&self) -> io::Result<File> {
        open_directory(
            self.leaf,
            self.follow,
            self.identity,
            (self.meta.dev(), self.meta.ino()),
        )
    }
    fn name(&self) -> &OsStr {
        let bytes = self.path.as_os_str().as_bytes();
        let name = bytes.rsplit(|&b| b == b'/').find(|part| !part.is_empty());
        OsStr::from_bytes(name.unwrap_or(b"/"))
    }
    fn kind(&self, follow: bool) -> char {
        if follow == self.follow {
            return kind(&self.meta);
        }
        match metadata(self.leaf, follow, false) {
            Ok(m) => kind(&m),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 'N',
            Err(e) if e.raw_os_error() == Some(40) => 'L',
            Err(_) => '?',
        }
    }
    fn link(&self) -> OsString {
        if self.meta.is_symlink() {
            fs::read_link(self.leaf)
                .unwrap_or_default()
                .into_os_string()
        } else {
            OsString::new()
        }
    }
    fn filesystem(&self) -> String {
        let base = if self.meta.is_symlink() {
            Path::new(".")
        } else {
            self.leaf
        };
        let path = if base.as_os_str().is_empty() {
            Path::new(".")
        } else {
            base
        };
        path.canonicalize()
            .ok()
            .and_then(|path| {
                bu_sys::mounts()
                    .ok()?
                    .into_iter()
                    .filter(|m| path.starts_with(&m.target))
                    .max_by_key(|m| m.target.len())
            })
            .map(|m| legacy_text(m.kind))
            .unwrap_or_default()
    }
}
fn glob(pattern: &OsStr, name: &OsStr, fold: bool) -> bool {
    bu_walk::matches_bytes(pattern.as_bytes(), name.as_bytes(), fold)
}

fn kind(m: &Metadata) -> char {
    match m.mode() & 0o170000 {
        0o010000 => 'p',
        0o020000 => 'c',
        0o040000 => 'd',
        0o060000 => 'b',
        0o100000 => 'f',
        0o120000 => 'l',
        0o140000 => 's',
        _ => 'U',
    }
}
fn metadata(path: &Path, follow: bool, fallback: bool) -> io::Result<Metadata> {
    if follow {
        match fs::metadata(path) {
            Err(e) if fallback && e.kind() == io::ErrorKind::NotFound => (),
            other => return other,
        }
    }
    fs::symlink_metadata(path)
}
fn stamp(m: &Metadata, k: char) -> Option<Timestamp> {
    let (s, n) = match k {
        'a' => (m.atime(), m.atime_nsec()),
        'c' => (m.ctime(), m.ctime_nsec()),
        'B' => {
            let t = m
                .created()
                .ok()?
                .duration_since(SystemTime::UNIX_EPOCH)
                .ok()?;
            (t.as_secs() as i64, t.subsec_nanos() as i64)
        }
        _ => (m.mtime(), m.mtime_nsec()),
    };
    Timestamp::new(s, n as u32).ok()
}
fn nanos(t: Timestamp) -> i128 {
    i128::from(t.seconds()) * 1_000_000_000 + i128::from(t.nanoseconds())
}

struct Number(char, i128);
impl Number {
    fn test(&self, x: i128) -> bool {
        match self.0 {
            '-' => x < self.1,
            '+' => x > self.1,
            _ => x == self.1,
        }
    }
}
enum Expr {
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Comma(Vec<Expr>),
    Not(Box<Expr>),
    Const(bool),
    Glob(String, OsString, bool),
    Regex(Box<Regex>),
    Type(bool, String),
    Empty,
    Size(Number, i128),
    Perm(char, u32),
    Count(String, Number),
    Unknown(bool),
    Access(u32),
    Filesystem(String),
    Same(u64, u64),
    Newer(char, Timestamp),
    Age(char, Number, i128, i128),
    Used(Number),
    Prune,
    Quit,
    Delete,
    Output(output::Output),
    Exec(Exec),
}
impl Expr {
    fn eval(&mut self, e: &Entry, s: &mut State) -> io::Result<bool> {
        if s.quit {
            return Ok(false);
        }
        let m = &e.meta;
        Ok(match self {
            Self::And(v) => {
                for x in v {
                    if !x.eval(e, s)? {
                        return Ok(false);
                    }
                }
                true
            }
            Self::Or(v) => {
                for x in v {
                    if x.eval(e, s)? {
                        return Ok(true);
                    }
                }
                false
            }
            Self::Comma(v) => {
                let mut last = false;
                for x in v {
                    last = x.eval(e, s)?
                }
                last
            }
            Self::Not(x) => !x.eval(e, s)?,
            Self::Const(b) => *b,
            Self::Glob(which, pat, fold) => {
                let link;
                let text = match which.as_str() {
                    "name" => e.name(),
                    "lname" if !m.is_symlink() => return Ok(false),
                    "lname" => {
                        link = e.link();
                        &link
                    }
                    _ => e.path.as_os_str(),
                };
                glob(pat, text, *fold)
            }
            Self::Regex(r) => {
                let path = e.path.as_os_str().as_bytes();
                r.find_bytes(path)
                    .map_err(io::Error::other)?
                    .is_some_and(|range| range == (0..path.len()))
            }
            Self::Type(other, types) => {
                let k = if *other {
                    match e.kind(!e.follow) {
                        'N' | 'L' => 'l',
                        k => k,
                    }
                } else {
                    kind(m)
                };
                types.contains(k)
            }
            Self::Empty => {
                if m.is_dir() {
                    bu_sys::directory_names(&e.directory()?)?.is_empty()
                } else {
                    m.is_file() && m.len() == 0
                }
            }
            Self::Size(n, unit) => n.test((i128::from(m.len()) + *unit - 1) / *unit),
            Self::Perm(how, bits) => {
                let actual = m.mode() & 0o7777;
                match how {
                    '-' => actual & *bits == *bits,
                    '/' => *bits == 0 || actual & *bits != 0,
                    _ => actual == *bits,
                }
            }
            Self::Count(field, n) => n.test(match field.as_str() {
                "-uid" => m.uid() as i128,
                "-gid" => m.gid() as i128,
                "-inum" => m.ino() as i128,
                _ => m.nlink() as i128,
            }),
            Self::Unknown(user) => {
                if *user {
                    bu_sys::owner_name(m.uid()).is_none()
                } else {
                    bu_sys::group_name(m.gid()).is_none()
                }
            }
            Self::Access(mode) => bu_sys::access(e.leaf.as_os_str().as_bytes(), *mode).is_ok(),
            Self::Filesystem(name) => e.filesystem() == *name,
            Self::Same(dev, ino) => m.dev() == *dev && m.ino() == *ino,
            Self::Newer(k, t) => stamp(m, *k).is_some_and(|a| a > *t),
            Self::Age(k, n, base, unit) => {
                stamp(m, *k).is_some_and(|a| n.test((*base - nanos(a)).div_euclid(*unit)))
            }
            Self::Used(n) => {
                let diff = i128::from(m.atime()) - i128::from(m.ctime());
                diff >= 0 && n.test((diff + 86399) / 86400)
            }
            Self::Prune => {
                s.prune = true;
                true
            }
            Self::Quit => {
                s.quit = true;
                true
            }
            Self::Delete => {
                if e.path.as_os_str() == "." {
                    return Ok(true);
                }
                // A followed directory needs rmdir even below the start.
                // A no-follow status would instead unlink the link itself.
                let result = if (e.depth == 0 || e.follow) && m.is_dir() {
                    e.at().remove(true)
                } else {
                    e.relative()
                        .status()
                        .and_then(|st| e.at().remove(st.is_dir()))
                };
                match result {
                    Ok(()) => true,
                    Err(err) if s.plan.ignore_race && err.kind() == io::ErrorKind::NotFound => true,
                    Err(err) => {
                        s.error(e.path, err);
                        false
                    }
                }
            }
            Self::Output(o) => {
                o.write(e, s)?;
                true
            }
            Self::Exec(cmd) => cmd.run(e, s)?,
        })
    }
    fn finish(&mut self, s: &mut State) -> io::Result<()> {
        match self {
            Self::And(xs) | Self::Or(xs) | Self::Comma(xs) => {
                for x in xs {
                    x.finish(s)?
                }
            }
            Self::Not(x) => x.finish(s)?,
            Self::Exec(cmd) => cmd.flush(s)?,
            Self::Output(o) => o.flush()?,
            _ => (),
        }
        Ok(())
    }
}

fn open_directory(
    leaf: &Path,
    follow: bool,
    identity: (u64, u64),
    expected: (u64, u64),
) -> io::Result<File> {
    let relative = bu_sys::Entry {
        parent: None,
        name: leaf,
    };
    let link = if follow {
        let status = relative.status()?;
        if (status.st_dev, status.st_ino) != identity {
            return Err(io::Error::other("file changed during traversal"));
        }
        status.is_symlink()
    } else {
        false
    };
    let dir = if link {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(bu_sys::O_DIRECTORY as i32)
            .open(leaf)?
    } else {
        relative.open_directory()?
    };
    bu_walk::verify_directory(&dir, expected)?;
    Ok(dir)
}

#[derive(Clone)]
struct Visit {
    path: PathBuf,
    leaf: PathBuf,
    depth: usize,
}
struct Frame {
    visit: Visit,
    meta: Metadata,
    identity: (u64, u64),
    dir: Option<Rc<File>>,
}
enum Step {
    Enter(Visit),
    Leave,
}

fn pin(path: &Path) -> io::Result<File> {
    bu_sys::Entry {
        parent: None,
        name: path,
    }
    .pin_directory()
}

// Keep the starting directory and a bounded window of recent ancestors.
// A queued -execdir owns its own pin. On ascent refill a window at a time,
// checking every component exactly as on descent, never reopening a display path.
const WINDOW: usize = 64;
fn parent_dir(base: &Rc<File>, frames: &mut [Frame], plan: &Plan) -> io::Result<Rc<File>> {
    let Some(last) = frames.last() else {
        return Ok(base.clone());
    };
    if let Some(dir) = &last.dir {
        return Ok(dir.clone());
    }
    let keep = frames.len().saturating_sub(WINDOW);
    let mut parent = base.clone();
    for (i, frame) in frames.iter_mut().enumerate() {
        if let Some(dir) = &frame.dir {
            parent = dir.clone();
            continue;
        }
        bu_sys::change_directory(parent.as_fd())?;
        let v = &frame.visit;
        let dir = open_directory(
            &v.leaf,
            plan.follow(v.depth),
            frame.identity,
            (frame.meta.dev(), frame.meta.ino()),
        )?;
        parent = Rc::new(dir);
        if i >= keep {
            frame.dir = Some(parent.clone());
        }
    }
    Ok(parent)
}

fn start(root: &Path) -> io::Result<(Visit, Rc<File>)> {
    let bytes = root.as_os_str().as_bytes();
    let end = bytes.iter().rposition(|&b| b != b'/').map_or(0, |i| i + 1);
    let (parent, leaf) = if end == 0 && !bytes.is_empty() {
        (Path::new("/"), Path::new("."))
    } else {
        let split = bytes[..end]
            .iter()
            .rposition(|&b| b == b'/')
            .map_or(0, |i| i + 1);
        let parent = if split == 0 {
            Path::new(".")
        } else {
            Path::new(OsStr::from_bytes(&bytes[..split]))
        };
        (parent, Path::new(OsStr::from_bytes(&bytes[split..end])))
    };
    // Pathname resolution follows intermediate links in a supplied operand.
    // Pin its parent before inspecting the final component.
    let dir = pin(parent)?;
    Ok((
        Visit {
            path: root.to_owned(),
            leaf: leaf.to_owned(),
            depth: 0,
        },
        Rc::new(dir),
    ))
}

fn search(plan: &Plan, expr: &mut Expr, out: &mut dyn Write) -> io::Result<bool> {
    let mut s = State {
        plan,
        out,
        // An absolute search can proceed even when "." cannot be searched.
        origin: pin(Path::new(".")),
        failed: false,
        prune: false,
        quit: false,
    };
    for root in &plan.roots {
        let ready = if root.is_relative() {
            s.origin()
                .and_then(|dir| bu_sys::change_directory(dir.as_fd()))
        } else {
            Ok(())
        };
        let (first, base) = match ready.and_then(|_| start(root)) {
            Ok(v) => v,
            Err(err) => {
                s.error(root, err);
                continue;
            }
        };
        let mut stack = vec![Step::Enter(first)];
        let mut frames: Vec<Frame> = Vec::new();
        let mut ancestors = HashSet::new();
        let mut device = None;
        while let Some(step) = stack.pop() {
            let (v, previous) = match step {
                Step::Enter(v) => (v, None),
                Step::Leave => {
                    let Frame {
                        visit: v,
                        meta,
                        identity,
                        ..
                    } = frames.pop().unwrap();
                    ancestors.remove(&(meta.dev(), meta.ino()));
                    if !plan.depth {
                        continue;
                    }
                    (v, Some((meta, identity)))
                }
            };
            // find is single-threaded. Resolve std metadata, link and access
            // calls in the pinned parent. Ordinary -exec uses origin.
            let result = (|| -> io::Result<()> {
                let parent = parent_dir(&base, &mut frames, plan)?;
                bu_sys::change_directory(parent.as_fd())?;
                let trailing = v.depth == 0 && root.as_os_str().as_bytes().ends_with(b"/");
                let follow = plan.follow(v.depth) || trailing;
                let entering = previous.is_none();
                // Postorder visits still describe the original directory.
                let (meta, identity) = if let Some(saved) = previous {
                    saved
                } else {
                    let physical = fs::symlink_metadata(&v.leaf)?;
                    let identity = (physical.dev(), physical.ino());
                    let meta = if follow && physical.is_symlink() {
                        metadata(&v.leaf, true, !trailing)?
                    } else {
                        physical
                    };
                    if trailing && !meta.is_dir() {
                        return Err(io::ErrorKind::NotADirectory.into());
                    }
                    (meta, identity)
                };
                let id = (meta.dev(), meta.ino());
                let descend = entering
                    && meta.is_dir()
                    && v.depth < plan.max
                    && (!plan.walk.one_file_system
                        || *device.get_or_insert(meta.dev()) == meta.dev());
                if descend && !ancestors.insert(id) {
                    return Err(io::Error::other("File system loop detected"));
                }
                let entry = Entry {
                    path: &v.path,
                    root,
                    depth: v.depth,
                    meta,
                    follow,
                    parent: &parent,
                    leaf: &v.leaf,
                    identity,
                };
                s.prune = false;
                if v.depth >= plan.min && !(descend && plan.depth) {
                    match expr.eval(&entry, &mut s) {
                        Ok(true) if plan.implicit && !s.quit => {
                            output::print(s.out, &v.path, b'\n')?
                        }
                        Err(err) => s.error(&v.path, err),
                        _ => {}
                    }
                }
                if descend && !s.quit {
                    if !s.prune {
                        let children = entry
                            .directory()
                            .and_then(|dir| Ok((bu_sys::directory_names(&dir)?, Rc::new(dir))));
                        let depth = frames.len();
                        if depth > WINDOW {
                            frames[depth - WINDOW].dir = None;
                        }
                        frames.push(Frame {
                            visit: v.clone(),
                            meta: entry.meta,
                            identity,
                            dir: children.as_ref().ok().map(|(_, dir)| dir.clone()),
                        });
                        stack.push(Step::Leave);
                        let (mut names, _) = children?;
                        names.sort_unstable();
                        stack.extend(names.into_iter().rev().map(|name| {
                            Step::Enter(Visit {
                                path: v.path.join(&name),
                                leaf: name.into(),
                                depth: v.depth + 1,
                            })
                        }));
                    } else {
                        ancestors.remove(&id);
                    }
                }
                Ok(())
            })();
            if let Err(err) = result {
                if !(v.depth > 0 && plan.ignore_race && err.kind() == io::ErrorKind::NotFound) {
                    s.error(&v.path, err)
                }
            }
            if s.quit {
                break;
            }
        }
        if s.quit {
            break;
        }
    }
    expr.finish(&mut s)?;
    Ok(!s.failed)
}
fn main() -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return DIAG.error(e, 1);
    }
    let args: Vec<_> = env::args_os().skip(1).collect();
    let (plan, mut expr) = match parse::parse(&args) {
        Ok(Ok(pair)) => pair,
        Ok(Err(code)) => return code,
        Err(e) => return DIAG.error(e, 1),
    };
    let mut success = false;
    let result = bu_io::stdout(|out| {
        success = search(&plan, &mut expr, out)?;
        Ok(())
    });
    DIAG.finish(result, u8::from(!success))
}
