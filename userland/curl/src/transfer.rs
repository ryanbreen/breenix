use super::*;
use bu_http::{url::Scheme, Response};
use std::{
    cell::Cell,
    fs::File,
    io::BufReader,
    net::{SocketAddr, TcpStream},
    os::unix::fs::DirBuilderExt,
    rc::Rc,
    time::{Duration, Instant},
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
}
impl Read for Connection {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.tcp.set_read_timeout(self.remaining()?)?;
        self.tcp.read(b)
    }
}
impl Write for Connection {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.tcp.set_write_timeout(self.remaining()?)?;
        self.tcp.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.tcp.flush()
    }
}
pub(crate) fn connect(opts: &Options, url: &Url, deadline: Option<Instant>) -> Result<Connection> {
    let start = Instant::now();
    let mut addresses = Vec::new();
    for entry in opts.0.options.iter().filter(|o| o.name == "resolve") {
        let (host, rest) = split(entry.value.unwrap().as_bytes(), b':');
        let (port, ip) = split(rest, b':');
        if host.eq_ignore_ascii_case(&url.host) && port == url.port.to_string().as_bytes() {
            let ip = bu_inet::parse_ip(ip).ok_or(BAD)?;
            addresses.push(SocketAddr::new(ip, url.port));
        }
    }
    let dns = (6, "Could not resolve host");
    if addresses.is_empty() {
        addresses = bu_inet::endpoints(&url.host, url.port).map_err(|_| dns)?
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
    .map_err(|e| {
        if transport(e) == TIME {
            TIME
        } else {
            (7, "Failed to connect")
        }
    })?;
    Ok(Connection {
        tcp,
        deadline: Rc::new(Cell::new(if url.scheme == Scheme::Https {
            Some(end)
        } else {
            deadline
        })),
    })
}

fn field(buf: &mut Vec<u8>, name: &[u8], value: &[u8]) -> Result<()> {
    if !token_name(name) || value.iter().any(|b| b.is_ascii_control() && *b != 9) {
        return Err(BAD);
    }
    buf.extend(name);
    buf.extend(b": ");
    buf.extend(value);
    buf.extend(b"\r\n");
    Ok(())
}
fn token_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_|~\x60".contains(b))
}
fn request(
    opts: &Options,
    origin: &Url,
    url: &Url,
    verb: &[u8],
    body: Option<&[u8]>,
    auth: &mut Auth,
    offset: u64,
) -> Result<Vec<u8>> {
    if !token_name(verb) {
        return Err(BAD);
    }
    let mut buf = [verb, b" ", &url.target, b" HTTP/1.1\r\n"].concat();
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
            if !token_name(&name) || matches!(&name[..], b"transfer-encoding" | b"content-length") {
                return Err(BAD);
            }
            if !origin.allows(url, false)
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
                field(&mut buf, key, value.trim_ascii())?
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
    default(
        b"User-Agent",
        opts.get("user-agent")
            .unwrap_or(concat!("curl/", env!("CARGO_PKG_VERSION")).as_bytes()),
    )?;
    default(
        b"Accept",
        if opts.has("json") {
            b"application/json"
        } else {
            b"*/*"
        },
    )?;
    default(b"Connection", b"close")?;
    if let Some(value) = opts.get("referer") {
        default(b"Referer", value)?
    }
    if offset > 0 {
        default(b"Range", format!("bytes={offset}-").as_bytes())?
    } else if let Some(range) = opts.get("range") {
        default(b"Range", &[b"bytes=".as_slice(), range].concat())?
    }
    if let Some(value) = opts.get("cookie").filter(|_| origin.allows(url, false)) {
        if !value.contains(&b'=') {
            return Err((2, "expected cookie name=value"));
        }
        default(b"Cookie", value)?
    }
    if let Some(login) = auth.request_field(url, verb, body.unwrap_or_default()) {
        default(b"Authorization", &login)?
    }
    if let Some(bytes) = body {
        default(b"Content-Length", bytes.len().to_string().as_bytes())?;
    }
    // An upload (-T) is sent as it is, without a form type.
    if body.is_some() && !opts.has("upload-file") {
        default(
            b"Content-Type",
            if opts.has("json") {
                b"application/json"
            } else {
                b"application/x-www-form-urlencoded"
            },
        )?;
    }
    buf.extend(b"\r\n");
    Ok(buf)
}
fn send(
    mut stream: impl Read + Write + 'static,
    req: &[u8],
    body: Option<&[u8]>,
) -> Result<BufReader<Box<dyn Read>>> {
    stream
        .write_all(req)
        .and_then(|()| stream.write_all(body.unwrap_or_default()))
        .and_then(|()| stream.flush())
        .map_err(|e| {
            if transport(e) == TIME {
                TIME
            } else {
                (55, "Failed sending data")
            }
        })?;
    Ok(BufReader::new(Box::new(stream)))
}
fn output(path: Option<&OsStr>) -> Result<Box<dyn Write>> {
    match path {
        Some(p) if p != "-" => Ok(Box::new(File::create(p).map_err(|_| WRITE)?)),
        _ => Ok(Box::new(io::stdout())),
    }
}
const RANGE: Error = (33, "Cannot resume at the requested offset");

