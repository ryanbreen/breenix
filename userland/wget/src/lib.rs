//! Byte-oriented file downloads over HTTP, HTTPS, and FTP.
#![forbid(unsafe_code)]
use bu_http::{
    auth,
    cookies::{Dialect, Jar},
    url,
};
mod convert;
mod ftp;
mod links;
mod options;
#[cfg(test)]
mod site_tests;
mod spider;
#[cfg(test)]
mod tests;
mod web;
use bu_sys::Entry;
use bu_time::{Timestamp, Zone};
use options::Options;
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

/// A time limit of zero stands for none.
fn limits(opt: &Options) -> (Option<Duration>, Option<Duration>) {
    let connect = opt.connect_timeout.unwrap_or(Duration::from_secs(60));
    let some = |time: Duration| Some(time).filter(|t| !t.is_zero());
    (some(connect), opt.read_timeout.and_then(some))
}
fn connect(opt: &Options, u: &Url) -> Result<TcpStream> {
    let (limit, read) = limits(opt);
    let mut addresses = bu_inet::endpoints(&u.host, u.port)?;
    addresses.retain(|addr| addr.is_ipv4() || !opt.ipv4);
    let stream = bu_inet::try_addresses(&addresses, |addr| bu_inet::connect(addr, limit))?;
    stream.set_read_timeout(read)?;
    stream.set_write_timeout(read)?;
    Ok(stream)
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

/// The -P directory, made if it is missing.
fn root(opt: &Options) -> Result<Option<File>> {
    let Some(prefix) = opt.prefix.as_ref().filter(|_| opt.output.is_none()) else {
        return Ok(None);
    };
    std::fs::create_dir_all(prefix)?;
    File::open(prefix).map(Some)
}

#[derive(Default)]
struct Target {
    parent: Option<File>,
    /// The names of the directories below the -P directory.
    dirs: Vec<OsString>,
    name: OsString,
    file: Option<File>,
    offset: u64,
    modified: Option<SystemTime>,
    /// This run wrote to the file.
    written: bool,
    /// The file holds a page named like a directory.
    nested: bool,
    /// -A or -R leaves the file out, so it is only read for its links. A local
    /// file of that name is not this run's, and says nothing about it.
    unwanted: bool,
}
fn entry<'a>(parent: &'a Option<File>, name: &'a OsStr) -> Entry<'a> {
    Entry {
        parent: parent.as_ref(),
        name: Path::new(name),
    }
}
/// Whether a download that finds its name taken replaces that file. Others
/// take the next free number.
fn replaces(opt: &Options) -> bool {
    opt.resume || opt.timestamp || opt.walks() && opt.tree()
}
impl Target {
    /// Open the local file for a URL. In a recursive HTTP download a page
    /// `/p` and pages below `/p/` need one name for a file and a directory.
    /// The page is then kept as `p/index.html`, whichever comes first. If
    /// this walk already filled that name, the later page takes the next free
    /// `index.html.1`, as a plain download does beside an existing file. It
    /// cannot tell whose an existing numbered file is, so it leaves that alone.
    fn new(opt: &Options, url: &Url, walk: &mut spider::Walk, unwanted: bool) -> Result<Self> {
        let mut target = Self {
            unwanted,
            ..Self::default()
        };
        if opt.spider || opt.output.is_some() {
            return Ok(target);
        }
        target.parent = root(opt)?;
        if opt.tree() {
            for (index, part) in url.folders().enumerate() {
                let part = part?;
                // The first one is the host.
                if index == 0 && opt.no_host || (1..=opt.cut).contains(&index) {
                    continue;
                }
                target.enter(opt, url, walk, OsStr::from_bytes(&part))?;
            }
        }
        target.name = if opt.mirror && url.scheme == Scheme::Ftp && url.path().ends_with(b"/") {
            ".listing".into()
        } else {
            OsStr::from_bytes(&url.filename()?).to_owned()
        };
        if opt.adjust && !target.exists() {
            // An earlier run learned the type of the file.
            for suffix in [".html", ".css"] {
                let mut name = target.name.clone();
                name.push(suffix);
                if entry(&target.parent, &name).status().is_ok() {
                    target.name = name;
                    break;
                }
            }
        }
        target.locate(opt, url, walk)?;
        Ok(target)
    }
    /// Go into a directory, making it if needed.
    fn enter(
        &mut self,
        opt: &Options,
        url: &Url,
        walk: &mut spider::Walk,
        name: &OsStr,
    ) -> Result<()> {
        let dir = entry(&self.parent, name);
        if let Err(e) = dir.create_directory(0o777) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
        let mut opened = dir.open_component(false);
        if opt.walks()
            && url.scheme != Scheme::Ftp
            && opened
                .as_ref()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotADirectory)
        {
            walk.make_room(&self.parent, name)?;
            opened = dir.open_component(false);
        }
        self.parent = Some(opened?);
        self.dirs.push(name.to_owned());
        Ok(())
    }
    /// Find the file that the download continues, compares, or replaces.
    fn locate(&mut self, opt: &Options, url: &Url, walk: &spider::Walk) -> Result<()> {
        let shares = opt.walks() && opt.tree() && url.scheme != Scheme::Ftp;
        while replaces(opt) && !self.unwanted {
            match entry(&self.parent, &self.name).open_write_nofollow() {
                Ok(f) => {
                    let meta = f.metadata()?;
                    if !meta.is_file() || meta.nlink() != 1 {
                        return Err(io::Error::other("unsafe output file"));
                    }
                    if !shares || !walk.holds(&f, self.nested)? {
                        self.file = Some(f);
                        break;
                    }
                    let stem = self.name.clone();
                    for index in 1u64.. {
                        self.name = stem.clone();
                        self.name.push(format!(".{index}"));
                        match entry(&self.parent, &self.name).status() {
                            Ok(_) => {}
                            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                            Err(e) => return Err(e),
                        }
                    }
                    self.nested = true;
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) if shares && e.kind() == io::ErrorKind::IsADirectory => {
                    let name = std::mem::replace(&mut self.name, "index.html".into());
                    self.parent = Some(entry(&self.parent, &name).open_component(false)?);
                    self.dirs.push(name);
                    self.nested = true;
                }
                Err(e) => return Err(e),
            }
        }
        if let Some(f) = &self.file {
            if opt.resume {
                self.offset = f.metadata()?.len()
            }
            if opt.timestamp {
                self.modified = Some(f.metadata()?.modified()?)
            }
        }
        Ok(())
    }
    /// Take the name that a reply gives the file.
    fn rename(
        &mut self,
        opt: &Options,
        url: &Url,
        walk: &spider::Walk,
        name: OsString,
    ) -> Result<()> {
        if opt.spider || opt.output.is_some() || name == self.name {
            return Ok(());
        }
        self.name = name;
        self.file = None;
        self.modified = None;
        self.offset = 0;
        self.locate(opt, url, walk)
    }
    fn exists(&self) -> bool {
        entry(&self.parent, &self.name).status().is_ok()
    }
    /// The size to compare with the server's: that of the file as it came,
    /// if -k -K changed it.
    fn size(&self, opt: &Options) -> Option<u64> {
        let mut name = self.name.clone();
        name.push(".orig");
        let original = entry(&self.parent, &name).open_read_nofollow();
        match original.ok().filter(|_| opt.backup) {
            Some(file) => Some(file.metadata().ok()?.len()),
            None => Some(self.file.as_ref()?.metadata().ok()?.len()),
        }
    }
    /// Get ready for another try after a transfer that failed.
    fn again(&mut self, opt: &Options, output: &mut Option<File>, start: u64) -> Result<()> {
        if self.written {
            self.modified = None;
        }
        if opt.resume {
            if let Some(file) = output.as_ref().or(self.file.as_ref()) {
                self.offset = file.metadata()?.len();
            }
        } else if let Some(file) = output {
            file.set_len(start)?;
            file.seek(SeekFrom::Start(start))?;
        }
        Ok(())
    }
    fn writer<'a>(&'a mut self, job: &'a mut Job<'_>, append: bool) -> Result<Box<dyn Write + 'a>> {
        if job.opt.spider {
            return Ok(Box::new(io::sink()));
        }
        self.written = true;
        if self.unwanted {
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
                            job.made = Some(spider::identity(&f)?);
                            self.file = Some(f);
                            self.name = name;
                            break;
                        }
                        Err(e)
                            if e.kind() == io::ErrorKind::AlreadyExists
                                && !replaces(job.opt)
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

