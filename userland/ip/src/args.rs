//! Words of a command line, and the diagnostics ip(8) gives for bad ones.
use bu_netcfg::{refuse, Result};
use std::io;
use std::net::IpAddr;

pub const INET: u8 = 2;
pub const INET6: u8 = 10;
pub const LINK: u8 = 17;
pub const BRIDGE: u8 = 7;

/// A command line, read one word at a time.
#[derive(Clone)]
pub struct Words<'a>(pub &'a [&'a [u8]]);
impl<'a> Words<'a> {
    pub fn next(&mut self) -> Option<&'a [u8]> {
        let (first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }
    pub fn peek(&self) -> Option<&'a [u8]> {
        self.0.first().copied()
    }
    /// The value of the option just read.
    pub fn value(&mut self) -> Result<&'a [u8]> {
        self.next().ok_or_else(incomplete)
    }
    pub fn on_off(&mut self, option: &str) -> Result<bool> {
        match self.value()? {
            b"on" => Ok(true),
            b"off" => Ok(false),
            word => Err(say(
                &[
                    b"Error: argument of \"",
                    option.as_bytes(),
                    b"\" must be \"on\" or \"off\", not \"",
                    word,
                    b"\"",
                ],
                1,
            )),
        }
    }
    /// A number the reference refuses with `why`.
    pub fn number(&mut self, why: &str) -> Result<u32> {
        let word = self.value()?;
        number(word).ok_or_else(|| wrong(word, why))
    }
}

pub fn say(parts: &[&[u8]], status: u8) -> io::Error {
    refuse([parts.concat(), b"\n".into()].concat(), status)
}
pub fn incomplete() -> io::Error {
    refuse("Command line is not complete. Try option \"help\"\n", 255)
}
pub fn wrong(word: &[u8], why: &str) -> io::Error {
    say(
        &[
            b"Error: argument \"",
            word,
            b"\" is wrong: ",
            why.as_bytes(),
        ],
        255,
    )
}
pub fn garbage(option: &str, word: &[u8]) -> io::Error {
    say(
        &[
            b"Error: either \"",
            option.as_bytes(),
            b"\" is duplicate, or \"",
            word,
            b"\" is garbage.",
        ],
        255,
    )
}
/// Set an option that may be given once.
pub fn once<T>(slot: &mut Option<T>, option: &str, word: &[u8], value: T) -> Result<()> {
    if slot.is_some() {
        return Err(say(
            &[
                b"Error: duplicate \"",
                option.as_bytes(),
                b"\": \"",
                word,
                b"\" is the second value.",
            ],
            255,
        ));
    }
    *slot = Some(value);
    Ok(())
}
pub fn unknown(word: &[u8], object: &str) -> io::Error {
    say(
        &[
            b"Command \"",
            word,
            b"\" is unknown, try \"ip ",
            object.as_bytes(),
            b" help\".",
        ],
        255,
    )
}
/// The name of an interface for `option`: not empty, with no blank or slash,
/// and at most `most` bytes.
pub fn interface<'a>(word: &'a [u8], option: &str, most: usize) -> Result<&'a [u8]> {
    let bad = |b: &u8| *b == b'/' || b.is_ascii_whitespace();
    if word.is_empty() || word.len() > most || word.iter().any(bad) {
        return Err(wrong(word, &format!("{option} not a valid ifname")));
    }
    Ok(word)
}
/// The longest interface name, one less than IFNAMSIZ of netdevice(7).
pub const LONGEST: usize = 15;
pub fn no_device(name: &[u8]) -> io::Error {
    say(&[b"Cannot find device \"", name, b"\""], 1)
}
/// A change that the kernel cannot be asked for without netlink(7).
pub fn unsupported() -> io::Error {
    refuse("RTNETLINK answers: Operation not supported\n", 2)
}

