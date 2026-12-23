//! A small HTTP site for the option cases of curl and wget. `/echo` answers
//! with the request itself, so a golden records what the reference sent. The
//! site serves until the driver ends the case with an empty connection.
use super::{check, TIME};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
};

struct Request {
    verb: String,
    target: String,
    version: String,
    fields: Vec<String>,
    body: Vec<u8>,
}
impl Request {
    /// None for a connection that closes without a request.
    fn read(stream: &TcpStream) -> io::Result<Option<Self>> {
        let mut input = BufReader::new(stream).take(65536);
        let mut lines = Vec::new();
        loop {
            let mut line = Vec::new();
            if input.read_until(b'\n', &mut line)? == 0 && lines.is_empty() {
                return Ok(None);
            }
            check(line.ends_with(b"\r\n"))?;
            line.truncate(line.len() - 2);
            if line.is_empty() {
                break;
            }
            lines.push(String::from_utf8(line).map_err(io::Error::other)?);
        }
        let first = lines.remove(0);
        let mut words = first.split(' ').map(str::to_owned);
        let (Some(verb), Some(target), Some(version), None) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            return Err(io::Error::other("malformed request line"));
        };
        let mut request = Self {
            verb,
            target,
            version,
            fields: lines,
            body: Vec::new(),
        };
        let length = request.field("content-length").map(str::parse);
        let length = length.transpose().map_err(io::Error::other)?.unwrap_or(0);
        request.body = vec![0; length];
        input.read_exact(&mut request.body)?;
        Ok(Some(request))
    }
    fn field(&self, name: &str) -> Option<&str> {
        self.fields.iter().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }
    /// The request line, the fields in order, and the body. It leaves out
    /// what only says which client this is and how it frames connections, and
    /// a form's random boundary reads BOUNDARY.
    fn echo(&self) -> Vec<u8> {
        let mut fields: Vec<_> = self
            .fields
            .iter()
            .filter(|line| {
                let line = line.to_ascii_lowercase();
                let own = ["user-agent: curl/", "user-agent: wget", "accept: */*"];
                let framing = ["connection:", "proxy-connection:", "accept-encoding:"];
                !own.iter().chain(&framing).any(|s| line.starts_with(s))
            })
            .cloned()
            .collect();
        fields.sort();
        let head = format!("{} {} {}\n", self.verb, self.target, self.version);
        let text = [
            head.as_bytes(),
            fields.join("\n").as_bytes(),
            b"\n\n",
            &self.body,
        ]
        .concat();
        let boundary = self
            .field("content-type")
            .and_then(|v| v.split_once("boundary="));
        match boundary {
            Some((_, boundary)) => replace(&text, boundary.as_bytes(), b"BOUNDARY"),
            None => text,
        }
    }
}
fn replace(text: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(&byte) = rest.first() {
        if let Some(tail) = rest.strip_prefix(from).filter(|_| !from.is_empty()) {
            out.extend(to);
            rest = tail;
        } else {
            out.push(byte);
            rest = &rest[1..];
        }
    }
    out
}

/// "compressed" and a newline, in a gzip member (RFC 1952).
const PACKED: &[u8] = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\x03\x4b\xce\xcf\x2d\x28\x4a\x2d\x2e\x4e\x4d\xe1\x02\x00\xbb\x6d\x4f\xc8\x0b\x00\x00\x00";

/// The site that the recursive wget cases walk.
fn page(path: &str, port: u16) -> Option<(&'static str, String)> {
    let (kind, text) = match path {
        "/site/" => (
            "text/html",
            "<html><head><link rel=\"stylesheet\" href=\"style.css\"></head>\n\
             <body><img src='pic.png'>\n\
             <a href=\"page?n=1&amp;m=2\">page</a> <a href=\"sub/deep.html#part\">deep</a>\n\
             <a href=notes.txt>notes</a> <a href=\"/other/top.html\">top</a>\n\
             <a href=\"http://localhost:PORT/site/far.html\">far</a></body></html>\n",
        ),
        "/site/page?n=1&m=2" => ("text/html", "<a href=\"./\">home</a>\n"),
        "/site/sub/deep.html" => (
            "text/html",
            "<a href=\"leaf.html\">leaf</a> <a href=\"../pic.png\">pic</a>\n",
        ),
        "/site/sub/leaf.html" => ("text/html", "leaf\n"),
        "/site/far.html" => ("text/html", "far\n"),
        "/site/notes.txt" => ("text/plain", "notes\n"),
        "/site/style.css" => ("text/css", "body { background: url(back.png) }\n"),
        "/site/pic.png" => ("image/png", "pic\n"),
        "/site/back.png" => ("image/png", "back\n"),
        "/other/top.html" => ("text/html", "top\n"),
        _ => return None,
    };
    Some((kind, text.replace("PORT", &port.to_string())))
}

