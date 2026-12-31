//! TCP's MD5 signatures (RFC 2385), with the keys of TCP_MD5SIG and TCP_MD5SIG_EXT:
//! each segment between two ends that have the same key carries a digest of itself and
//! of that key. A segment without the right one is dropped, and nothing answers it.
//!
//! A key belongs to a socket and to a peer, or to a network of peers. Nothing shows it:
//! not /proc, nor a log, nor sock_diag, and its memory is wiped when it goes.
//!
//! RFC 6691 has an end offer the segment size that its link takes without regard for
//! options. So the sender of signed segments has less data in each (`room`).

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use super::super::ip::Ip;
use super::super::ipv4::PROTOCOL_TCP;
use super::{
    write_segment_header, Arrived, Inbound, Segment, TcpHeader, TCP_HEADER_MIN_SIZE, TCP_OPT_END, TCP_OPT_NOP,
};
use crate::syscall::errno::{ENOENT, ENOMEM};

#[allow(dead_code)] // One caller of the digest of a whole buffer is in user space.
#[path = "../../../../libs/libbreenix/src/crypto/md5.rs"]
mod md5;

const KIND: u8 = 19;
const DIGEST: usize = 16;
/// The option, after two of no operation, which align what follows. It comes first, as
/// other options can end the list.
const OPTION: usize = 4 + DIGEST;
/// The most options a header has.
const OPTIONS: usize = 40;
/// The longest key (TCP_MD5SIG_MAXKEYLEN).
pub const KEY: usize = 80;
/// The most peers and networks that one socket has keys for.
const PEERS: usize = 512;

/// Segments dropped for a signature that is wrong, is missing, or that no one asked for.
pub static REFUSED: AtomicU64 = AtomicU64::new(0);

/// The signature a segment came with, and the two bytes of its header, with the length
/// and the flags, that `TcpHeader` has in part only.
#[derive(Debug)]
pub struct Signature {
    digest: [u8; DIGEST],
    bits: [u8; 2],
}

impl Signature {
    /// The one in `header`, all of a segment's header.
    pub fn of(header: &[u8]) -> Option<Self> {
        let mut options = &header[TCP_HEADER_MIN_SIZE..];
        loop {
            options = match *options {
                [] | [TCP_OPT_END, ..] => return None,
                [TCP_OPT_NOP, ref rest @ ..] => rest,
                [kind, len, ..] => {
                    let option = options.get(2..usize::from(len))?;
                    if let (KIND, Ok(digest)) = (kind, option.try_into()) {
                        return Some(Self { digest, bits: [header[12], header[13]] });
                    }
                    &options[usize::from(len)..]
                }
                [_] => return None,
            };
        }
    }
}

/// The bytes of a peer's address that are the same in all of a network, and the key.
/// An IPv4 network counts its bits from the IPv4-mapped prefix.
pub struct Key {
    net: Ip,
    prefix: u8,
    len: u8,
    bytes: [u8; KEY],
}

impl Drop for Key {
    fn drop(&mut self) {
        crate::random::erase::wipe(&mut self.bytes);
    }
}

/// The first `prefix` bits of `addr`.
fn network(addr: Ip, prefix: u8) -> Ip {
    let mask = u128::MAX.checked_shl(128 - u32::from(prefix)).unwrap_or(0);
    (u128::from_be_bytes(addr.as_v6()) & mask).to_be_bytes().into()
}

impl Key {
    /// `key`, of at most KEY bytes, for the peers whose address begins with the first
    /// `prefix` bits of `addr`, or for that one alone. None for more bits than it has.
    pub fn new(addr: Ip, prefix: Option<u8>, key: &[u8]) -> Option<Self> {
        let before = if addr.is_v4() { 96 } else { 0 };
        let prefix = match prefix {
            Some(bits) if bits <= 128 - before => before + bits,
            Some(_) => return None,
            None => 128,
        };
        let mut bytes = [0; KEY];
        bytes.get_mut(..key.len())?.copy_from_slice(key);
        Some(Self { net: network(addr, prefix), prefix, len: key.len() as u8, bytes })
    }

    /// Whether it says to forget the key of its peers.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether it is for `peer`. No network has peers of both versions.
    fn covers(&self, peer: Ip) -> bool {
        self.net.is_v4() == peer.is_v4() && network(peer, self.prefix) == self.net
    }

