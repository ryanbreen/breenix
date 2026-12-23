//! ftp:// (RFC 959, with EPSV from RFC 2428 and SIZE and MDTM from RFC 3659)
//! and tftp:// (RFC 1350). The command sequence follows the reference's:
//! log in, PWD, one CWD for each directory of the path, then EPSV (or PASV),
//! TYPE, and the transfer.
use super::*;
use crate::transfer::{connect, destination, sending, transport, Connection, Report, TIME, URL};
use bu_http::url::decode;
use std::{fs::File, io::BufReader, net::SocketAddr, time::Duration};

const WEIRD: Error = (8, "Weird server reply");
const MISSING: Error = (78, "The file does not exist");
const CWD: Error = (9, "Server denied you to change to the given directory");

/// The output file, opened when the first byte arrives, as an error reply
/// leaves no file behind.
pub(crate) struct Lazy<'a> {
    opts: &'a Options<'a>,
    path: Option<&'a OsStr>,
    offset: u64,
    out: Option<Box<dyn Write>>,
    failed: Option<Error>,
    pub(crate) count: u64,
}
impl<'a> Lazy<'a> {
    pub(crate) fn new(opts: &'a Options<'a>, path: Option<&'a OsStr>, offset: u64) -> Self {
        Self {
            opts,
            path,
            offset,
            out: None,
            failed: None,
            count: 0,
        }
    }
    fn open(&mut self) -> io::Result<&mut Box<dyn Write>> {
        if self.out.is_none() {
            match destination(self.opts, self.path, self.offset) {
                Ok(out) => self.out = Some(out),
                Err(e) => {
                    self.failed = Some(e);
                    return Err(io::Error::other("cannot open the output"));
                }
            }
        }
        Ok(self.out.as_mut().unwrap())
    }
    /// Open an empty output if nothing arrived, and flush it.
    pub(crate) fn finish(&mut self) -> Result<()> {
        let failed = self.open().and_then(|out| out.flush()).err();
        match (self.failed.take(), failed) {
            (Some(e), _) => Err(e),
            (None, Some(_)) => Err(WRITE),
            (None, None) => Ok(()),
        }
    }
    /// The error behind a failed write, if the output caused it.
    fn cause(&mut self, other: Error) -> Error {
        self.failed.take().unwrap_or(other)
    }
}
impl Write for Lazy<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.open()?.write(buf)?;
        self.count += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        match &mut self.out {
            Some(out) => out.flush(),
            None => Ok(()),
        }
    }
}

struct Control<'a> {
    input: BufReader<Connection>,
    dump: &'a mut Option<Box<dyn Write>>,
    verbose: bool,
    /// The code of the last reply, for %{http_code}.
    code: u16,
}
impl Control<'_> {
    fn reply(&mut self) -> Result<Vec<u8>> {
        let mut lines = Vec::new();
        let last = bu_ftp::reply(&mut self.input, &mut lines).map_err(|e| {
            if e.kind() == io::ErrorKind::InvalidData {
                WEIRD
            } else {
                transport(e)
            }
        })?;
        for line in lines.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
            if let Some(file) = self.dump {
                file.write_all(&[line, b"\r\n"].concat())
                    .map_err(|_| WRITE)?
            }
            if self.verbose {
                let _ = io::stderr().write_all(&[b"< ", line, b"\n"].concat());
            }
        }
        self.code = std::str::from_utf8(&last[..3])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or(WEIRD)?;
        Ok(last)
    }
    fn send(&mut self, verb: &[u8], arg: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut line = verb.to_vec();
        if let Some(arg) = arg {
            if arg.iter().any(|b| matches!(b, 0 | 10 | 13)) {
                return Err(URL);
            }
            line.push(b' ');
            // RFC 959 section 4.1.3: IAC in a pathname is doubled (RFC 854).
            for &b in arg {
                line.push(b);
                if b == 255 {
                    line.push(b)
                }
            }
        }
        if self.verbose {
            let _ = io::stderr().write_all(&[b"> ", &line[..], b"\n"].concat());
        }
        line.extend(b"\r\n");
        let stream = self.input.get_mut();
        stream
            .write_all(&line)
            .and_then(|()| stream.flush())
            .map_err(|e| {
                if transport(e) == TIME {
                    TIME
                } else {
                    (55, "Failed sending data")
                }
            })?;
        self.reply()
    }
    /// Open the data connection, which has the same deadline as this one.
    fn data(&mut self, timeout: Option<Duration>) -> Result<Connection> {
        let mut peer = self.input.get_ref().tcp.peer_addr().map_err(transport)?;
        let mut line = self.send(b"EPSV", None)?;
        if line[0] == b'5' && peer.is_ipv4() {
            line = self.send(b"PASV", None)?;
        }
        let port = bu_ftp::passive_port(&line).map_err(|_| (13, "Weird server reply to PASV"))?;
        peer.set_port(port);
        self.input.get_ref().beside(peer, timeout)
    }
    fn binary(&mut self, on: bool) -> Result<()> {
        match self.send(b"TYPE", Some(if on { b"I" } else { b"A" }))?[0] {
            b'2' => Ok(()),
            _ => Err((17, "Couldn't set the transfer type")),
        }
    }
}