const DIGITS: &[u8] = b"0123456789";

/// The status, the fields of the reply, and the body.
type Reply = (&'static str, String, Vec<u8>);

fn reply(request: &Request, port: u16) -> Reply {
    let plain = |body: &[u8]| ("200 OK", "Content-Type: text/plain\r\n".into(), body.into());
    let found = |to: &str| {
        (
            "302 Found",
            format!("Location: {to}\r\n"),
            b"moved\n".into(),
        )
    };
    let target = request.target.as_str();
    if let Some(name) = target.strip_prefix("/files/") {
        return plain(format!("{name}\n").as_bytes());
    }
    if let Some((kind, text)) = page(target, port) {
        return ("200 OK", format!("Content-Type: {kind}\r\n"), text.into());
    }
    match target {
        "/hop" => found("/echo"),
        "/old" => found("/files/new.txt"),
        "/far" => found(&format!("http://localhost:{port}/echo")),
        "/login" => {
            let (status, fields, body) = found("/echo");
            let cookies = "Set-Cookie: visit=7; Path=/; HttpOnly\r\n\
                           Set-Cookie: user=ann; Path=/\r\n\
                           Set-Cookie: other=no; Path=/elsewhere\r\n";
            (status, fields + cookies, body)
        }
        "/auth" if request.field("authorization").is_none() => (
            "401 Unauthorized",
            "WWW-Authenticate: Basic realm=\"r\"\r\n".into(),
            b"denied\n".into(),
        ),
        "/named" => (
            "200 OK",
            "Content-Disposition: attachment; filename=\"given.txt\"\r\n".into(),
            b"named\n".into(),
        ),
        "/dated" => {
            let since = request.field("if-modified-since").unwrap_or("none");
            let fields = "Last-Modified: Fri, 02 Jan 2026 03:04:05 GMT\r\n";
            ("200 OK", fields.into(), format!("since {since}\n").into())
        }
        "/digits" => {
            let span = request
                .field("range")
                .and_then(|r| r.strip_prefix("bytes="))
                .and_then(|r| r.split_once('-'));
            let Some((start, end)) = span else {
                return plain(DIGITS);
            };
            let start = start.parse().unwrap_or(0).min(DIGITS.len() - 1);
            let end = end.parse().unwrap_or(DIGITS.len() - 1).max(start);
            let fields = format!("Content-Range: bytes {start}-{end}/{}\r\n", DIGITS.len());
            ("206 Partial Content", fields, DIGITS[start..=end].into())
        }
        "/packed" => (
            "200 OK",
            "Content-Type: text/plain\r\nContent-Encoding: gzip\r\n".into(),
            PACKED.into(),
        ),
        "/busy" => ("503 Service Unavailable", String::new(), b"busy\n".into()),
        // A proxy request holds a whole URL or, for CONNECT, a host.
        _ if target.starts_with("/echo") || !target.starts_with('/') || target == "/auth" => {
            plain(&request.echo())
        }
        _ => ("404 Not Found", String::new(), b"gone\n".into()),
    }
}

pub(super) fn serve(stream: TcpStream, listener: TcpListener, port: u16) -> io::Result<()> {
    let mut next = Some(stream);
    let mut flaky = 0;
    loop {
        let mut stream = match next.take() {
            Some(stream) => stream,
            None => listener.accept()?.0,
        };
        stream.set_read_timeout(Some(TIME))?;
        stream.set_write_timeout(Some(TIME))?;
        let Some(mut request) = Request::read(&stream)? else {
            return Ok(());
        };
        if request.target == "/flaky" {
            // No reply, then a server error, then an answer.
            flaky += 1;
            request.target = match flaky {
                1 => continue,
                2 => "/busy".into(),
                _ => "/files/flaky".into(),
            };
        }
        let (status, fields, body) = reply(&request, port);
        let head = format!(
            "HTTP/1.1 {status}\r\n{fields}Connection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        // A client that has what it needs can close first.
        let _ = stream.write_all(head.as_bytes()).and_then(|()| {
            let body: &[u8] = if request.verb == "HEAD" { b"" } else { &body };
            stream.write_all(body)
        });
    }
}
