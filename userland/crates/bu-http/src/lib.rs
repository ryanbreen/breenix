//! HTTP/1.1 over an arbitrary stream (RFC 9110 and RFC 9112).
//! No pipelining. Headers (including interim responses) and trailers each
//! have a 64 KiB budget. Entity bytes go directly to the caller's writer.
#![forbid(unsafe_code)]
pub mod auth;
#[cfg(test)]
mod tests;
pub mod url;
use std::io::{self, BufRead, Read, Write};

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP message")
}

pub fn request(
    mut stream: impl Write,
    authority: &[u8],
    target: &[u8],
    head: bool,
    offset: u64,
    since: Option<&str>,
    authorization: Option<&[u8]>,
) -> io::Result<()> {
    if since.is_some_and(|s| s.bytes().any(|b| b.is_ascii_control())) {
        return Err(bad());
    }
    let mut buf = fields(
        if head { b"HEAD" } else { b"GET" },
        authority,
        target,
        authorization,
    )?;
    if offset != 0 {
        write!(buf, "Range: bytes={offset}-\r\n")?
    } else if let Some(date) = since {
        write!(buf, "If-Modified-Since: {date}\r\n")?
    }
    buf.write_all(b"\r\n")?;
    stream.write_all(&buf)?;
    stream.flush()
}
/// The request line and the fields every request carries.
fn fields(
    method: &[u8],
    authority: &[u8],
    target: &[u8],
    authorization: Option<&[u8]>,
) -> io::Result<Vec<u8>> {
    if authority.is_empty()
        || !target.starts_with(b"/")
        || authority
            .iter()
            .chain(target)
            .any(|b| !b.is_ascii_graphic())
        || authorization.is_some_and(|s| s.iter().any(u8::is_ascii_control))
    {
        return Err(bad());
    }
    let mut buf = [method, b" ", target, b" HTTP/1.1\r\nHost: ", authority].concat();
    buf.write_all(b"\r\nUser-Agent: Wget\r\nAccept: */*\r\nAccept-Encoding: identity\r\nConnection: close\r\n")?;
    if let Some(credentials) = authorization {
        buf.write_all(b"Authorization: ")?;
        buf.write_all(credentials)?;
        buf.write_all(b"\r\n")?;
    }
    Ok(buf)
}
/// A POST of BODY, sent as form data the way wget's --post-data sends it.
pub fn post(
    mut stream: impl Write,
    authority: &[u8],
    target: &[u8],
    authorization: Option<&[u8]>,
    body: &[u8],
) -> io::Result<()> {
    let mut buf = fields(b"POST", authority, target, authorization)?;
    write!(
        buf,
        "Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    buf.write_all(body)?;
    stream.write_all(&buf)?;
    stream.flush()
}

enum Framing {
    Close,
    Length(u64),
    Chunked,
}
pub struct Response {
    pub status: u16,
    fields: Vec<(Vec<u8>, Vec<u8>)>,
    framing: Framing,
}
fn line(input: &mut impl BufRead, budget: &mut u64) -> io::Result<Vec<u8>> {
    let mut row = Vec::new();
    *budget -= input.take(*budget).read_until(10, &mut row)? as u64;
    if !row.ends_with(b"\r\n") {
        return Err(bad());
    }
    row.truncate(row.len() - 2);
    if row.iter().any(|b| b.is_ascii_control() && *b != 9) {
        return Err(bad());
    }
    Ok(row)
}
fn field(row: &[u8]) -> io::Result<(&[u8], &[u8])> {
    let i = row.iter().position(|&b| b == b':').ok_or_else(bad)?;
    let key = &row[..i];
    if key.is_empty()
        || key
            .iter()
            .any(|b| !(b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_|~\x60".contains(b)))
    {
        return Err(bad());
    }
    Ok((key, row[i + 1..].trim_ascii()))
}
fn number(digits: &[u8], radix: u32) -> io::Result<u64> {
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return Err(bad());
    }
    u64::from_str_radix(std::str::from_utf8(digits).map_err(|_| bad())?, radix).map_err(|_| bad())
}
fn show(out: &mut impl Write, line: &[u8]) -> io::Result<()> {
    out.write_all(b"  ")?;
    out.write_all(line)?;
    out.write_all(b"\n")
}
impl Response {
    pub fn header(&self, name: &[u8]) -> Option<&[u8]> {
        self.fields
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
    }
    /// The lines of a field that can be repeated, in order.
    pub fn headers(&self, name: &'static [u8]) -> impl Iterator<Item = &[u8]> {
        self.fields
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_slice())
    }
    pub fn length(&self) -> Option<u64> {
        if let Framing::Length(len) = self.framing {
            Some(len)
        } else {
            None
        }
    }
    pub fn read(input: &mut impl BufRead, head: bool, mut display: impl Write) -> io::Result<Self> {
        Self::parse(input, head, |row| {
            if row.is_empty() {
                Ok(())
            } else {
                show(&mut display, row)
            }
        })
    }
    /// Preserve status lines, original field spelling, and CRLF for header dumps.
    pub fn read_raw(
        input: &mut impl BufRead,
        head: bool,
        headers: &mut Vec<u8>,
    ) -> io::Result<Self> {
        Self::parse(input, head, |row| {
            headers.extend_from_slice(row);
            headers.extend_from_slice(b"\r\n");
            Ok(())
        })
    }
    fn parse(
        input: &mut impl BufRead,
        head: bool,
        mut display: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> io::Result<Self> {
        let mut budget = 65536;
        loop {
            let first = line(input, &mut budget)?;
            if first.len() < 12
                || !(first.starts_with(b"HTTP/1.1 ") || first.starts_with(b"HTTP/1.0 "))
                || first.get(12).is_some_and(|b| *b != 32)
            {
                return Err(bad());
            }
            let status = number(&first[9..12], 10)? as u16;
            if !(100..600).contains(&status) || status == 101 {
                return Err(bad());
            }
            display(&first)?;
            let mut fields = Vec::new();
            let mut length = None;
            let mut chunked = false;
            loop {
                let row = line(input, &mut budget)?;
                if row.is_empty() {
                    display(&row)?;
                    break;
                }
                let (key, value) = field(&row)?;
                display(&row)?;
                if key.eq_ignore_ascii_case(b"content-length") {
                    for n in value.split(|&b| b == b',') {
                        let len = number(n.trim_ascii(), 10)?;
                        if length.replace(len).is_some_and(|x| x != len) {
                            return Err(bad());
                        }
                    }
                }
                if key.eq_ignore_ascii_case(b"transfer-encoding") {
                    if chunked || !value.eq_ignore_ascii_case(b"chunked") {
                        return Err(bad());
                    }
                    chunked = true
                }
                fields.push((key.to_vec(), value.to_vec()));
            }
            if length.is_some() && chunked {
                return Err(bad());
            }
            if status < 200 {
                continue;
            }
            let framing = if head || matches!(status, 204 | 304) {
                Framing::Length(0)
            } else if chunked {
                Framing::Chunked
            } else if let Some(n) = length {
                Framing::Length(n)
            } else {
                Framing::Close
            };
            return Ok(Self {
                status,
                fields,
                framing,
            });
        }
    }
    pub fn copy_body(self, input: &mut impl BufRead, mut out: impl Write) -> io::Result<u64> {
        match self.framing {
            Framing::Close => io::copy(input, &mut out),
            Framing::Length(n) => exact(input, &mut out, n),
            Framing::Chunked => {
                let mut total = 0u64;
                loop {
                    let row = line(input, &mut 8192)?;
                    let n = number(row.split(|b| *b == b';').next().unwrap().trim_ascii(), 16)?;
                    if n == 0 {
                        break;
                    }
                    total = total.checked_add(n).ok_or_else(bad)?;
                    exact(input, &mut out, n)?;
                    if !line(input, &mut 2)?.is_empty() {
                        return Err(bad());
                    }
                }
                let mut remaining = 65536;
                loop {
                    let row = line(input, &mut remaining)?;
                    if row.is_empty() {
                        return Ok(total);
                    }
                    field(&row)?;
                }
            }
        }
    }
}
fn exact(input: &mut impl BufRead, out: &mut impl Write, n: u64) -> io::Result<u64> {
    if io::copy(&mut input.take(n), out)? != n {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(n)
}