/// The login: -u, then the URL's own, then anonymous.
fn login(opts: &Options, url: &Url) -> Result<(Vec<u8>, Vec<u8>)> {
    if let Some(user) = opts.get("user") {
        let (u, p) = split(user, b':');
        let pass = if user.contains(&b':') {
            p.to_vec()
        } else {
            password().map_err(|_| (2, "cannot read password from terminal"))?
        };
        return Ok((u.to_vec(), pass));
    }
    if let Some(login) = &url.login {
        let (u, p) = split(login, b':');
        return Ok((decode(u), decode(p)));
    }
    Ok((b"anonymous".to_vec(), b"ftp@example.com".to_vec()))
}

/// "A-B" or "A-": the first byte and how many bytes, if limited.
fn range(opts: &Options) -> Result<(u64, Option<u64>)> {
    let Some(spec) = opts.get("range") else {
        return Ok((0, None));
    };
    let (a, b) = split(spec, b'-');
    let number = |s: &[u8]| {
        std::str::from_utf8(s)
            .ok()
            .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or(BAD)
    };
    let start = number(a)?;
    if b.is_empty() {
        return Ok((start, None));
    }
    let end = number(b)?;
    Ok((start, Some(end.checked_sub(start).ok_or(BAD)? + 1)))
}

fn mdtm(line: &[u8]) -> Option<String> {
    let s = std::str::from_utf8(line.get(4..18)?).ok()?;
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let text = format!(
        "{}-{}-{} {}:{}:{}",
        &s[..4],
        &s[4..6],
        &s[6..8],
        &s[8..10],
        &s[10..12],
        &s[12..]
    );
    let zone = bu_time::Zone::utc();
    let t = zone
        .parse(&text, bu_time::Timestamp::new(0, 0).ok()?)
        .ok()?;
    zone.format(t, "%a, %d %b %Y %H:%M:%S GMT").ok()
}

pub(crate) struct Job<'a> {
    pub(crate) url: &'a Url,
    pub(crate) path: Option<&'a OsStr>,
    pub(crate) offset: u64,
    pub(crate) upload: Option<&'a [u8]>,
    pub(crate) rate: Option<u64>,
    pub(crate) deadline: Option<std::time::Instant>,
}

pub(crate) fn ftp(
    opts: &Options,
    job: &Job,
    dump: &mut Option<Box<dyn Write>>,
    info: &mut Report,
) -> Result<()> {
    let connection = connect(opts, job.url, job.deadline)?;
    info.remote = connection.tcp.peer_addr().ok().map(|a| a.ip());
    let timeout = super::transfer::duration(opts.get("connect-timeout"))?;
    let mut control = Control {
        input: BufReader::new(connection),
        dump,
        verbose: opts.has("verbose"),
        code: 0,
    };
    let result = session(opts, job, &mut control, timeout, info);
    info.status = control.code;
    result
}

