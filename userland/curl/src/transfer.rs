use super::*;
use bu_http::{
    cookies::{Dialect, Jar},
    date,
    url::Scheme,
    Paced, Response,
};
use std::{
    cell::Cell,
    fs::File,
    io::{BufRead, BufReader},
    net::{SocketAddr, TcpStream},
    os::unix::fs::DirBuilderExt,
    rc::Rc,
    time::{Duration, Instant, SystemTime},
};
pub(crate) const URL: Error = (3, "invalid URL");
const DEFAULT_REDIRECTS: usize = 50;
pub(crate) const TIME: Error = (28, "Operation timed out");
pub(crate) fn duration(opt: Option<&[u8]>) -> Result<Option<Duration>> {
    opt.map(|v| {
        std::str::from_utf8(v)
            .ok()
            .and_then(|s| s.parse().ok())
            .and_then(|s| Duration::try_from_secs_f64(s).ok())
            .ok_or(BAD)
    })
    .transpose()
    .map(|d| d.filter(|v| !v.is_zero()))
}
pub(crate) fn transport(e: io::Error) -> Error {
    match e.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => TIME,
        io::ErrorKind::UnexpectedEof => (18, "partial file"),
        _ if e
            .get_ref()
            .is_some_and(|e| e.is::<bu_http::UnknownCoding>()) =>
        {
            (61, "Unrecognized content encoding type")
        }
        _ => (56, "failure receiving data"),
    }
}
pub(crate) struct Connection {
    pub(crate) tcp: TcpStream,
    deadline: Rc<Cell<Option<Instant>>>,
}
impl Connection {
    fn remaining(&self) -> io::Result<Option<Duration>> {
        self.deadline
            .get()
            .map(|end| {
                end.checked_duration_since(Instant::now())
                    .filter(|v| !v.is_zero())
                    .ok_or_else(|| io::ErrorKind::TimedOut.into())
            })
            .transpose()
    }
    /// Another connection for the same transfer, as FTP needs for its data.
    pub(crate) fn beside(&self, peer: SocketAddr, timeout: Option<Duration>) -> Result<Self> {
        let left = self.remaining().map_err(transport)?;
        let time = left.into_iter().chain(timeout).min();
        let tcp = bu_inet::connect(peer, time).map_err(|e| match transport(e) {
            TIME => TIME,
            _ => (7, "Failed to connect"),
        })?;
        Ok(Self {
            tcp,
            deadline: self.deadline.clone(),
        })
    }
}
impl Read for Connection {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.tcp.set_read_timeout(self.remaining()?)?;
        self.tcp.read(b)
    }
}
impl Write for Connection {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let left = self.remaining()?;
        self.tcp.set_write_timeout(left)?;
        // The system's limit can start over each time the peer takes a little,
        // so write no more than a small piece between looks at the clock.
        let most = left.map_or(usize::MAX, |_| 16 * 1024);
        self.tcp.write(&b[..b.len().min(most)])
    }
    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}
/// The server refused the connection, which --retry-connrefused forgives.
const REFUSED: Error = (7, "Failed to connect: Connection refused");
pub(crate) fn connect(opts: &Options, url: &Url, deadline: Option<Instant>) -> Result<Connection> {
    let (host, port) = route::direct(opts, url)?;
    let dns = (6, "Could not resolve host");
    let tls = url.scheme == Scheme::Https;
    open(opts, (&host, port), dns, tls, deadline)
}
/// Connect to a server or a proxy. With `tls`, the time limit for connecting
/// stays until the handshake ends.
fn open(
    opts: &Options,
    (name, number): (&[u8], u16),
    dns: Error,
    tls: bool,
    deadline: Option<Instant>,
) -> Result<Connection> {
    let start = Instant::now();
    let mut addresses = Vec::new();
    for entry in opts.all("resolve") {
        let (host, rest) = split(entry, b':');
        let (port, ip) = split(rest, b':');
        if host.eq_ignore_ascii_case(name) && port == number.to_string().as_bytes() {
            let ip = bu_inet::parse_ip(ip).ok_or(BAD)?;
            addresses.push(SocketAddr::new(ip, number));
        }
    }
    if addresses.is_empty() {
        addresses = bu_inet::endpoints(name, number).map_err(|_| dns)?
    }
    addresses.retain(SocketAddr::is_ipv4);
    if addresses.is_empty() {
        return Err(dns);
    }
    let timeout = duration(opts.get("connect-timeout"))?.unwrap_or(Duration::from_secs(300));
    let end = start.checked_add(timeout).ok_or(BAD)?;
    let end = deadline.map_or(end, |total| total.min(end));
    let tcp = bu_inet::try_addresses(&addresses, |addr| {
        let time = end.saturating_duration_since(Instant::now());
        if time.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        bu_inet::connect(addr, Some(time))
    })
    .map_err(|e| match e.kind() {
        io::ErrorKind::ConnectionRefused => REFUSED,
        _ if transport(e) == TIME => TIME,
        _ => (7, "Failed to connect"),
    })?;
    Ok(Connection {
        tcp,
        deadline: Rc::new(Cell::new(if tls { Some(end) } else { deadline })),
    })
}