/// A number as strtoul(3) reads it in base 0: decimal, 0x hexadecimal, or
/// octal after a leading zero.
pub fn number(word: &[u8]) -> Option<u32> {
    match word {
        [b'0', b'x' | b'X', rest @ ..] => digits(rest, 16),
        [b'0', rest @ ..] if !rest.is_empty() => digits(rest, 8),
        _ => digits(word, 10),
    }
}
/// A number in one base, with no sign.
pub fn digits(word: &[u8], radix: u32) -> Option<u32> {
    let s = std::str::from_utf8(word).ok()?;
    if s.starts_with('+') {
        return None;
    }
    u32::from_str_radix(s, radix).ok()
}
/// Two numbers joined by `by`, or one for both.
pub fn pair(word: &[u8], by: u8) -> Option<(u32, u32)> {
    match word.iter().position(|&b| b == by) {
        Some(i) => Some((number(&word[..i])?, number(&word[i + 1..])?)),
        None => number(word).map(|n| (n, n)),
    }
}

/// An address and prefix length. `whole` is off when a length was given.
/// `default`, `any`, and `all` have no family unless the command line names
/// one, and then `any` and `all` take every address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prefix {
    pub family: u8,
    pub bytes: Vec<u8>,
    pub len: u8,
    pub whole: bool,
    pub every: bool,
}
pub fn octets(ip: IpAddr) -> Vec<u8> {
    match ip {
        IpAddr::V4(a) => a.octets().into(),
        IpAddr::V6(a) => a.octets().into(),
    }
}
pub fn address(bytes: &[u8]) -> Option<IpAddr> {
    if let Ok(v) = <[u8; 4]>::try_from(bytes) {
        return Some(v.into());
    }
    <[u8; 16]>::try_from(bytes).ok().map(Into::into)
}
/// Whether two addresses agree in their first `len` bits.
pub fn same(a: &[u8], b: &[u8], len: u8) -> bool {
    let (whole, rest) = (len as usize / 8, len % 8);
    a.len() == b.len()
        && a.get(..whole) == b.get(..whole)
        && (rest == 0
            || a.get(whole)
                .zip(b.get(whole))
                .is_some_and(|(x, y)| (x ^ y) >> (8 - rest) == 0))
}
impl Prefix {
    /// Read ADDRESS[/LENGTH]. An IPv4 address may leave out trailing zero
    /// octets when a length follows. `family` is 0 for either one.
    fn read(word: &[u8], family: u8) -> Option<Self> {
        let (text, length) = match word.iter().position(|&b| b == b'/') {
            Some(i) => (&word[..i], Some(&word[i + 1..])),
            None => (word, None),
        };
        let bytes = match bu_inet::parse_ip(text) {
            Some(ip) => octets(ip),
            None if family != INET6 && !text.contains(&b':') => short(text)?,
            None => return None,
        };
        let kind = if bytes.len() == 4 { INET } else { INET6 };
        let most = bytes.len() as u8 * 8;
        let len = match length {
            None => most,
            // A mask in place of a length, as 255.0.0.0.
            Some(m) if kind == INET && m.contains(&b'.') => {
                let mask = u32::from_be_bytes(octets(bu_inet::parse_ip(m)?).try_into().ok()?);
                (mask.leading_ones() == mask.count_ones()).then_some(mask.leading_ones() as u8)?
            }
            Some(n) => number(n).filter(|&n| n <= most.into())? as u8,
        };
        (matches!(family, 0 | LINK) || family == kind).then_some(Self {
            family: kind,
            bytes,
            len,
            whole: length.is_none(),
            every: false,
        })
    }
    fn expected(word: &[u8], family: u8, what: &str) -> io::Error {
        let kind = match family {
            INET => "inet",
            INET6 => "inet6",
            _ => "any valid",
        };
        say(
            &[
                b"Error: ",
                kind.as_bytes(),
                b" ",
                what.as_bytes(),
                b" is expected rather than \"",
                word,
                b"\".",
            ],
            1,
        )
    }
    /// A prefix, or `default`, `any`, or `all` for the zero-length one.
    pub fn parse(word: &[u8], family: u8) -> Result<Self> {
        if matches!(word, b"default" | b"any" | b"all") {
            let kind = if family == INET6 { INET6 } else { family };
            let size = if kind == INET6 { 16 } else { 4 };
            return Ok(Self {
                family: kind,
                bytes: vec![0; size],
                len: 0,
                whole: false,
                every: kind == 0 && word != b"default",
            });
        }
        Self::read(word, family).ok_or_else(|| Self::expected(word, family, "prefix"))
    }
    /// An address with no length.
    pub fn address(word: &[u8], family: u8) -> Result<Self> {
        Self::read(word, family)
            .filter(|p| p.whole)
            .ok_or_else(|| Self::expected(word, family, "address"))
    }
    pub fn contains(&self, bytes: &[u8]) -> bool {
        self.family == 0 || same(&self.bytes, bytes, self.len)
    }
    /// Whether this may choose an address of a family. A length of 0 takes
    /// every address of its own family and none of another.
    pub fn suits(&self, family: u8) -> bool {
        self.family == 0 || self.family == family
    }
}
/// An IPv4 address with trailing octets left out: 127, or 127.5.
fn short(text: &[u8]) -> Option<Vec<u8>> {
    let mut bytes = vec![];
    for octet in text.split(|&b| b == b'.') {
        if octet.is_empty() || !octet.iter().all(u8::is_ascii_digit) {
            return None;
        }
        bytes.push(std::str::from_utf8(octet).ok()?.parse().ok()?);
    }
    (bytes.len() < 4).then(|| {
        bytes.resize(4, 0);
        bytes
    })
}

