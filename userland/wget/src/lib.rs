//! Byte-oriented file downloads over HTTP, HTTPS, and FTP.
#![forbid(unsafe_code)]
use bu_http::{auth, url};
mod ftp;
mod links;
#[cfg(test)]
mod site_tests;
mod spider;
#[cfg(test)]
mod tests;
mod web;
use bu_sys::Entry;
use bu_time::{Timestamp, Zone};
use std::{
    ffi::{OsStr, OsString},
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Result, Seek, SeekFrom, Write},
    net::TcpStream,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
    process::ExitCode,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use url::{split, Scheme, Url};

const HELP: &str = "Usage: wget [OPTIONS] URL...
Retrieve files over HTTP, HTTPS, or FTP.
  -O, --output-document=FILE   combine downloads in FILE (- for stdout)
  -q, --quiet                  silence progress and diagnostics
  -c, --continue               resume a partial file
  -i, --input-file=FILE        read one URL per line (- for stdin)
  -S, --server-response        show server replies
  -Q, --quota=SIZE             stop -r and -i once SIZE bytes have arrived
      --user=NAME              log in to HTTP and FTP servers as NAME
      --password=WORD          log in with WORD
      --http-user=NAME         use NAME instead of --user for HTTP
      --http-password=WORD     use WORD instead of --password for HTTP
  -r, --recursive              follow links to depth five
  -l, --level=DEPTH            follow links to DEPTH (0 or inf for no limit)
  -np, --no-parent             stay under the starting directory
  -N, --timestamping           skip unchanged files
  -m, --mirror                 recurse without a depth limit and timestamp files
      --spider                 check availability without saving files
      --post-data=DATA         send DATA with POST to each HTTP URL
      --post-file=FILE         send the contents of FILE with POST instead
      --no-check-certificate   disable TLS identity checks (unsafe)";

#[derive(Default)]
struct Options {
    output: Option<OsString>,
    input: Option<OsString>,
    quiet: bool,
    resume: bool,
    recursive: bool,
    no_parent: bool,
    timestamp: bool,
    mirror: bool,
    spider: bool,
    insecure: bool,
    show: bool,
    /// Link depth. The default is five, and 0 means unlimited.
    level: Option<usize>,
    /// Bytes, or 0 for unlimited.
    quota: u64,
    user: Option<OsString>,
    password: Option<OsString>,
    http_user: Option<OsString>,
    http_password: Option<OsString>,
    /// The body of a POST, given inline or named as a file.
    post_data: Option<OsString>,
    post_file: Option<OsString>,
}

/// A --post-file that cannot be read: GNU's message stands alone, and the
/// exit status is 3.
#[derive(Debug)]
struct PostFile(String);
impl std::fmt::Display for PostFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for PostFile {}

fn invalid() -> io::Error {
    io::Error::other("invalid option or missing argument\nTry 'wget --help' for usage.")
}
/// A byte count with an optional fraction and a binary suffix.
fn size(spec: &[u8]) -> Option<u64> {
    if spec == b"inf" {
        return Some(0);
    }
    let (number, unit) = match spec.split_last()? {
        (b'k' | b'K', number) => (number, 1u64 << 10),
        (b'm' | b'M', number) => (number, 1 << 20),
        (b'g' | b'G', number) => (number, 1 << 30),
        (b't' | b'T', number) => (number, 1 << 40),
        _ => (spec, 1),
    };
    let (whole, part) = split(number, b'.');
    if whole.len() + part.len() == 0 || !whole.iter().chain(part).all(u8::is_ascii_digit) {
        return None;
    }
    let whole = whole.iter().try_fold(0u64, |n, b| {
        n.checked_mul(10)?.checked_add(u64::from(b - b'0'))
    })?;
    let part = part
        .iter()
        .rev()
        .fold(0.0, |n, b| (n + f64::from(b - b'0')) / 10.0);
    whole
        .checked_mul(unit)?
        .checked_add((part * unit as f64) as u64)
}
/// One decimal below ten units, as GNU's quota message has it.
fn human(bytes: u64) -> String {
    let mut scaled = bytes as f64;
    let mut unit = 0;
    while scaled >= 1024.0 && unit < 6 {
        scaled /= 1024.0;
        unit += 1;
    }
    let digits = usize::from(unit > 0 && scaled < 10.0);
    let suffix = ["", "K", "M", "G", "T", "P", "E"][unit];
    format!("{scaled:.digits$}{suffix}")
}

