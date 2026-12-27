//! The domains to look for a name in, as a router (RFC 8106 section 5.2) or a
//! DHCPv6 server (RFC 3646 section 4) lists them: names as DNS writes them (RFC
//! 1035 section 3.1), one behind the other.

/// The longest name as text (RFC 1035 section 2.3.4 less the root's label and
/// the length of the first).
const LONGEST: usize = 253;

/// A domain name of letters, digits, hyphens, and underscores, so that it can
/// stand in resolv.conf(5) whoever sent it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Domain {
    text: [u8; LONGEST],
    len: u8,
}

impl core::fmt::Debug for Domain {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Domain {
    /// The name at the start of `encoded`, and what is behind it. None for the
    /// root, which also pads a list, and for a name that is cut off, too long,
    /// or not one of a host.
    fn split(encoded: &[u8]) -> Option<(Self, &[u8])> {
        let mut domain = Self { text: [0; LONGEST], len: 0 };
        let mut rest = encoded;
        loop {
            let (&len, behind) = rest.split_first()?;
            if len == 0 {
                return (domain.len != 0).then_some((domain, behind));
            }
            // A longer one is a pointer, which these lists do not have.
            let (label, behind) = behind.split_at_checked(usize::from(len)).filter(|_| len < 64)?;
            if !label.iter().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')) {
                return None;
            }
            if domain.len != 0 {
                domain.push(b".")?;
            }
            domain.push(label)?;
            rest = behind;
        }
    }

    fn push(&mut self, part: &[u8]) -> Option<()> {
        let at = usize::from(self.len);
        self.text.get_mut(at..at + part.len())?.copy_from_slice(part);
        self.len += part.len() as u8;
        Some(())
    }

    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.text[..usize::from(self.len)]).unwrap_or("")
    }
}

/// The domains of a list, up to the first that is none.
pub fn list(mut encoded: &[u8]) -> impl Iterator<Item = Domain> + Clone + '_ {
    core::iter::from_fn(move || {
        let (domain, rest) = Domain::split(encoded)?;
        encoded = rest;
        Some(domain)
    })
}
