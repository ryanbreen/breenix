//! A fixture directory and the servers that answer from it.
//!
//! `DIR/fixture.tsv` has one service row per line, with tab-separated fields.
//! Lines that are empty or start with `#` are ignored. Every named file is
//! relative to DIR, and the whole fixture is read into memory before any
//! socket is bound, so the servers never read the file system afterwards.
//!
//! | Row | Answer |
//! |---|---|
//! | `http PORT METHOD TARGET STATUS TYPE FILE [HEADER]` | FILE as the body; `-` is empty, a TYPE of `-` sends no Content-Type |
//! | `ftp PORT DIR` | the tree under DIR, read-only, with uploads kept for the server's lifetime; passive data on PORT+1 |
//! | `tftp PORT DIR` | the files under DIR over UDP, with uploads kept as for ftp |
//! | `telnet PORT FILE` | FILE, then the server closes |
//! | `dns PORT NAME TYPE TTL VALUE` | one record over UDP: A, AAAA, NS, CNAME, PTR, MX (`PREF HOST`), or TXT |
//! | `whois PORT QUERY FILE` | FILE for the query line QUERY |
//! | `nc PORT FILE` | FILE, once the client has closed its sending side |
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Read, Write},
    net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::{Component, Path},
    sync::Arc,
    thread,
    time::Duration,
};

/// How long a server waits for a client that has gone quiet.
pub(crate) const IDLE: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HttpRow {
    pub method: Vec<u8>,
    pub target: Vec<u8>,
    pub status: u16,
    pub kind: Option<Vec<u8>>,
    pub body: Vec<u8>,
    pub header: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DnsRow {
    pub name: Vec<u8>,
    pub kind: u16,
    pub ttl: u32,
    pub data: Vec<u8>,
}

/// A read-only tree with an upload overlay shared by every session.
#[derive(Clone, Debug, Default)]
pub(crate) struct Tree {
    pub files: BTreeMap<String, Vec<u8>>,
    pub dirs: BTreeSet<String>,
}

#[derive(Debug)]
pub(crate) enum Service {
    Http(Vec<HttpRow>),
    Ftp(Tree),
    Tftp(Tree),
    Telnet(Vec<u8>),
    Dns(Vec<DnsRow>),
    Whois(Vec<(Vec<u8>, Vec<u8>)>),
    Nc(Vec<u8>),
}

impl Service {
    fn name(&self) -> &'static str {
        match self {
            Self::Http(_) => "http",
            Self::Ftp(_) => "ftp",
            Self::Tftp(_) => "tftp",
            Self::Telnet(_) => "telnet",
            Self::Dns(_) => "dns",
            Self::Whois(_) => "whois",
            Self::Nc(_) => "nc",
        }
    }
    fn udp(&self) -> bool {
        matches!(self, Self::Tftp(_) | Self::Dns(_))
    }
}

/// The parsed fixture: one service per port.
#[derive(Debug, Default)]
pub struct Fixture {
    services: BTreeMap<u16, Service>,
}

fn fail(line: usize, message: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("fixture.tsv:{line}: {message}"),
    )
}

/// A fixture path: relative, without `..`, inside the fixture directory.
fn inside(dir: &Path, name: &str, line: usize) -> io::Result<std::path::PathBuf> {
    let relative = Path::new(name);
    if name.is_empty()
        || !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
    {
        return Err(fail(line, format!("{name}: not a path inside the fixture")));
    }
    Ok(dir.join(relative))
}

fn content(dir: &Path, name: &str, line: usize) -> io::Result<Vec<u8>> {
    if name == "-" {
        return Ok(Vec::new());
    }
    fs::read(inside(dir, name, line)?).map_err(|e| fail(line, format!("{name}: {e}")))
}

fn tree(dir: &Path, name: &str, line: usize) -> io::Result<Tree> {
    let root = inside(dir, name, line)?;
    let mut tree = Tree::default();
    let mut pending = vec![(root, String::new())];
    while let Some((path, prefix)) = pending.pop() {
        let entries = fs::read_dir(&path).map_err(|e| fail(line, format!("{name}: {e}")))?;
        for entry in entries {
            let entry = entry?;
            let file = entry
                .file_name()
                .into_string()
                .map_err(|_| fail(line, "tree names must be UTF-8"))?;
            let key = if prefix.is_empty() {
                file
            } else {
                format!("{prefix}/{file}")
            };
            let kind = entry.file_type()?;
            if kind.is_dir() {
                tree.dirs.insert(key.clone());
                pending.push((entry.path(), key));
            } else if kind.is_file() {
                tree.files.insert(key, fs::read(entry.path())?);
            } else {
                return Err(fail(line, format!("{key}: only files and directories")));
            }
        }
    }
    Ok(tree)
}

