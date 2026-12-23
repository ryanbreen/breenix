//! HTTP/1.1 over an arbitrary stream (RFC 9110 and RFC 9112).
//! No pipelining. Headers (including interim responses) and trailers each
//! have a 64 KiB budget. Entity bytes go directly to the caller's writer.
#![forbid(unsafe_code)]
pub mod auth;
pub mod cookies;
pub mod date;
mod pace;
#[cfg(test)]
mod tests;
pub mod url;
pub use pace::Paced;
use std::io::{self, BufRead, BufReader, Read, Write};

fn bad() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP message")
}

/// A request under construction, with the fields wget always sends.
pub struct Request {
    line: Vec<u8>,
    fields: Vec<(Vec<u8>, Vec<u8>)>,
}
impl Request {
    pub fn new(method: &[u8], authority: &[u8], target: &[u8]) -> io::Result<Self> {
        if !token(method)
            || authority.is_empty()
            || !target.starts_with(b"/")
            || authority
                .iter()
                .chain(target)
                .any(|b| !b.is_ascii_graphic())
        {
            return Err(bad());
        }
        let mut request = Self {
            line: [method, b" ", target, b" HTTP/1.1\r\n"].concat(),
            fields: Vec::new(),
        };
        request.set(b"Host", authority)?;
        request.set(b"User-Agent", b"Wget")?;
        request.set(b"Accept", b"*/*")?;
        request.set(b"Accept-Encoding", b"identity")?;
        request.set(b"Connection", b"close")?;
        Ok(request)
    }
    /// Set a field. A later value replaces an earlier one.
    pub fn set(&mut self, name: &[u8], value: &[u8]) -> io::Result<()> {
        if !token(name) || value.iter().any(|b| b.is_ascii_control() && *b != 9) {
            return Err(bad());
        }
        let new = (name.to_vec(), value.to_vec());
        match self.position(name) {
            Some(at) => self.fields[at] = new,
            None => self.fields.push(new),
        }
        Ok(())
    }
    pub fn remove(&mut self, name: &[u8]) {
        if let Some(at) = self.position(name) {
            self.fields.remove(at);
        }
    }
    fn position(&self, name: &[u8]) -> Option<usize> {
        self.fields
            .iter()
            .position(|(key, _)| key.eq_ignore_ascii_case(name))
    }
    /// Send the request. A body is form data unless a field says otherwise.
    pub fn send(mut self, mut stream: impl Write, body: Option<&[u8]>) -> io::Result<()> {
        if let Some(body) = body {
            if self.position(b"Content-Type").is_none() {
                self.set(b"Content-Type", b"application/x-www-form-urlencoded")?;
            }
            self.set(b"Content-Length", body.len().to_string().as_bytes())?;
        }
        let mut wire = self.line;
        for (name, value) in &self.fields {
            wire.extend([name, &b": "[..], value, b"\r\n"].concat());
        }
        wire.extend(b"\r\n");
        wire.extend(body.unwrap_or_default());
        stream.write_all(&wire)?;
        stream.flush()
    }
}