/// The server answered with an error status.
#[derive(Debug)]
struct Refused {
    status: u16,
    reason: String,
    url: String,
}
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "server returned HTTP {}", self.status)
    }
}
impl std::error::Error for Refused {}
fn refused(error: &io::Error) -> Option<&Refused> {
    error.get_ref()?.downcast_ref()
}

/// The end of a transfer that worked.
struct Done {
    /// The URL after redirects.
    url: Url,
    /// The size of the file, and the size that the server announced.
    size: u64,
    total: Option<u64>,
    /// For a page, whether it is a style sheet.
    css: Option<bool>,
}

struct Job<'a> {
    opt: &'a Options,
    output: Option<File>,
    status: u8,
    /// Bytes of file data received, for --quota.
    received: u64,
    done: Option<Done>,
    /// The device and inode of the file made for the current URL.
    made: Option<(u64, u64)>,
    /// A file was asked for, so --wait applies to the next.
    begun: bool,
    saved: convert::Saved,
}
impl<'a> Job<'a> {
    fn new(opt: &'a Options) -> Self {
        Self {
            opt,
            output: None,
            status: 0,
            received: 0,
            done: None,
            made: None,
            begun: false,
            saved: convert::Saved::default(),
        }
    }
    /// The quota stops -r and -i between files. The current file is completed,
    /// and URLs given as operands are still fetched.
    fn spent(&self) -> bool {
        self.opt.quota != 0 && self.received > self.opt.quota
    }
    /// Whether -nc keeps the local file. A file that an earlier try for the
    /// same URL made is not one to keep.
    fn keeps(&self, target: &Target) -> bool {
        let opt = self.opt;
        if !opt.no_clobber || opt.spider || opt.output.is_some() {
            return false;
        }
        let status = entry(&target.parent, &target.name).status();
        status.is_ok_and(|s| self.made != Some((s.st_dev, s.st_ino)))
    }
    fn fail(&mut self, code: u8, error: io::Error) {
        match refused(&error) {
            Some(e) if self.opt.terse && self.opt.spider => {
                let broken = "Remote file does not exist -- broken link!!!";
                self.opt.say(format_args!("{}:\n{broken}", e.url))
            }
            Some(e) if self.opt.terse => self.opt.say(format_args!(
                "{}:\n{} ERROR {}: {}.",
                e.url,
                clock(),
                e.status,
                e.reason
            )),
            _ => self.opt.say(format_args!("wget: {error}")),
        }
        self.note(code)
    }
    /// Keep the lowest nonzero status, as the fail paths do.
    fn note(&mut self, code: u8) {
        if self.status == 0 || code < self.status {
            self.status = code
        }
    }
    /// Wait between files, for -w, by 0.5 to 1.5 times that with --random-wait.
    fn pause(&mut self) {
        let wait = self.opt.wait.filter(|_| self.begun);
        self.begun = true;
        let Some(mut wait) = wait else {
            return;
        };
        let mut random = [0; 2];
        if self.opt.random_wait && bu_sys::random_bytes(&mut random).is_ok() {
            wait = wait.mul_f64(0.5 + f64::from(u16::from_ne_bytes(random)) / 65536.0);
        }
        std::thread::sleep(wait);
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
        if self.opt.eager {
            if let Err(e) = walk.auth.start_basic() {
                return self.fail(6, e);
            }
        }
        while let Some((url, depth)) = walk.next() {
            if self.opt.walks() && self.spent() {
                return;
            }
            match web::welcome(&url, self.opt, &mut walk) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    self.fail(4, e);
                    continue;
                }
            }
            // With -nc a local file stands in for the server's.
            let unwanted = !self.opt.no_clobber && self.opt.skims(&url);
            let mut target = match Target::new(self.opt, &url, &mut walk, unwanted) {
                Ok(t) => t,
                Err(e) => {
                    self.fail(3, e);
                    continue;
                }
            };
            let result = self.one(&url, &mut target, &mut walk, depth);
            if let Err(e) = result {
                if let Some(message) = e.get_ref().filter(|d| d.is::<options::BodyFile>()) {
                    self.opt.say(format_args!("{message}"));
                    self.note(3);
                    continue;
                }
                let last = refused(&e).is_some_and(|r| self.opt.retry_codes.contains(&r.status));
                self.fail(
                    match e.kind() {
                        _ if auth::is_denied(&e) => 6,
                        _ if last => 4,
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
    /// Get one file, trying again as the options allow.
    fn one(
        &mut self,
        url: &Url,
        target: &mut Target,
        walk: &mut spider::Walk,
        depth: usize,
    ) -> Result<()> {
        let opt = self.opt;
        self.made = None;
        if self.keeps(target) {
            return web::keep(self, url, target, walk, depth, None);
        }
        target.unwanted = opt.skims(url);
        let mut start = 0;
        if let Some(file) = &mut self.output {
            if opt.resume {
                target.offset = file.metadata()?.len()
            }
            start = file.stream_position().unwrap_or(0);
        }
        self.pause();
        if !opt.terse {
            let raw = [&url.authority[..], &url.target].concat();
            opt.say(format_args!("Retrieving {}", String::from_utf8_lossy(&raw)));
        }
        let mut tries = 0;
        let result = loop {
            tries += 1;
            self.done = None;
            let result = if url.scheme == Scheme::Ftp {
                ftp::get(self, url, target, walk, depth)
            } else {
                web::get(self, url, target, walk, depth)
            };
            let Err(error) = result else {
                break result;
            };
            // Nothing takes back what standard output already got.
            let sent = target.written && opt.output.as_deref() == Some(OsStr::new("-"));
            if tries >= opt.attempts() || sent || !passing(&error, opt) {
                break Err(error);
            }
            opt.say(format_args!("wget: {error}; trying again"));
            let longest = opt.retry_wait.unwrap_or(Duration::from_secs(10));
            std::thread::sleep(Duration::from_secs(tries).min(longest));
            target.again(opt, &mut self.output, start)?;
        };
        let result = match &target.file {
            Some(file) => {
                let page = target.written || result.is_ok();
                result.and(walk.record(file, page, target.nested))
            }
            None => result,
        };
        result.and_then(|()| self.finish(url, target, tries))
    }
    /// Report a file that arrived.
    fn finish(&mut self, url: &Url, target: &Target, tries: u64) -> Result<()> {
        let opt = self.opt;
        let Some(done) = self.done.take() else {
            return Ok(());
        };
        let place = convert::Place {
            dirs: target.dirs.clone(),
            name: opt.output.clone().unwrap_or_else(|| target.name.clone()),
        };
        if target.written && opt.terse {
            let mut path = opt.prefix.clone().filter(|_| opt.output.is_none());
            for part in place.dirs.iter().chain([&place.name]) {
                match &mut path {
                    Some(path) => {
                        path.push("/");
                        path.push(part);
                    }
                    None => path = Some(part.clone()),
                }
            }
            let total = done.total.map(|n| format!("/{n}")).unwrap_or_default();
            opt.say(format_args!(
                "{} URL:{} [{}{total}] -> \"{}\" [{tries}]",
                clock(),
                show(&done.url),
                done.size,
                path.unwrap_or_default().to_string_lossy()
            ));
        }
        let kept = !opt.walks() || spider::wants(opt, url);
        if kept && opt.convert && place.name != "-" {
            let css = done.css.filter(|_| target.written);
            self.saved.add(url, &done.url, place, css);
        }
        Ok(())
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
        let opt = self.opt;
        if let Some(name) = &opt.output {
            if opt.no_clobber && name != "-" && Path::new(name).exists() {
                let name = bu_quote::locale(name);
                opt.say(format_args!("File {name} already there; not retrieving."));
                self.status = 1;
                return Ok(());
            }
            if name != "-" && !opt.spider {
                self.output = Some(
                    OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(!opt.resume)
                        .open(name)?,
                )
            }
            if opt.walks() && !opt.spider {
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
        if let Some(name) = &opt.load_cookies {
            match std::fs::read(name) {
                Ok(text) => opt.cookies.jar().load(&text, now()),
                Err(e) => opt.say(format_args!(
                    "Cannot open cookies file {}: {}",
                    bu_quote::locale(name),
                    bu_inet::reason(&e)
                )),
            }
        }
        for arg in urls {
            self.fetch(arg.as_bytes())
        }
        if let Some(name) = &opt.input {
            if name == "-" {
                self.list(io::stdin().lock())?
            } else {
                self.list(BufReader::new(File::open(name)?))?
            }
        }
        if let Some(name) = &opt.save_cookies {
            let mut text = format!(
                "# HTTP Cookie File\n# Generated by Wget on {}.\n# Edit at your own risk.\n\n",
                clock()
            )
            .into_bytes();
            text.extend(opt.cookies.jar().lines(opt.keep_session, now()));
            std::fs::write(name, text)?;
        }
        if opt.convert {
            let start = std::time::Instant::now();
            drop(self.output.take());
            let count = std::mem::take(&mut self.saved).convert(opt)?;
            let time = start.elapsed().as_secs_f64();
            opt.say(format_args!(
                "Converted links in {count} files in {time:.3} seconds."
            ));
        }
        Ok(())
    }
}

/// Whether the same request could work a moment later.
fn passing(error: &io::Error, opt: &Options) -> bool {
    use io::ErrorKind::*;
    match refused(error) {
        Some(e) => opt.retry_codes.contains(&e.status),
        None => matches!(
            error.kind(),
            TimedOut | WouldBlock | UnexpectedEof | ConnectionReset | ConnectionAborted
        ),
    }
}
/// The local time, as GNU's messages have it.
fn clock() -> String {
    let zone = std::env::var("TZ").ok();
    let zone = Zone::load(zone.as_deref()).unwrap_or_else(|_| Zone::utc());
    let now = Timestamp::new(now(), 0);
    now.and_then(|t| zone.format(t, "%Y-%m-%d %H:%M:%S"))
        .unwrap_or_default()
}
fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}
fn show(url: &Url) -> String {
    let scheme = match url.scheme {
        Scheme::Http => "http",
        Scheme::Https => "https",
        Scheme::Ftp => "ftp",
    };
    let place = [&url.authority[..], &url.target].concat();
    format!("{scheme}://{}", String::from_utf8_lossy(&place))
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let (mut opt, urls) = match Options::parse(argv.skip(1)) {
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
    if let Err(e) = opt.open_log() {
        eprintln!("wget: {e}");
        return ExitCode::from(3);
    }
    let mut job = Job::new(&opt);
    if let Err(e) = job.run(urls) {
        job.fail(3, e)
    }
    if job.spent() {
        opt.say(format_args!(
            "Download quota of {} EXCEEDED!",
            human(opt.quota)
        ));
    }
    ExitCode::from(job.status)
}