/// A hardware address: hexadecimal octets with colons, or an IP address for
/// a tunnel.
pub fn hardware(word: &[u8]) -> Result<Vec<u8>> {
    let bad = || say(&[b"\"", word, b"\" is invalid lladdr."], 1);
    if word.contains(&b'.') {
        return bu_inet::parse_ip(word).map(octets).ok_or_else(bad);
    }
    word.split(|&b| b == b':')
        .map(|p| {
            std::str::from_utf8(p)
                .ok()
                .filter(|s| (1..=2).contains(&s.len()) && !s.starts_with('+'))
                .and_then(|s| u8::from_str_radix(s, 16).ok())
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        let read = |s: &str| Prefix::read(s.as_bytes(), 0).map(|p| (p.bytes, p.len, p.whole));
        assert_eq!(read("127/8"), Some((vec![127, 0, 0, 0], 8, false)));
        assert_eq!(read("127.5/16"), Some((vec![127, 5, 0, 0], 16, false)));
        assert_eq!(read("127.0.0.1"), Some((vec![127, 0, 0, 1], 32, true)));
        assert_eq!(read("::1").map(|p| p.1), Some(128));
        for bad in ["", "127.0.0.1/33", "127..1/8", "::1/129", "127.0.0.1/", "x"] {
            assert_eq!(read(bad), None, "{bad}");
        }
        assert!(same(&[127, 5, 0, 1], &[127, 5, 7, 1], 21));
        assert!(!same(&[127, 5, 0, 1], &[127, 5, 8, 1], 21));
    }

    #[test]
    fn numbers_and_hardware_addresses() {
        assert_eq!(
            (number(b"0x10"), number(b"010"), number(b"10")),
            (Some(16), Some(8), Some(10))
        );
        assert_eq!(
            (number(b"+1"), number(b"0x+1"), number(b"")),
            (None, None, None)
        );
        assert_eq!(hardware(b"2:0:0:0:0:ff").unwrap(), [2, 0, 0, 0, 0, 255]);
        assert!(hardware(b"zz").is_err() && hardware(b"02::03").is_err());
    }
}
