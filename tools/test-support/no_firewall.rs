//! The kernel's packet filter without rules, for host checks of what is around
//! it. Its own are in tools/firewall-host-tests and tools/firewall-suite.

use super::interface::Link;

/// The connection of a packet, which nobody knows without rules.
#[allow(dead_code)] // Only the firewall reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    pub state: u32,
    pub entry: Option<(bool, u32)>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Pass {
    pub joined: Option<u16>,
}

impl Pass {
    pub fn joined(self, longest: usize) -> Self {
        Self { joined: Some(longest as u16) }
    }

    pub fn answer(&self) -> Option<Seen> {
        None
    }

    pub fn looped(self) -> Self {
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stopped {
    Filtered,
    Scattered,
    Changes,
}

/// Nothing is translated.
#[derive(Default)]
pub struct Journey;

#[derive(Debug, PartialEq, Eq)]
pub enum Goes {
    On,
    As(Vec<u8>),
    Nowhere,
}

pub fn sees_output() -> bool {
    false
}

pub fn sees_arrivals(_: &Pass) -> bool {
    false
}

pub fn joins() -> bool {
    false
}

/// Whether this host says that it sends packets on.
pub static FORWARDS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn forwards(_v6: bool) -> bool {
    FORWARDS.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn set_forwards(_v6: bool, _on: bool) {}

pub fn readdressed() {}

pub fn arrives(_: &[u8], _v6: bool, _: Link, _: &mut Pass, _: &mut Journey) -> Goes {
    Goes::On
}

pub fn departs(_: &[u8], _v6: bool, _: Link, _: &mut Pass, _: &mut Journey) -> Goes {
    Goes::On
}

pub fn leaves(_: &[u8], _: &[u8], _v6: bool, _: Link, _: &mut Pass, _: &mut Journey) -> Goes {
    Goes::On
}

#[cfg(target_arch = "aarch64")]
pub fn reads(_there: usize, _len: usize, _own: impl FnOnce() -> bool) -> bool {
    true
}

pub fn admits4<T>(_: &T, _: &mut Pass, _: &mut Journey) -> Goes {
    Goes::On
}

pub fn admits6<T>(_: &T, _: &mut Pass, _: &mut Journey) -> Goes {
    Goes::On
}

pub fn lets_out6(_: &[u8], _: usize, _: Link, _: Option<Seen>) -> Result<Pass, Stopped> {
    Ok(Pass::default())
}

// What netlink's sockets ask of it.

pub struct Asker;

pub enum Dump {}

impl Dump {
    pub fn is_over(&self) -> bool {
        match *self {}
    }

    pub fn next(&mut self, _room: usize) -> Result<Vec<u8>, i32> {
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
