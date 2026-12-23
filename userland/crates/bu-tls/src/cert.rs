//! TLS server identity. Check proof of possession independently of the
//! caller's policy on path and hostname verification (RFC 8446 §4.4.3).
mod der;
mod signature;
mod store;
#[cfg(test)]
mod tests;

use der::Der;
use signature::{Algorithm, Key};
use std::io;
use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};
pub(crate) use store::{anchors, import};

pub(crate) fn verify(
    chain: &[Vec<u8>],
    host: &[u8],
    roots: Option<&[Vec<u8>]>,
    scheme: u16,
    message: &[u8],
    signature: &[u8],
) -> io::Result<()> {
    let bad = |s| io::Error::new(io::ErrorKind::InvalidData, s);
    let leaf = chain
        .first()
        .and_then(|der| Certificate::parse(der))
        .ok_or_else(|| bad("invalid server certificate"))?;
    let algorithm = match scheme {
        0x0403 if matches!(leaf.key, Key::Ec(key) if key.len() == 65) => Algorithm::Ec(256),
        0x0503 if matches!(leaf.key, Key::Ec(key) if key.len() == 97) => Algorithm::Ec(384),
        0x0804 => Algorithm::Pss(256),
        0x0805 => Algorithm::Pss(384),
        0x0806 => Algorithm::Pss(512),
        _ => return Err(bad("unsupported CertificateVerify algorithm")),
    };
    if !leaf.key.verifies(algorithm, message, signature) {
        return Err(bad("invalid TLS CertificateVerify signature"));
    }
    if let Some(anchors) = roots {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs() as i64;
        if !leaf.matches(host) {
            return Err(bad("certificate name mismatch"));
        }
        if !path(&leaf, &chain[1..], anchors, now) {
            return Err(bad("invalid or untrusted certificate chain"));
        }
    }
    Ok(())
}

struct Certificate<'a> {
    signed: &'a [u8],
    algorithm: &'a [u8],
    signature: &'a [u8],
    issuer: &'a [u8],
    subject: &'a [u8],
    start: i64,
    end: i64,
    key: Key<'a>,
    san: Option<&'a [u8]>,
    ca: bool,
    limit: u32,
    usage: u8,
    allowed: bool,
}

impl<'a> Certificate<'a> {
    fn parse(raw: &'a [u8]) -> Option<Self> {
        let mut cert = Der::sequence(raw)?;
        let start = cert.0;
        let mut tbs = cert.seq()?;
        let signed = &start[..start.len() - cert.0.len()];
        let algorithm = cert.seq()?.0;
        let signature = cert.aligned_bits()?;
        cert.end()?;
        let v3 = tbs.peek() == Some(0xa0);
        if v3 && tbs.read(0xa0)? != [2, 1, 2] {
            return None;
        }
        tbs.integer()?;
        if tbs.seq()?.0 != algorithm {
            return None;
        }
        let issuer = tbs.seq()?.0;
        if issuer.is_empty() {
            return None;
        }
        let mut validity = tbs.seq()?;
        let start = validity.time()?;
        let end = validity.time()?;
        validity.end()?;
        let subject = tbs.seq()?.0;
        let key = public_key(tbs.seq()?)?;
        let mut c = Self {
            signed,
            algorithm,
            signature,
            issuer,
            subject,
            start,
            end,
            key,
            san: None,
            ca: false,
            limit: u32::MAX,
            usage: 255,
            allowed: true,
        };
        if v3 && tbs.peek() == Some(0xa3) {
            c.extensions(Der::sequence(tbs.read(0xa3)?)?)?;
        }
        tbs.end()?;
        Some(c)
    }

