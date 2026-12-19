//! Byte-oriented file downloads over HTTP, HTTPS, and FTP.
#![forbid(unsafe_code)]
mod ftp;
mod spider;
#[cfg(test)]
mod tests;
mod url;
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
  -r, --recursive              follow links to depth five
  -np, --no-parent             stay under the starting directory
  -N, --timestamping           skip unchanged files
  -m, --mirror                 recurse without a depth limit and timestamp files
      --spider                 check availability without saving files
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
}
impl Options {
    fn parse(mut args: impl Iterator<Item = OsString>) -> Result<(Self, Vec<OsString>)> {
        let mut opt = Self::default();
        let mut urls = Vec::new();
        let invalid =
            || io::Error::other("invalid option or missing argument\nTry 'wget --help' for usage.");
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
                b"--mirror" => opt.mirror = true,
                b"--server-response" => opt.show = true,
                b"--version" | b"-V" => {
                    println!("wget (Breenix Wonderland) {}", env!("CARGO_PKG_VERSION"));
                    return Ok((Self::default(), Vec::new()));
                }
                b"--help" | b"-h" => {
                    println!("{HELP}");
                    return Ok((Self::default(), Vec::new()));
                }
                [b'-', b'-', ..] => {
                    let (key, value) = split(raw, b'=');
                    let dst = match key {
                        b"--output-document" => &mut opt.output,
                        b"--input-file" => &mut opt.input,
                        _ => return Err(invalid()),
                    };
                    *dst = Some(if raw.contains(&b'=') {
                        OsStr::from_bytes(value).to_owned()
                    } else {
                        args.next().ok_or_else(invalid)?
                    })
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
                            b'm' => opt.mirror = true,
                            b'S' => opt.show = true,
                            b'O' | b'i' => {
                                let dst = if *flag == b'O' {
                                    &mut opt.output
                                } else {
                                    &mut opt.input
                                };
                                *dst = Some(if i + 1 == flags.len() {
                                    args.next().ok_or_else(invalid)?
                                } else {
                                    OsStr::from_bytes(&flags[i + 1..]).to_owned()
                                });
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
}
fn entry<'a>(parent: &'a Option<File>, name: &'a OsStr) -> Entry<'a> {
    Entry {
        parent: parent.as_ref(),
        name: Path::new(name),
    }
}
impl Target {
    fn new(opt: &Options, url: &Url) -> Result<Self> {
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
                    parent = Some(dir.open_component(false)?)
                }
            }
            name = if opt.mirror && url.scheme == Scheme::Ftp && url.path().ends_with(b"/") {
                ".listing".into()
            } else {
                OsStr::from_bytes(&url.filename()?).to_owned()
            };
            if opt.resume || opt.timestamp || opt.recursive {
                match entry(&parent, &name).open_write_nofollow() {
                    Ok(f) => {
                        let meta = f.metadata()?;
                        if !meta.is_file() || meta.nlink() != 1 {
                            return Err(io::Error::other("unsafe output file"));
                        }
                        file = Some(f)
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    // A previous recursive fetch may have followed a trailing-slash
                    // redirect. Let HTTP resolve it before trying to create the file.
                    Err(e)
                        if opt.recursive
                            && url.scheme != Scheme::Ftp
                            && e.kind() == io::ErrorKind::IsADirectory => {}
                    Err(e) => return Err(e),
                }
            }
        }
        let mut target = Self {
            parent,
            name,
            file,
            offset: 0,
            modified: None,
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
}
impl Job<'_> {
    fn fail(&mut self, code: u8, error: io::Error) {
        if !self.opt.quiet {
            eprintln!("wget: {error}")
        }
        if self.status == 0 || code < self.status {
            self.status = code
        }
    }
    fn fetch(&mut self, raw: &[u8]) {
        let root = match Url::parse(raw) {
            Ok(u) => u,
            Err(e) => return self.fail(2, e),
        };
        let mut walk = spider::Walk::new(root);
        while let Some((url, depth)) = walk.pending.pop_front() {
            let mut target = match Target::new(self.opt, &url) {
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
            if let Err(e) = result {
                self.fail(
                    match e.kind() {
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
    let mut job = Job {
        opt: &opt,
        output: None,
        status: 0,
    };
    if let Err(e) = job.run(urls) {
        job.fail(3, e)
    }
    ExitCode::from(job.status)
}
