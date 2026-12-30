//! The kernel's packet filter without rules, for host checks of what is around
//! it. Its own are in tools/firewall-host-tests and tools/firewall-suite.

use super::interface::Link;

/// The connection of a packet, which nobody knows without rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {}

#[derive(Clone, Copy, Debug, Default)]
pub struct Pass;

impl Pass {
    pub fn looped(self) -> Self {
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    Filtered,
    Scattered,
}


pub fn sees_output() -> bool {
    false
}

#[cfg(target_arch = "aarch64")]
pub fn reads(_there: usize, _len: usize) -> bool {
    true
}

pub fn admits4<T>(_: &T, _: &mut Pass) -> bool {
    true
}

pub fn admits6<T>(_: &T, _: &mut Pass) -> bool {
    true
}

pub fn lets_out6(_: &[u8], _: usize, _: Link, _: Option<Seen>) -> Result<Pass, Stopped> {
    Ok(Pass)
}

// What netlink's sockets ask of it.

pub struct Asker;

pub enum Dump {}

impl Dump {
    pub fn is_over(&self) -> bool {
        match *self {}
    }

    pub fn next(&mut self, _room: usize, _now: u64) -> Result<Vec<u8>, i32> {
        match *self {}
    }
}

pub struct Reply {
    pub answers: Vec<Vec<u8>>,
    pub dump: Option<Dump>,
}

pub fn asker<T>(_port: u32, _: T, _busy: bool) -> Asker {
    Asker
}

pub fn answer(_: &[u8], _: &Asker, _: impl FnOnce(Result<Vec<Vec<u8>>, i32>)) -> Result<Reply, i32> {
    unreachable!("no check speaks to the firewall")
}

pub fn listen() {}
pub fn unlisten() {}

pub fn now_ms() -> u64 {
    0
}