enum Framing {
    Close,
    Length(u64),
    Chunked,
}
pub struct Response {
    pub status: u16,
    pub reason: Vec<u8>,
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
/// A token of RFC 9110 section 5.6.2, such as a method or a field name.
pub fn token(word: &[u8]) -> bool {
    !word.is_empty()
        && word
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_|~\x60".contains(b))
}
fn field(row: &[u8]) -> io::Result<(&[u8], &[u8])> {
    let i = row.iter().position(|&b| b == b':').ok_or_else(bad)?;
    let key = &row[..i];
    if !token(key) {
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
                reason: first.get(13..).unwrap_or_default().to_vec(),
                fields,
                framing,
            });
        }
    }
    pub fn copy_body(self, input: &mut impl BufRead, mut out: impl Write) -> io::Result<u64> {
        let mut body = self.body(input);
        io::copy(&mut body, &mut out)
    }
    /// Like copy_body, undoing the gzip or deflate coding of the reply. The
    /// result is the length of the body as it arrived.
    pub fn copy_decoded(self, input: &mut impl BufRead, mut out: impl Write) -> io::Result<u64> {
        let coding = self.header(b"Content-Encoding").unwrap_or_default();
        let coding = coding.to_ascii_lowercase();
        let zipped = match coding.as_slice() {
            b"" | b"identity" => return self.copy_body(input, out),
            b"gzip" | b"x-gzip" => true,
            b"deflate" => false,
            _ => return Err(io::Error::other(UnknownCoding)),
        };
        let mut body = BufReader::new(self.body(input));
        // A reply to HEAD, and an empty one, has nothing to decode.
        let Some(&first) = body.fill_buf()?.first() else {
            return Ok(0);
        };
        // The coding is a zlib stream (RFC 9110 section 8.4.1.2), but some
        // servers send bare DEFLATE data. A zlib stream starts with method 8.
        let format = match first {
            _ if zipped => bu_flate::Format::Gzip,
            first if first & 15 == 8 => bu_flate::Format::Zlib,
            _ => bu_flate::Format::Raw,
        };
        bu_flate::decode(&mut body, &mut out, format, &mut Default::default())?;
        // Check the framing of the rest too.
        io::copy(&mut body, &mut io::sink())?;
        Ok(body.get_ref().count)
    }
    fn body<R: BufRead>(self, input: R) -> Body<R> {
        Body {
            input,
            state: match self.framing {
                Framing::Close => State::Close,
                Framing::Length(n) => State::Counted(n),
                Framing::Chunked => State::Size,
            },
            chunked: matches!(self.framing, Framing::Chunked),
            count: 0,
        }
    }
    /// The file name of a Content-Disposition field (RFC 6266), without any
    /// directory. Names that no file can have give None.
    pub fn disposition(&self) -> Option<Vec<u8>> {
        let mut rest = url::split(self.header(b"Content-Disposition")?, b';').1;
        while !rest.is_empty() {
            let (key, tail) = url::split(rest, b'=');
            let tail = tail.trim_ascii_start();
            let mut value = Vec::new();
            if let Some(mut quoted) = tail.strip_prefix(b"\"") {
                loop {
                    let (&byte, after) = quoted.split_first()?;
                    quoted = after;
                    match byte {
                        b'"' => break,
                        // Some servers send a path with plain backslashes.
                        b'\\' if matches!(after, [b'"' | b'\\', ..]) => {
                            value.push(after[0]);
                            quoted = &after[1..];
                        }
                        _ => value.push(byte),
                    }
                }
                rest = url::split(quoted, b';').1;
            } else {
                let (word, after) = url::split(tail, b';');
                value.extend(word.trim_ascii());
                rest = after;
            }
            if key.trim_ascii().eq_ignore_ascii_case(b"filename") {
                let name = value.rsplit(|b| matches!(b, b'/' | b'\\')).next()?;
                let usable = !matches!(name, b"" | b"." | b"..")
                    && !name.iter().any(|b| b.is_ascii_control());
                return usable.then(|| name.to_vec());
            }
        }
        None
    }
}

/// The reply has a Content-Encoding that copy_decoded cannot undo.
#[derive(Debug)]
pub struct UnknownCoding;
impl std::fmt::Display for UnknownCoding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unrecognized content encoding")
    }
}
impl std::error::Error for UnknownCoding {}

enum State {
    /// The end of the connection ends the body.
    Close,
    /// This many bytes are left, of the body or of a chunk.
    Counted(u64),
    /// A chunk's size line comes next.
    Size,
    Done,
}
/// The bytes of a body, without its framing.
struct Body<R> {
    input: R,
    state: State,
    chunked: bool,
    count: u64,
}
impl<R: BufRead> Read for Body<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            match self.state {
                State::Close => {
                    let n = self.input.read(buf)?;
                    self.count += n as u64;
                    return Ok(n);
                }
                State::Done => return Ok(0),
                State::Counted(0) if !self.chunked => self.state = State::Done,
                State::Counted(0) => {
                    if !line(&mut self.input, &mut 2)?.is_empty() {
                        return Err(bad());
                    }
                    self.state = State::Size;
                }
                State::Counted(left) => {
                    let n = self.input.by_ref().take(left).read(buf)?;
                    if n == 0 {
                        return Err(io::ErrorKind::UnexpectedEof.into());
                    }
                    self.state = State::Counted(left - n as u64);
                    self.count += n as u64;
                    return Ok(n);
                }
                State::Size => {
                    let row = line(&mut self.input, &mut 8192)?;
                    let size = url::split(&row, b';').0.trim_ascii();
                    self.state = match number(size, 16)? {
                        0 => {
                            let mut budget = 65536;
                            loop {
                                let row = line(&mut self.input, &mut budget)?;
                                if row.is_empty() {
                                    break;
                                }
                                field(&row)?;
                            }
                            State::Done
                        }
                        n => State::Counted(n),
                    }
                }
            }
        }
    }
}
