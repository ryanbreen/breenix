//! The three entry points differ only in their initial format and quoting.
#![forbid(unsafe_code)]
mod options;
mod render;
use bu_diag::Diagnostics;
use bu_time::{TimeStyle, Timestamp, Zone};
use bu_walk::Follow;
use options::*;
use std::{
    collections::HashSet,
    env,
    ffi::OsString,
    fs::{self, Metadata},
    io::{self, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::ExitCode,
    time::SystemTime,
};

struct Entry {
    path: PathBuf,
    name: OsString,
    meta: Metadata,
    grouped_dir: bool,
    link: Option<Box<Link>>,
}

struct Link {
    target: Option<PathBuf>,
    meta: Option<Metadata>,
}

fn groups_as_directory(path: &Path, meta: &Metadata) -> bool {
    meta.is_dir() || (meta.is_symlink() && path.is_dir())
}

#[test]
fn group_directory_link_without_following_it_for_recursion() {
    let link = env::temp_dir().join(format!("ls-dir-link-{}", std::process::id()));
    std::os::unix::fs::symlink(".", &link).unwrap();
    let meta = fs::symlink_metadata(&link).unwrap();
    let grouped = groups_as_directory(&link, &meta);
    fs::remove_file(link).unwrap();
    assert!(grouped);
    assert!(!meta.is_dir());
}

impl Listing<'_> {
    fn read_entry(&mut self, path: PathBuf, name: OsString, operand: bool) -> io::Result<Entry> {
        let o = self.o;
        let meta = if o.follow == Some(Follow::Logical)
            || operand && o.follow == Some(Follow::Arguments)
        {
            match fs::metadata(&path) {
                Err(e)
                    if !operand
                        && o.format != Format::Long
                        && e.kind() == io::ErrorKind::NotFound =>
                {
                    fs::symlink_metadata(&path)?
                }
                result => result?,
            }
        } else {
            let m = fs::symlink_metadata(&path)?;
            if operand
                && m.is_symlink()
                && (o.follow == Some(Follow::Physical)
                    || (!o.directory && o.format != Format::Long && o.mark != Indicator::Classify))
            {
                fs::metadata(&path)
                    .ok()
                    .filter(Metadata::is_dir)
                    .unwrap_or(m)
            } else {
                m
            }
        };
        // The directory iterator owns a link in /proc/self/fd. Resolve its
        // display data while it is open and diagnose readlink in scan order,
        // before sorting. Plain -l needs the link text alone.
        let long = o.format == Format::Long;
        let need_type = self.link_target || (long && (o.color || o.mark != Indicator::None));
        let link = (meta.is_symlink() && (long || need_type)).then(|| {
            let target = if long {
                fs::read_link(&path)
                    .inspect_err(|e| self.fail("read symbolic link", &path, e, 1))
                    .ok()
            } else {
                None
            };
            let meta = if need_type {
                fs::metadata(&path).ok()
            } else {
                None
            };
            Box::new(Link { target, meta })
        });
        let grouped_dir = o.group_dirs
            && match &link {
                Some(link) if need_type => link.meta.as_ref().is_some_and(Metadata::is_dir),
                _ => groups_as_directory(&path, &meta),
            };
        Ok(Entry {
            path,
            name,
            meta,
            grouped_dir,
            link,
        })
    }
}

impl Entry {
    fn timestamp(&self, time: Time) -> Option<Timestamp> {
        let m = &self.meta;
        let (s, n) = match time {
            Time::Modified => (m.mtime(), m.mtime_nsec()),
            Time::Access => (m.atime(), m.atime_nsec()),
            Time::Change => (m.ctime(), m.ctime_nsec()),
            Time::Birth => {
                return m
                    .created()
                    .ok()
                    .and_then(instant)
                    .or_else(|| self.timestamp(Time::Modified))
            }
        };
        Timestamp::new(s, n.try_into().ok()?).ok()
    }
}
fn instant(t: SystemTime) -> Option<Timestamp> {
    let d = t.duration_since(SystemTime::UNIX_EPOCH).ok()?;
    Timestamp::new(d.as_secs().try_into().ok()?, d.subsec_nanos()).ok()
}