/// Ask a proxy for a connection to the server, and return its reply's header.
fn tunnel(
    opts: &Options,
    url: &Url,
    proxy: &route::Proxy,
    stream: &mut Connection,
) -> Result<Vec<u8>> {
    let place = [&url.host[..], format!(":{}", url.port).as_bytes()].concat();
    let mut ask = [b"CONNECT ", &place[..], b" HTTP/1.1\r\n"].concat();
    field(&mut ask, b"Host", &place)?;
    if let Some(login) = &proxy.login {
        field(&mut ask, b"Proxy-Authorization", login)?;
    }
    field(&mut ask, b"User-Agent", agent(opts))?;
    ask.extend(b"\r\n");
    stream.write_all(&ask).map_err(sending)?;
    // Read no further than the header, as the server's own bytes follow it.
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        if head.len() == 65536 || stream.read(&mut byte).map_err(transport)? == 0 {
            return Err((56, "Proxy CONNECT aborted"));
        }
        head.push(byte[0]);
    }
    let reply = Response::read_raw(&mut &head[..], true, &mut Vec::new()).map_err(transport)?;
    if !(200..300).contains(&reply.status) {
        let text = format!("CONNECT tunnel failed, response {}", reply.status);
        return Err(message(56, text));
    }
    Ok(head)
}
pub(crate) fn sending(e: io::Error) -> Error {
    if transport(e) == TIME {
        TIME
    } else {
        (55, "Failed sending data")
    }
}
fn agent<'a>(opts: &'a Options) -> &'a [u8] {
    opts.get("user-agent")
        .unwrap_or(concat!("curl/", env!("CARGO_PKG_VERSION")).as_bytes())
}

