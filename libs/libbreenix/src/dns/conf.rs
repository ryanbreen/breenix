//! resolv.conf(5), as far as a lookup here uses it: the servers, the search
//! list, and `ndots`. Pure code, which gets the file line by line.

use core::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};

use super::DNS_PORT;

pub const SERVERS: usize = 3;
/// How many domains are searched.
const DOMAINS: usize = 6;
/// The longest name, as text.
const NAME: usize = 255;

/// A domain name of up to 255 bytes.
#[derive(Clone, Copy)]
pub struct Domain {
    bytes: [u8; NAME],
    len: u8,
}

impl Domain {
    /// `parts` one behind the other, if they fit.
    fn of(parts: &[&[u8]]) -> Option<Self> {
        let mut domain = Self { bytes: [0; NAME], len: 0 };
        for part in parts {
            let at = usize::from(domain.len);
            domain.bytes.get_mut(at..at + part.len())?.copy_from_slice(part);
            domain.len += part.len() as u8;
        }
        Some(domain)
    }

    pub fn text(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

pub struct Config {
    servers: [Option<SocketAddr>; SERVERS],
    search: [Option<Domain>; DOMAINS],
    /// How many dots let a name be tried as it is first.
    ndots: usize,
}

/// `text` as an address. One of IPv6 can have its link behind it, which `scope`
/// gives the number of.
pub fn address(text: &str, port: u16, scope: impl FnOnce(&str) -> Option<u32>) -> Option<SocketAddr> {
    let Some((addr, zone)) = text.split_once('%') else {
        return text.parse::<IpAddr>().ok().map(|addr| (addr, port).into());
    };
    let (addr, zone): (Ipv6Addr, _) = (addr.parse().ok()?, zone.parse().ok().or_else(|| scope(zone))?);
    Some(SocketAddrV6::new(addr, port, 0, zone).into())
}

impl Config {
    pub const fn new() -> Self {
        Self { servers: [None; SERVERS], search: [None; DOMAINS], ndots: 1 }
    }

    /// Take in the words of a line.
    pub fn line<'a>(&mut self, mut words: impl Iterator<Item = &'a [u8]>, scope: impl FnOnce(&str) -> Option<u32>) {
        match words.next() {
            Some(b"nameserver") => {
                let server = words.next().and_then(|word| address(core::str::from_utf8(word).ok()?, DNS_PORT, scope));
                if let (Some(free), Some(_)) = (self.servers.iter_mut().find(|slot| slot.is_none()), server) {
                    *free = server;
                }
            }
            // The last line of the two counts.
            Some(keyword @ (b"search" | b"domain")) => {
                self.search = [None; DOMAINS];
                let most = if keyword == b"domain" { 1 } else { DOMAINS };
                for (slot, word) in self.search.iter_mut().zip(words.take(most)) {
                    *slot = Domain::of(&[word.strip_suffix(b".").unwrap_or(word)]);
                }
            }
            Some(b"options") => {
                for word in words {
                    let ndots = word.strip_prefix(b"ndots:").and_then(|n| core::str::from_utf8(n).ok()?.parse().ok());
                    self.ndots = ndots.map_or(self.ndots, |ndots: usize| ndots.min(15));
                }
            }
            _ => {}
        }
    }

    pub fn servers(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        self.servers.iter().flatten().copied()
    }

    /// The names to ask for `name`, in turn: itself, and with each domain of
    /// the search list. A name with enough dots goes first as it is, and the
    /// others last. One that ends with a dot is whole.
    pub fn names(&self, name: &[u8]) -> impl Iterator<Item = Domain> + '_ {
        let (own, whole) = name.strip_suffix(b".").map_or((name, false), |own| (own, true));
        let own = Domain::of(&[own]);
        let first = whole || name.iter().filter(|byte| **byte == b'.').count() >= self.ndots;
        let searched = self.search.iter().flatten().filter(move |_| !whole).filter_map(move |domain| {
            // The root in the list is the name as it is, which has its turn.
            Domain::of(&[own.as_ref()?.text(), b".", domain.text()]).filter(|_| domain.len != 0)
        });
        own.filter(|_| first).into_iter().chain(searched).chain(own.filter(|_| !first))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Config {
        let mut config = Config::new();
        for line in text.lines() {
            config.line(line.split_ascii_whitespace().map(str::as_bytes), |zone| (zone == "eth0").then_some(2));
        }
        config
    }

    fn names(config: &Config, name: &str) -> Vec<String> {
        config.names(name.as_bytes()).map(|name| String::from_utf8(name.text().to_vec()).unwrap()).collect()
    }

    #[test]
    fn servers_of_both_kinds_and_the_search_list() {
        let config = read("# x\nnameserver 192.0.2.1\nnameserver bad\nnameserver fe80::1%eth0\nnameserver fe80::1%lost\n\
            nameserver 2001:db8::1\nnameserver 192.0.2.9\nsearch a.test. b.test\noptions rotate ndots:2 ndots:x\n");
        let servers: Vec<_> = config.servers().map(|server| server.to_string()).collect();
        assert_eq!(servers, ["192.0.2.1:53", "[fe80::1%2]:53", "[2001:db8::1]:53"]);
        assert_eq!(names(&config, "host"), ["host.a.test", "host.b.test", "host"]);
        assert_eq!(names(&config, "w.x.y"), ["w.x.y", "w.x.y.a.test", "w.x.y.b.test"]);
        assert_eq!(names(&config, "host."), ["host"]);
        assert_eq!(names(&read("search a.test b.test\ndomain c.test d.test"), "host"), ["host.c.test", "host"]);
        assert_eq!(names(&read("search ."), "host"), ["host"]);
        assert_eq!(names(&read(""), "host.test"), ["host.test"]);
        // What gets too long with a domain is asked for without.
        let long = ["x".repeat(63); 3].map(|label| label + ".").concat() + &"y".repeat(60);
        assert_eq!(names(&read("search domain.test"), &long), [long.clone()]);
        assert_eq!(names(&read("search domain.test"), &"z".repeat(300)), [""; 0]);
    }
}
