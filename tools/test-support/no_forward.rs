//! Forwarding for host checks of a kernel that does not forward.

use super::counters::Mib;

pub fn forward4<C, P, S, J>(_: &C, _: &P, _: &mut S, _: &mut J) -> Mib {
    unreachable!("nothing is forwarded")
}

pub fn forward6<P, S, J>(_: &P, _: &mut S, _: &mut J) -> Mib {
    unreachable!("nothing is forwarded")
}
