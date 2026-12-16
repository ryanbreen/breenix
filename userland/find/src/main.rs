//! A find expression is compiled once, then evaluated in traversal order.
//! Global traversal controls apply even inside a short-circuited expression.
mod action;
mod output;
mod parse;
use action::Exec;
use bu_diag::Diagnostics;
use bu_regex::Regex;
use bu_time::{Timestamp, Zone};
use bu_walk::{Disk, Event, FileSystem, Follow, Node};
use std::{
    cell::Cell,
    env,
    ffi::{OsStr, OsString},
    fs::{self, Metadata},
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::ExitCode,
    time::SystemTime,
};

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
    out: &'a mut dyn Write,
    failed: bool,
    quit: bool,
    prune: bool,
}
impl State<'_> {
    fn error(&mut self, path: &Path, error: io::Error) {
        self.failed = true;
        DIAG.error(
            format!(
                "{}: {}",
                bu_quote::Style::Locale.quote(&path.to_string_lossy()),
                bu_diag::file_error(&error)
            ),
            1,
        );
    }
}
struct Entry<'a> {
    path: &'a Path,
    root: &'a Path,
    depth: usize,
    meta: Metadata,
    follow: bool,
}
impl Entry<'_> {
    fn name(&self) -> &OsStr {
        let bytes = self.path.as_os_str().as_bytes();
        let name = bytes.rsplit(|&b| b == b'/').find(|part| !part.is_empty());
        OsStr::from_bytes(name.unwrap_or(b"/"))
    }
    fn kind(&self, follow: bool) -> char {
        if follow == self.follow {
            return kind(&self.meta);
        }
        match metadata(self.path, follow, false) {
            Ok(m) => kind(&m),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 'N',
            Err(e) if e.raw_os_error() == Some(40) => 'L',
            Err(_) => '?',
        }
    }
    fn link(&self) -> OsString {
        if self.meta.is_symlink() {
            fs::read_link(self.path)
                .unwrap_or_default()
                .into_os_string()
        } else {
            OsString::new()
        }
    }
    fn filesystem(&self) -> String {
        let base = if self.meta.is_symlink() {
            self.path.parent().unwrap_or(Path::new("."))
        } else {
            self.path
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
            .map(|m| m.kind)
            .unwrap_or_default()
    }
}
fn glob(pattern: &OsStr, name: &OsStr, fold: bool) -> bool {
    if let (Some(p), Some(n)) = (pattern.to_str(), name.to_str()) {
        return if fold {
            bu_walk::matches(&p.to_lowercase(), &n.to_lowercase())
        } else {
            bu_walk::matches(p, n)
        };
    }
    // With malformed input match byte by byte. Keep high bytes distinct
    // and outside alphabetic classes while preserving ASCII glob syntax.
    let bytes = |s: &OsStr| -> String {
        s.as_bytes()
            .iter()
            .map(|&b| {
                if b.is_ascii() {
                    char::from(if fold { b.to_ascii_lowercase() } else { b })
                } else {
                    char::from_u32(0xe000 + u32::from(b)).unwrap()
                }
            })
            .collect()
    };
    bu_walk::matches(&bytes(pattern), &bytes(name))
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
                let path = e.path.to_string_lossy();
                r.find(&path)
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
                    fs::read_dir(e.path)?.next().transpose()?.is_none()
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
            Self::Access(mode) => bu_sys::access(e.path.as_os_str().as_bytes(), *mode).is_ok(),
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
                let result = if m.is_dir() && !e.path.is_symlink() {
                    fs::remove_dir(e.path)
                } else {
                    fs::remove_file(e.path)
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

// bu-walk asks for children immediately after Enter. A pruned directory
// must never be opened, even if it would have produced a read error.
#[derive(Default)]
struct Tree {
    skip: Cell<bool>,
    quit: Cell<bool>,
}
impl FileSystem for Tree {
    fn stat(&self, path: &Path, follow: bool) -> io::Result<Node> {
        if self.quit.get() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match Disk.stat(path, follow) {
            Err(e) if follow && e.kind() == io::ErrorKind::NotFound => Disk.stat(path, false),
            result => result,
        }
    }
    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        if self.skip.get() || self.quit.get() {
            Ok(vec![])
        } else {
            Disk.children(path)
        }
    }
}
fn search(plan: &Plan, expr: &mut Expr, out: &mut dyn Write) -> io::Result<bool> {
    let mut s = State {
        plan,
        out,
        failed: false,
        prune: false,
        quit: false,
    };
    let tree = Tree::default();
    for root in &plan.roots {
        let mut level = 0;
        bu_walk::walk(&tree, root, plan.walk, |path, event| {
            if s.quit {
                return;
            }
            let event = match event {
                Err(err) => {
                    if !(level > 0 && plan.ignore_race && err.kind() == io::ErrorKind::NotFound) {
                        s.error(path, err)
                    }
                    return;
                }
                Ok(Event::Cycle) => {
                    DIAG.error(
                        format!("File system loop detected at {}", path.display()),
                        1,
                    );
                    s.failed = true;
                    return;
                }
                Ok(event) => event,
            };
            if event == Event::Leave {
                level -= 1
            }
            let depth = level;
            if event == Event::Enter {
                level += 1;
                tree.skip.set(depth >= plan.max)
            }
            if depth < plan.min
                || event == Event::Enter && plan.depth
                || event == Event::Leave && !plan.depth
            {
                return;
            }
            let follow = plan.follow(depth);
            let meta = match metadata(path, follow, true) {
                Ok(m) => m,
                Err(err) => {
                    s.error(path, err);
                    return;
                }
            };
            let entry = Entry {
                path,
                root,
                depth,
                meta,
                follow,
            };
            s.prune = false;
            let result = expr.eval(&entry, &mut s).and_then(|hit| {
                if hit && plan.implicit && !s.quit {
                    output::print(s.out, path, b'\n')?
                }
                Ok(())
            });
            if let Err(err) = result {
                s.error(path, err)
            }
            if s.prune && event == Event::Enter {
                tree.skip.set(true)
            }
            tree.quit.set(s.quit);
        });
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
