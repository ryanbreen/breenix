//! Tells who listens on rtnetlink(7)'s groups what changed: links, addresses,
//! routes, and neighbors, whoever changed them.
//!
//! Many hands change those: requests, ioctls, DHCP, routers, other hosts, and
//! timers. So nothing here is told what a change was. `changed` wakes `kndiscd`,
//! which lists everything as a program would and tells the difference to the
//! list before. Something that came and went in between is not told of, and
//! without a listener nothing is listed.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::netlink::{differences, Row};
use super::{firewall, inet6, nd_timer, rtnetlink};
use crate::socket::netlink::{Listeners, NETLINK_ROUTE};
use crate::sync::SleepLock;

/// The sockets in a group.
static LISTENERS: AtomicUsize = AtomicUsize::new(0);

/// What the listeners know of. None without one.
fn known() -> &'static SleepLock<Option<Vec<Row>>> {
    static KNOWN: spin::Once<SleepLock<Option<Vec<Row>>>> = spin::Once::new();
    KNOWN.call_once(|| SleepLock::new(None))
}

/// One more socket listens, for the changes from now on. ENOBUFS without the
/// memory for it. `unlisten` ends it.
pub fn listen() -> Result<(), i32> {
    let mut known = known().lock();
    if LISTENERS.load(Ordering::Acquire) == 0 {
        *known = None;
    }
    tell_since(&mut known);
    if known.is_none() {
        *known = Some(rtnetlink::everything()?);
    }
    LISTENERS.fetch_add(1, Ordering::AcqRel);
    // `kndiscd` sleeps past `next` without a listener.
    nd_timer::note(Some(0));
    Ok(())
}

/// When there is next something to tell though nothing is done: the time of
/// something listed is over.
pub fn next() -> Option<u64> {
    if LISTENERS.load(Ordering::Acquire) == 0 { None } else { inet6::next_change() }
}

/// One less. It takes no lock, because `tell` can be who closes a socket.
pub fn unlisten() {
    if LISTENERS.fetch_sub(1, Ordering::AcqRel) == 1 {
        nd_timer::note(Some(0));
    }
}

/// Something may have changed. Thread or softirq context, with no lock of `net`
/// held. The firewall asks for the addresses then, listener or not.
pub fn changed() {
    firewall::readdressed();
    if LISTENERS.load(Ordering::Acquire) != 0 {
        nd_timer::note(Some(0));
    }
}

/// Tell the listeners what changed since the last time. `kndiscd` does it after
/// each of its passes.
pub fn tell() {
    // An address whose time is over goes in such a pass.
    firewall::readdressed();
    // Without a listener there never was one, or its list is still here.
    let mut known = known().lock();
    if LISTENERS.load(Ordering::Acquire) == 0 {
        *known = None;
    }
    tell_since(&mut known);
}

fn tell_since(known: &mut Option<Vec<Row>>) {
    let Some(before) = known else { return };
    // Without memory for the lists it is all told of after the next change.
    if let (Ok(after), Ok(listeners)) = (rtnetlink::everything(), Listeners::of(NETLINK_ROUTE)) {
        // Rounded up as the times in the lists are, so that 500 s are 500.
        let now = inet6::now_ms().div_ceil(1_000) as u32;
        differences(before, &after, now, |group, notice| listeners.tell(group, &notice));
        *before = after;
    }
}