fn number<T: std::str::FromStr>(field: &str, what: &str, line: usize) -> io::Result<T> {
    field
        .parse()
        .map_err(|_| fail(line, format!("invalid {what} {field}")))
}

/// RFC 1035 section 3.1: a name as labels, each at most 63 bytes.
pub(crate) fn encode_name(name: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let name = name.strip_suffix(b".").unwrap_or(name);
    if !name.is_empty() {
        for label in name.split(|&b| b == b'.') {
            if label.is_empty() || label.len() > 63 {
                return None;
            }
            out.push(label.len() as u8);
            out.extend_from_slice(label);
        }
    }
    out.push(0);
    (out.len() <= 255).then_some(out)
}

fn dns_row(fields: &[&str], line: usize) -> io::Result<DnsRow> {
    let [name, kind, ttl, value] = fields else {
        return Err(fail(line, "dns rows are: dns PORT NAME TYPE TTL VALUE"));
    };
    let ttl = number(ttl, "TTL", line)?;
    let host = |value: &str| encode_name(value.as_bytes()).ok_or_else(|| fail(line, "invalid name"));
    let (kind, data) = match *kind {
        "A" => {
            let ip: std::net::Ipv4Addr = number(value, "IPv4 address", line)?;
            (1, ip.octets().to_vec())
        }
        "AAAA" => {
            let ip: std::net::Ipv6Addr = number(value, "IPv6 address", line)?;
            (28, ip.octets().to_vec())
        }
        "NS" => (2, host(value)?),
        "CNAME" => (5, host(value)?),
        "PTR" => (12, host(value)?),
        "MX" => {
            let (pref, exchange) = value
                .split_once(' ')
                .ok_or_else(|| fail(line, "MX values are: PREFERENCE HOST"))?;
            let mut data = number::<u16>(pref, "preference", line)?.to_be_bytes().to_vec();
            data.extend(host(exchange)?);
            (15, data)
        }
        "TXT" => {
            let mut data = Vec::new();
            for chunk in value.as_bytes().chunks(255) {
                data.push(chunk.len() as u8);
                data.extend_from_slice(chunk);
            }
            if value.is_empty() {
                data.push(0);
            }
            (16, data)
        }
        other => return Err(fail(line, format!("unsupported record type {other}"))),
    };
    let lower = name.to_ascii_lowercase();
    let lower = lower.strip_suffix('.').unwrap_or(&lower);
    encode_name(lower.as_bytes()).ok_or_else(|| fail(line, "invalid name"))?;
    Ok(DnsRow {
        name: lower.as_bytes().to_vec(),
        kind,
        ttl,
        data,
    })
}

impl Fixture {
    /// Read DIR/fixture.tsv and every file it names.
    pub fn load(dir: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(dir.join("fixture.tsv"))?;
        let mut fixture = Self::default();
        for (index, row) in text.lines().enumerate() {
            let line = index + 1;
            if row.is_empty() || row.starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = row.split('\t').collect();
            let [proto, port, rest @ ..] = fields.as_slice() else {
                return Err(fail(line, "expected PROTOCOL and PORT"));
            };
            let port: u16 = number(port, "port", line)?;
            if port == 0 {
                return Err(fail(line, "port 0 is not a fixed port"));
            }
            let service = match (*proto, rest) {
                ("http", [method, target, status, kind, file, header @ ..]) if header.len() < 2 => {
                    let status: u16 = number(status, "status", line)?;
                    if crate::http::reason(status).is_none() {
                        return Err(fail(line, format!("unsupported status {status}")));
                    }
                    if !target.starts_with('/') && *target != "*" {
                        return Err(fail(line, "targets start with /"));
                    }
                    let row = HttpRow {
                        method: method.as_bytes().to_vec(),
                        target: target.as_bytes().to_vec(),
                        status,
                        kind: (*kind != "-").then(|| kind.as_bytes().to_vec()),
                        body: content(dir, file, line)?,
                        header: header.first().map(|h| h.as_bytes().to_vec()),
                    };
                    match fixture.services.get_mut(&port) {
                        Some(Service::Http(rows)) => {
                            rows.push(row);
                            continue;
                        }
                        _ => Service::Http(vec![row]),
                    }
                }
                ("ftp", [root]) => {
                    if port == u16::MAX {
                        return Err(fail(line, "ftp needs PORT+1 for its data"));
                    }
                    Service::Ftp(tree(dir, root, line)?)
                }
                ("tftp", [root]) => Service::Tftp(tree(dir, root, line)?),
                ("telnet", [file]) => Service::Telnet(content(dir, file, line)?),
                ("nc", [file]) => Service::Nc(content(dir, file, line)?),
                ("whois", [query, file]) => {
                    let pair = (query.as_bytes().to_vec(), content(dir, file, line)?);
                    match fixture.services.get_mut(&port) {
                        Some(Service::Whois(rows)) => {
                            rows.push(pair);
                            continue;
                        }
                        _ => Service::Whois(vec![pair]),
                    }
                }
                ("dns", fields) => {
                    let row = dns_row(fields, line)?;
                    match fixture.services.get_mut(&port) {
                        Some(Service::Dns(rows)) => {
                            rows.push(row);
                            continue;
                        }
                        _ => Service::Dns(vec![row]),
                    }
                }
                ("http" | "ftp" | "tftp" | "telnet" | "nc" | "whois", _) => {
                    return Err(fail(line, format!("wrong number of fields for {proto}")))
                }
                (other, _) => return Err(fail(line, format!("unknown protocol {other}"))),
            };
            if let Some(old) = fixture.services.get(&port) {
                return Err(fail(
                    line,
                    format!("port {port} already serves {}", old.name()),
                ));
            }
            fixture.services.insert(port, service);
        }
        let ftp_data: Vec<u16> = fixture
            .services
            .iter()
            .filter(|(_, s)| matches!(s, Service::Ftp(_)))
            .map(|(p, _)| p + 1)
            .collect();
        for data in ftp_data {
            if fixture.services.get(&data).is_some_and(|s| !s.udp()) {
                return Err(fail(0, format!("port {data} carries ftp data")));
            }
        }
        Ok(fixture)
    }