    // RFC 5280 §4.2. Fail closed for unsupported critical extensions, and
    // constraints even if a non-conforming issuer marks them noncritical.
    fn extensions(&mut self, mut entries: Der<'a>) -> Option<()> {
        let mut seen = Vec::new();
        while entries.peek().is_some() {
            let mut ext = entries.seq()?;
            let oid = ext.oid()?;
            if seen.len() >= 128 || seen.contains(&oid) {
                return None;
            }
            seen.push(oid);
            let critical = ext.flag()?;
            let value = ext.read(4)?;
            ext.end()?;
            match oid {
                [85, 29, 19] => {
                    let mut bc = Der::sequence(value)?;
                    self.ca = bc.flag()?;
                    if self.ca && bc.peek().is_some() {
                        self.limit = bc.number()?;
                    }
                    bc.end()?;
                }
                [85, 29, 15] => {
                    let mut usage = Der(value);
                    let bits = usage.read(3)?;
                    usage.end()?;
                    if !(2..=3).contains(&bits.len())
                        || bits[0] > 7
                        || bits.last()? & ((1u8 << bits[0]) - 1) != 0
                    {
                        return None;
                    }
                    self.usage = bits[1];
                }
                [85, 29, 37] => {
                    let mut eku = Der::sequence(value)?;
                    let mut server = false;
                    while eku.peek().is_some() {
                        server |= matches!(
                            eku.oid()?,
                            b"\x2b\x06\x01\x05\x05\x07\x03\x01" | b"\x55\x1d\x25\x00"
                        );
                    }
                    self.allowed &= server;
                }
                [85, 29, 17] => self.san = Some(Der::sequence(value)?.0),
                [85, 29, 30 | 33 | 36 | 54] => self.allowed = false,
                _ if critical => self.allowed = false,
                _ => {}
            }
        }
        Some(())
    }

    fn matches(&self, host: &[u8]) -> bool {
        let host = host.strip_suffix(b".").unwrap_or(host);
        let ip = std::str::from_utf8(host)
            .ok()
            .and_then(|s| s.parse::<IpAddr>().ok());
        let Some(san) = self.san else {
            return false;
        };
        let mut names = Der(san);
        let mut found = false;
        while let Some(tag) = names.peek() {
            let Some(value) = names.read(tag) else {
                return false;
            };
            found |= match (tag, ip) {
                (0x82, None) => matches_dns(value, host),
                (0x87, Some(IpAddr::V4(addr))) => addr.octets() == value,
                (0x87, Some(IpAddr::V6(addr))) => addr.octets() == value,
                _ => false,
            };
        }
        found
    }

    fn valid(&self, now: i64) -> bool {
        self.allowed && self.start <= now && now <= self.end
    }

    fn issued_by(&self, issuer: &Self, now: i64, depth: u32, budget: &mut usize) -> bool {
        if self.issuer != issuer.subject
            || !issuer.ca
            || issuer.usage & 4 == 0
            || !issuer.valid(now)
            || issuer.limit < depth
            || *budget == 0
        {
            return false;
        }
        *budget -= 1;
        signature_algorithm(Der(self.algorithm))
            .is_some_and(|alg| issuer.key.verifies(alg, self.signed, self.signature))
    }
}

// A bounded search for a path from the leaf to a local trust anchor.
// Server-supplied certificates can be in arbitrary order after the leaf.
// Names must match byte-for-byte. A peer's self-signature confers no trust.
fn path(leaf: &Certificate<'_>, chain: &[Vec<u8>], anchors: &[Vec<u8>], now: i64) -> bool {
    if chain.len() > 15 || leaf.usage & 128 == 0 || !leaf.valid(now) {
        return false;
    }
    let intermediates: Vec<_> = chain
        .iter()
        .filter_map(|data| Certificate::parse(data))
        .collect();
    let roots: Vec<_> = anchors
        .iter()
        .filter_map(|data| Certificate::parse(data))
        .collect();
    let mut queue = std::collections::VecDeque::from([(leaf, 0)]);
    let mut seen = 0u16;
    let mut budget = 48;
    while let Some((child, depth)) = queue.pop_front() {
        if roots
            .iter()
            .any(|root| child.issued_by(root, now, depth, &mut budget))
        {
            return true;
        }
        for (i, parent) in intermediates.iter().enumerate() {
            if seen & (1 << i) == 0 && child.issued_by(parent, now, depth, &mut budget) {
                seen |= 1 << i;
                queue.push_back((parent, depth + u32::from(parent.subject != parent.issuer)));
            }
        }
    }
    false
}