fn field(buf: &mut Vec<u8>, name: &[u8], value: &[u8]) -> Result<()> {
    if !bu_http::token(name) || value.iter().any(|b| b.is_ascii_control() && *b != 9) {
        return Err(BAD);
    }
    buf.extend(name);
    buf.extend(b": ");
    buf.extend(value);
    buf.extend(b"\r\n");
    Ok(())
}
/// One request of a transfer.
struct Ask<'a> {
    url: &'a Url,
    /// Whether this server gets the login, the cookies, and the Host that the
    /// options give: the first one does, and others with --location-trusted.
    trusted: bool,
    /// The proxy that gets the whole request, which it does for http.
    proxy: Option<&'a route::Proxy>,
    /// A proxy passes this on without reading it, as it does for https.
    tunneled: bool,
    verb: &'a [u8],
    body: Option<&'a Payload>,
    offset: u64,
    cookies: Option<Vec<u8>>,
    since: Option<Since>,
}
fn request(opts: &Options, ask: &Ask, auth: &mut Auth) -> Result<Vec<u8>> {
    let Ask {
        url, verb, body, ..
    } = *ask;
    if !bu_http::token(verb) {
        return Err(BAD);
    }
    let mut buf = [verb, b" "].concat();
    if ask.proxy.is_some() {
        buf.extend(b"http://");
        buf.extend(url.authority.strip_suffix(b":80").unwrap_or(&url.authority));
    }
    buf.extend([&url.target, &b" HTTP/1.1\r\n"[..]].concat());
    let mut custom = Vec::new();
    for opt in opts.0.options.iter().filter(|o| o.name == "header") {
        let raw = opt.value.unwrap().as_bytes();
        let headers = if let Some(path) = raw.strip_prefix(b"@") {
            read(path)?
        } else {
            if raw.contains(&10) || raw.contains(&13) {
                return Err(BAD);
            }
            raw.to_vec()
        };
        for row in headers.split(|b| *b == 10).filter(|s| !s.is_empty()) {
            let empty = !row.contains(&b':');
            let (key, value) = if empty {
                let Some(name) = row.strip_suffix(b";") else {
                    continue;
                };
                (name, b"".as_slice())
            } else {
                split(row, b':')
            };
            let name = key.to_ascii_lowercase();
            if !bu_http::token(&name)
                || matches!(&name[..], b"transfer-encoding" | b"content-length")
            {
                return Err(BAD);
            }
            if ask.tunneled && name == b"proxy-authorization" {
                // This is a secret of the proxy, and the server would get it.
                continue;
            }
            if !ask.trusted
                && matches!(
                    &name[..],
                    b"authorization" | b"proxy-authorization" | b"cookie" | b"host"
                )
            {
                continue;
            }
            if empty {
                buf.extend(key);
                buf.extend(b":\r\n");
            } else if !value.trim_ascii().is_empty() {
                let mut value = value.trim_ascii().to_vec();
                if let Some(kind) = body
                    .and_then(|b| b.kind.as_deref())
                    .filter(|k| name == b"content-type" && k.starts_with(b"multipart/"))
                {
                    // A form's own type needs the boundary to make sense.
                    value.extend([b";", split(kind, b';').1].concat());
                }
                field(&mut buf, key, &value)?
            }
            custom.push(name);
        }
    }
    let mut default = |name: &[u8], value: &[u8]| {
        if !custom.iter().any(|s| s.eq_ignore_ascii_case(name)) {
            field(&mut buf, name, value)?
        }
        Ok(())
    };
    default(b"Host", &url.authority)?;
    default(b"User-Agent", agent(opts))?;
    default(
        b"Accept",
        if opts.has("json") {
            b"application/json"
        } else {
            b"*/*"
        },
    )?;
    default(b"Connection", b"close")?;
    if opts.has("compressed") {
        default(b"Accept-Encoding", b"deflate, gzip")?
    }
    if let Some(login) = ask.proxy.and_then(|p| p.login.as_deref()) {
        default(b"Proxy-Authorization", login)?
    }
    if let Some(since) = ask.since {
        let name: &[u8] = if since.unmodified {
            b"If-Unmodified-Since"
        } else {
            b"If-Modified-Since"
        };
        default(name, date::format(since.at).as_bytes())?
    }
    if let Some(value) = opts.get("referer") {
        default(b"Referer", value)?
    }
    if ask.offset > 0 {
        default(b"Range", format!("bytes={}-", ask.offset).as_bytes())?
    } else if let Some(range) = opts.get("range") {
        default(b"Range", &[b"bytes=".as_slice(), range].concat())?
    }
    let mut cookies: Vec<&[u8]> = ask.cookies.as_deref().into_iter().collect();
    if ask.trusted {
        cookies.extend(opts.all("cookie").filter(|c| c.contains(&b'=')));
    }
    if !cookies.is_empty() {
        default(b"Cookie", &cookies.join(&b"; "[..]))?
    }
    let bytes = body.map(|b| &b.bytes[..]).unwrap_or_default();
    if let Some(token) = opts.get("oauth2-bearer") {
        if ask.trusted {
            default(b"Authorization", &[b"Bearer ", token].concat())?
        }
    } else if let Some(login) = auth.request_field(url, verb, bytes) {
        default(b"Authorization", &login)?
    }
    if let Some(body) = body {
        default(b"Content-Length", body.bytes.len().to_string().as_bytes())?;
        if let Some(kind) = &body.kind {
            default(b"Content-Type", kind)?;
        }
    }
    buf.extend(b"\r\n");
    Ok(buf)
}
fn send(
    mut stream: impl Read + Write + 'static,
    req: &[u8],
    body: Option<&Payload>,
    rate: Option<u64>,
    deadline: Option<Instant>,
) -> Result<BufReader<Box<dyn Read>>> {
    let bytes = body.map(|b| &b.bytes[..]).unwrap_or_default();
    stream
        .write_all(req)
        .and_then(|()| Paced::new(&mut stream, rate, deadline).write_all(bytes))
        .and_then(|()| stream.flush())
        .map_err(sending)?;
    Ok(BufReader::new(Box::new(stream)))
}
/// Standard output without a buffer, for -N.
struct Direct;
impl Write for Direct {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let mut out = io::stdout();
        let n = out.write(data)?;
        out.flush().map(|()| n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn output(opts: &Options, path: Option<&OsStr>) -> Result<Box<dyn Write>> {
    match path {
        Some(p) if p != "-" => Ok(Box::new(File::create(p).map_err(|_| WRITE)?)),
        _ if opts.has("no-buffer") => Ok(Box::new(Direct)),
        _ => Ok(Box::new(io::stdout())),
    }
}
const RANGE: Error = (33, "Cannot resume at the requested offset");

fn resume_offset(opts: &Options, path: Option<&OsStr>) -> Result<u64> {
    let Some(value) = opts.get("continue-at") else {
        return Ok(0);
    };
    if opts.has("range") {
        return Err(BAD);
    }
    if value != b"-" {
        return opts.number("continue-at").map(Option::unwrap_or_default);
    }
    let Some(path) = path else {
        return Ok(0);
    };
    match std::fs::metadata(path) {
        Ok(meta) => Ok(meta.len()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
        Err(_) => Err(WRITE),
    }
}

/// Where a transfer starts. Another try starts where the first one did, so take
/// back what a failed one added to the file.
fn resume(opts: &Options, path: Option<&OsStr>, resumed: &mut Option<(u64, u64)>) -> Result<u64> {
    let meta = path.and_then(|p| std::fs::metadata(p).ok());
    let length = meta.filter(|m| m.is_file()).map_or(0, |m| m.len());
    let Some((offset, first)) = *resumed else {
        let offset = resume_offset(opts, path)?;
        *resumed = Some((offset, length));
        return Ok(offset);
    };
    if let Some(path) = path.filter(|_| opts.has("continue-at") && length > first) {
        let file = File::options().write(true).open(path).map_err(|_| WRITE)?;
        file.set_len(first).map_err(|_| WRITE)?;
    }
    Ok(offset)
}

fn check_range(reply: &Response, offset: u64) -> Result<()> {
    let mut fields = reply.headers(b"Content-Range");
    let (unit, span) = split(fields.next().ok_or(RANGE)?, b' ');
    let (bounds, total) = split(span, b'/');
    let (start, end) = split(bounds, b'-');
    let number = |s: &[u8]| {
        std::str::from_utf8(s)
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or(RANGE)
    };
    if fields.next().is_some() || !unit.eq_ignore_ascii_case(b"bytes") {
        return Err(RANGE);
    }
    if reply.status == 416 && bounds == b"*" && total.iter().all(u8::is_ascii_digit) {
        return (number(total)? == offset).then_some(()).ok_or(RANGE);
    }
    let end = number(end)?;
    if reply.status != 206
        || number(start)? != offset
        || end < offset
        || (total != b"*" && end >= number(total)?)
        || reply.length().is_some_and(|len| len != end - offset + 1)
    {
        return Err(RANGE);
    }
    Ok(())
}

/// Make the directories that a file needs, for --create-dirs.
fn directories(opts: &Options, path: &OsStr) -> Result<()> {
    let parent = std::path::Path::new(path).parent();
    match parent.filter(|_| opts.has("create-dirs")) {
        Some(parent) => std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o750)
            .create(parent)
            .map_err(|_| WRITE),
        None => Ok(()),
    }
}

pub(crate) fn destination(
    opts: &Options,
    path: Option<&OsStr>,
    offset: u64,
) -> Result<Box<dyn Write>> {
    if let Some(p) = path {
        directories(opts, p)?;
        if opts.has("continue-at") {
            let file = File::options()
                .append(true)
                .create(offset == 0 || opts.get("continue-at") != Some(b"-"))
                .open(p)
                .map_err(|_| WRITE)?;
            let own = opts.get("continue-at") == Some(b"-");
            if own && file.metadata().map_err(|_| WRITE)?.len() != offset {
                return Err(RANGE);
            }
            return Ok(Box::new(file));
        }
    }
    output(opts, path)
}
#[derive(Default)]
pub(crate) struct Report {
    elapsed: Duration,
    pub(crate) remote: Option<std::net::IpAddr>,
    content_type: Vec<u8>,
    exitcode: u8,
    pub(crate) status: u16,
    pub(crate) size: u64,
    hops: usize,
    /// The scheme of %{url_effective}, with its "://".
    scheme: &'static [u8],
    /// The last URL, once there is something to report about it.
    url: Option<Url>,
    /// Seconds that the server asks for before another try.
    wait: Option<u64>,
    /// When the file last changed, in seconds since 1970.
    pub(crate) modified: Option<i64>,
}

fn report(mut format: &[u8], info: &Report) -> Result<()> {
    let Some(url) = &info.url else {
        return Ok(());
    };
    let mut out = Vec::new();
    while let Some((&ch, tail)) = format.split_first() {
        format = tail;
        match (ch, tail.split_first()) {
            (b'%', Some((b'{', s))) if s.contains(&b'}') => {
                let (key, rest) = split(s, b'}');
                format = rest;
                match key {
                    b"http_code" | b"response_code" => {
                        out.extend(format!("{:03}", info.status).bytes())
                    }
                    b"time_total" => {
                        out.extend(format!("{:.6}", info.elapsed.as_secs_f64()).bytes())
                    }
                    b"content_type" => out.extend(&info.content_type),
                    b"remote_ip" => {
                        if let Some(ip) = info.remote {
                            out.extend(ip.to_string().bytes())
                        }
                    }
                    b"exitcode" => out.extend(info.exitcode.to_string().bytes()),
                    b"size_download" => out.extend(info.size.to_string().bytes()),
                    b"num_redirects" => out.extend(info.hops.to_string().bytes()),
                    b"url_effective" => {
                        out.extend(match url.scheme {
                            Scheme::Https => b"https://".as_slice(),
                            Scheme::Http => b"http://",
                            Scheme::Ftp => info.scheme,
                        });
                        out.extend(&url.authority);
                        out.extend(&url.target)
                    }
                    _ => {
                        let _ = io::stderr().write_all(
                            &[b"curl: unknown --write-out variable: '", key, b"'\n"].concat(),
                        );
                    }
                }
            }
            (b'%', Some((b'%', s))) => {
                out.push(b'%');
                format = s
            }
            (b'\\', Some((&c, s))) => {
                format = s;
                out.push(match c {
                    b'n' => 10,
                    b'r' => 13,
                    b't' => 9,
                    _ => c,
                })
            }
            _ => out.push(ch),
        }
    }
    io::stdout().write_all(&out).map_err(|_| WRITE)
}
const TFTP: &[u8] = b"tftp://";
/// The URL and its scheme for %{url_effective}. A tftp:// URL is read as an
/// ftp:// one whose port defaults to 69.
fn target(raw: &[u8], braces: bool) -> Result<(&'static [u8], Url)> {
    let scheme = raw
        .windows(3)
        .position(|w| w == b"://")
        .map(|i| raw[..i].to_ascii_lowercase());
    if scheme.as_deref() == Some(b"tftp") {
        let mut url = Url::parse(&[b"ftp", &raw[4..]].concat()).map_err(|_| URL)?;
        let host_port = url
            .authority
            .rsplit(|b| *b == b']')
            .next()
            .unwrap_or_default();
        if !host_port.contains(&b':') {
            url.port = 69;
        }
        return Ok((TFTP, url));
    }
    let url = if braces {
        Url::parse_braces(raw)
    } else {
        Url::parse(raw)
    }
    .map_err(|_| URL)?;
    Ok((
        if url.scheme == Scheme::Ftp {
            b"ftp://"
        } else {
            b""
        },
        url,
    ))
}
/// The time of -z: fetch what changed after it or, with `unmodified`, before.
#[derive(Clone, Copy)]
struct Since {
    at: i64,
    unmodified: bool,
}
impl Since {
    /// A date in UTC, or else a file whose time counts.
    fn read(opts: &Options) -> Option<Self> {
        let text = opts.get("time-cond")?;
        let (text, unmodified) = match text.strip_prefix(b"-") {
            Some(text) => (text, true),
            None => (text, false),
        };
        let midnight = || date::parse(&[text, b" 00:00"].concat());
        let seconds = |time: SystemTime| {
            let after = time.duration_since(SystemTime::UNIX_EPOCH).ok()?;
            i64::try_from(after.as_secs()).ok()
        };
        let file = || {
            let meta = std::fs::metadata(OsStr::from_bytes(text)).ok()?;
            seconds(meta.modified().ok()?)
        };
        let at = date::parse(text).or_else(midnight).or_else(file);
        if at.is_none() {
            opts.warn("Illegal date format for -z, --time-cond (and not a filename). ");
            opts.warn("Disabling time condition. See curl_getdate(3) for valid date syntax.");
        }
        at.map(|at| Self { at, unmodified })
    }
    /// Whether the reply has nothing that the user wants. A server that
    /// checks If-Unmodified-Since itself answers 412.
    fn excludes(self, status: u16, modified: Option<i64>) -> bool {
        match status {
            304 => true,
            412 => self.unmodified,
            200 => modified.is_some_and(|m| (m > self.at) == self.unmodified),
            _ => false,
        }
    }
}
fn now() -> i64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// What the transfers of one command share.
pub(super) struct Session<'a> {
    opts: &'a Options<'a>,
    body: Option<Payload>,
    dump: Option<Box<dyn Write>>,
    jar: Option<Jar>,
    since: Option<Since>,
    rate: Option<u64>,
    /// The offset that -C gave the first try of a URL, and how long the file
    /// was then.
    resumed: Option<(u64, u64)>,
    /// The file that the last try of a URL wrote, which -J can replace.
    made: Option<OsString>,
}
impl<'a> Session<'a> {
    pub(super) fn new(opts: &'a Options<'a>, body: Option<Payload>) -> Result<Self> {
        // -b names a file unless it holds a cookie. A missing file is an
        // empty jar, as it is before the first run.
        let mut jar = None;
        for name in opts.all("cookie").filter(|c| !c.contains(&b'=')) {
            let text = super::read(name).unwrap_or_default();
            jar.get_or_insert_with(|| Jar::new(Dialect::Curl))
                .load(&text, now());
        }
        if opts.has("cookie-jar") {
            jar.get_or_insert_with(|| Jar::new(Dialect::Curl));
        }
        Ok(Self {
            opts,
            body,
            dump: None,
            jar,
            since: Since::read(opts),
            rate: opts.rate()?,
            resumed: None,
            made: None,
        })
    }

