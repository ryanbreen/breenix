//! Forwarding for host checks of a kernel that does not forward.

use super::counters::Mib;
use core::sync::atomic::{AtomicI32, Ordering};

pub enum Setting {
    ProxyNdp,
}

pub enum Place {
    All,
    Ethernet,
}

/// proxy_ndp of `eth0`.
pub static PROXY_NDP: AtomicI32 = AtomicI32::new(0);

pub fn get(_: Setting, place: Place) -> i32 {
    match place {
        Place::All => 0,
        Place::Ethernet => PROXY_NDP.load(Ordering::Relaxed),
    }
}

pub fn forward4<C, P, S, J>(_: &C, _: &P, _: &mut S, _: &mut J) -> Mib {
    unreachable!("nothing is forwarded")
}

pub fn forward6<P, S, J>(_: &P, _: &mut S, _: &mut J) -> Mib {
    unreachable!("nothing is forwarded")
}