impl Options {
    fn sort_entries(&self, entries: &mut [Entry]) {
        if self.sort == Order::None {
            return;
        }
        entries.sort_by(|a, b| {
            let group = b.grouped_dir.cmp(&a.grouped_dir);
            let key = match self.sort {
                Order::Time => b.timestamp(self.time).cmp(&a.timestamp(self.time)),
                Order::Size => b.meta.len().cmp(&a.meta.len()),
                Order::Version => {
                    bu_collate::version_bytes(a.name.as_encoded_bytes(), b.name.as_encoded_bytes())
                }
                Order::Extension => a.path.extension().cmp(&b.path.extension()),
                Order::Width => render::width(a.name.as_encoded_bytes())
                    .cmp(&render::width(b.name.as_encoded_bytes())),
                _ => std::cmp::Ordering::Equal,
            }
            .then_with(|| match (a.name.to_str(), b.name.to_str()) {
                (Some(a), Some(b)) => bu_locale::collate(a, b),
                _ => a.name.cmp(&b.name),
            });
            group.then(if self.reverse { key.reverse() } else { key })
        })
    }
}

struct Listing<'a> {
    o: &'a Options,
    diag: Diagnostics<'a>,
    zone: Zone,
    now: Timestamp,
    style: TimeStyle<'a>,
    colors: bu_color::Stream<'a>,
    status: u8,
    position: usize,
    names: Vec<usize>,
    directories: Vec<usize>,
    host: OsString,
    link_target: bool,
}