    /// One line per service, for `fixtured --check`.
    pub fn describe(&self) -> String {
        let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let mut out = String::new();
        for (port, service) in &self.services {
            let detail = match service {
                Service::Http(rows) => count(rows.len(), "target", "targets"),
                Service::Ftp(t) | Service::Tftp(t) => format!(
                    "{}, {}",
                    count(t.files.len(), "file", "files"),
                    count(t.dirs.len(), "directory", "directories")
                ),
                Service::Telnet(b) | Service::Nc(b) => count(b.len(), "byte", "bytes"),
                Service::Dns(rows) => count(rows.len(), "record", "records"),
                Service::Whois(rows) => count(rows.len(), "query", "queries"),
            };
            let transport = if service.udp() { "udp" } else { "tcp" };
            out.push_str(&format!("{}\t{transport}\t{port}\t{detail}\n", service.name()));
        }
        out
    }
}

/// The bound sockets of a started fixture. The servers run on detached
/// threads until the process exits.
pub struct Running {
    pub bound: Vec<(&'static str, SocketAddr)>,
}

/// Bind every service on ADDRESS, then serve each on its own thread.
/// Binding finishes before this returns, so a client may connect at once.
pub fn start(fixture: Fixture, address: IpAddr) -> io::Result<Running> {
    let mut bound = Vec::new();
    let mut work: Vec<Box<dyn FnOnce() + Send>> = Vec::new();
    for (port, service) in fixture.services {
        let at = SocketAddr::new(address, port);
        let name = service.name();
        bound.push((name, at));
        match service {
            Service::Tftp(tree) => {
                let socket = UdpSocket::bind(at)?;
                work.push(Box::new(move || crate::tftp::serve(socket, tree)));
            }
            Service::Dns(rows) => {
                let socket = UdpSocket::bind(at)?;
                work.push(Box::new(move || crate::dns::serve(socket, &rows)));
            }
            Service::Ftp(tree) => {
                let control = TcpListener::bind(at)?;
                let data = TcpListener::bind(SocketAddr::new(address, port + 1))?;
                bound.push(("ftp-data", data.local_addr()?));
                let state = Arc::new(crate::ftp::Shared::new(tree, data));
                work.push(Box::new(move || {
                    accept(control, move |s| crate::ftp::session(s, &state))
                }));
            }
            Service::Http(rows) => {
                let listener = TcpListener::bind(at)?;
                let rows = Arc::new(rows);
                work.push(Box::new(move || {
                    accept(listener, move |s| crate::http::exchange(s, &rows))
                }));
            }
            Service::Telnet(banner) => {
                let listener = TcpListener::bind(at)?;
                work.push(Box::new(move || {
                    accept(listener, move |s| say_and_close(s, &banner))
                }));
            }
            Service::Nc(reply) => {
                let listener = TcpListener::bind(at)?;
                work.push(Box::new(move || {
                    accept(listener, move |s| listen_then_reply(s, &reply))
                }));
            }
            Service::Whois(rows) => {
                let listener = TcpListener::bind(at)?;
                work.push(Box::new(move || {
                    accept(listener, move |s| whois(s, &rows))
                }));
            }
        }
    }
    for job in work {
        thread::spawn(job);
    }
    Ok(Running { bound })
}

/// Serve connections one at a time, in arrival order, so a battery's steps
/// see the same sequence on every run. A failed exchange ends only itself.
fn accept(listener: TcpListener, mut serve: impl FnMut(TcpStream) -> io::Result<()>) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let _ = stream.set_read_timeout(Some(IDLE));
        let _ = stream.set_write_timeout(Some(IDLE));
        let _ = serve(stream);
    }
}

