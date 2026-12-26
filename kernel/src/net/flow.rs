//! Which socket of an SO_REUSEPORT group takes a flow (socket(7): incoming
//! connections and datagrams are spread over the group's sockets).
//!
//! Each member ranks each flow by a keyed hash of both, and the highest rank
//! takes it. A flow stays with its socket while other members come and go, and
//! without the key a peer cannot aim its flows at one member.

use super::ip::Ip;
use crate::random::{fill, siphash};
use core::sync::atomic::{AtomicU64, Ordering};

/// Local address and port, then the peer's: 12 bytes when both are IPv4, so
/// that hashing one takes no longer than it has to, and 36 otherwise.
#[derive(Clone, Copy)]
pub struct Flow {
    bytes: [u8; Self::MAX],
    len: usize,
}

impl Flow {
    const MAX: usize = 36;

    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Drawn when the first group is bound. Until then both halves are 0.
static KEY: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

pub fn flow(local: (Ip, u16), peer: (Ip, u16)) -> Flow {
    let mut bytes = [0; Flow::MAX];
    let (ours, theirs) = (local.1.to_be_bytes(), peer.1.to_be_bytes());
    if let (Some(local), Some(peer)) = (local.0.as_v4(), peer.0.as_v4()) {
        bytes[..4].copy_from_slice(&local);
        bytes[4..6].copy_from_slice(&ours);
        bytes[6..10].copy_from_slice(&peer);
        bytes[10..12].copy_from_slice(&theirs);
        return Flow { bytes, len: 12 };
    }
    bytes[..16].copy_from_slice(&local.0.as_v6());
    bytes[16..18].copy_from_slice(&ours);
    bytes[18..34].copy_from_slice(&peer.0.as_v6());
    bytes[34..].copy_from_slice(&theirs);
    Flow { bytes, len: Flow::MAX }
}

/// Draw the key. Thread context, before a socket joins a group: `rank` runs in
/// the receive path, which does not draw from the random pool.
pub fn prepare() {
    for half in &KEY {
        if half.load(Ordering::Relaxed) == 0 {
            let mut bytes = [0; 8];
            fill(&mut bytes);
            // The first of two callers at once keeps its draw.
            let drawn = u64::from_ne_bytes(bytes) | 1;
            let _ = half.compare_exchange(0, drawn, Ordering::Relaxed, Ordering::Relaxed);
        }
    }
}

/// How strongly the group member numbered `member` claims `flow`.
pub fn rank(flow: &Flow, member: u64) -> u64 {
    let mut key = [0; 16];
    key[..8].copy_from_slice(&KEY[0].load(Ordering::Relaxed).to_ne_bytes());
    key[8..].copy_from_slice(&KEY[1].load(Ordering::Relaxed).to_ne_bytes());
    let mut message = [0; Flow::MAX + 8];
    message[..flow.len].copy_from_slice(flow.bytes());
    message[flow.len..][..8].copy_from_slice(&member.to_ne_bytes());
    siphash::hash(&key, &message[..flow.len + 8])
}