fn resume_offset(opts: &Options, path: Option<&OsStr>) -> Result<u64> {
    let Some(value) = opts.get("continue-at") else {
        return Ok(0);
    };
    if value != b"-" || opts.has("range") {
        return Err(BAD);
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

pub(crate) fn destination(
    opts: &Options,
    path: Option<&OsStr>,
    offset: u64,
) -> Result<Box<dyn Write>> {
    if let Some(p) = path {
        if opts.has("create-dirs") {
            if let Some(parent) = std::path::Path::new(p).parent() {
                std::fs::DirBuilder::new()
                    .recursive(true)
                    .mode(0o750)
                    .create(parent)
                    .map_err(|_| WRITE)?;
            }
        }
        if opts.has("continue-at") {
            let file = File::options()
                .append(true)
                .create(offset == 0)
                .open(p)
                .map_err(|_| WRITE)?;
            if file.metadata().map_err(|_| WRITE)?.len() != offset {
                return Err(RANGE);
            }
            return Ok(Box::new(file));
        }
    }
    output(path)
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
}

fn report(mut format: &[u8], url: &Url, info: &Report) -> Result<()> {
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
fn target(raw: &[u8]) -> Result<(&'static [u8], Url)> {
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
    let url = Url::parse(raw).map_err(|_| URL)?;
    Ok((
        if url.scheme == Scheme::Ftp {
            b"ftp://"
        } else {
            b""
        },
        url,
    ))
}
/// Error 22 names the HTTP status that ended the transfer.
const HTTP_ERROR: &str = "The requested URL returned error: ";
/// Fetch one URL. The message of an error is ready to print.
pub(super) fn fetch(
    opts: &Options,
    raw: &[u8],
    dest: Option<Option<&OsStr>>,
    body: Option<&[u8]>,
    dump: &mut Option<Box<dyn Write>>,
) -> std::result::Result<(), (u8, String)> {
    let mut status = 0;
    transfer(opts, raw, dest, body, dump, &mut status).map_err(|(code, msg)| {
        if msg == HTTP_ERROR {
            (code, format!("{msg}{status}"))
        } else {
            (code, msg.to_string())
        }
    })
}
fn transfer(
    opts: &Options,
    raw: &[u8],
    dest: Option<Option<&OsStr>>,
    mut body: Option<&[u8]>,
    dump: &mut Option<Box<dyn Write>>,
    last_status: &mut u16,
) -> Result<()> {
    let start = Instant::now();
    let deadline = duration(opts.get("max-time"))?
        .map(|d| Instant::now().checked_add(d).ok_or(BAD))
        .transpose()?;
    if raw.iter().any(|b| b"[]{}".contains(b)) {
        return Err((3, "URL globbing is unsupported"));
    }
    let (scheme, mut origin) = target(raw)?;
    if opts.has("get") {
        if let Some(bytes) = body.take() {
            origin.target.push(if origin.target.contains(&b'?') {
                b'&'
            } else {
                b'?'
            });
            origin.target.extend(bu_http::url::encode(bytes));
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
    let path = path.filter(|p| *p != "-");
    let offset = resume_offset(opts, path)?;
    if dump.is_none() {
        if let Some(p) = opts.get("dump-header") {
            *dump = Some(output(Some(OsStr::from_bytes(p)))?);
        }
    }
    let upload = ftp::upload(opts);
    let mut body = match &upload {
        Ok(Some(bytes)) => Some(bytes.as_slice()),
        _ => body,
    };
    let mut url = origin.clone();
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
    let mut info = Report {
        scheme,
        ..Report::default()
    };
    let result = (|| {
        let uploaded = upload.as_ref().map_err(|e| *e)?.as_deref();
        if origin.scheme == Scheme::Ftp {
            let job = ftp::Job {
                url: &origin,
                path,
                offset,
                upload: uploaded,
                deadline,
            };
            return if scheme == TFTP {
                ftp::tftp(opts, &job, &mut info)
            } else {
                ftp::ftp(opts, &job, dump, &mut info)
            };
        }
        let mut auth = opts.auth(&origin)?;
        let mut answered = false;
        loop {
            if url.scheme == Scheme::Ftp {
                return Err((1, "unsupported protocol"));
            }
            let verb = opts.get("request").unwrap_or(if head {
                b"HEAD"
            } else if uploaded.is_some() {
                b"PUT"
            } else if body.is_some() {
                b"POST"
            } else {
                b"GET"
            });
            let req = request(opts, &origin, &url, verb, body, &mut auth, offset)?;
            let tcp = connect(opts, &url, deadline)?;
            info.remote = tcp.tcp.peer_addr().ok().map(|a| a.ip());
            if opts.has("verbose") {
                let _ =
                    io::stderr().write_all(&[b"> ".as_slice(), split(&req, 10).0, b"\n"].concat());
            }
            let mut input = if url.scheme == Scheme::Https {
                // TLS takes ownership of the stream. Release the connect deadline after negotiation.
                let limit = tcp.deadline.clone();
                let tls = bu_tls::Client::connect(tcp, &url.host, !opts.has("insecure")).map_err(
                    |e| {
                        if transport(e) == TIME {
                            TIME
                        } else {
                            (60, "TLS handshake or certificate verification failed")
                        }
                    },
                )?;
                limit.set(deadline);
                send(tls, &req, body)?
            } else {
                send(tcp, &req, body)?
            };
            let mut headers = Vec::new();
            let reply = Response::read_raw(&mut input, head, &mut headers).map_err(transport)?;
            let status = reply.status;
            info.status = status;
            info.content_type = reply.header(b"content-type").unwrap_or_default().to_vec();
            if opts.has("verbose") {
                eprintln!("< HTTP {status}")
            }
            if let Some(file) = dump {
                file.write_all(&headers).map_err(|_| WRITE)?
            }
            if status == 401
                && !answered
                && (opts.has("digest") || opts.has("anyauth"))
                && auth.challenge(&url, &reply, 0, opts.has("anyauth")).is_ok()
            {
                answered = true;
                continue;
            }
            if opts.has("location") && matches!(status, 301 | 302 | 303 | 307 | 308) {
                if let Some(location) = reply.header(b"location") {
                    if include && path.is_none() {
                        io::stdout().write_all(&headers).map_err(|_| WRITE)?;
                    }
                    if info.hops == limit {
                        return Err((47, "too many redirects"));
                    }
                    url = url.resolve(location).map_err(|_| URL)?;
                    if include && path.is_some() {
                        // Keep -i and -I out of the destination until success.
                        // Even with unlimited hops, retain at most the default
                        // chain's worth of full-size bu-http header blocks.
                        if pending.len() + headers.len() > DEFAULT_REDIRECTS * 65536 {
                            return Err((56, "redirect headers too large"));
                        }
                        pending.extend_from_slice(&headers);
                    }
                    if matches!(status, 301..=303) {
                        body = None
                    }
                    info.hops += 1;
                    answered = false;
                    continue;
                }
            }

            let http_error = (22, HTTP_ERROR);
            if offset > 0 && status == 416 && check_range(&reply, offset).is_ok() {
                // The requested range starts at EOF. Discard any error body.
                return (resume_offset(opts, path)? == offset)
                    .then_some(())
                    .ok_or(RANGE);
            }
            if status >= 400 && opts.has("fail") {
                return Err(http_error);
            }
            if offset > 0 {
                check_range(&reply, offset)?;
            }
            let mut sink = destination(opts, path, offset)?;
            if include {
                sink.write_all(&pending).map_err(|_| WRITE)?;
                sink.write_all(&headers).map_err(|_| WRITE)?;
            }
            if !head {
                info.size = reply.copy_body(&mut input, &mut sink).map_err(transport)?;
            }
            sink.flush().map_err(|_| WRITE)?;
            return if status >= 400 && opts.has("fail-with-body") {
                Err(http_error)
            } else {
                Ok(())
            };
        }
    })();
    *last_status = info.status;
    if let Some(format) = opts.get("write-out") {
        info.elapsed = start.elapsed();
        info.exitcode = result.as_ref().err().map_or(0, |e| e.0);
        let written = report(format, &url, &info);
        result.and(written)
    } else {
        result
    }
}