    /// Write the jar that -c names. The transfers are done, so a failure is
    /// only a warning.
    pub(super) fn save_cookies(&self) {
        let (Some(name), Some(jar)) = (self.opts.get("cookie-jar"), &self.jar) else {
            return;
        };
        let mut text = b"# Netscape HTTP Cookie File\n\
              # https://curl.se/docs/http-cookies.html\n\
              # This file was generated by libcurl! Edit at your own risk.\n\n"
            .to_vec();
        text.extend(jar.lines(true, now()));
        let done = if name == b"-" {
            io::stdout().write_all(&text)
        } else {
            std::fs::write(OsStr::from_bytes(name), text)
        };
        if done.is_err() {
            let name = String::from_utf8_lossy(name);
            self.opts.warn(&format!("failed to save cookies in {name}"));
        }
    }

    /// Fetch one URL, trying again as --retry allows.
    pub(super) fn fetch(&mut self, raw: &[u8], dest: Option<Option<&OsStr>>) -> Result<()> {
        let opts = self.opts;
        let mut tries = opts.number("retry")?.unwrap_or(0);
        let fixed = opts.number("retry-delay")?.filter(|n| *n > 0);
        let limit = opts.number("retry-max-time")?.filter(|n| *n > 0);
        let limit = limit.map(Duration::from_secs);
        let start = Instant::now();
        let mut pause = 1;
        let upload = ftp::upload(opts);
        self.resumed = None;
        self.made = None;
        loop {
            let mut info = Report::default();
            let begun = Instant::now();
            let result = self.transfer(raw, dest, &upload, &mut info);
            info.elapsed = begun.elapsed();
            let reason = Some(&result).filter(|_| tries > 0);
            if let Some(reason) = reason.and_then(|result| transient(opts, result, &info)) {
                let seconds = info.wait.or(fixed).unwrap_or(pause);
                let wait = Duration::from_secs(seconds);
                if limit.is_none_or(|limit| start.elapsed().saturating_add(wait) <= limit) {
                    if let Err(error) = result {
                        opts.complain(error);
                    }
                    let plural = if seconds == 1 { "" } else { "s" };
                    let left = if tries == 1 { "retry" } else { "retries" };
                    opts.warn(&format!(
                        "Problem {reason}. Will retry in {seconds} second{plural}. {tries} {left} left."
                    ));
                    std::thread::sleep(wait);
                    // Each pause is twice the last, up to ten minutes.
                    pause = (pause * 2).min(600);
                    tries -= 1;
                    continue;
                }
            }
            let Some(format) = opts.get("write-out") else {
                return result;
            };
            info.exitcode = result.as_ref().err().map_or(0, |e| e.0);
            return result.and(report(format, &info));
        }
    }
}

/// Why another try could go better, or None when it could not.
fn transient(opts: &Options, result: &Result<()>, info: &Report) -> Option<&'static str> {
    let ftp = info.url.as_ref().is_some_and(|u| u.scheme == Scheme::Ftp);
    match (result, info.status) {
        (Err(error), _) if *error == TIME => Some(": timeout"),
        (Err(error), _) if *error == REFUSED && opts.has("retry-connrefused") => {
            Some(": connection refused")
        }
        (_, 408 | 429 | 500 | 502 | 503 | 504 | 522 | 524) if !ftp => Some(": HTTP error"),
        (Err(_), 400..=499) if ftp => Some(": FTP error"),
        (Err(_), _) if opts.has("retry-all-errors") => Some("(retrying all errors)"),
        _ => None,
    }
}

