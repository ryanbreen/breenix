//! Numbered archives and logrotate(8) version 2 state.
use super::{Timestamp, Zone};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
pub struct Options<'a> {
    pub state: &'a Path,
    pub force: bool,
    pub debug: bool,
    pub verbose: bool,
    pub skip: bool,
    pub wait: bool,
    pub log: Option<&'a OsStr>,
}
#[derive(Clone, Copy)]
enum Interval {
    Size(u64),
    Hourly,
    Daily,
    Weekly,
    Monthly,
    Yearly,
}
#[derive(Clone)]
struct Rule {
    interval: Interval,
    keep: u32,
    create: Option<u32>,
    copy: bool,
    truncate: bool,
    empty: bool,
    missing: bool,
    gzip: bool,
    delay: bool,
    min: u64,
    max: Option<u64>,
}
impl Default for Rule {
    fn default() -> Self {
        Self {
            interval: Interval::Size(1048576),
            keep: 0,
            create: None,
            copy: false,
            truncate: false,
            empty: true,
            missing: false,
            gzip: false,
            delay: false,
            min: 0,
            max: None,
        }
    }
}
fn bad() -> io::Error {
    io::Error::other("invalid or unsupported logrotate directive")
}
fn number(s: &[u8]) -> io::Result<u64> {
    let (s, factor) = match s {
        [n @ .., b'k' | b'K'] => (n, 1024),
        [n @ .., b'M'] => (n, 1 << 20),
        [n @ .., b'G'] => (n, 1 << 30),
        _ => (s, 1),
    };
    std::str::from_utf8(s)
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .and_then(|n| n.checked_mul(factor))
        .ok_or_else(bad)
}
fn words(mut line: &[u8]) -> io::Result<Vec<&[u8]>> {
    let mut out = Vec::new();
    while !line.is_empty() {
        let (word, rest) = if matches!(line[0], b'"' | b'\'') {
            let end = line[1..]
                .iter()
                .position(|c| *c == line[0])
                .ok_or_else(bad)?
                + 1;
            (&line[1..end], &line[end + 1..])
        } else {
            line.split_at(
                line.iter()
                    .position(u8::is_ascii_whitespace)
                    .unwrap_or(line.len()),
            )
        };
        if word.is_empty() || word.contains(&0) {
            return Err(bad());
        }
        out.push(word);
        line = rest.trim_ascii_start()
    }
    Ok(out)
}
fn expand(path: &Path) -> io::Result<Vec<PathBuf>> {
    let base = path.file_name().ok_or_else(bad)?;
    if !base.as_bytes().iter().any(|b| b"*?[".contains(b)) {
        return Ok(vec![path.into()]);
    }
    let mut found = Vec::new();
    let parent = path
        .parent()
        .filter(|x| !x.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    for entry in fs::read_dir(parent)? {
        let e = entry?;
        if !e.file_name().as_bytes().starts_with(b".") && bu_walk::matches(base, e.file_name()) {
            found.push(e.path())
        }
    }
    found.sort();
    Ok(found)
}
fn config(
    path: &Path,
    defaults: &mut Rule,
    rules: &mut BTreeMap<PathBuf, Rule>,
    depth: usize,
) -> io::Result<()> {
    if depth > 16 {
        return Err(bad());
    }
    if path.is_dir() {
        let mut entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            if e.file_type()?.is_file() && !e.file_name().as_bytes().starts_with(b".") {
                config(&e.path(), defaults, rules, depth + 1)?
            }
        }
        return Ok(());
    }
    let data = fs::read(path)?;
    let mut paths = Vec::new();
    let mut local = None;
    for line in data.split(|b| *b == b'\n').map(<[u8]>::trim_ascii) {
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        if line == b"}" {
            let rule: Rule = local.take().ok_or_else(bad)?;
            for path in paths.drain(..) {
                if rules.insert(path, rule.clone()).is_some() {
                    return Err(io::Error::other("duplicate log entry"));
                }
            }
            continue;
        }
        if local.is_none() && (line.ends_with(b"{") || matches!(line[0], b'/' | b'"' | b'\'')) {
            let header = line.strip_suffix(b"{").unwrap_or(line).trim_ascii();
            for word in words(header)? {
                paths.extend(expand(Path::new(OsStr::from_bytes(word)))?)
            }
            if line.ends_with(b"{") {
                local = Some(defaults.clone())
            }
            continue;
        }
        let rule = local.as_mut().unwrap_or(defaults);
        match words(line)?.as_slice() {
            [b"include", file] if depth < 16 => {
                config(Path::new(OsStr::from_bytes(file)), rule, rules, depth + 1)?
            }
            [b"size", s] => rule.interval = Interval::Size(number(s)?),
            [b"minsize", s] => rule.min = number(s)?,
            [b"maxsize", s] => rule.max = Some(number(s)?),
            [b"hourly"] => rule.interval = Interval::Hourly,
            [b"daily"] => rule.interval = Interval::Daily,
            [b"weekly"] => rule.interval = Interval::Weekly,
            [b"monthly"] => rule.interval = Interval::Monthly,
            [b"yearly"] => rule.interval = Interval::Yearly,
            [b"rotate", n] => {
                rule.keep = u32::try_from(number(n)?)
                    .ok()
                    .filter(|n| *n <= 100000)
                    .ok_or_else(bad)?
            }
            [b"create"] => rule.create = Some(u32::MAX),
            [b"create", mode] => {
                rule.create = Some(
                    u32::from_str_radix(std::str::from_utf8(mode).map_err(|_| bad())?, 8)
                        .ok()
                        .filter(|m| *m <= 0o7777)
                        .ok_or_else(bad)?,
                )
            }
            [b"nocreate"] => rule.create = None,
            [b"copytruncate"] => {
                rule.copy = true;
                rule.truncate = true
            }
            [b"copy"] => {
                rule.copy = true;
                rule.truncate = false
            }
            [b"nocopy"] | [b"nocopytruncate"] => {
                rule.copy = false;
                rule.truncate = false
            }
            [b"compress"] => rule.gzip = true,
            [b"nocompress"] => rule.gzip = false,
            [b"delaycompress"] => rule.delay = true,
            [b"nodelaycompress"] => rule.delay = false,
            [b"missingok"] => rule.missing = true,
            [b"nomissingok"] => rule.missing = false,
            [b"ifempty"] => rule.empty = true,
            [b"notifempty"] => rule.empty = false,
            _ => return Err(bad()),
        }
    }
    if local.is_some() || !paths.is_empty() {
        return Err(bad());
    }
    Ok(())
}
fn safe() -> OpenOptions {
    let mut o = OpenOptions::new();
    o.custom_flags((bu_sys::OpenFlags::NOFOLLOW | bu_sys::OpenFlags::NONBLOCK) as i32);
    o
}
fn regular(file: &File) -> io::Result<()> {
    let m = file.metadata()?;
    if !m.is_file() || m.nlink() != 1 {
        return Err(io::Error::other("expected a regular file with one link"));
    }
    Ok(())
}
fn archive(path: &Path, n: u32, gzip: bool) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(format!(".{n}"));
    if gzip {
        s.push(".gz")
    }
    s.into()
}
fn create_like(path: &Path, original: &fs::Metadata, mode: u32) -> io::Result<File> {
    let file = safe().create_new(true).write(true).mode(0o600).open(path)?;
    let created = file.metadata()?;
    if (created.uid(), created.gid()) != (original.uid(), original.gid()) {
        std::os::unix::fs::fchown(&file, Some(original.uid()), Some(original.gid()))?;
    }
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    Ok(file)
}

