//! Where a request connects: the server, a stand-in for it, or an HTTP
//! proxy. Also which protocols a transfer may use.
use super::*;
use bu_http::{auth::basic_field, url::Scheme};
use std::net::Ipv4Addr;

pub(crate) struct Proxy {
    pub(crate) host: Vec<u8>,
    pub(crate) port: u16,
    /// The Proxy-Authorization value.
    pub(crate) login: Option<Vec<u8>>,
}

fn variable(names: &[&str]) -> Option<Vec<u8>> {
    let found = names.iter().find_map(std::env::var_os);
    found.map(|v| v.as_bytes().to_vec())
}

/// The proxy for a URL: -x, or the environment, unless a list exempts it.
pub(crate) fn proxy(opts: &Options, url: &Url) -> Result<Option<Proxy>> {
    let given = opts.get("proxy").map(<[u8]>::to_vec);
    if url.scheme == Scheme::Ftp && given.is_none() {
        return Ok(None);
    }
    // A web server's CGI program gets a request's Proxy field as HTTP_PROXY,
    // so only the small spelling counts for http.
    let raw = given.or_else(|| match url.scheme {
        Scheme::Https => variable(&["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]),
        _ => variable(&["http_proxy", "all_proxy", "ALL_PROXY"]),
    });
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    let exempt = opts.get("noproxy").map(<[u8]>::to_vec);
    let exempt = exempt.or_else(|| variable(&["no_proxy", "NO_PROXY"]));
    if exempt.is_some_and(|list| matches(&list, &url.host)) {
        return Ok(None);
    }
    if url.scheme == Scheme::Ftp {
        return Err((1, "FTP and TFTP through a proxy are unsupported"));
    }
    let scheme = raw.windows(3).position(|w| w == b"://").map(|i| &raw[..i]);
    if scheme.is_some_and(|s| !s.eq_ignore_ascii_case(b"http")) {
        return Err((7, "Unsupported proxy scheme"));
    }
    let proxy = Url::parse(&raw).map_err(|_| (5, "Could not resolve proxy: invalid name"))?;
    let after = proxy.authority.rsplit(|b| *b == b']').next();
    let port = if after.unwrap_or_default().contains(&b':') {
        proxy.port
    } else {
        1080
    };
    let decode = bu_http::url::decode;
    let login = match (opts.get("proxy-user"), &proxy.login) {
        (Some(login), _) if login.contains(&b':') => Some(login.to_vec()),
        (Some(user), _) => {
            let secret = password().map_err(|_| (2, "cannot read password from terminal"))?;
            Some([user, b":", &secret].concat())
        }
        (None, Some(login)) => {
            let (user, secret) = split(login, b':');
            Some([&decode(user)[..], b":", &decode(secret)].concat())
        }
        (None, None) => None,
    };
    Ok(Some(Proxy {
        host: proxy.host,
        port,
        login: login.as_deref().map(basic_field),
    }))
}

/// Whether a list such as "localhost,.example.com,127.0.0.0/8" names a host.
fn matches(list: &[u8], host: &[u8]) -> bool {
    if list.trim_ascii() == b"*" {
        return true;
    }
    let address = |text: &[u8]| std::str::from_utf8(text).ok()?.parse::<Ipv4Addr>().ok();
    list.split(|b| matches!(b, b',' | b' ' | b'\t'))
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            if let Some(ip) = address(host) {
                let (net, bits) = split(entry, b'/');
                let bits = match bits {
                    b"" => Some(32),
                    _ => std::str::from_utf8(bits).ok().and_then(|b| b.parse().ok()),
                };
                let mask = match bits {
                    Some(0) => 0,
                    Some(bits @ 1..=32) => u32::MAX << (32 - bits),
                    _ => return false,
                };
                return address(net)
                    .is_some_and(|net| u32::from(net) & mask == u32::from(ip) & mask);
            }
            let entry = entry
                .strip_prefix(b".")
                .unwrap_or(entry)
                .to_ascii_lowercase();
            host.strip_suffix(&entry[..])
                .is_some_and(|rest| rest.is_empty() || rest.ends_with(b"."))
        })
}

/// The host and the port to connect to without a proxy. The first
/// --connect-to that matches HOST1:PORT1 gives them, and an empty part
/// matches or keeps anything.
pub(crate) fn direct(opts: &Options, url: &Url) -> Result<(Vec<u8>, u16)> {
    const BAD: Error = (2, "option --connect-to: is badly used here");
    for value in opts.all("connect-to") {
        let mut rest = value;
        let mut part = || {
            let part = match rest.strip_prefix(b"[") {
                Some(inner) => {
                    let (host, tail) = split(inner, b']');
                    rest = tail.strip_prefix(b":").unwrap_or(tail);
                    host
                }
                None => {
                    let (part, tail) = split(rest, b':');
                    rest = tail;
                    part
                }
            };
            part.to_ascii_lowercase()
        };
        let (from, port, to, new) = (part(), part(), part(), part());
        let number = |text: &[u8]| match text {
            b"" => Ok(url.port),
            _ => std::str::from_utf8(text)
                .ok()
                .and_then(|p| p.parse().ok())
                .ok_or(BAD),
        };
        if (from.is_empty() || from == url.host) && number(&port)? == url.port {
            let host = if to.is_empty() { url.host.clone() } else { to };
            return Ok((host, number(&new)?));
        }
    }
    Ok((url.host.clone(), url.port))
}

/// The protocols that a list such as "=https" or "-all,http" leaves.
fn listed(list: &[u8], name: &str) -> bool {
    let mut allowed = true;
    for entry in list.split(|b| *b == b',') {
        let (sign, word) = match entry.split_first() {
            Some((sign @ (b'+' | b'-' | b'='), word)) => (*sign, word),
            _ => (b'+', entry),
        };
        let hit = word.eq_ignore_ascii_case(name.as_bytes()) || word.eq_ignore_ascii_case(b"all");
        match sign {
            b'=' => allowed = hit,
            b'-' => allowed &= !hit,
            _ => allowed |= hit,
        }
    }
    allowed
}
pub(crate) fn permitted(opts: &Options, name: &str, redirect: bool) -> Result<()> {
    let fits = |key| opts.get(key).is_none_or(|list| listed(list, name));
    if fits("proto") && (!redirect || fits("proto-redir")) {
        return Ok(());
    }
    let place = if redirect { " (in redirect)" } else { "" };
    Err(message(1, format!("Protocol \"{name}\" disabled{place}")))
}

#[test]
fn exemptions() {
    for (list, host, exempt) in [
        ("*", "example.test", true),
        ("foo, .example.test", "example.test", true),
        ("EXAMPLE.test", "www.example.test", true),
        ("ample.test", "example.test", false),
        ("127.0.0.0/8", "127.0.0.1", true),
        ("127.0.0.0/33", "127.0.0.1", false),
        ("127.0.0.1", "127.0.0.2", false),
        ("", "example.test", false),
    ] {
        assert_eq!(matches(list.as_bytes(), host.as_bytes()), exempt, "{list}");
    }
}
#[test]
fn protocols() {
    for (list, http, https) in [
        ("=https", false, true),
        ("-http", false, true),
        ("-all,http", true, false),
        ("=bogus", false, false),
        ("ftp", true, true),
    ] {
        assert_eq!(listed(list.as_bytes(), "http"), http, "{list}");
        assert_eq!(listed(list.as_bytes(), "https"), https, "{list}");
    }
}