impl Options {
    /// Store the value of an option that takes one.
    fn value(&mut self, name: &[u8], value: OsString) -> Result<()> {
        let quoted = |value: &OsStr| bu_quote::locale(value);
        match name {
            b"--output-document" => self.output = Some(value),
            b"--input-file" => self.input = Some(value),
            b"--user" => self.user = Some(value),
            b"--password" => self.password = Some(value),
            b"--http-user" => self.http_user = Some(value),
            b"--http-password" => self.http_password = Some(value),
            b"--post-data" => self.post_data = Some(value),
            b"--post-file" => self.post_file = Some(value),
            b"--quota" => {
                self.quota = size(value.as_bytes()).ok_or_else(|| {
                    io::Error::other(format!("--quota: Invalid byte value {}", quoted(&value)))
                })?
            }
            b"--level" => {
                let depth = match value.as_bytes() {
                    b"inf" => Some(0),
                    v => std::str::from_utf8(v).ok().and_then(|v| v.parse().ok()),
                };
                self.level = Some(depth.ok_or_else(|| {
                    io::Error::other(format!("--level: Invalid number {}.", quoted(&value)))
                })?)
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }
    /// GNU's -m stands for -r -N -l inf, so a later -l changes the depth.
    fn mirror(&mut self) {
        self.mirror = true;
        self.level = Some(0);
    }
    fn login(&self, url: &Url) -> Result<Option<auth::Login>> {
        let (mut user, mut password) = (self.user.as_ref(), self.password.as_ref());
        if url.scheme != Scheme::Ftp {
            user = self.http_user.as_ref().or(user);
            password = self.http_password.as_ref().or(password);
        }
        auth::Login::new(url.login.as_deref(), user, password)
    }
    /// Both sources of a POST body at once are refused, as GNU refuses them.
    fn conflict(&self) -> Option<&'static str> {
        (self.post_data.is_some() && self.post_file.is_some())
            .then_some("You cannot specify both --post-data and --post-file.")
    }
    /// The body to POST, if any. A --post-file is read for each URL.
    fn post_body(&self) -> Result<Option<Vec<u8>>> {
        if let Some(data) = &self.post_data {
            return Ok(Some(data.as_bytes().to_vec()));
        }
        let Some(name) = &self.post_file else {
            return Ok(None);
        };
        std::fs::read(name).map(Some).map_err(|e| {
            io::Error::other(PostFile(format!(
                "BODY data file {} missing: {}",
                bu_quote::locale(name),
                bu_inet::reason(&e)
            )))
        })
    }
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<(Self, Vec<OsString>)> {
        let mut opt = Self::default();
        let mut urls = Vec::new();
        while let Some(arg) = args.next() {
            let raw = arg.as_bytes();
            let expanded;
            let raw = if raw.starts_with(b"--") && raw.len() > 2 {
                let key = split(raw, b'=').0;
                let mut names = [
                    "--no-check-certificate",
                    "--spider",
                    "--quiet",
                    "--continue",
                    "--recursive",
                    "--no-parent",
                    "--timestamping",
                    "--mirror",
                    "--server-response",
                    "--version",
                    "--help",
                    "--output-document",
                    "--input-file",
                    "--level",
                    "--quota",
                    "--user",
                    "--password",
                    "--http-user",
                    "--http-password",
                    "--post-data",
                    "--post-file",
                ]
                .into_iter()
                .filter(|name| name.as_bytes().starts_with(key));
                let name = names.next().ok_or_else(invalid)?;
                if names.next().is_some() {
                    return Err(invalid());
                }
                expanded = [name.as_bytes(), &raw[key.len()..]].concat();
                expanded.as_slice()
            } else {
                raw
            };
            match raw {
                b"--" => {
                    urls.extend(args);
                    break;
                }
                b"-" | [] => urls.push(arg),
                b"--no-check-certificate" => opt.insecure = true,
                b"--spider" => opt.spider = true,
                b"--quiet" => opt.quiet = true,
                b"--continue" => opt.resume = true,
                b"--recursive" => opt.recursive = true,
                b"-np" | b"--no-parent" => opt.no_parent = true,
                b"--timestamping" => opt.timestamp = true,
                b"--mirror" => opt.mirror(),
                b"--server-response" => opt.show = true,
                b"--version" | b"-V" => {
                    println!(
                        "{}",
                        bu_diag::version_line("wget", env!("CARGO_PKG_VERSION"))
                    );
                    return Ok((Self::default(), Vec::new()));
                }
                b"--help" | b"-h" => {
                    println!("{HELP}");
                    return Ok((Self::default(), Vec::new()));
                }
                [b'-', b'-', ..] => {
                    let (key, value) = split(raw, b'=');
                    let value = if raw.contains(&b'=') {
                        OsStr::from_bytes(value).to_owned()
                    } else {
                        args.next().ok_or_else(invalid)?
                    };
                    opt.value(key, value)?
                }
                [b'-', flags @ ..] => {
                    let mut cluster = flags.iter().enumerate();
                    while let Some((i, flag)) = cluster.next() {
                        match flag {
                            b'n' if flags.get(i + 1) == Some(&b'p') => {
                                cluster.next();
                                opt.no_parent = true;
                            }
                            b'q' => opt.quiet = true,
                            b'r' => opt.recursive = true,
                            b'c' => opt.resume = true,
                            b'N' => opt.timestamp = true,
                            b'm' => opt.mirror(),
                            b'S' => opt.show = true,
                            b'O' | b'i' | b'l' | b'Q' => {
                                let value = if i + 1 == flags.len() {
                                    args.next().ok_or_else(invalid)?
                                } else {
                                    OsStr::from_bytes(&flags[i + 1..]).to_owned()
                                };
                                let name: &[u8] = match flag {
                                    b'O' => b"--output-document",
                                    b'i' => b"--input-file",
                                    b'l' => b"--level",
                                    _ => b"--quota",
                                };
                                opt.value(name, value)?;
                                break;
                            }
                            _ => return Err(invalid()),
                        }
                    }
                }
                _ => urls.push(arg),
            }
        }
        if urls.is_empty() && opt.input.is_none() {
            return Err(io::Error::other("missing URL"));
        }
        opt.recursive |= opt.mirror;
        opt.timestamp |= opt.mirror;
        if opt.output.is_some() {
            opt.timestamp = false
        }
        Ok((opt, urls))
    }
}

fn connect(u: &Url) -> Result<TcpStream> {
    bu_inet::try_addresses(&bu_inet::endpoints(&u.host, u.port)?, |addr| {
        bu_inet::connect(addr, Some(Duration::from_secs(60)))
    })
}
fn parse_time(s: &str) -> Option<SystemTime> {
    let t = Zone::utc()
        .parse(s, Timestamp::new(0, 0).ok()?)
        .ok()?
        .seconds();
    UNIX_EPOCH.checked_add(Duration::from_secs(t.try_into().ok()?))
}
fn http_date(bytes: &[u8]) -> Option<SystemTime> {
    let s = std::str::from_utf8(bytes).ok()?;
    if s.len() != 29 || !s.ends_with(" GMT") {
        return None;
    }
    parse_time(s.get(5..25)?)
}
fn format_date(t: SystemTime) -> Option<String> {
    let sec = t
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs()
        .try_into()
        .ok()?;
    Zone::utc()
        .format(Timestamp::new(sec, 0).ok()?, "%a, %d %b %Y %H:%M:%S GMT")
        .ok()
}
fn range(value: &[u8], offset: u64) -> Result<u64> {
    let invalid = || io::Error::other("unexpected Content-Range");
    let (unit, span) = split(value, b' ');
    let (bounds, total) = split(span, b'/');
    let (start, end) = split(bounds, b'-');
    let number = |s: &[u8]| {
        std::str::from_utf8(s)
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(invalid)
    };
    let end = number(end)?;
    if !unit.eq_ignore_ascii_case(b"bytes")
        || offset == 0
        || number(start)? != offset
        || end < offset
        || end.checked_add(1) != Some(number(total)?)
    {
        return Err(invalid());
    }
    Ok(end - offset + 1)
}

struct Target {
    parent: Option<File>,
    name: OsString,
    file: Option<File>,
    offset: u64,
    modified: Option<SystemTime>,
    /// This run wrote to the file.
    written: bool,
    /// The file holds a page named like a directory.
    nested: bool,
}
fn entry<'a>(parent: &'a Option<File>, name: &'a OsStr) -> Entry<'a> {
    Entry {
        parent: parent.as_ref(),
        name: Path::new(name),
    }
}
impl Target {
    /// Open the local file for a URL. In a recursive HTTP download a page
    /// `/p` and pages below `/p/` need one name for a file and a directory.
    /// The page is then kept as `p/index.html`, whichever comes first. If
    /// this walk already filled that name, the later page takes the next free
    /// `index.html.1`, as a plain download does beside an existing file. It
    /// cannot tell whose an existing numbered file is, so it leaves that alone.
    fn new(opt: &Options, url: &Url, walk: &mut spider::Walk) -> Result<Self> {
        let shares = opt.recursive && url.scheme != Scheme::Ftp;
        let mut nested = false;
        let mut parent = None;
        let mut name = OsString::new();
        let mut file = None;
        if !opt.spider && opt.output.is_none() {
            if opt.recursive {
                for part in url.folders() {
                    let part = part?;
                    let dir = entry(&parent, OsStr::from_bytes(&part));
                    if let Err(e) = dir.create_directory(0o777) {
                        if e.kind() != io::ErrorKind::AlreadyExists {
                            return Err(e);
                        }
                    }
                    let mut opened = dir.open_component(false);
                    if shares
                        && opened
                            .as_ref()
                            .is_err_and(|e| e.kind() == io::ErrorKind::NotADirectory)
                    {
                        walk.make_room(&parent, OsStr::from_bytes(&part))?;
                        opened = dir.open_component(false);
                    }
                    parent = Some(opened?)
                }
            }
            name = if opt.mirror && url.scheme == Scheme::Ftp && url.path().ends_with(b"/") {
                ".listing".into()
            } else {
                OsStr::from_bytes(&url.filename()?).to_owned()
            };
            if opt.resume || opt.timestamp || opt.recursive {
                loop {
                    match entry(&parent, &name).open_write_nofollow() {
                        Ok(f) => {
                            let meta = f.metadata()?;
                            if !meta.is_file() || meta.nlink() != 1 {
                                return Err(io::Error::other("unsafe output file"));
                            }
                            if !shares || !walk.holds(&f, nested)? {
                                file = Some(f);
                                break;
                            }
                            let stem = name.clone();
                            for index in 1u64.. {
                                name = stem.clone();
                                name.push(format!(".{index}"));
                                match entry(&parent, &name).status() {
                                    Ok(_) => {}
                                    Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                                    Err(e) => return Err(e),
                                }
                            }
                            nested = true;
                            break;
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                        Err(e) if shares && e.kind() == io::ErrorKind::IsADirectory => {
                            parent = Some(entry(&parent, &name).open_component(false)?);
                            nested = true;
                            name = "index.html".into();
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
        let mut target = Self {
            parent,
            name,
            file,
            offset: 0,
            modified: None,
            written: false,
            nested,
        };
        if let Some(f) = &target.file {
            if opt.resume {
                target.offset = f.metadata()?.len()
            }
            if opt.timestamp {
                target.modified = Some(f.metadata()?.modified()?)
            }
        }
        Ok(target)
    }
    fn writer<'a>(&'a mut self, job: &'a mut Job<'_>, append: bool) -> Result<Box<dyn Write + 'a>> {
        if job.opt.spider {
            return Ok(Box::new(io::sink()));
        }
        if job.opt.output.as_deref() == Some(OsStr::new("-")) {
            return Ok(Box::new(io::stdout().lock()));
        }
        let file = if let Some(ref mut output) = job.output {
            output
        } else {
            if self.file.is_none() {
                let mut index = 0u32;
                loop {
                    let mut name = self.name.clone();
                    if index > 0 {
                        name.push(format!(".{index}"))
                    }
                    match entry(&self.parent, &name).create_new(0o666) {
                        Ok(f) => {
                            self.file = Some(f);
                            break;
                        }
                        Err(e)
                            if e.kind() == io::ErrorKind::AlreadyExists
                                && !job.opt.recursive
                                && !job.opt.timestamp
                                && !job.opt.resume
                                && index < 10000 =>
                        {
                            index += 1
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
            self.written = true;
            self.file.as_mut().unwrap()
        };
        if append {
            if file.seek(SeekFrom::End(0))? != self.offset {
                return Err(io::Error::other("partial file changed during transfer"));
            }
        } else if job.opt.output.is_none() || self.offset != 0 {
            file.set_len(0)?;
            file.rewind()?;
        }
        Ok(Box::new(file))
    }
    fn timestamp(&self, time: Option<SystemTime>) -> Result<()> {
        if let (Some(f), Some(t)) = (&self.file, time) {
            f.set_modified(t)?
        }
        Ok(())
    }
}

struct Job<'a> {
    opt: &'a Options,
    output: Option<File>,
    status: u8,
    /// Bytes of file data received, for --quota.
    received: u64,
}
impl Job<'_> {
    /// The quota stops -r and -i between files. The current file is completed,
    /// and URLs given as operands are still fetched.
    fn spent(&self) -> bool {
        self.opt.quota != 0 && self.received > self.opt.quota
    }
    fn fail(&mut self, code: u8, error: io::Error) {
        if !self.opt.quiet {
            eprintln!("wget: {error}")
        }
        self.note(code)
    }
    /// Keep the lowest nonzero status, as the fail paths do.
    fn note(&mut self, code: u8) {
        if self.status == 0 || code < self.status {
            self.status = code
        }
    }
    fn fetch(&mut self, raw: &[u8]) {
        let (root, login) = match Url::parse(raw).and_then(|mut url| {
            let login = self.opt.login(&url)?;
            if url.scheme != Scheme::Ftp {
                url.login = None;
            }
            Ok((url, login))
        }) {
            Ok(v) => v,
            Err(e) => return self.fail(2, e),
        };
        let mut walk = spider::Walk::new(root, login);
        while let Some((url, depth)) = walk.next() {
            if self.opt.recursive && self.spent() {
                return;
            }
            let mut target = match Target::new(self.opt, &url, &mut walk) {
                Ok(t) => t,
                Err(e) => {
                    self.fail(3, e);
                    continue;
                }
            };
            if self.opt.resume {
                if let Some(file) = &self.output {
                    match file.metadata() {
                        Ok(m) => target.offset = m.len(),
                        Err(e) => {
                            self.fail(3, e);
                            continue;
                        }
                    }
                }
            }
            if !self.opt.quiet {
                let _ = io::stderr().write_all(
                    &[b"Retrieving ", &url.authority[..], &url.target[..], b"\n"].concat(),
                );
            }
            let result = if url.scheme == Scheme::Ftp {
                ftp::get(self, &url, &mut target, &mut walk, depth)
            } else {
                web::get(self, &url, &mut target, &mut walk, depth)
            };
            let result = match &target.file {
                Some(file) => {
                    let page = target.written || result.is_ok();
                    result.and(walk.record(file, page, target.nested))
                }
                None => result,
            };
            if let Err(e) = result {
                if let Some(PostFile(message)) = e.get_ref().and_then(|d| d.downcast_ref()) {
                    if !self.opt.quiet {
                        eprintln!("{message}")
                    }
                    self.note(3);
                    continue;
                }
                self.fail(
                    match e.kind() {
                        _ if auth::is_denied(&e) => 6,
                        io::ErrorKind::PermissionDenied => 5,
                        io::ErrorKind::NotFound => 8,
                        io::ErrorKind::InvalidData => 7,
                        io::ErrorKind::WriteZero
                        | io::ErrorKind::StorageFull
                        | io::ErrorKind::BrokenPipe => 3,
                        _ => 4,
                    },
                    e,
                )
            }
        }
    }
    fn list(&mut self, mut input: impl BufRead) -> Result<()> {
        let mut line = Vec::new();
        loop {
            line.clear();
            if input.by_ref().take(8194).read_until(10, &mut line)? == 0 {
                return Ok(());
            }
            let url = line.trim_ascii();
            if url.len() > 8192 || line.len() == 8194 && !line.ends_with(b"\n") {
                return Err(io::Error::other("input URL exceeds 8192 bytes"));
            }
            if !url.is_empty() {
                if self.spent() {
                    self.status = 1;
                    return Ok(());
                }
                self.fetch(url)
            }
        }
    }
    fn run(&mut self, urls: Vec<OsString>) -> Result<()> {
        if let Some(name) = &self.opt.output {
            if name != "-" && !self.opt.spider {
                self.output = Some(
                    OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(!self.opt.resume)
                        .open(name)?,
                )
            }
            if self.opt.recursive && !self.opt.spider {
                use std::os::fd::AsFd;
                let metadata = match &self.output {
                    Some(file) => file.metadata()?,
                    None => File::from(io::stdout().as_fd().try_clone_to_owned()?).metadata()?,
                };
                if !metadata.is_file() {
                    eprintln!("-k or -r can be used together with -O only if outputting to a regular file.");
                    self.status = 1;
                    return Ok(());
                }
            }
        }
        for arg in urls {
            self.fetch(arg.as_bytes())
        }
        if let Some(name) = &self.opt.input {
            if name == "-" {
                self.list(io::stdin().lock())?
            } else {
                self.list(BufReader::new(File::open(name)?))?
            }
        }
        Ok(())
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let (opt, urls) = match Options::parse(argv.skip(1)) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("wget: {e}");
            return ExitCode::from(2);
        }
    };
    if let Some(message) = opt.conflict() {
        eprintln!("{message}");
        return ExitCode::FAILURE;
    }
    let mut job = Job {
        opt: &opt,
        output: None,
        status: 0,
        received: 0,
    };
    if let Err(e) = job.run(urls) {
        job.fail(3, e)
    }
    if job.spent() && !opt.quiet {
        eprintln!("Download quota of {} EXCEEDED!", human(opt.quota));
    }
    ExitCode::from(job.status)
}