fn compress(path: &Path) -> io::Result<()> {
    let mut input = safe().read(true).open(path)?;
    regular(&input)?;
    let mut name = path.as_os_str().to_owned();
    name.push(".gz");
    let meta = input.metadata()?;
    let mut out = create_like(Path::new(&name), &meta, meta.mode() & 0o777)?;
    if let Err(e) = bu_flate::encode(&mut input, &mut out, bu_flate::Format::Gzip, 6, None, 0)
        .and_then(|_| out.sync_all())
    {
        fs::remove_file(name)?;
        return Err(e);
    }
    fs::remove_file(path)
}
impl Rule {
    fn rotate(&self, path: &Path, meta: &fs::Metadata) -> io::Result<()> {
        let mode = meta.mode() & 0o777;
        let first = archive(path, 1, false);
        if self.keep > 0 {
            for i in (1..=self.keep).rev() {
                let src = archive(path, i, self.gzip && (!self.delay || i > 1));
                if !src.try_exists()? {
                    continue;
                }
                if i == self.keep {
                    fs::remove_file(src)?
                } else {
                    let next = archive(path, i + 1, self.gzip);
                    if self.gzip && self.delay && i == 1 {
                        compress(&src)?;
                        fs::rename(archive(path, i, true), next)?
                    } else {
                        fs::rename(src, next)?
                    }
                }
            }
        }
        if self.copy {
            let mut src = safe().read(true).write(self.truncate).open(path)?;
            regular(&src)?;
            if self.keep > 0 {
                let mut out = create_like(&first, meta, mode)?;
                io::copy(&mut src, &mut out)?;
                out.sync_all()?;
            }
            if self.truncate {
                src.set_len(0)?
            }
        } else {
            if self.keep == 0 {
                fs::remove_file(path)?
            } else {
                if first.try_exists()? {
                    return Err(io::Error::other("archive already exists"));
                }
                fs::rename(path, &first)?;
            }
            if let Some(m) = self.create {
                create_like(path, meta, if m == u32::MAX { mode } else { m })?;
            }
        }
        if self.keep > 0 && self.gzip && !self.delay {
            compress(&first)?
        }
        Ok(())
    }
}
const HEADER: &[u8] = b"logrotate state -- version 2";
type State = BTreeMap<OsString, String>;
fn read_state(file: &mut File) -> io::Result<State> {
    let mut state = State::new();
    let mut data = Vec::new();
    file.read_to_end(&mut data)?;
    if data.is_empty() {
        return Ok(state);
    }
    let mut lines = data.split(|b| *b == b'\n');
    if lines.next() != Some(HEADER) {
        return Err(io::Error::other("invalid state file"));
    }
    for line in lines.filter(|s| !s.is_empty()) {
        let end = line
            .iter()
            .rposition(|b| *b == b'"')
            .filter(|i| *i > 0 && line.starts_with(b"\""))
            .ok_or_else(bad)?;
        let stamp = std::str::from_utf8(line[end + 1..].trim_ascii()).map_err(|_| bad())?;
        state.insert(
            OsStr::from_bytes(&line[1..end]).to_owned(),
            stamp.to_owned(),
        );
    }
    Ok(state)
}
fn due(interval: Interval, len: u64, last: &str, now: &str) -> io::Result<bool> {
    let fields = |s: &str| {
        s.split(['-', ':'])
            .map(|f| f.parse::<u32>().map_err(|_| bad()))
            .collect::<io::Result<Vec<_>>>()
    };
    let (a, b) = (fields(last)?, fields(now)?);
    if a.len() < 4 || b.len() < 4 {
        return Err(bad());
    }
    Ok(match interval {
        Interval::Size(n) => len >= n,
        Interval::Hourly => a[..4] != b[..4],
        Interval::Daily => a[..3] != b[..3],
        Interval::Monthly => a[..2] != b[..2],
        Interval::Yearly => a[0] != b[0],
        Interval::Weekly => {
            let day = |v: &[u32]| -> io::Result<i64> {
                let date = format!("{:04}-{:02}-{:02}", v[0], v[1], v[2]);
                Ok(Zone::utc()
                    .parse(&date, Timestamp::new(0, 0).map_err(|_| bad())?)
                    .map_err(|_| bad())?
                    .seconds()
                    .div_euclid(86400))
            };
            (day(&a)? + 4).div_euclid(7) != (day(&b)? + 4).div_euclid(7)
        }
    })
}
impl Options<'_> {
    pub fn execute(&self, files: &[&OsStr]) -> io::Result<()> {
        let syslog = !self.debug && self.log == Some(OsStr::new("syslog"));
        let mut log = if self.debug || syslog {
            None
        } else {
            self.log
                .map(|s| {
                    let file = safe()
                        .write(true)
                        .create(true)
                        .truncate(false)
                        .mode(0o600)
                        .open(s)?;
                    regular(&file)?;
                    file.set_len(0)?;
                    Ok::<_, io::Error>(file)
                })
                .transpose()?
        };
        let mut report = |label: &[u8], name: &OsStr| -> io::Result<()> {
            let msg = [label, name.as_bytes(), b"\n"].concat();
            if self.verbose {
                io::stderr().write_all(&msg)?
            }
            if syslog {
                // LOG_USER | LOG_INFO
                bu_syslog::local(14, b"logrotate", &msg[..msg.len() - 1])?;
            }
            if let Some(out) = log.as_mut() {
                out.write_all(&msg)?
            }
            Ok(())
        };
        let mut rules = BTreeMap::new();
        let mut defaults = Rule::default();
        for file in files {
            report(b"reading config file ", file)?;
            config(Path::new(file), &mut defaults, &mut rules, 0)?
        }
        let mut state = State::new();
        let mut handle = None;
        if self.state != Path::new("/dev/null") && (!self.debug || self.state.try_exists()?) {
            let mut f = safe()
                .read(true)
                .write(!self.debug)
                .create(!self.debug)
                .mode(0o600)
                .open(self.state)?;
            regular(&f)?;
            if !self.skip && !self.debug {
                if self.wait {
                    bu_sys::launch::lock_number(f.as_raw_fd(), 2)?
                } else {
                    bu_sys::lock_exclusive(f.as_fd())?
                }
            }
            state = read_state(&mut f)?;
            handle = Some(f)
        }
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs();
        let now = Zone::load(std::env::var("TZ").ok().as_deref())
            .and_then(|z| z.format(Timestamp::new(secs as i64, 0)?, "%Y-%m-%d-%H:%M:%S"))
            .map_err(|_| bad())?;
        let mut result = Ok(());
        for (path, rule) in rules {
            let attempt = (|| -> io::Result<()> {
                let name = path.as_os_str();
                if name.as_bytes().contains(&b'\n') || name.as_bytes().contains(&b'"') {
                    return Err(bad());
                }
                report(b"considering log ", name)?;
                let m = match fs::symlink_metadata(&path) {
                    Err(e) if rule.missing && e.kind() == io::ErrorKind::NotFound => return Ok(()),
                    r => r?,
                };
                if !m.is_file() || m.nlink() != 1 {
                    return Err(io::Error::other("refusing linked or special log"));
                }
                let last = state.entry(name.to_owned()).or_insert_with(|| now.clone());
                let rotate = (rule.empty || m.len() != 0)
                    && (self.force
                        || rule.max.is_some_and(|n| m.len() > n)
                        || m.len() >= rule.min && due(rule.interval, m.len(), last, &now)?);
                if rotate {
                    report(b"log needs rotating", OsStr::new(""))?;
                    if !self.debug {
                        rule.rotate(&path, &m)?;
                        last.clone_from(&now)
                    }
                } else {
                    report(b"log does not need rotating", OsStr::new(""))?
                }
                Ok(())
            })();
            if result.is_ok() {
                result = attempt;
            }
        }
        if let Some(mut f) = handle.filter(|_| !self.debug) {
            let mut bytes = HEADER.to_vec();
            bytes.push(b'\n');
            for (name, stamp) in state {
                bytes.push(b'"');
                bytes.extend(name.as_bytes());
                writeln!(bytes, "\" {stamp}")?;
            }
            f.rewind()?;
            f.write_all(&bytes)?;
            f.set_len(bytes.len() as u64)?;
            f.sync_all()?
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_log_preserves_weekly_rotation_on_both_sides() {
        let root = std::env::temp_dir().join(format!("weekly-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let config = root.join("config");
        let state = root.join("state");
        let mut rules = String::new();
        let mut dates = String::from("logrotate state -- version 2\n");
        for name in ["a", "b", "c"] {
            let path = root.join(name);
            rules.push_str(&format!(
                "\"{}\" {{\nweekly\nrotate 4\ncreate\n}}\n",
                path.display()
            ));
            if name != "b" {
                fs::write(&path, b"x").unwrap();
                dates.push_str(&format!("\"{}\" 2000-1-1-0:0:0\n", path.display()));
            }
        }
        fs::write(&config, rules).unwrap();
        fs::write(&state, dates).unwrap();
        let opts = Options {
            state: &state,
            force: false,
            debug: false,
            verbose: false,
            wait: false,
            skip: false,
            log: None,
        };
        for _ in 0..2 {
            assert_eq!(
                opts.execute(&[config.as_os_str()]).unwrap_err().kind(),
                io::ErrorKind::NotFound
            );
        }
        for name in ["a", "c"] {
            assert_eq!(fs::read(root.join(format!("{name}.1"))).unwrap(), b"x");
            assert!(!root.join(format!("{name}.2")).exists());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn copied_log_and_state_keep_non_text_names() {
        let root = std::env::temp_dir().join(format!("rotate-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join(OsStr::from_bytes(b"x\xff"));
        let config = root.join("config");
        let state = root.join("state");
        fs::write(&path, b"raw\xfe").unwrap();
        fs::write(
            &config,
            [
                b"\"".as_slice(),
                path.as_os_str().as_bytes(),
                b"\" {\nrotate 2\ncopytruncate\nsize 8\n}\n",
            ]
            .concat(),
        )
        .unwrap();
        let mut opts = Options {
            state: &state,
            force: true,
            debug: false,
            verbose: false,
            wait: false,
            skip: false,
            log: None,
        };
        opts.execute(&[config.as_os_str()]).unwrap();
        assert!(fs::read(&path).unwrap().is_empty());
        assert_eq!(fs::read(archive(&path, 1, false)).unwrap(), b"raw\xfe");
        assert!(read_state(&mut File::open(&state).unwrap())
            .unwrap()
            .contains_key(path.as_os_str()));
        opts.force = false;
        fs::write(&path, b"keep").unwrap();
        opts.execute(&[config.as_os_str()]).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        fs::remove_dir_all(root).unwrap();
    }
}