// RFC 6125 §6.4. Require a subjectAltName and allow only a single,
// complete leftmost wildcard. Literal IP addresses use only iPAddress.
fn matches_dns(pattern: &[u8], host: &[u8]) -> bool {
    if host.len() > 253
        || !host.split(|&b| b == b'.').all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with(b"-")
                && !part.ends_with(b"-")
                && part.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        })
    {
        return false;
    }
    if let Some(suffix) = pattern.strip_prefix(b"*.") {
        return suffix.contains(&b'.')
            && host
                .splitn(2, |&b| b == b'.')
                .nth(1)
                .is_some_and(|rest| rest.eq_ignore_ascii_case(suffix));
    }
    host.eq_ignore_ascii_case(pattern)
}

const RSA: &[u8] = b"\x2a\x86\x48\x86\xf7\x0d\x01\x01";
fn optional_null(mut params: Der<'_>) -> Option<()> {
    if params.peek().is_some() && !params.read(5)?.is_empty() {
        return None;
    }
    params.end()
}

fn public_key(mut spki: Der<'_>) -> Option<Key<'_>> {
    let mut algorithm = spki.seq()?;
    let data = spki.aligned_bits()?;
    spki.end()?;
    match algorithm.oid()? {
        b"\x2a\x86\x48\xce\x3d\x02\x01" => {
            // RFC 5480 §2.1.1.1. Bind each curve OID to its point width.
            let width = match algorithm.oid()? {
                b"\x2a\x86\x48\xce\x3d\x03\x01\x07" => 65,
                b"\x2b\x81\x04\x00\x22" => 97,
                _ => return None,
            };
            if data.len() != width || data[0] != 4 {
                return None;
            }
            algorithm.end()?;
            Some(Key::Ec(data))
        }
        b"\x2a\x86\x48\x86\xf7\x0d\x01\x01\x01" => {
            optional_null(algorithm)?;
            let mut rsa = Der::sequence(data)?;
            let n = rsa.integer()?;
            let e = rsa.number()?;
            rsa.end()?;
            Some(Key::Rsa(n, e))
        }
        _ => None,
    }
}

fn sha2(mut id: Der<'_>) -> Option<usize> {
    let bits = match id
        .oid()?
        .strip_prefix(b"\x60\x86\x48\x01\x65\x03\x04\x02")?
    {
        [1] => 256,
        [2] => 384,
        [3] => 512,
        _ => return None,
    };
    optional_null(id)?;
    Some(bits)
}

fn signature_algorithm(mut alg: Der<'_>) -> Option<Algorithm> {
    let oid = alg.oid()?;
    if let Some(suffix) = oid.strip_prefix(b"\x2a\x86\x48\xce\x3d\x04\x03") {
        alg.end()?;
        return Some(Algorithm::Ec(match suffix {
            [2] => 256,
            [3] => 384,
            [4] => 512,
            _ => return None,
        }));
    }
    match oid.strip_prefix(RSA)? {
        [10] => {
            let mut params = alg.seq()?;
            alg.end()?;
            let bits = sha2(Der::sequence(params.read(0xa0)?)?)?;
            let mut mgf = Der::sequence(params.read(0xa1)?)?;
            if mgf.oid()?.strip_prefix(RSA)? != [8] || sha2(mgf.seq()?)? != bits {
                return None;
            }
            mgf.end()?;
            let mut salt = Der(params.read(0xa2)?);
            if salt.number()? as usize != bits / 8 {
                return None;
            }
            salt.end()?;
            params.end()?;
            Some(Algorithm::Pss(bits))
        }
        suffix => {
            optional_null(alg)?;
            Some(Algorithm::Pkcs1(match suffix {
                [11] => 256,
                [12] => 384,
                [13] => 512,
                _ => return None,
            }))
        }
    }
}
