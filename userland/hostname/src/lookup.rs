//! hostname(1) THE FQDN, hosts(5), and resolv.conf(5).
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
use libbreenix::dns;
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
use std::net::Ipv4Addr;
use std::{fs, io, net::IpAddr};

#[derive(Default)]
struct Record {
    canonical: Vec<u8>,
    aliases: Vec<Vec<u8>>,
    addresses: Vec<Vec<u8>>,
}

impl Record {
    fn render(&self, field: &str) -> Vec<u8> {
        match field {
            "ip-address" => self.addresses.join(&b' '),
            "alias" => self.aliases.join(&b' '),
            "domain" => self
                .canonical
                .splitn(2, |&c| c == b'.')
                .nth(1)
                .unwrap_or_default()
                .to_vec(),
            _ => self.canonical.clone(),
        }
    }
}

fn fields(line: &[u8]) -> impl Iterator<Item = &[u8]> {
    line.split(|&b| b == b'#')
        .next()
        .unwrap_or_default()
        .split(u8::is_ascii_whitespace)
        .filter(|s| !s.is_empty())
}

fn hosts(data: &[u8], name: &[u8]) -> Option<Record> {
    let mut result = Record::default();
    for line in data.split(|&b| b == b'\n') {
        let mut words = fields(line);
        let Some(address) = words
            .next()
            .and_then(|s| std::str::from_utf8(s).ok()?.parse::<IpAddr>().ok())
        else {
            continue;
        };
        let Some(canonical) = words.next() else {
            continue;
        };
        let aliases: Vec<_> = words.collect();
        if !canonical.eq_ignore_ascii_case(name)
            && !aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
        {
            continue;
        }
        if result.canonical.is_empty() {
            result.canonical = canonical.to_vec();
        }
        for alias in aliases {
            if !result.aliases.iter().any(|a| a.eq_ignore_ascii_case(alias)) {
                result.aliases.push(alias.to_vec());
            }
        }
        let address = address.to_string().into_bytes();
        if !result.addresses.contains(&address) {
            result.addresses.push(address);
        }
    }
    (!result.canonical.is_empty()).then_some(result)
}

fn resolve(name: &[u8]) -> Option<Record> {
    if let Some(record) = hosts(&fs::read("/etc/hosts").unwrap_or_default(), name) {
        return Some(record);
    }
    lookup(name)
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
fn lookup(name: &[u8]) -> Option<Record> {
    let (canonical, addresses) = bu_sys::resolve_host(name).ok()?;
    let aliases = if name.eq_ignore_ascii_case(&canonical) {
        vec![]
    } else {
        vec![name.to_vec()]
    };
    Some(Record {
        canonical,
        aliases,
        addresses: addresses
            .into_iter()
            .map(|ip| ip.to_string().into_bytes())
            .collect(),
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
fn lookup(name: &[u8]) -> Option<Record> {
    let text = std::str::from_utf8(name).ok()?;
    if let Ok(address) = text.parse::<IpAddr>() {
        return Some(Record {
            canonical: name.to_vec(),
            addresses: vec![address.to_string().into_bytes()],
            aliases: vec![],
        });
    }
    let conf = fs::read("/etc/resolv.conf").unwrap_or_default();
    let server = conf
        .split(|&b| b == b'\n')
        .find_map(|line| {
            let mut words = fields(line);
            if words.next()? != b"nameserver" {
                return None;
            }
            Some(
                std::str::from_utf8(words.next()?)
                    .ok()?
                    .parse::<Ipv4Addr>()
                    .ok()?
                    .octets(),
            )
        })
        .or_else(dns::dhcp_nameserver)?;
    let answer = dns::resolve_all(text, server).ok()?;
    let canonical = answer.canonical[..answer.canonical_len].to_vec();
    let aliases = if name.eq_ignore_ascii_case(&canonical) {
        vec![]
    } else {
        vec![name.to_vec()]
    };
    let addresses = answer.answers[..answer.len]
        .iter()
        .map(|a| Ipv4Addr::from(a.addr).to_string().into_bytes())
        .collect();
    Some(Record {
        canonical,
        aliases,
        addresses,
    })
}

pub fn query(name: &[u8], field: &str) -> io::Result<Vec<u8>> {
    resolve(name)
        .map(|r| r.render(field))
        .ok_or_else(|| io::Error::other("Name or service not known"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn alias_selects_canonical_domain_and_all_addresses() {
        let v4 = Ipv4Addr::LOCALHOST;
        let v6 = Ipv6Addr::LOCALHOST;
        let table = format!("{v4} a.b.c A other # ignored\n{v6} a.b.c a\n");
        let record = hosts(table.as_bytes(), b"a").unwrap();
        assert_eq!(record.render("fqdn"), b"a.b.c");
        assert_eq!(record.render("domain"), b"b.c");
        assert_eq!(record.render("alias"), b"A other");
        assert_eq!(record.render("ip-address"), format!("{v4} {v6}").as_bytes());
    }

    #[test]
    fn suite_name_differs_from_its_canonical_name() {
        // The fqdn case sets this name in the guest, whose /etc/hosts holds
        // just this line. Printing the node name would not match the golden.
        let manifest = include_str!("../suite/manifest.json");
        let golden = include_bytes!("../suite/golden/fqdn.out");
        let row = manifest
            .lines()
            .find(|l| l.contains(r#""id": "fqdn""#))
            .unwrap();
        let name = row.split(r#""BTEST_HOST_INITIAL": ""#).nth(1).unwrap();
        let name = name.split('"').next().unwrap().as_bytes();
        let record = hosts(b"127.0.0.1 localhost\n", name).unwrap();
        assert_eq!(record.render("fqdn"), golden.trim_ascii_end());
        assert_ne!(name, golden.trim_ascii_end());
    }
}
