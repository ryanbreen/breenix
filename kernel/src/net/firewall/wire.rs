//! The bytes of nfnetlink's messages for nftables: attributes in and out.
//!
//! The kinds of messages and attributes are those of the published netlink
//! specification of nftables (docs.kernel.org, "Family nftables netlink
//! specification"), whose lists give each its number by its place. The
//! attributes of `limit` and `byteorder`, which that lacks, are as nft 1.1.3
//! sends them.
//!
//! What comes is bytes from a user. Every length is checked, and an attribute
//! that this kernel does not act on refuses its message.

use alloc::vec::Vec;

use crate::syscall::errno::{EINVAL, ENOMEM, EOPNOTSUPP, ERANGE};

/// `struct nlmsghdr`, and the `struct nfgenmsg` after it.
pub const HEADER: usize = 16;
pub const FAMILY_HEADER: usize = 4;
/// An attribute's length and kind.
const ATTRIBUTE: usize = 4;

/// Why something is refused: an errno, and where in its message the attribute
/// is that was at fault, or 0 when it is the message as a whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub errno: i32,
    pub at: u32,
}

impl From<i32> for Fault {
    fn from(errno: i32) -> Self {
        Self { errno, at: 0 }
    }
}

/// `errno` for the attribute at `at`.
pub fn fault(errno: i32, at: u32) -> Fault {
    Fault { errno, at }
}

fn aligned(len: usize) -> usize {
    len.next_multiple_of(4)
}

/// Attributes one after another.
#[derive(Clone, Copy, Debug)]
pub struct Attributes<'a> {
    bytes: &'a [u8],
    /// Where they begin in their message.
    at: u32,
}

/// One attribute.
#[derive(Clone, Copy, Debug)]
pub struct Attribute<'a> {
    pub kind: u16,
    pub data: &'a [u8],
    /// Where it begins in its message, header and all.
    pub at: u32,
}

impl<'a> Attributes<'a> {
    /// Those after the family header of `message`, or EINVAL when it has none.
    pub fn of(message: &'a [u8]) -> Result<Self, Fault> {
        let bytes = message.get(HEADER + FAMILY_HEADER..).ok_or(EINVAL)?;
        Ok(Self { bytes, at: (HEADER + FAMILY_HEADER) as u32 })
    }

    /// Each in turn. EINVAL ends them at one whose length cannot be.
    pub fn each(self) -> impl Iterator<Item = Result<Attribute<'a>, Fault>> {
        let mut rest = self;
        core::iter::from_fn(move || {
            // Fewer bytes than an attribute's header are padding.
            let header = rest.bytes.get(..ATTRIBUTE)?;
            let len = usize::from(u16::from_ne_bytes([header[0], header[1]]));
            // The top bits say that it holds others, or is in network order.
            let kind = u16::from_ne_bytes([header[2], header[3]]) & 0x3fff;
            let Some(data) = rest.bytes.get(ATTRIBUTE..len) else {
                rest.bytes = &[];
                return Some(Err(EINVAL.into()));
            };
            let attribute = Attribute { kind, data, at: rest.at };
            let next = aligned(len).min(rest.bytes.len());
            rest = Self { bytes: &rest.bytes[next..], at: rest.at + next as u32 };
            Some(Ok(attribute))
        })
    }

    /// The attributes by their kinds, all below `N`. One that is not in `known`,
    /// a bit for each kind, is something this kernel does not do.
    pub fn table<const N: usize>(self, known: u32) -> Result<[Option<Attribute<'a>>; N], Fault> {
        let mut table = [None; N];
        for attribute in self.each() {
            let attribute = attribute?;
            let kind = usize::from(attribute.kind);
            if kind >= N || known >> kind & 1 == 0 {
                return Err(fault(EOPNOTSUPP, attribute.at));
            }
            table[kind] = Some(attribute);
        }
        Ok(table)
    }
}