impl Session<'_> {
    fn transfer(
        &mut self,
        raw: &[u8],
        dest: Option<Option<&OsStr>>,
        upload: &Result<Option<Payload>>,
        info: &mut Report,
    ) -> Result<()> {
        let opts = self.opts;
        let deadline = duration(opts.get("max-time"))?
            .map(|d| Instant::now().checked_add(d).ok_or(BAD))
            .transpose()?;
        let literal = opts.has("globoff");
        if !literal && raw.iter().any(|b| b"[]{}".contains(b)) {
            return Err((3, "URL globbing is unsupported"));
        }
        let (scheme, mut origin) = target(raw, literal)?;
        info.scheme = scheme;
        let mut body = self.body.as_ref();
        if opts.has("get") && !opts.has("form") && !opts.has("form-string") {
            if let Some(data) = body.take() {
                let mut query = bu_http::url::encode(&data.bytes);
                lower_escapes(&mut query);
                origin.target.push(if origin.target.contains(&b'?') {
                    b'&'
                } else {
                    b'?'
                });
                origin.target.extend(query);
            }
        }
        // -T to a URL that ends in a slash names the remote file after the local one.
        if let Some(name) = opts.get("upload-file").filter(|n| *n != b"-") {
            let end = origin.path().len();
            if origin.path().ends_with(b"/") {
                let base = name.rsplit(|b| *b == b'/').next().unwrap_or(name);
                let query = origin.target.split_off(end);
                origin.target.extend(bu_http::url::encode(base));
                origin.target.extend(query);
            }
        }
        let own_name = matches!(dest, Some(None));
        let path = match dest {
            // The last name of an ftp:// or tftp:// path names the output,
            // including a directory's, and the reference's default otherwise.
            Some(None) if origin.scheme == Scheme::Ftp => {
                let mut trimmed = origin.path();
                while let Some(rest) = trimmed.strip_suffix(b"/") {
                    trimmed = rest
                }
                let file = trimmed.rsplit(|b| *b == b'/').next().unwrap();
                Some(OsStr::from_bytes(if matches!(file, b"" | b"." | b"..") {
                    b"curl_response"
                } else {
                    file
                }))
            }
            Some(None) => {
                let raw_path = split(split(raw, b'#').0, b'?').0;
                let file = raw_path.rsplit(|b| *b == b'/').next().unwrap();
                if origin.path().ends_with(b"/") || matches!(file, b"" | b"." | b"..") {
                    return Err((23, "Remote file name has no length"));
                }
                Some(OsStr::from_bytes(file))
            }
            _ => dest.flatten(),
        };
        let within = |name: &OsStr| match opts.get("output-dir") {
            Some(dir) => PathBuf::from(OsStr::from_bytes(dir)).join(name).into(),
            None => name.to_owned(),
        };
        let path: Option<OsString> = path.filter(|p| *p != "-").map(within);
        let offset = resume(opts, path.as_deref(), &mut self.resumed)?;
        if self.dump.is_none() {
            if let Some(p) = opts.get("dump-header") {
                self.dump = Some(output(opts, Some(OsStr::from_bytes(p)))?);
            }
        }
        let mut put = matches!(upload, Ok(Some(_)));
        if let Ok(Some(upload)) = upload {
            body = Some(upload);
        }
        info.url = Some(origin.clone());
        let uploaded = upload.as_ref().map_err(|e| *e)?.as_ref();
        let first = match (scheme, origin.scheme) {
            (TFTP, _) => "tftp",
            (_, Scheme::Ftp) => "ftp",
            (_, Scheme::Http) => "http",
            (_, Scheme::Https) => "https",
        };
        route::permitted(opts, first, false)?;
        if origin.scheme == Scheme::Ftp {
            route::proxy(opts, &origin)?;
            let job = ftp::Job {
                url: &origin,
                path: path.as_deref(),
                offset,
                upload: uploaded.map(|u| &u.bytes[..]),
                rate: self.rate,
                deadline,
            };
            if scheme == TFTP {
                ftp::tftp(opts, &job, info)?;
            } else {
                ftp::ftp(opts, &job, &mut self.dump, info)?;
            }
            return keep_time(opts, path.as_deref(), info);
        }
        let mut url = origin.clone();
        let mut trusted = true;
        let head = opts.has("head");
        let include = head || opts.has("include");
        let mut pending = Vec::new();
        let limit = match opts.get("max-redirs") {
            None => DEFAULT_REDIRECTS,
            Some(b"-1") => usize::MAX,
            Some(n) => std::str::from_utf8(n)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or(BAD)?,
        };
        let login = opts.login(&origin)?;
        let mut auth = opts.auth(&origin, login.clone())?;
        let mut answered = false;
        loop {
            if url.scheme == Scheme::Ftp {
                return Err((1, "unsupported protocol"));
            }
            info.url = Some(url.clone());
            let verb = opts.get("request").unwrap_or(if head {
                b"HEAD"
            } else if put {
                b"PUT"
            } else if body.is_some() {
                b"POST"
            } else {
                b"GET"
            });
            let tls = url.scheme == Scheme::Https;
            let proxy = route::proxy(opts, &url)?;
            let ask = Ask {
                url: &url,
                trusted,
                proxy: proxy.as_ref().filter(|_| !tls),
                tunneled: tls && proxy.is_some(),
                verb,
                body,
                offset,
                cookies: self.jar.as_ref().and_then(|jar| jar.field(&url, now())),
                since: self.since,
            };
            let req = request(opts, &ask, &mut auth)?;
            let mut headers = Vec::new();
            let tcp = match &proxy {
                Some(proxy) => {
                    let dns = || {
                        let name = String::from_utf8_lossy(&proxy.host);
                        message(5, format!("Could not resolve proxy: {name}"))
                    };
                    let place = (&proxy.host[..], proxy.port);
                    let mut tcp = open(opts, place, dns(), tls, deadline)?;
                    if tls {
                        headers = tunnel(opts, &url, proxy, &mut tcp)?;
                    }
                    tcp
                }
                None => connect(opts, &url, deadline)?,
            };
            info.remote = tcp.tcp.peer_addr().ok().map(|a| a.ip());
            if opts.has("verbose") {
                let _ =
                    io::stderr().write_all(&[b"> ".as_slice(), split(&req, 10).0, b"\n"].concat());
            }
            let mut input = if tls {
                // TLS takes ownership of the stream. Release the connect deadline after negotiation.
                let limit = tcp.deadline.clone();
                let tls = secure(opts, tcp, &url.host)?;
                limit.set(deadline);
                send(tls, &req, body, self.rate, deadline)?
            } else {
                send(tcp, &req, body, self.rate, deadline)?
            };
            if input.fill_buf().map_err(transport)?.is_empty() {
                return Err((52, "Empty reply from server"));
            }
            let reply = Response::read_raw(&mut input, head, &mut headers).map_err(transport)?;
            let status = reply.status;
            info.status = status;
            info.content_type = reply.header(b"content-type").unwrap_or_default().to_vec();
            info.modified = reply.header(b"last-modified").and_then(date::parse);
            info.wait = reply.header(b"retry-after").and_then(retry_after);
            if let Some(jar) = &mut self.jar {
                jar.store(&url, &reply, now());
            }
            if opts.has("verbose") {
                eprintln!("< HTTP {status}")
            }
            if let Some(file) = &mut self.dump {
                file.write_all(&headers).map_err(|_| WRITE)?
            }
            if status == 401
                && !answered
                && !opts.has("oauth2-bearer")
                && (opts.has("digest") || opts.has("anyauth"))
                && auth.challenge(&url, &reply, 0, opts.has("anyauth")).is_ok()
            {
                answered = true;
                continue;
            }
            let follow = opts.has("location") || opts.has("location-trusted");
            if follow && matches!(status, 301 | 302 | 303 | 307 | 308) {
                if let Some(location) = reply.header(b"location") {
                    if include && path.is_none() {
                        io::stdout().write_all(&headers).map_err(|_| WRITE)?;
                    }
                    if info.hops == limit {
                        return Err(message(47, format!("Maximum ({limit}) redirects followed")));
                    }
                    let next = url.resolve(location).map_err(|_| URL)?;
                    let name = match next.scheme {
                        Scheme::Http => "http",
                        Scheme::Https => "https",
                        Scheme::Ftp => "ftp",
                    };
                    route::permitted(opts, name, true)?;
                    if opts.has("location-trusted") && !url.allows(&next, false) {
                        auth = opts.auth(&next, login.clone())?;
                    }
                    url = next;
                    trusted = opts.has("location-trusted") || origin.allows(&url, false);
                    if include && path.is_some() {
                        // Keep -i and -I out of the destination until success.
                        // Even with unlimited hops, retain at most the default
                        // chain's worth of full-size bu-http header blocks.
                        if pending.len() + headers.len() > DEFAULT_REDIRECTS * 65536 {
                            return Err((56, "redirect headers too large"));
                        }
                        pending.extend_from_slice(&headers);
                    }
                    // A POST turns into a GET, and an upload does after a 303.
                    if status == 303 || matches!(status, 301 | 302) && !put {
                        body = None;
                        put = false;
                    }
                    info.hops += 1;
                    answered = false;
                    continue;
                }
            }

            let http_error = || {
                let text = format!("The requested URL returned error: {status}");
                Err(message(22, text))
            };
            if offset > 0 && status == 416 && check_range(&reply, offset).is_ok() {
                // The requested range starts at EOF. Discard any error body.
                return (resume_offset(opts, path.as_deref())? == offset)
                    .then_some(())
                    .ok_or(RANGE);
            }
            if status >= 400 && opts.has("fail") {
                return http_error();
            }
            let unwanted = self
                .since
                .is_some_and(|since| since.excludes(status, info.modified));
            if unwanted && !include {
                // Leave the file that this one would have replaced.
                return if status >= 400 && opts.has("fail-with-body") {
                    http_error()
                } else {
                    Ok(())
                };
            }
            if offset > 0 {
                check_range(&reply, offset)?;
            }
            // -J takes the name the server gives, but replaces no file for it.
            let given = reply
                .disposition()
                .filter(|_| own_name && opts.has("remote-header-name"));
            let path = match &given {
                Some(name) => Some(within(OsStr::from_bytes(name))),
                None => path,
            };
            let mut sink = if given.is_some() && (path.is_none() || self.made != path) {
                fresh(opts, path.as_deref())?
            } else {
                destination(opts, path.as_deref(), offset)?
            };
            self.made.clone_from(&path);
            if include {
                sink.write_all(&pending).map_err(|_| WRITE)?;
                sink.write_all(&headers).map_err(|_| WRITE)?;
            }
            if !head && !unwanted {
                let mut sink = Paced::new(&mut sink, self.rate, deadline);
                let copied = if opts.has("compressed") {
                    reply.copy_decoded(&mut input, &mut sink)
                } else {
                    reply.copy_body(&mut input, &mut sink)
                };
                info.size = copied.map_err(transport)?;
            }
            sink.flush().map_err(|_| WRITE)?;
            drop(sink);
            keep_time(opts, path.as_deref(), info)?;
            return if status >= 400 && opts.has("fail-with-body") {
                http_error()
            } else {
                Ok(())
            };
        }
    }
}

