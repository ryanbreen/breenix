//! Cookies (RFC 6265), and the tab-separated file that curl, wget, and
//! browsers exchange them in. There is no public suffix list. A Domain
//! attribute needs an inner dot, and cannot be a suffix such as co.uk.
use crate::{
    date,
    url::{split, Scheme, Url},
    Response,
};
use std::net::IpAddr;

/// Enough for any site, and a bound on one that keeps inventing names.
const LIMIT: usize = 3000;
/// The bound of RFC 6265 section 6.1 on one cookie.
const SIZE: usize = 4096;

/// Where the two commands' files and headers differ.
#[derive(Clone, Copy, PartialEq)]
pub enum Dialect {
    /// Longer names go first among equal paths, `#HttpOnly_` marks a cookie
    /// that scripts cannot read, and no cookie outlives 400 days.
    Curl,
    /// A host carries a port that is not its scheme's own.
    Wget,
}

#[derive(Clone, Debug, PartialEq)]
struct Cookie {
    host: Vec<u8>,
    port: Option<u16>,
    /// Hosts below this one get the cookie too.
    subdomains: bool,
    path: Vec<u8>,
    secure: bool,
    http_only: bool,
    /// Seconds since 1970, or None for a session cookie.
    expires: Option<i64>,
    name: Vec<u8>,
    value: Vec<u8>,
}

/// The cookies, oldest first.
pub struct Jar {
    dialect: Dialect,
    cookies: Vec<Cookie>,
}

fn address(host: &[u8]) -> Option<IpAddr> {
    std::str::from_utf8(host).ok()?.parse().ok()
}
/// Nothing sent to this host leaves the machine, so it counts as secure.
fn local(host: &[u8]) -> bool {
    host == b"localhost" || address(host).is_some_and(|ip| ip.is_loopback())
}
fn secure(url: &Url) -> bool {
    url.scheme == Scheme::Https || local(&url.host)
}
/// RFC 6265 section 5.1.3, without the case of equal names.
fn below(host: &[u8], domain: &[u8]) -> bool {
    address(host).is_none()
        && host
            .strip_suffix(domain)
            .is_some_and(|rest| rest.ends_with(b"."))
}
/// Whether unrelated sites are likely to share this domain, as they do co.uk
/// and com.au. RFC 6265 section 5.3 calls it a public suffix.
fn shared(domain: &[u8]) -> bool {
    const COMMON: [&[u8]; 15] = [
        b"ac", b"co", b"com", b"edu", b"go", b"gob", b"gov", b"ltd", b"me", b"mil", b"ne", b"net",
        b"or", b"org", b"plc",
    ];
    let (second, top) = split(domain, b'.');
    top.len() == 2 && COMMON.contains(&second)
}
/// RFC 6265 section 5.1.4.
fn covers(scope: &[u8], path: &[u8]) -> bool {
    path.strip_prefix(scope)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/") || scope.ends_with(b"/"))
}

