//! TLS 1.3 client (RFC 8446).
#![forbid(unsafe_code)]
#[cfg(test)]
mod tests;

use std::io::{self, Read, Write};
// Safe, portable portions of Breenix's FIPS 197, SP 800-38D, RFC 8439,
// and RFC 7748 implementations, kept self-contained for the portable core.
mod aes;
mod cert;
mod chacha;
mod client;
mod poly1305;
mod record;
mod x25519;
pub use client::Client;
#[cfg(any(test, feature = "fixture"))]
pub mod fixture;
use record::*;
use x25519::{x25519, x25519_basepoint};

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}
fn ensure(ok: bool) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(invalid("invalid TLS 1.3 message"))
    }
}
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    // Lengths are public. Keep the accumulator opaque through every iteration.
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .fold(0u8, |v, (x, y)| std::hint::black_box(v | (x ^ y)))
            == 0
}

fn take<'a>(s: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    let (part, rest) = s
        .split_at_checked(n)
        .ok_or_else(|| invalid("truncated TLS message"))?;
    *s = rest;
    Ok(part)
}
fn number(s: &mut &[u8], n: usize) -> io::Result<usize> {
    Ok(take(s, n)?.iter().fold(0, |a, b| 256 * a + usize::from(*b)))
}
fn vector<'a>(s: &mut &'a [u8], n: usize) -> io::Result<&'a [u8]> {
    let len = number(s, n)?;
    take(s, len)
}
fn sized(n: usize, b: &[u8]) -> Vec<u8> {
    let mut out = b.len().to_be_bytes()[std::mem::size_of::<usize>() - n..].to_vec();
    out.extend(b);
    out
}
fn message(t: u8, b: &[u8]) -> Vec<u8> {
    let mut out = vec![t];
    out.extend(sized(3, b));
    out
}
fn extension(t: u16, b: &[u8]) -> Vec<u8> {
    let mut out = t.to_be_bytes().to_vec();
    out.extend(sized(2, b));
    out
}
fn random() -> io::Result<[u8; 32]> {
    let mut key = [0; 32];
    if bu_sys::random_bytes(&mut key)? != 32 {
        return Err(io::Error::other("short random read"));
    }
    Ok(key)
}
fn plain(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    w.write_all(&[22, 3, 3])?;
    w.write_all(&sized(2, body))?;
    w.flush()
}
fn client_hello(host: &[u8], public: &[u8; 32]) -> io::Result<Vec<u8>> {
    ensure((1..=253).contains(&host.len()) && host.is_ascii() && !host.contains(&0))?;
    let mut hello = vec![3, 3];
    hello.extend(random()?);
    hello.extend([0, 0, 4, 19, 3, 19, 1, 1, 0]);
    let mut ext = extension(43, &[2, 3, 4]);
    ext.extend(extension(10, &[0, 2, 0, 29]));
    ext.extend(extension(51, &sized(2, &extension(29, public))));
    ext.extend(extension(
        13,
        &[0, 14, 4, 3, 8, 4, 8, 5, 8, 6, 4, 1, 5, 1, 6, 1],
    ));
    if std::str::from_utf8(host)
        .unwrap()
        .parse::<std::net::IpAddr>()
        .is_err()
    {
        let mut name = vec![0];
        name.extend(sized(2, host));
        ext.extend(extension(0, &sized(2, &name)));
    }
    hello.extend(sized(2, &ext));
    Ok(message(1, &hello))
}