    /// RFC 2385 section 2.0: the pseudo-header, the header without its options and with a
    /// checksum of 0, the data, and the key.
    fn digest(&self, src: Ip, dst: Ip, header: &[u8], data: &[&[u8]], len: usize) -> [u8; DIGEST] {
        let mut digest = self.begin(src, dst, header, len);
        data.iter().for_each(|piece| digest.update(piece));
        self.end(digest)
    }

    /// `len` is that of the header with its options, and of the data.
    fn begin(&self, src: Ip, dst: Ip, header: &[u8], len: usize) -> md5::Md5 {
        let mut digest = md5::Md5::new();
        if let (Some(src), Some(dst)) = (src.as_v4(), dst.as_v4()) {
            let [hi, lo] = (len as u16).to_be_bytes();
            digest.update(&src);
            digest.update(&dst);
            digest.update(&[0, PROTOCOL_TCP, hi, lo]);
        } else {
            // RFC 8200 section 8.1.
            digest.update(&src.as_v6());
            digest.update(&dst.as_v6());
            digest.update(&(len as u32).to_be_bytes());
            digest.update(&[0, 0, 0, PROTOCOL_TCP]);
        }
        digest.update(&header[..16]);
        digest.update(&[0, 0]);
        digest.update(&header[18..TCP_HEADER_MIN_SIZE]);
        digest
    }

    fn end(&self, mut digest: md5::Md5) -> [u8; DIGEST] {
        digest.update(&self.bytes[..usize::from(self.len)]);
        digest.finalize()
    }
}

/// What a segment to a peer with `key` has less of data.
pub fn room(key: Option<&Arc<Key>>) -> usize {
    if key.is_some() { OPTION } else { 0 }
}

/// The options of a segment with a signature.
pub struct Signed {
    bytes: [u8; OPTIONS],
    len: usize,
}

impl Signed {
    /// `options`, at most 20 bytes, and the signature of `seg`, which is sent with `data`.
    #[inline(never)]
    pub(super) fn new(key: &Key, seg: &Segment, options: &[u8], data: &[u8]) -> Self {
        let len = options.len() + OPTION;
        let mut bytes = [0; OPTIONS];
        bytes[..4].copy_from_slice(&[TCP_OPT_NOP, TCP_OPT_NOP, KIND, 2 + DIGEST as u8]);
        bytes[OPTION..len].copy_from_slice(options);
        let mut header = [0; TCP_HEADER_MIN_SIZE + OPTIONS];
        let header = &mut header[..TCP_HEADER_MIN_SIZE + len];
        write_segment_header(seg, &bytes[..len], header);
        let digest = key.digest(seg.src_ip, seg.dst_ip, header, &[data], header.len() + data.len());
        bytes[4..OPTION].copy_from_slice(&digest);
        Self { bytes, len }
    }