/// A file that must not exist yet.
fn fresh(opts: &Options, path: Option<&OsStr>) -> Result<Box<dyn Write>> {
    let path = path.ok_or(WRITE)?;
    directories(opts, path)?;
    let file = File::options().write(true).create_new(true).open(path);
    Ok(Box::new(file.map_err(|_| WRITE)?))
}

/// Give a saved file the time that the server gave, for -R.
fn keep_time(opts: &Options, path: Option<&OsStr>, info: &Report) -> Result<()> {
    let time = info
        .modified
        .filter(|_| opts.has("remote-time"))
        .and_then(|at| u64::try_from(at).ok())
        .and_then(|at| SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(at)));
    if let (Some(path), Some(time)) = (path, time) {
        let kept = File::options().append(true).open(path);
        if kept.and_then(|file| file.set_modified(time)).is_err() {
            opts.warn("Failed to set the filetime on the output");
        }
    }
    Ok(())
}

/// Seconds, or a date (RFC 9110 section 10.2.3).
fn retry_after(value: &[u8]) -> Option<u64> {
    let seconds = std::str::from_utf8(value).ok().and_then(|n| n.parse().ok());
    let until = || u64::try_from(date::parse(value)? - now()).ok();
    seconds.or_else(until).filter(|n| *n > 0)
}

