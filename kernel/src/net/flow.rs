//! Which socket of an SO_REUSEPORT group takes a flow (socket(7): incoming
//! connections and datagrams are spread over the group's sockets).
//!
//! Each member ranks each flow by a keyed hash of both, and the highest rank
//! takes it. A flow stays with its socket while other members come and go, and
//! without the key a peer cannot aim its flows at one member.

use crate::random::{fill, siphash};
use core::sync::atomic::{AtomicU64, Ordering};

/// Local address and port, then the peer's.
pub type Flow = [u8; 12];

/// Drawn when the first group is bound. Until then both halves are 0.
static KEY: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

pub fn flow(local: ([u8; 4], u16), peer: ([u8; 4], u16)) -> Flow {
    let mut flow = [0; 12];
    flow[..4].copy_from_slice(&local.0);
    flow[4..6].copy_from_slice(&local.1.to_be_bytes());
    flow[6..10].copy_from_slice(&peer.0);
    flow[10..].copy_from_slice(&peer.1.to_be_bytes());
    flow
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
    let mut message = [0; 20];
    message[..12].copy_from_slice(flow);
    message[12..].copy_from_slice(&member.to_ne_bytes());
    siphash::hash(&key, &message)
}