fn session(
    opts: &Options,
    job: &Job,
    c: &mut Control,
    timeout: Option<Duration>,
    info: &mut Report,
) -> Result<()> {
    if c.reply()?[0] != b'2' {
        return Err(WEIRD);
    }
    let denied = (67, "Access denied");
    let (user, pass) = login(opts, job.url)?;
    match c.send(b"USER", Some(&user))?[0] {
        b'2' => {}
        b'3' if c.send(b"PASS", Some(&pass))?[0] == b'2' => {}
        _ => return Err(denied),
    }
    c.send(b"PWD", None)?;
    let path = job.url.path().strip_prefix(b"/").unwrap_or_default();
    let parts: Vec<&[u8]> = path.split(|b| *b == b'/').collect();
    let (file, dirs) = parts.split_last().unwrap();
    for (i, dir) in dirs.iter().enumerate() {
        let name = match dir {
            [] if i == 0 => b"/".to_vec(),
            [] => continue,
            _ => decode(dir),
        };
        if c.send(b"CWD", Some(&name))?[0] != b'2' {
            return Err(CWD);
        }
    }
    let file = decode(file);
    if let Some(bytes) = job.upload {
        let mut data = c.data(timeout)?;
        c.binary(true)?;
        let upload = (25, "Failed FTP upload");
        if c.send(b"STOR", Some(&file))?[0] != b'1' {
            return Err(upload);
        }
        bu_http::Paced::new(&mut data, job.rate, job.deadline)
            .write_all(bytes)
            .map_err(sending)?;
        drop(data);
        if c.reply()?[0] != b'2' {
            return Err(upload);
        }
        return Lazy::new(opts, job.path, 0).finish();
    }
    if opts.has("head") {
        if file.is_empty() {
            return Ok(());
        }
        let mut headers = Vec::new();
        let modified = c.send(b"MDTM", Some(&file))?;
        if modified.starts_with(b"213 ") {
            if let Some(date) = mdtm(&modified) {
                headers.extend(format!("Last-Modified: {date}\r\n").bytes());
            }
        }
        c.binary(true)?;
        let size = c.send(b"SIZE", Some(&file))?;
        if size.starts_with(b"213 ") {
            headers.extend(b"Content-Length: ");
            headers.extend(&size[4..]);
            headers.extend(b"\r\n");
        } else if size.starts_with(b"550") {
            return Err(MISSING);
        }
        c.send(b"REST", Some(b"0"))?;
        let mut out = Lazy::new(opts, job.path, 0);
        out.write_all(&headers).map_err(|_| out.cause(WRITE))?;
        return out.finish();
    }
    if file.is_empty() || opts.has("list-only") {
        let mut data = c.data(timeout)?;
        c.binary(false)?;
        let verb = opts.get("request").unwrap_or(if opts.has("list-only") {
            b"NLST"
        } else {
            b"LIST"
        });
        if c.send(verb, None)?[0] != b'1' {
            return Err((19, "The FTP server refused the listing"));
        }
        // A listing comes in ASCII mode; each CR LF arrives as LF.
        let mut out = Lazy::new(opts, job.path, 0);
        let copied = bu_ftp::ascii(&mut data, &mut out, false);
        drop(data);
        info.size = out.count;
        copied.map_err(|e| out.cause(transport(e)))?;
        if c.reply()?[0] != b'2' {
            return Err((18, "partial file"));
        }
        return out.finish();
    }
    if opts.has("remote-time") {
        let line = c.send(b"MDTM", Some(&file))?;
        let date = Some(&line).filter(|l| l.starts_with(b"213 "));
        info.modified = date
            .and_then(|line| mdtm(line))
            .and_then(|date| bu_http::date::parse(date.as_bytes()));
    }
    let mut data = c.data(timeout)?;
    c.binary(true)?;
    let reply = c.send(b"SIZE", Some(&file))?;
    if reply.starts_with(b"550") {
        return Err(MISSING);
    }
    let size = reply
        .strip_prefix(b"213 ")
        .and_then(|s| std::str::from_utf8(s).ok()?.parse::<u64>().ok());
    if job.offset > 0 {
        if size == Some(job.offset) {
            return Ok(());
        }
        if c.send(b"REST", Some(job.offset.to_string().as_bytes()))?[0] != b'3' {
            return Err((36, "Couldn't resume download"));
        }
    }
    let (start, limit) = range(opts)?;
    if start > 0 && c.send(b"REST", Some(start.to_string().as_bytes()))?[0] != b'3' {
        return Err((31, "Couldn't use REST"));
    }
    let reply = c.send(b"RETR", Some(&file))?;
    if reply[0] != b'1' {
        return Err(if reply.starts_with(b"550") {
            MISSING
        } else {
            (19, "The FTP server refused the download")
        });
    }
    let mut out = Lazy::new(opts, job.path, job.offset);
    let mut paced = bu_http::Paced::new(&mut out, job.rate, job.deadline);
    let copied = match limit {
        Some(n) => io::copy(&mut (&mut data).take(n), &mut paced),
        None => io::copy(&mut data, &mut paced),
    };
    drop(data);
    info.size = out.count;
    copied.map_err(|e| out.cause(transport(e)))?;
    let done = c.reply()?;
    let cut = limit.is_some_and(|n| out.count == n);
    if done[0] != b'2' && !(cut && done[0] == b'4') {
        return Err((18, "partial file"));
    }
    if limit.is_none() && size.is_some_and(|s| s != out.count + job.offset) {
        return Err((18, "partial file"));
    }
    out.finish()
}