impl<'a> Attribute<'a> {
    /// The attributes that this one holds.
    pub fn nested(&self) -> Attributes<'a> {
        Attributes { bytes: self.data, at: self.at + ATTRIBUTE as u32 }
    }

    pub fn fault(&self, errno: i32) -> Fault {
        fault(errno, self.at)
    }

    pub fn u8(&self) -> Result<u8, Fault> {
        self.data.first().copied().ok_or(self.fault(ERANGE))
    }


    pub fn u32(&self) -> Result<u32, Fault> {
        let bytes = self.data.first_chunk().ok_or(self.fault(ERANGE))?;
        Ok(u32::from_be_bytes(*bytes))
    }

    pub fn u64(&self) -> Result<u64, Fault> {
        let bytes = self.data.first_chunk().ok_or(self.fault(ERANGE))?;
        Ok(u64::from_be_bytes(*bytes))
    }

    /// Text up to its NUL, of at most `most` bytes with that.
    pub fn text(&self, most: usize) -> Result<&'a [u8], Fault> {
        let text = self.data.split(|&byte| byte == 0).next().unwrap_or(&[]);
        if text.len() < most { Ok(text) } else { Err(self.fault(ERANGE)) }
    }
}

/// A copy, or ENOMEM.
pub fn copied(bytes: &[u8]) -> Result<Vec<u8>, i32> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).map_err(|_| ENOMEM)?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}

/// Messages one after another, as they are written. Without memory for them
/// there are none.
#[derive(Default)]
pub struct Writer {
    bytes: Vec<u8>,
    failed: bool,
}

/// Where a message or an attribute with others in it began.
#[must_use]
pub struct Open(usize);

impl Writer {
    pub const fn new() -> Self {
        Self { bytes: Vec::new(), failed: false }
    }

    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    pub fn finish(self) -> Result<Vec<u8>, i32> {
        if self.failed { Err(ENOMEM) } else { Ok(self.bytes) }
    }

    /// Forget what was written since there were `len` bytes.
    pub fn cut(&mut self, len: usize) {
        self.bytes.truncate(len);
    }

    pub fn put(&mut self, bytes: &[u8]) {
        if self.failed || self.bytes.try_reserve(bytes.len()).is_err() {
            self.failed = true;
        } else {
            self.bytes.extend_from_slice(bytes);
        }
    }

    /// Begin a message to the socket with the address `port`. `close` ends it.
    pub fn message(&mut self, kind: u16, flags: u16, sequence: u32, port: u32) -> Open {
        let open = Open(self.bytes.len());
        self.put(&[0; 4]);
        self.put(&kind.to_ne_bytes());
        self.put(&flags.to_ne_bytes());
        self.put(&sequence.to_ne_bytes());
        self.put(&port.to_ne_bytes());
        open
    }

    pub fn close(&mut self, open: Open) {
        let len = (self.bytes.len() - open.0.min(self.bytes.len())) as u32;
        if let Some(place) = self.bytes.get_mut(open.0..open.0 + 4) {
            place.copy_from_slice(&len.to_ne_bytes());
        }
    }

    /// Begin an attribute that holds others. `end` ends it. As in Linux's
    /// answers, its kind does not say that it does.
    pub fn nest(&mut self, kind: u16) -> Open {
        let open = Open(self.bytes.len());
        self.put(&[0; 2]);
        self.put(&kind.to_ne_bytes());
        open
    }

    pub fn end(&mut self, open: Open) {
        // The length has 16 bits, and what is written here stays far below.
        let len = (self.bytes.len() - open.0.min(self.bytes.len())) as u16;
        if let Some(place) = self.bytes.get_mut(open.0..open.0 + 2) {
            place.copy_from_slice(&len.to_ne_bytes());
        }
    }

    pub fn attribute(&mut self, kind: u16, data: &[u8]) {
        self.put(&((ATTRIBUTE + data.len()) as u16).to_ne_bytes());
        self.put(&kind.to_ne_bytes());
        self.put(data);
        self.put(&[0; 3][..aligned(data.len()) - data.len()]);
    }

    pub fn u32(&mut self, kind: u16, value: u32) {
        self.attribute(kind, &value.to_be_bytes());
    }

    pub fn u64(&mut self, kind: u16, value: u64) {
        self.attribute(kind, &value.to_be_bytes());
    }

    /// Text, with the NUL that ends it.
    pub fn text(&mut self, kind: u16, text: &[u8]) {
        self.put(&((ATTRIBUTE + text.len() + 1) as u16).to_ne_bytes());
        self.put(&kind.to_ne_bytes());
        self.put(text);
        self.put(&[0; 4][..aligned(text.len() + 1) - text.len()]);
    }
}
