//! RFC 9562 UUIDs in network byte order. Callers supply the clock and
//! fresh random bytes so the layouts can be tested independently of both.
#![forbid(unsafe_code)]
use std::{fmt, time::Duration};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Uuid(pub [u8; 16]);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Variant {
    Ncs,
    Rfc,
    Microsoft,
    Future,
}

impl fmt::Display for Uuid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, b) in self.0.iter().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) {
                f.write_str("-")?;
            }
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl Uuid {
    pub fn parse(s: &[u8]) -> Option<Self> {
        if s.len() != 36 {
            return None;
        }
        let mut bytes = [0; 16];
        let mut input = s.iter().copied();
        for (i, byte) in bytes.iter_mut().enumerate() {
            if matches!(i, 4 | 6 | 8 | 10) && input.next() != Some(b'-') {
                return None;
            }
            let mut digit = || char::from(input.next()?).to_digit(16);
            *byte = (16 * digit()? + digit()?) as u8;
        }
        Some(Self(bytes))
    }

    pub fn namespace(s: &[u8]) -> Option<Self> {
        let key = match s {
            b"@dns" => 0x10,
            b"@url" => 0x11,
            b"@oid" => 0x12,
            b"@x500" => 0x14,
            _ => return Self::parse(s),
        };
        let mut ns = 0x6ba7b810_9dad_11d1_80b4_00c04fd430c8u128.to_be_bytes();
        ns[3] = key;
        Some(Self(ns))
    }
    pub fn variant(self) -> Variant {
        match self.0[8] {
            0..=127 => Variant::Ncs,
            128..=191 => Variant::Rfc,
            192..=223 => Variant::Microsoft,
            _ => Variant::Future,
        }
    }
    pub fn version(self) -> u8 {
        self.0[6] >> 4
    }

    fn tagged(mut bytes: [u8; 16], version: u8) -> Self {
        bytes[6] = (bytes[6] & 15) | (version << 4);
        bytes[8] = (bytes[8] & 63) | 128;
        Self(bytes)
    }

    fn digest(self, name: &[u8], algorithm: &str, version: u8) -> Self {
        let mut hash = bu_hash::new(algorithm, None).unwrap();
        hash.update(&self.0);
        hash.update(name);
        Self::tagged(hash.finish()[..16].try_into().unwrap(), version)
    }
    pub fn v3(self, name: &[u8]) -> Self {
        self.digest(name, "md5", 3)
    }
    pub fn v5(self, name: &[u8]) -> Self {
        self.digest(name, "sha1", 5)
    }
    pub fn v4(random: [u8; 16]) -> Self {
        Self::tagged(random, 4)
    }

    // Gregorian ticks since 1582-10-15, modulo the wire field's 60 bits.
    fn ticks(unix: Duration) -> u64 {
        ((unix.as_nanos() / 100 + 122_192_928_000_000_000) as u64) & ((1 << 60) - 1)
    }
    pub fn v1(unix: Duration, mut random: [u8; 16]) -> Self {
        let t = Self::ticks(unix).to_be_bytes();
        random[..4].copy_from_slice(&t[4..]);
        random[4..6].copy_from_slice(&t[2..4]);
        random[6..8].copy_from_slice(&t[..2]);
        // Mark the random node as multicast (section 6.10).
        random[10] |= 1;
        Self::tagged(random, 1)
    }
    pub fn v6(unix: Duration, mut random: [u8; 16]) -> Self {
        let t = Self::ticks(unix);
        let ordered = ((t >> 12) << 16) | (t & 4095);
        random[..8].copy_from_slice(&ordered.to_be_bytes());
        random[10] |= 1;
        Self::tagged(random, 6)
    }
    pub fn v7(unix: Duration, mut random: [u8; 16]) -> Self {
        random[..6].copy_from_slice(&(unix.as_millis() as u64).to_be_bytes()[2..]);
        Self::tagged(random, 7)
    }
}
