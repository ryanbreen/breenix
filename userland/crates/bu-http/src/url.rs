//! URI references (RFC 3986). Never decode delimiters before component splitting.
use std::io::{self, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scheme {
    Http,
    Https,
    Ftp,
}

#[derive(Clone, Hash)]
pub struct Url {
    pub scheme: Scheme,
    pub host: Vec<u8>,
    pub authority: Vec<u8>,
    pub port: u16,
    pub target: Vec<u8>,
    pub login: Option<Vec<u8>>,
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid URL or file name")
}
pub fn split(input: &[u8], sep: u8) -> (&[u8], &[u8]) {
    input
        .iter()
        .position(|b| *b == sep)
        .map_or((input, &[]), |n| (&input[..n], &input[n + 1..]))
}
pub fn decode(mut b: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    while let Some((&ch, tail)) = b.split_first() {
        if ch == b'%' && tail.len() >= 2 && tail[..2].iter().all(u8::is_ascii_hexdigit) {
            let n = u8::from_str_radix(std::str::from_utf8(&tail[..2]).unwrap(), 16).unwrap();
            v.push(n);
            b = &tail[2..];
        } else {
            v.push(ch);
            b = tail
        }
    }
    v
}
fn component(b: &[u8]) -> Result<Vec<u8>> {
    let name = decode(b);
    if matches!(&name[..], b"" | b"." | b"..") || name.contains(&0) || name.contains(&b'/') {
        return Err(invalid());
    }
    Ok(name)
}
pub fn encode(bytes: &[u8]) -> Vec<u8> {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut out = Vec::new();
    for &ch in bytes {
        if !ch.is_ascii_graphic()
            || matches!(
                ch,
                b'"' | b'<' | b'>' | b'\\' | b'^' | b'{' | b'}' | b'|' | b'\x60'
            )
        {
            out.extend([b'%', HEX[(ch >> 4) as usize], HEX[(ch & 15) as usize]]);
        } else {
            out.push(ch)
        }
    }
    out
}
fn path(raw: &[u8], braces: bool) -> Result<Vec<u8>> {
    if raw.len() > 8192 {
        return Err(invalid());
    }
    let raw = split(raw, b'#').0;
    let p = split(raw, b'?').0;
    let mut result = vec![b'/'];
    let mut pieces = p
        .strip_prefix(b"/")
        .unwrap_or(p)
        .split(|b| *b == b'/')
        .peekable();
    while let Some(piece) = pieces.next() {
        match piece {
            b"." => {}
            b".." => {
                if result.len() > 1 {
                    result.pop();
                    result.truncate(result.iter().rposition(|&b| b == b'/').unwrap() + 1)
                }
            }
            _ => {
                result.extend(piece);
                if pieces.peek().is_some() {
                    result.push(b'/')
                }
            }
        }
    }
    result.extend(&raw[p.len()..]);
    let target = if braces {
        let pieces: Vec<_> = result
            .split_inclusive(|b| matches!(b, b'{' | b'}'))
            .flat_map(|piece| match piece.split_last() {
                Some((&brace @ (b'{' | b'}'), text)) => [encode(text), vec![brace]].concat(),
                _ => encode(piece),
            })
            .collect();
        pieces
    } else {
        encode(&result)
    };
    if target.len() > 8192 {
        return Err(invalid());
    }
    Ok(target)
}
impl Url {
    /// A URL the user typed or listed, which can carry a login.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        Self::read(bytes, true, false)
    }
    /// Like parse, keeping braces as they are for a server that wants them.
    pub fn parse_braces(bytes: &[u8]) -> Result<Self> {
        Self::read(bytes, true, true)
    }
    fn read(bytes: &[u8], trusted: bool, braces: bool) -> Result<Self> {
        if bytes.len() > 8192 {
            return Err(invalid());
        }
        let (scheme, raw) = match bytes.windows(3).position(|w| w == b"://") {
            Some(i) => match bytes[..i].to_ascii_lowercase().as_slice() {
                b"http" => (Scheme::Http, &bytes[i + 3..]),
                b"https" => (Scheme::Https, &bytes[i + 3..]),
                b"ftp" => (Scheme::Ftp, &bytes[i + 3..]),
                _ => return Err(invalid()),
            },
            None => (Scheme::Http, bytes),
        };
        Self::absolute(scheme, raw, trusted, braces)
    }
    fn absolute(scheme: Scheme, raw: &[u8], trusted: bool, braces: bool) -> Result<Self> {
        let end = raw
            .iter()
            .position(|b| b"/?#".contains(b))
            .unwrap_or(raw.len());
        let mut authority = &raw[..end];
        let mut login = None;
        if let Some(i) = authority.iter().rposition(|b| *b == b'@') {
            // RFC 9110 section 4.2.4: an HTTP login in a reference from the
            // network is an error, not an instruction.
            if scheme != Scheme::Ftp && !trusted {
                return Err(invalid());
            }
            login = Some(authority[..i].to_vec());
            authority = &authority[i + 1..];
        }
        let (host, p) = if authority.starts_with(b"[") {
            let i = authority
                .iter()
                .position(|b| *b == b']')
                .ok_or_else(invalid)?;
            let tail = &authority[i + 1..];
            if !tail.is_empty() && !tail.starts_with(b":") {
                return Err(invalid());
            }
            (
                &authority[1..i],
                tail.strip_prefix(b":").unwrap_or_default(),
            )
        } else {
            split(authority, b':')
        };
        if matches!(host, b"" | b"." | b"..")
            || host
                .iter()
                .any(|c| !(c.is_ascii_alphanumeric() || b".-_:".contains(c)))
        {
            return Err(invalid());
        }
        let port = if p.is_empty() {
            match scheme {
                Scheme::Http => 80,
                Scheme::Https => 443,
                Scheme::Ftp => 21,
            }
        } else {
            std::str::from_utf8(p)
                .ok()
                .and_then(|s| s.parse::<u16>().ok())
                .filter(|p| *p != 0)
                .ok_or_else(invalid)?
        };
        Ok(Self {
            scheme,
            host: host.to_ascii_lowercase(),
            authority: authority.to_ascii_lowercase(),
            port,
            login,
            target: path(&raw[end..], braces)?,
        })
    }
    pub fn path(&self) -> &[u8] {
        split(&self.target, b'?').0
    }
    pub fn dir(&self) -> &[u8] {
        let p = self.path();
        &p[..=p.iter().rposition(|b| *b == b'/').unwrap()]
    }
    pub fn filename(&self) -> Result<Vec<u8>> {
        let mut name = match &self.path()[self.dir().len()..] {
            b"" => b"index.html".to_vec(),
            raw => component(raw)?,
        };
        for &b in &self.target[self.path().len()..] {
            if b == b'/' {
                name.extend(b"%2F")
            } else {
                name.push(b)
            }
        }
        Ok(name)
    }
    pub fn folders(&self) -> impl Iterator<Item = Result<Vec<u8>>> + '_ {
        std::iter::once(Ok(self.authority.clone())).chain(
            self.dir()
                .split(|b| *b == b'/')
                .filter(|s| !s.is_empty())
                .map(component),
        )
    }
    pub fn resolve(&self, reference: &[u8]) -> Result<Self> {
        let raw = split(reference.trim_ascii(), b'#').0;
        if let Some(rest) = raw.strip_prefix(b"//") {
            return Self::absolute(self.scheme, rest, false, false);
        }
        if split(split(raw, b'/').0, b'?').0.contains(&b':') {
            if !raw.windows(3).any(|w| w == b"://") {
                return Err(invalid());
            }
            return Self::read(raw, false, false);
        }
        let mut new = self.clone();
        new.target = match raw.first() {
            None => self.target.clone(),
            Some(b'/') => path(raw, false)?,
            Some(b'?') => path(&[self.path(), raw].concat(), false)?,
            _ => path(&[self.dir(), raw].concat(), false)?,
        };
        Ok(new)
    }
    pub fn allows(&self, url: &Self, no_parent: bool) -> bool {
        self.host == url.host
            && self.port == url.port
            && self.scheme == url.scheme
            && (!no_parent || url.path().starts_with(self.dir()))
    }
}