impl Cookie {
    /// RFC 6265 sections 5.2 and 5.3. None for one that has to be ignored.
    fn read(field: &[u8], url: &Url, now: i64, dialect: Dialect) -> Option<Self> {
        let (pair, mut attributes) = split(field, b';');
        if !pair.contains(&b'=') {
            return None;
        }
        let (name, value) = split(pair, b'=');
        let (name, value) = (name.trim_ascii(), value.trim_ascii());
        if name.is_empty()
            || name.len() + value.len() > SIZE
            || pair.trim_ascii().iter().any(u8::is_ascii_control)
        {
            return None;
        }
        let own = match url.scheme {
            Scheme::Http => 80,
            Scheme::Https => 443,
            Scheme::Ftp => return None,
        };
        // The default path is the directory of the request.
        let dir = url.dir();
        let mut cookie = Self {
            host: url.host.clone(),
            port: Some(url.port).filter(|p| dialect == Dialect::Wget && *p != own),
            subdomains: false,
            path: dir
                .strip_suffix(b"/")
                .filter(|d| !d.is_empty())
                .unwrap_or(b"/")
                .to_vec(),
            secure: false,
            http_only: false,
            expires: None,
            name: name.to_vec(),
            value: value.to_vec(),
        };
        let mut age = None;
        let mut domain = false;
        while !attributes.is_empty() {
            let (one, rest) = split(attributes, b';');
            attributes = rest;
            let (key, value) = split(one, b'=');
            let value = value.trim_ascii();
            match key.trim_ascii().to_ascii_lowercase().as_slice() {
                b"secure" => cookie.secure = true,
                b"httponly" => cookie.http_only = true,
                b"path" if value.starts_with(b"/") && !value.iter().any(u8::is_ascii_control) => {
                    cookie.path = value.to_vec()
                }
                b"expires" => cookie.expires = date::parse(value).or(cookie.expires),
                b"max-age" => {
                    let number = std::str::from_utf8(value).ok().and_then(|v| v.parse().ok());
                    age = number.map(|n: i64| now.saturating_add(n)).or(age)
                }
                b"domain" => {
                    let name = value
                        .strip_prefix(b".")
                        .unwrap_or(value)
                        .to_ascii_lowercase();
                    if name.is_empty() {
                        continue;
                    }
                    domain = true;
                    if name == url.host {
                        cookie.subdomains = address(&name).is_none() && !shared(&name);
                    } else if below(&url.host, &name) && name.contains(&b'.') && !shared(&name) {
                        cookie.subdomains = true;
                        cookie.host = name;
                    } else {
                        return None;
                    }
                }
                _ => {}
            }
        }
        // Max-Age wins over Expires.
        cookie.expires = age.or(cookie.expires);
        if dialect == Dialect::Curl {
            cookie.expires = cookie
                .expires
                .map(|at| at.min(now.saturating_add(400 * 86400)));
        }
        // A plain connection cannot set, or replace, what only a secure one
        // may send. The two name prefixes promise more (RFC 6265bis).
        let prefix = |p: &[u8]| name.len() >= p.len() && name[..p.len()].eq_ignore_ascii_case(p);
        let refused = cookie.secure && !secure(url)
            || prefix(b"__Secure-") && !cookie.secure
            || prefix(b"__Host-") && (!cookie.secure || domain || cookie.path != b"/");
        (!refused).then_some(cookie)
    }

    /// One line of a cookie file.
    fn parse(line: &[u8], dialect: Dialect) -> Option<Self> {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let marked = Some(line)
            .filter(|_| dialect == Dialect::Curl)
            .and_then(|l| l.strip_prefix(b"#HttpOnly_"));
        let http_only = marked.is_some();
        let line = marked.unwrap_or(line);
        if line.starts_with(b"#") {
            return None;
        }
        let fields: Vec<&[u8]> = line.split(|b| *b == b'\t').collect();
        // A cookie with an empty value can lose the last field.
        let &[host, subdomains, path, secure, expires, name, ref value @ ..] = &fields[..] else {
            return None;
        };
        let value = match value {
            [] => b"".as_slice(),
            [value] => value,
            _ => return None,
        };
        let (host, port) = match address(host) {
            Some(_) => (host, None),
            None => split_port(host)?,
        };
        let host = host.strip_prefix(b".").unwrap_or(host).to_ascii_lowercase();
        let expires: i64 = std::str::from_utf8(expires).ok()?.parse().ok()?;
        let fits = |field: &[u8]| !field.iter().any(|b| b.is_ascii_control() || *b == b';');
        if host.is_empty() || name.is_empty() || !fits(name) || !fits(value) || !fits(path) {
            return None;
        }
        Some(Self {
            subdomains: subdomains.eq_ignore_ascii_case(b"TRUE")
                && address(&host).is_none()
                && !shared(&host),
            host,
            port,
            path: if path.starts_with(b"/") {
                path.to_vec()
            } else {
                b"/".to_vec()
            },
            secure: secure.eq_ignore_ascii_case(b"TRUE"),
            http_only,
            expires: (expires > 0).then_some(expires),
            name: name.to_vec(),
            value: value.to_vec(),
        })
    }

