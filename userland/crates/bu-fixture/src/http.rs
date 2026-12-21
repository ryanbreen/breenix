//! HTTP/1.1 from RFC 9110 and RFC 9112: one request per connection, and
//! each answer closes the connection. No Date or Server field, so the answers
//! do not vary between runs.
use crate::fixture::HttpRow;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpStream},
};

pub(crate) fn reason(status: u16) -> Option<&'static str> {
    Some(match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        410 => "Gone",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => return None,
    })
}

/// The request line and the fields, lowercased names, up to the blank line.
/// A request: its method, its target, and its field lines.
type Head = (Vec<u8>, Vec<u8>, Vec<Vec<u8>>);

fn head(input: &mut impl BufRead) -> io::Result<Head> {
    let mut lines = Vec::new();
    let mut total = 0;
    loop {
        let mut line = Vec::new();
        let n = input.take(8192).read_until(b'\n', &mut line)?;
        total += n;
        if n == 0 || total > 65536 {
            return Err(io::Error::other("incomplete request"));
        }
        while matches!(line.last(), Some(b'\n' | b'\r')) {
            line.pop();
        }
        if line.is_empty() {
            if lines.is_empty() {
                continue;
            }
            break;
        }
        lines.push(line);
    }
    let first = lines.remove(0);
    let mut words = first.split(|&b| b == b' ').filter(|w| !w.is_empty());
    let (Some(method), Some(target)) = (words.next(), words.next()) else {
        return Err(io::Error::other("bad request line"));
    };
    Ok((method.to_vec(), target.to_vec(), lines))
}

/// An absolute-form target (RFC 9112 section 3.2.2) names the same path.
fn origin_form(target: &[u8]) -> &[u8] {
    for scheme in [&b"http://"[..], b"https://"] {
        if let Some(rest) = target.strip_prefix(scheme) {
            return rest
                .iter()
                .position(|&b| b == b'/')
                .map_or(b"/", |i| &rest[i..]);
        }
    }
    target
}

fn field<'a>(fields: &'a [Vec<u8>], name: &[u8]) -> Option<&'a [u8]> {
    fields.iter().find_map(|f| {
        let (key, value) = f.split_at(f.iter().position(|&b| b == b':')?);
        key.eq_ignore_ascii_case(name).then(|| value[1..].trim_ascii())
    })
}

pub(crate) fn choose<'a>(rows: &'a [HttpRow], method: &[u8], target: &[u8]) -> Option<&'a HttpRow> {
    let exact = |m: &[u8]| {
        rows.iter()
            .find(|r| r.method == m && r.target == target)
            .or_else(|| rows.iter().find(|r| r.method == m && r.target == b"*"))
    };
    // HEAD answers as GET would, without the body (RFC 9110 section 9.3.2).
    exact(method).or_else(|| (method == b"HEAD").then(|| exact(b"GET")).flatten())
}

pub(crate) fn answer(row: Option<&HttpRow>, head_only: bool) -> Vec<u8> {
    let status = row.map_or(404, |r| r.status);
    let kind = row.and_then(|r| r.kind.as_deref());
    let body = row.map_or(&[][..], |r| &r.body);
    let header = row.and_then(|r| r.header.as_deref());
    let mut out = format!(
        "HTTP/1.1 {status} {}\r\n",
        reason(status).unwrap_or("Unknown")
    )
    .into_bytes();
    if let Some(kind) = kind {
        out.extend_from_slice(b"Content-Type: ");
        out.extend_from_slice(kind);
        out.extend_from_slice(b"\r\n");
    }
    if let Some(header) = header {
        out.extend_from_slice(header);
        out.extend_from_slice(b"\r\n");
    }
    let bodiless = matches!(status, 204 | 304);
    if !bodiless {
        out.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    if !head_only && !bodiless {
        out.extend_from_slice(body);
    }
    out
}

pub(crate) fn exchange(stream: TcpStream, rows: &[HttpRow]) -> io::Result<()> {
    let mut input = BufReader::new(&stream);
    let (method, target, fields) = head(&mut input)?;
    if field(&fields, b"expect").is_some_and(|v| v.eq_ignore_ascii_case(b"100-continue")) {
        (&stream).write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
    }
    if let Some(length) = field(&fields, b"content-length") {
        let length: u64 = std::str::from_utf8(length)
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&n| n <= 1 << 20)
            .ok_or_else(|| io::Error::other("bad Content-Length"))?;
        io::copy(&mut (&mut input).take(length), &mut io::sink())?;
    }
    let row = choose(rows, &method, origin_form(&target));
    (&stream).write_all(&answer(row, method == b"HEAD"))?;
    stream.shutdown(Shutdown::Write)?;
    // Read until the client closes, so the close does not reset the answer.
    io::copy(&mut (&stream).take(1 << 20), &mut io::sink())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(method: &str, target: &str, status: u16, body: &str) -> HttpRow {
        HttpRow {
            method: method.into(),
            target: target.into(),
            status,
            kind: Some(b"text/plain".to_vec()),
            body: body.into(),
            header: None,
        }
    }

    #[test]
    fn requests_choose_rows_and_answers_are_fixed() {
        let rows = [row("GET", "/a", 200, "a\n"), row("POST", "*", 201, "made\n")];
        assert_eq!(
            answer(choose(&rows, b"HEAD", b"/a"), true),
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(choose(&rows, b"POST", b"/any").unwrap().status, 201);
        assert_eq!(
            answer(choose(&rows, b"GET", b"/b"), false),
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        assert_eq!(origin_form(b"http://h:1/x?y"), b"/x?y");
        assert_eq!(origin_form(b"http://h"), b"/");
    }

    #[test]
    fn heads_end_at_the_blank_line() {
        let mut input = &b"\r\nGET /p HTTP/1.1\r\nHost: h\r\nContent-Length: 2\r\n\r\nab"[..];
        let (method, target, fields) = head(&mut input).unwrap();
        assert_eq!((method.as_slice(), target.as_slice()), (&b"GET"[..], &b"/p"[..]));
        assert_eq!(field(&fields, b"CONTENT-LENGTH"), Some(&b"2"[..]));
        assert_eq!(input, b"ab");
        assert!(head(&mut &b"GET /p HTTP/1.1\r\n"[..]).is_err());
    }
}