/// Send the whole reply, then read until the client closes, so the close
/// never races data the client is still sending.
fn say_and_close(mut stream: TcpStream, reply: &[u8]) -> io::Result<()> {
    stream.write_all(reply)?;
    stream.shutdown(Shutdown::Write)?;
    io::copy(&mut stream, &mut io::sink())?;
    Ok(())
}

fn listen_then_reply(mut stream: TcpStream, reply: &[u8]) -> io::Result<()> {
    io::copy(&mut (&stream).take(1 << 20), &mut io::sink())?;
    stream.write_all(reply)?;
    stream.shutdown(Shutdown::Write)
}

/// RFC 3912: one query line, the answer, and the server closes.
fn whois(mut stream: TcpStream, rows: &[(Vec<u8>, Vec<u8>)]) -> io::Result<()> {
    let mut query = Vec::new();
    let mut byte = [0];
    while query.len() < 4096 && (&stream).read(&mut byte)? == 1 && byte[0] != b'\n' {
        query.push(byte[0]);
    }
    if query.ends_with(b"\r") {
        query.pop();
    }
    let reply = rows
        .iter()
        .find(|(q, _)| *q == query)
        .map(|(_, r)| r.as_slice())
        .unwrap_or(b"% No entries found\r\n");
    stream.write_all(reply)?;
    stream.shutdown(Shutdown::Write)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(rows: &str, files: &[(&str, &[u8])]) -> io::Result<Fixture> {
        let dir = std::env::temp_dir().join(format!(
            "bu-fixture-{}-{}",
            std::process::id(),
            rows.len() + files.len() * 1000
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        fs::write(dir.join("fixture.tsv"), rows)?;
        for (name, bytes) in files {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, bytes)?;
        }
        let result = Fixture::load(&dir);
        fs::remove_dir_all(&dir)?;
        result
    }

    #[test]
    fn rows_are_checked_before_serving() {
        let ok = fixture(
            "# comment\nhttp\t49900\tGET\t/a\t200\ttext/plain\ta.txt\nhttp\t49900\tGET\t/b\t302\t-\t-\tLocation: /a\nftp\t49902\troot\ndns\t49903\tExample.TEST.\tMX\t60\t5 mail.example.test\n",
            &[("a.txt", b"a\n"), ("root/x/y", b"y")],
        )
        .unwrap();
        assert_eq!(
            ok.describe(),
            "http\ttcp\t49900\t2 targets\nftp\ttcp\t49902\t1 file, 1 directory\ndns\tudp\t49903\t1 record\n"
        );
        let Some(Service::Dns(rows)) = ok.services.get(&49903) else {
            panic!("dns row")
        };
        assert_eq!(rows[0].name, b"example.test");
        assert_eq!(rows[0].data[..2], [0, 5]);
        for (rows, message) in [
            ("http\t1\tGET\t/a\t299\t-\t-\n", "unsupported status 299"),
            ("nc\t1\t../escape\n", "not a path inside"),
            ("telnet\t1\tmissing\n", "missing"),
            ("nc\t1\t-\ntelnet\t1\t-\n", "already serves nc"),
            ("ftp\t1\t.\nnc\t2\t-\n", "carries ftp data"),
            ("gopher\t1\t-\n", "unknown protocol"),
            ("dns\t1\tx\tSRV\t1\tv\n", "unsupported record type"),
        ] {
            let error = fixture(rows, &[]).unwrap_err().to_string();
            assert!(error.contains(message), "{rows:?}: {error}");
        }
    }

    #[test]
    fn names_encode_as_labels() {
        assert_eq!(encode_name(b"a.bc.").unwrap(), b"\x01a\x02bc\x00");
        assert_eq!(encode_name(b".").unwrap(), b"\x00");
        assert!(encode_name(b"a..b").is_none());
        assert!(encode_name(&[b'x'; 64]).is_none());
    }
}