impl Listing<'_> {
    fn fail(&mut self, what: &str, path: &Path, error: &io::Error, status: u8) {
        self.status = self.status.max(status);
        self.diag.error(
            format_args!(
                "cannot {what} {}: {}",
                bu_quote::diagnostic(path),
                bu_diag::file_error(error)
            ),
            status,
        );
    }
    fn entries(&mut self, dir: &Path, operand: bool) -> Option<Vec<Entry>> {
        let iter = match fs::read_dir(dir) {
            Ok(i) => i,
            Err(e) => {
                self.fail("open directory", dir, &e, if operand { 2 } else { 1 });
                return None;
            }
        };
        let mut entries = Vec::new();
        let dots = [".", ".."]
            .into_iter()
            .filter(|_| self.o.all)
            .map(|s| Ok(s.into()));
        for item in dots.chain(iter.map(|r| r.map(|d| d.file_name()))) {
            let name = match item {
                Ok(n) => n,
                Err(e) => {
                    self.fail("read directory", dir, &e, 1);
                    continue;
                }
            };
            if !self.o.visible(&name) {
                continue;
            }
            let path = dir.join(&name);
            match self.read_entry(path.clone(), name, false) {
                Ok(e) => entries.push(e),
                Err(e) => self.fail("access", &path, &e, 1),
            }
        }
        self.o.sort_entries(&mut entries);
        Some(entries)
    }
    fn list(&mut self, paths: Vec<PathBuf>, out: &mut impl Write) -> io::Result<()> {
        let headers = self.o.recurse || paths.len() > 1;
        let (mut files, mut dirs) = (vec![], vec![]);
        for p in paths {
            match self.read_entry(p.clone(), p.as_os_str().to_owned(), true) {
                Ok(e) if !self.o.directory && e.meta.is_dir() => dirs.push(e),
                Ok(e) => files.push(e),
                Err(e) => self.fail("access", &p, &e, 2),
            }
        }
        let mut separate = !files.is_empty();
        self.o.sort_entries(&mut files);
        self.render(&files, false, out)?;
        self.o.sort_entries(&mut dirs);
        // Retire an identity only after its last child. Aliases in other branches
        // remain visible, while -RL cannot descend through an ancestor twice.
        enum Step {
            Visit(Box<Entry>),
            Leave((u64, u64)),
        }
        let visit = |dir| Step::Visit(Box::new(dir));
        let mut stack: Vec<_> = dirs.into_iter().rev().map(visit).collect();
        let mut active = HashSet::new();
        while let Some(step) = stack.pop() {
            let dir = match step {
                Step::Visit(d) => d,
                Step::Leave(id) => {
                    active.remove(&id);
                    continue;
                }
            };
            let id = (dir.meta.dev(), dir.meta.ino());
            if !active.insert(id) {
                self.status = 2;
                self.diag.error(
                    format_args!(
                        "{}: not listing already-listed directory",
                        bu_quote::diagnostic(&dir.path)
                    ),
                    2,
                );
                continue;
            }
            stack.push(Step::Leave(id));
            let Some(entries) = self.entries(&dir.path, active.len() == 1) else {
                continue;
            };
            if headers {
                if separate {
                    self.position += 1;
                    out.write_all(self.end())?
                }
                // A recursive heading retains the operand prefix, including "./".
                let name = render::quoted_name(self.o.quote, dir.path.as_os_str());
                if self.o.dired {
                    out.write_all(b"  ")?;
                    self.position += 2;
                    self.directories
                        .extend([self.position, self.position + name.len()]);
                }
                out.write_all(&name)?;
                out.write_all(b":")?;
                self.position += name.len() + 2;
                out.write_all(self.end())?;
            }
            separate = true;
            self.render(&entries, true, out)?;
            if self.o.recurse {
                stack.extend(
                    entries
                        .into_iter()
                        .rev()
                        .filter(|e| e.meta.is_dir() && e.name != "." && e.name != "..")
                        .map(visit),
                );
            }
        }
        if self.o.dired {
            for (tag, offsets) in [("DIRED", &self.names), ("SUBDIRED", &self.directories)] {
                if !offsets.is_empty() {
                    write!(out, "//{tag}//")?;
                    for n in offsets {
                        write!(out, " {n}")?
                    }
                    writeln!(out)?;
                }
            }
            use bu_quote::Style::*;
            let style = match self.o.quote {
                Literal => "literal",
                Shell => "shell",
                ShellAlways => "shell-always",
                ShellEscape => "shell-escape",
                C => "c",
                Escape => "escape",
                Locale => "locale",
            };
            writeln!(out, "//DIRED-OPTIONS// --quoting-style={style}")?;
        }
        Ok(())
    }
    fn end(&self) -> &'static [u8] {
        if self.o.zero {
            b"\0"
        } else {
            b"\n"
        }
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("ls", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 2);
    }
    let args = argv.skip(1).collect::<Vec<_>>();
    let parsed = match bu_opt::getopt_long(SPECS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 2),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(&HELP.replace("NAME", name), 0),
            "version" => return diag.version(version, 0),
            _ => {}
        }
    }
    let o = match Options::parse(name, &parsed.options) {
        Ok(o) => o,
        Err(e) => return diag.usage(e, 2),
    };
    let mut paths = parsed
        .operands
        .into_iter()
        .map(PathBuf::from)
        .collect::<Vec<_>>();
    if paths.is_empty() {
        paths.push(".".into())
    }
    let style = match TimeStyle::resolve(None, o.style.as_deref().and_then(std::ffi::OsStr::to_str))
    {
        Ok(s) => s,
        Err(_) if o.format != Format::Long => TimeStyle::parse("locale").unwrap(),
        Err(_) => {
            return diag.usage(
                format!(
                    "invalid time style '{}'",
                    bu_quote::diagnostic(o.style.as_deref().unwrap_or_default())
                ),
                2,
            )
        }
    };
    let zone = Zone::load(env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc());
    let raw = env::var_os("LS_COLORS").unwrap_or_default();
    let mut spec = String::new();
    for chunk in raw.as_encoded_bytes().utf8_chunks() {
        spec.push_str(chunk.valid());
        for byte in chunk.invalid() {
            use std::fmt::Write;
            let _ = write!(spec, "\\{byte:03o}");
        }
    }
    let colors = bu_color::Colors::parse(&spec);
    let enabled = o.color && colors.is_ok();
    if o.color && !enabled {
        diag.error("unparsable value for LS_COLORS environment variable", 1);
    }
    let colors = colors.unwrap_or_else(|_| bu_color::Colors::parse("").unwrap());
    let Some(now) = instant(SystemTime::now()) else {
        return diag.error("time out of range", 2);
    };
    let mut listing = Listing {
        o: &o,
        diag,
        zone,
        now,
        style,
        colors: colors.stream(enabled),
        status: 0,
        position: 0,
        names: vec![],
        directories: vec![],
        host: if o.hyperlink {
            bu_sys::system_fields()
                .map(|[_, node, ..]| node)
                .unwrap_or_default()
        } else {
            OsString::new()
        },
        link_target: enabled && colors.link_target(),
    };
    let result = bu_io::stdout(|out| listing.list(paths, out));
    listing.diag.finish(result, listing.status)
}