    fn live(&self, now: i64) -> bool {
        self.expires.is_none_or(|at| at > now)
    }
    fn applies(&self, url: &Url) -> bool {
        (self.host == url.host || self.subdomains && below(&url.host, &self.host))
            && self.port.is_none_or(|port| port == url.port)
            && covers(&self.path, url.path())
            && (!self.secure || secure(url))
    }
}
fn split_port(host: &[u8]) -> Option<(&[u8], Option<u16>)> {
    if !host.contains(&b':') {
        return Some((host, None));
    }
    let (host, port) = split(host, b':');
    Some((host, Some(std::str::from_utf8(port).ok()?.parse().ok()?)))
}

impl Jar {
    pub fn new(dialect: Dialect) -> Self {
        Self {
            dialect,
            cookies: Vec::new(),
        }
    }
    fn insert(&mut self, cookie: Cookie, now: i64) {
        self.cookies.retain(|old| {
            old.name != cookie.name
                || old.path != cookie.path
                || old.host != cookie.host
                || old.port != cookie.port
        });
        // An expired cookie only removes the one it names.
        if cookie.live(now) {
            if self.cookies.len() == LIMIT {
                self.cookies.remove(0);
            }
            self.cookies.push(cookie);
        }
    }
    /// Add the cookies of a file. Lines that hold none are skipped.
    pub fn load(&mut self, text: &[u8], now: i64) {
        for line in text.split(|b| *b == b'\n') {
            if let Some(cookie) = Cookie::parse(line, self.dialect) {
                self.insert(cookie, now);
            }
        }
    }
    /// Take the cookies that a reply from `url` sets.
    pub fn store(&mut self, url: &Url, reply: &Response, now: i64) {
        for field in reply.headers(b"Set-Cookie") {
            if let Some(cookie) = Cookie::read(field, url, now, self.dialect) {
                self.insert(cookie, now);
            }
        }
    }
    /// The Cookie field for a request, or None when no cookie applies.
    pub fn field(&self, url: &Url, now: i64) -> Option<Vec<u8>> {
        let mut sent: Vec<&Cookie> = self
            .cookies
            .iter()
            .rev()
            .filter(|c| c.live(now) && c.applies(url))
            .collect();
        // The longest path first, as RFC 6265 section 5.4 asks. The order
        // within a path is each reference's own.
        let curl = self.dialect == Dialect::Curl;
        sent.sort_by_key(|c| {
            std::cmp::Reverse((
                c.path.len(),
                c.port.is_some(),
                if curl { c.host.len() } else { 0 },
                if curl { c.name.len() } else { 0 },
            ))
        });
        let pairs: Vec<Vec<u8>> = sent
            .iter()
            .map(|c| [&c.name[..], b"=", &c.value].concat())
            .collect();
        (!pairs.is_empty()).then(|| pairs.join(&b"; "[..]))
    }
    /// The lines of a cookie file, newest first.
    pub fn lines(&self, session: bool, now: i64) -> Vec<u8> {
        let mut out = Vec::new();
        for c in self.cookies.iter().rev() {
            if !c.live(now) || c.expires.is_none() && !session {
                continue;
            }
            if c.http_only && self.dialect == Dialect::Curl {
                out.extend(b"#HttpOnly_");
            }
            if c.subdomains {
                out.push(b'.');
            }
            out.extend(&c.host);
            if let Some(port) = c.port {
                out.extend(format!(":{port}").bytes());
            }
            let flag = |on: bool| if on { "TRUE" } else { "FALSE" };
            out.extend(format!("\t{}\t", flag(c.subdomains)).bytes());
            out.extend(&c.path);
            let expires = c.expires.unwrap_or(0);
            out.extend(format!("\t{}\t{expires}\t", flag(c.secure)).bytes());
            out.extend(&c.name);
            out.push(b'\t');
            out.extend(&c.value);
            out.push(b'\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text.as_bytes()).unwrap()
    }
    fn jar(from: &str, fields: &[&str], dialect: Dialect) -> Jar {
        let mut text = b"HTTP/1.1 200 OK\r\n".to_vec();
        for field in fields {
            text.extend(format!("Set-Cookie: {field}\r\n").bytes());
        }
        text.extend(b"\r\n");
        let reply = Response::read(&mut &text[..], false, std::io::sink()).unwrap();
        let mut jar = Jar::new(dialect);
        jar.store(&url(from), &reply, 1000);
        jar
    }
    fn sent(jar: &Jar, to: &str) -> String {
        String::from_utf8(jar.field(&url(to), 1000).unwrap_or_default()).unwrap()
    }

    #[test]
    fn scope() {
        let fields = [
            "own=1",
            "wide=2; Domain=.example.test; Path=/",
            "deep=3; Path=/a/b",
            "safe=4; Secure; Path=/",
            "tld=5; Domain=test",
            "alien=6; Domain=other.test",
            "__Host-x=7; Secure; Path=/a",
            "old=8; Max-Age=0",
            "older=9; Expires=Thu, 01 Jan 1970 00:00:01 GMT",
        ];
        let jar = jar("https://www.example.test/a/page", &fields, Dialect::Curl);
        for (to, cookies) in [
            (
                "https://www.example.test/a/b/c",
                "deep=3; own=1; safe=4; wide=2",
            ),
            ("http://www.example.test/a/x", "own=1; wide=2"),
            ("http://www.example.test/ab", "wide=2"),
            ("http://api.example.test/a/", "wide=2"),
            ("http://notexample.test/", ""),
            ("http://example.test/", "wide=2"),
        ] {
            assert_eq!(sent(&jar, to), cookies, "{to}");
        }
    }

    #[test]
    fn no_cookie_for_a_public_suffix() {
        let fields = ["a=1; Domain=co.uk; Path=/", "b=2; Domain=site.co.uk"];
        let mut jar = jar("http://www.site.co.uk/", &fields, Dialect::Curl);
        jar.load(b".co.uk\tTRUE\t/\tFALSE\t0\tc\t3\n", 1000);
        assert_eq!(sent(&jar, "http://site.co.uk/"), "b=2");
        assert_eq!(sent(&jar, "http://other.co.uk/"), "");
    }

    #[test]
    fn plain_connections_cannot_set_secure_cookies() {
        let fields = ["a=1; Secure", "b=2"];
        let plain = jar("http://example.test/", &fields, Dialect::Curl);
        assert_eq!(sent(&plain, "https://example.test/"), "b=2");
        // Loopback traffic stays on the machine.
        let own = jar("http://localhost/", &fields, Dialect::Curl);
        assert_eq!(sent(&own, "http://localhost/"), "b=2; a=1");
    }

    #[test]
    fn files() {
        let fields = [
            "s=1",
            "k=2; Max-Age=50; HttpOnly",
            "far=3; Max-Age=99999999",
        ];
        let from = "http://example.test:8080/";
        let curl = jar(from, &fields, Dialect::Curl);
        let text = curl.lines(true, 1000);
        assert_eq!(
            String::from_utf8(text.clone()).unwrap(),
            "example.test\tFALSE\t/\tFALSE\t34561000\tfar\t3\n\
             #HttpOnly_example.test\tFALSE\t/\tFALSE\t1050\tk\t2\n\
             example.test\tFALSE\t/\tFALSE\t0\ts\t1\n"
        );
        let mut again = Jar::new(Dialect::Curl);
        again.load(&text, 1050);
        assert_eq!(again.field(&url(from), 1050).unwrap(), b"far=3; s=1");
        let wget = jar(from, &fields, Dialect::Wget);
        assert_eq!(
            String::from_utf8(wget.lines(false, 1000)).unwrap(),
            "example.test:8080\tFALSE\t/\tFALSE\t100000999\tfar\t3\n\
             example.test:8080\tFALSE\t/\tFALSE\t1050\tk\t2\n"
        );
        assert_eq!(sent(&wget, "http://example.test/"), "");
    }

    #[test]
    fn replies_cannot_add_lines_or_fields() {
        let jar = jar(
            "http://a.test/",
            &["a=b\tc", "d=e; Path=/\tx", "noise"],
            Dialect::Wget,
        );
        assert_eq!(jar.lines(true, 1000), b"a.test\tFALSE\t/\tFALSE\t0\td\te\n");
    }
}