fn server_hello(mut body: &[u8]) -> io::Result<(u16, [u8; 32])> {
    ensure(number(&mut body, 2)? == 0x303)?;
    take(&mut body, 32)?;
    ensure(vector(&mut body, 1)?.is_empty())?;
    let suite = number(&mut body, 2)? as u16;
    ensure(matches!(suite, AES | CHACHA) && number(&mut body, 1)? == 0)?;
    let mut ext = vector(&mut body, 2)?;
    ensure(body.is_empty())?;
    let mut version = false;
    let mut share = None;
    while !ext.is_empty() {
        let t = number(&mut ext, 2)?;
        let mut val = vector(&mut ext, 2)?;
        match t {
            43 if !version && val == [3, 4] => version = true,
            51 if share.is_none() => {
                ensure(number(&mut val, 2)? == 29)?;
                share = Some(
                    vector(&mut val, 2)?
                        .try_into()
                        .map_err(|_| invalid("invalid X25519 key"))?,
                );
                ensure(val.is_empty())?;
            }
            _ => return Err(invalid("unexpected ServerHello extension")),
        }
    }
    ensure(version)?;
    Ok((suite, share.ok_or_else(|| invalid("missing key share"))?))
}

// The entire transcript, including DER, is capped at 1 MiB. A record can
// contain several messages, but a change of keys must end at its boundary.
const LIMIT: usize = 1024 * 1024;
fn complete(bytes: &[u8]) -> io::Result<Option<usize>> {
    if bytes.len() < 4 {
        return Ok(None);
    }
    let end = 4 + number(&mut &bytes[1..], 3)?;
    ensure(end <= LIMIT)?;
    Ok((bytes.len() >= end).then_some(end))
}
#[derive(Default)]
struct Handshake {
    log: Vec<u8>,
    pending: Vec<u8>,
}
impl Handshake {
    fn next(
        &mut self,
        r: &mut impl Read,
        keys: Option<&mut Traffic>,
        expected: u8,
    ) -> io::Result<Vec<u8>> {
        self.next_one_of(r, keys, &[expected])
    }
    fn next_one_of(
        &mut self,
        r: &mut impl Read,
        mut keys: Option<&mut Traffic>,
        expected: &[u8],
    ) -> io::Result<Vec<u8>> {
        loop {
            if let Some(n) = complete(&self.pending)? {
                ensure(expected.contains(&self.pending[0]) && self.log.len() + n <= LIMIT)?;
                return Ok(self.pending.drain(..n).collect());
            }
            let data = if let Some(k) = &mut keys {
                let (t, data) = k.recv(r, true)?;
                ensure(t == 22 && !data.is_empty())?;
                data
            } else {
                let (h, data) = frame(r)?;
                ensure(h[0] == 22 && data.len() <= 16384)?;
                data
            };
            self.pending.extend(data)
        }
    }
}

fn certificates(mut body: &[u8]) -> io::Result<Vec<Vec<u8>>> {
    ensure(vector(&mut body, 1)?.is_empty())?;
    let mut list = vector(&mut body, 3)?;
    ensure(body.is_empty() && !list.is_empty())?;
    let mut chain = Vec::new();
    while !list.is_empty() {
        ensure(chain.len() < 12)?;
        let der = vector(&mut list, 3)?;
        ensure(!der.is_empty() && vector(&mut list, 2)?.is_empty())?;
        chain.push(der.to_vec());
    }
    Ok(chain)
}
fn signed(log: &[u8]) -> Vec<u8> {
    let mut signed = vec![32; 64];
    signed.extend(b"TLS 1.3, server CertificateVerify\0");
    signed.extend(hash(log));
    signed
}
struct Schedule {
    client: Traffic,
    server: Traffic,
    master: [u8; 32],
}
impl Schedule {
    fn new(suite: u16, shared: [u8; 32], log: &[u8]) -> io::Result<Self> {
        ensure(!ct_eq(&shared, &[0; 32]))?;
        let early = hmac(&[0; 32], &[0; 32]);
        let hs = hmac(&derive(&early, b"derived", &[]), &shared);
        Ok(Self {
            client: Traffic::new(suite, derive(&hs, b"c hs traffic", log)),
            server: Traffic::new(suite, derive(&hs, b"s hs traffic", log)),
            master: hmac(&derive(&hs, b"derived", &[]), &[0; 32]),
        })
    }
    fn application(&self, suite: u16, log: &[u8]) -> (Traffic, Traffic) {
        (
            Traffic::new(suite, derive(&self.master, b"c ap traffic", log)),
            Traffic::new(suite, derive(&self.master, b"s ap traffic", log)),
        )
    }
}