    pub fn options(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Whether to drop a segment for an end that has `key` for the peer, or none.
#[inline]
pub(super) fn refuses(key: Option<&Arc<Key>>, ip: &Arrived, header: &TcpHeader, payload: &Inbound<'_>) -> bool {
    (key.is_some() || header.signature.is_some()) && !is_right(key, ip, header, payload)
}

#[inline(never)]
fn is_right(key: Option<&Arc<Key>>, ip: &Arrived, header: &TcpHeader, payload: &Inbound<'_>) -> bool {
    let right = key.zip(header.signature.as_ref()).is_some_and(|(key, signature)| {
        let mut bytes = [0; TCP_HEADER_MIN_SIZE];
        bytes[..2].copy_from_slice(&header.src_port.to_be_bytes());
        bytes[2..4].copy_from_slice(&header.dst_port.to_be_bytes());
        bytes[4..8].copy_from_slice(&header.seq_num.to_be_bytes());
        bytes[8..12].copy_from_slice(&header.ack_num.to_be_bytes());
        bytes[12..14].copy_from_slice(&signature.bits);
        bytes[14..16].copy_from_slice(&header.window_size.to_be_bytes());
        bytes[18..].copy_from_slice(&header.urgent_ptr.to_be_bytes());
        let len = usize::from(header.data_offset) * 4 + payload.len();
        let mut digest = key.begin(ip.src, ip.dst, &bytes, len);
        payload.each(|piece| digest.update(piece));
        // Every byte is looked at, so that the time tells nothing of the first wrong one.
        let differs = key.end(digest).iter().zip(&signature.digest).fold(0, |all, (a, b)| all | (a ^ b));
        core::hint::black_box(differs) == 0
    });
    if !right {
        REFUSED.fetch_add(1, Ordering::Relaxed);
    }
    right
}

/// The keys of a socket, which do not change: a change makes other ones.
pub struct Keys(Vec<Arc<Key>>);

impl Keys {
    /// `old` with `key` in the place of the one for the same peers. ENOENT when it takes
    /// one away that is not there, and ENOMEM for one too many.
    pub fn with(old: Option<&Arc<Self>>, key: Key) -> Result<Option<Arc<Self>>, i32> {
        let old = old.map_or(&[][..], |keys| &keys.0);
        let same = |other: &&Arc<Key>| (other.net, other.prefix) == (key.net, key.prefix);
        let mut keys = Vec::new();
        keys.try_reserve_exact(old.len() + 1).map_err(|_| ENOMEM)?;
        keys.extend(old.iter().filter(|other| !same(other)).cloned());
        if key.is_empty() {
            if keys.len() == old.len() {
                return Err(ENOENT);
            }
        } else if keys.len() == PEERS {
            return Err(ENOMEM);
        } else {
            keys.push(Arc::try_new(key).map_err(|_| ENOMEM)?);
        }
        if keys.is_empty() {
            return Ok(None);
        }
        Arc::try_new(Self(keys)).map(Some).map_err(|_| ENOMEM)
    }

    /// Those of a socket from accept, whose connection to `peer` has `key`.
    pub fn of_child(key: &Key, peer: Ip) -> Result<Option<Arc<Self>>, i32> {
        Self::with(None, Key { net: peer, prefix: 128, len: key.len, bytes: key.bytes })
    }

    /// The key for `peer`: that of the smallest network it is in.
    pub fn find(keys: Option<&Arc<Self>>, peer: Ip) -> Option<Arc<Key>> {
        let covering = keys?.0.iter().filter(|key| key.covers(peer));
        covering.max_by_key(|key| key.prefix).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V4: [u8; 4] = [192, 0, 2, 9];

    fn keys(all: &[(Ip, Option<u8>, &[u8])]) -> Option<Arc<Keys>> {
        all.iter().fold(None, |keys, (addr, prefix, key)| {
            Keys::with(keys.as_ref(), Key::new(*addr, *prefix, key).unwrap()).ok().unwrap()
        })
    }

    fn found(keys: &Option<Arc<Keys>>, peer: impl Into<Ip>) -> Option<Vec<u8>> {
        Keys::find(keys.as_ref(), peer.into()).map(|key| key.bytes[..usize::from(key.len)].to_vec())
    }

    #[test]
    fn the_smallest_network_with_the_peer_has_its_key() {
        let mut v6 = [0u8; 16];
        v6[..4].copy_from_slice(&[0x20, 1, 0xd, 0xb8]);
        let any = Ip::ANY_V4;
        let keys = keys(&[(V4.into(), None, b"one"), (any, Some(0), b"all"), (V4.into(), Some(24), b"net")]);
        assert_eq!(found(&keys, V4).unwrap(), b"one");
        assert_eq!(found(&keys, [192, 0, 2, 10]).unwrap(), b"net");
        assert_eq!(found(&keys, [192, 0, 3, 9]).unwrap(), b"all");
        assert_eq!(found(&keys, v6), None, "the other version");
        let gone = Keys::with(keys.as_ref(), Key::new([192, 0, 2, 77].into(), Some(24), b"").unwrap());
        assert_eq!(found(&gone.ok().unwrap(), [192, 0, 2, 10]).unwrap(), b"all");
        assert_eq!(Keys::with(keys.as_ref(), Key::new(v6.into(), None, b"").unwrap()).err(), Some(ENOENT));
        assert!(Key::new(V4.into(), Some(33), b"k").is_none() && Key::new(v6.into(), Some(129), b"k").is_none());
        assert!(Key::new(v6.into(), Some(0), &[7; KEY]).is_some() && Key::new(any, None, &[7; KEY + 1]).is_none());
    }
}