/// curl's TFTP errors, by the error code of RFC 1350's ERROR packet.
fn tftp_error(e: io::Error) -> Error {
    let text = e.to_string();
    let code = text
        .strip_prefix("Error code ")
        .and_then(|s| s.split(':').next()?.parse::<u16>().ok());
    match code {
        Some(1) => (68, "TFTP: File Not Found"),
        Some(2) => (69, "TFTP: Access Violation"),
        Some(3) => (70, "Disk full or allocation exceeded"),
        Some(4) => (71, "TFTP: Illegal operation"),
        Some(5) => (72, "TFTP: Unknown transfer ID"),
        Some(6) => (73, "Remote file already exists"),
        Some(7) => (74, "TFTP: No such user"),
        Some(_) => (71, "TFTP: Illegal operation"),
        None if transport(e) == TIME => TIME,
        None => WEIRD,
    }
}

pub(crate) fn tftp(opts: &Options, job: &Job, info: &mut Report) -> Result<()> {
    if opts.has("head") {
        return Err(WEIRD);
    }
    let name = decode(job.url.path().strip_prefix(b"/").unwrap_or_default());
    let dns = (6, "Could not resolve host");
    let mut addresses: Vec<SocketAddr> =
        bu_inet::endpoints(&job.url.host, job.url.port).map_err(|_| dns)?;
    addresses.retain(SocketAddr::is_ipv4);
    if addresses.is_empty() {
        return Err(dns);
    }
    info.remote = addresses.first().map(SocketAddr::ip);
    if let Some(bytes) = job.upload {
        bu_tftp::put(&addresses, &name, true, bytes).map_err(tftp_error)?;
        return Lazy::new(opts, job.path, 0).finish();
    }
    let mut out = Lazy::new(opts, job.path, 0);
    let result = bu_tftp::get(&addresses, &name, true, &mut out);
    info.size = out.count;
    result.map_err(|e| out.cause(tftp_error(e)))?;
    out.finish()
}

/// The upload named by -T: a file, or standard input for "-". The first two
/// lines of the reference's complaint appear even with -s.
pub(crate) fn upload(opts: &Options) -> Result<Option<Payload>> {
    let Some(name) = opts.get("upload-file") else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    let read = if name == b"-" {
        io::stdin().read_to_end(&mut bytes)
    } else {
        File::open(OsStr::from_bytes(name)).and_then(|mut f| f.read_to_end(&mut bytes))
    };
    if read.is_err() {
        let _ = io::stderr().write_all(
            &[
                b"curl: cannot open '",
                name,
                b"'\ncurl: try 'curl --help' or 'curl --manual' for more information\n",
            ]
            .concat(),
        );
        return Err((26, "Failed to open/read local data from file/application"));
    }
    Ok(Some(Payload { bytes, kind: None }))
}