/// The reference writes the escapes of a -G query in small letters.
fn lower_escapes(query: &mut [u8]) {
    for i in 0..query.len().saturating_sub(2) {
        if query[i] == b'%' && query[i + 1..i + 3].iter().all(u8::is_ascii_hexdigit) {
            query[i + 1..i + 3].make_ascii_lowercase();
        }
    }
}

/// TLS over a connection, trusting the system's authorities, those of
/// --cacert, or with -k anyone.
fn secure(opts: &Options, tcp: Connection, host: &[u8]) -> Result<bu_tls::Client<Connection>> {
    let checked = !opts.has("insecure");
    let tls = match opts.get("cacert").filter(|_| checked) {
        Some(name) => {
            let roots = std::fs::read(OsStr::from_bytes(name))
                .ok()
                .and_then(|text| bu_tls::Authorities::read(&text))
                .ok_or_else(|| {
                    let name = String::from_utf8_lossy(name);
                    message(77, format!("error setting certificate file: {name}"))
                })?;
            bu_tls::Client::connect_trusting(tcp, host, &roots)
        }
        None => bu_tls::Client::connect(tcp, host, checked),
    };
    tls.map_err(|e| {
        if transport(e) == TIME {
            TIME
        } else {
            (60, "TLS handshake or certificate verification failed")
        }
    })
}

#[test]
fn a_tunnel_keeps_the_secret_of_the_proxy() {
    let args = [
        "-q",
        "-H",
        "Proxy-Authorization: Basic eDp5",
        "-H",
        "X-Plain: yes",
    ];
    let args = args.map(OsString::from);
    let Ok(opts) = parse(&args) else {
        panic!("bad options")
    };
    let url = Url::parse(b"https://example.test/").unwrap();
    for (tunneled, sent) in [(false, true), (true, false)] {
        let ask = Ask {
            url: &url,
            trusted: true,
            proxy: None,
            tunneled,
            verb: b"GET",
            body: None,
            offset: 0,
            cookies: None,
            since: None,
        };
        let text = request(&opts, &ask, &mut Auth::new(url.clone(), None)).unwrap();
        let text = String::from_utf8(text).unwrap();
        assert_eq!(text.contains("Proxy-Authorization"), sent);
        assert!(text.contains("X-Plain: yes"));
    }
}
