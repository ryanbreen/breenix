//! The bond: one port made of several cards' ports, which share its traffic and stand in for
//! one another. To the rest of the stack it is a port like theirs, with its own addresses,
//! DHCP client, and neighbors. `bonding.rs` and `lacp.rs` decide; this holds their state and
//! carries it out.
//!
//! What a packet needs is in `PLAN`, one word, so it takes no lock here. `BOND` is held only
//! to decide, never while a frame is sent. `kndiscd` runs the timers (`inet6::run_due`). Who
//! makes a bond or gives it a port holds `ADMIN`, in thread context, since such a change is
//! in the interface table, in the ports, and here.

use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use super::bonding::{Bond, Change, Plan, Refused, Shown};
use super::ethernet::ETHERNET_HEADER_SIZE;
use super::ethtool::Settings;
use super::interface::{Link, Name, Table};
use super::lacp::{Mac, ETHERTYPE_SLOW};
use super::packet::Fragments;
use super::{arp, control, dhcp, igmp, inet6, nd_timer, ports, proxies, rx_poll};
use crate::drivers::virtio::net_offload::{OffloadError, TxOffload};
use crate::sync::{IrqSpinLock, SleepLock};
use crate::syscall::errno::{EBUSY, EEXIST, EINVAL, ENODEV, ENOMEM, EOPNOTSUPP};

static ADMIN: SleepLock<()> = SleepLock::new(());
static BOND: IrqSpinLock<Option<Bond>> = IrqSpinLock::new(None);
/// `Plan::pack` of the bond's.
static PLAN: AtomicU64 = AtomicU64::new(0);
/// The bond's address in the low 48 bits, and 0 without a bond.
static ADDRESS: AtomicU64 = AtomicU64::new(0);
/// How many frames took turns.
static TURN: AtomicU32 = AtomicU32::new(0);
/// The switch has to hear that another port carries.
static MOVED: AtomicBool = AtomicBool::new(false);

fn plan() -> Plan {
    Plan::unpack(PLAN.load(Ordering::Acquire))
}

pub fn mac() -> Option<Mac> {
    match ADDRESS.load(Ordering::Acquire) {
        0 => None,
        address => address.to_be_bytes()[2..].try_into().ok(),
    }
}

/// Whether a port of it carries.
pub fn carries() -> bool {
    !plan().ports().is_empty()
}

fn with_table<R>(f: impl FnOnce(&mut Table) -> R) -> R {
    let _guard = super::net_lock_guard();
    let mut table = super::INTERFACES.lock();
    f(&mut table)
}

/// The bond's link, if there is one.
fn link() -> Option<Link> {
    with_table(|table| table.bond())
}

// ---------------------------------------------------------------------------
// Decisions

/// Do `f` with the bond, if there is one, and then what follows from it. No lock is held by
/// the caller but `ADMIN`.
fn act<R>(f: impl FnOnce(&mut Bond, u64) -> R) -> Option<R> {
    let result = BOND.lock().as_mut().map(|bond| f(bond, inet6::now_ms()))?;
    nd_timer::note(run_due());
    Some(result)
}

/// Do what the bond has due, and send its messages. Returns when it next has something.
pub(super) fn run_due() -> Option<u64> {
    if ADDRESS.load(Ordering::Acquire) == 0 {
        return None;
    }
    loop {
        let (message, due, changed) = {
            let mut held = BOND.lock();
            let bond = held.as_mut()?;
            let message = bond.poll(inet6::now_ms());
            (message, bond.due(), publish(bond))
        };
        if changed {
            // Its thread tells the interface table and the DHCP client.
            link().into_iter().for_each(super::wake_dhcp_worker);
        }
        if MOVED.swap(false, Ordering::AcqRel) {
            announce();
        }
        let Some((port, frame)) = message else { return due };
        // One that is lost is made up for by the next.
        let _ = super::send_frame(Link::Ethernet(port), &frame, None);
    }
}

/// Have the packets take the ports that `bond` has them take now. Returns whether it has a
/// link now and had none, or the other way around.
fn publish(bond: &mut Bond) -> bool {
    let plan = bond.plan();
    let old = Plan::unpack(PLAN.swap(plan.pack(), Ordering::AcqRel));
    let [a, b, c, d, e, f] = bond.mac;
    ADDRESS.store(u64::from_be_bytes([0, 0, a, b, c, d, e, f]), Ordering::Release);
    if bond.moves() && !plan.ports().is_empty() && plan.ports() != old.ports() {
        MOVED.store(true, Ordering::Release);
    }
    plan.ports().is_empty() != old.ports().is_empty()
}

/// Tell the switches by the port that carries now where the bond is: by an ARP request for
/// each of its own IPv4 addresses (RFC 5227 section 3's announcement), and an advertisement
/// of each IPv6 one (RFC 4861 section 7.2.6). Without either, any frame to all teaches
/// them the hardware address: a probe for no address, which no host answers or keeps (RFC
/// 5227 section 2.1.1). Those that pass groups on by port also hear of each one again.
fn announce() {
    let Some(bond) = link() else { return };
    let addresses = with_table(|table| table.address_list());
    let mut told = inet6::announce(bond);
    for address in addresses.as_slice().iter().filter(|address| address.link == bond) {
        told |= arp::request(bond, &address.ip).is_ok();
    }
    if !told {
        let _ = arp::probe_none(bond);
    }
    igmp::restate(bond);
}

/// How often a driver without word of its link's changes looks at that of `port`, in
/// milliseconds. None for one that is in no bond.
#[cfg(target_arch = "x86_64")]
pub fn monitor(port: Link) -> Option<u64> {
    if !ports::is_bonded(port) {
        return None;
    }
    let monitor = BOND.lock().as_ref()?.settings.monitor;
    Some(if monitor == 0 { 1000 } else { u64::from(monitor).clamp(50, 1000) })
}

/// The link of the port `link` changed, or it went up or down, or the bond itself did.
pub(super) fn look(link: Link) {
    let Some(port) = link.port() else { return };
    if ports::is_bonded(link) {
        let works = ports::linked(link) && ports::is_up(link);
        act(|bond, now| bond.link(port as u8, works, now));
    } else if ports::card(link) == Some(ports::Card::Bond) {
        act(|bond, now| bond.set_up(ports::is_up(link), now));
    }
}

// ---------------------------------------------------------------------------
// Packets

/// Take a frame that starts with `head` and has `len` bytes, which came by `port` of the bond.
/// Returns the bond if the frame counts as the bond's.
pub(super) fn received(port: Link, head: &[u8], len: usize) -> Option<Link> {
    let number = port.port()? as u8;
    let to = head.first_chunk::<6>()?;
    if let Some(traffic) = ports::traffic(port) {
        traffic.received(len, to);
    }
    if head.get(12..ETHERNET_HEADER_SIZE)? == ETHERTYPE_SLOW.to_be_bytes() {
        act(|bond, now| bond.received(number, head, now));
        return None;
    }
    if !plan().takes(number) {
        return None;
    }
    // It is the one behind the cards.
    ports::links().last()
}

/// Send `frame` by the port, or the ports, that it goes by.
pub(super) fn transmit(frame: &[u8]) -> Result<(), &'static str> {
    let mut sent = Err("no port of the bond carries");
    for port in plan().picks(frame, || TURN.fetch_add(1, Ordering::Relaxed)) {
        let one = super::send_frame(Link::Ethernet(*port), frame, None);
        if sent.is_err() {
            sent = one;
        }
    }
    sent
}

/// The Mb/s of the ports that carry, and whether they are full duplex: together where
/// each packet goes by one of them, else the slowest. None if one is not known.
pub(super) fn speed() -> Option<(u32, bool)> {
    let plan = plan();
    let speeds = plan.ports().iter().map(|port| port_speed(*port));
    let add = |(sum, every): (u32, bool), (mbps, full): (u32, bool)| {
        (if plan.is_single() { sum + mbps } else { sum.min(mbps) }, every && full)
    };
    speeds.reduce(|one, other| Some(add(one?, other?)))?
}

fn port_speed(port: u8) -> Option<(u32, bool)> {
    match ports::settings(Link::Ethernet(port)) {
        Some(Settings::Copper(phy)) => phy.speed,
        _ => None,
    }
}

/// Whether the port that a connection's segments leave by has no room, `head` being such a
/// frame's start with only its addresses and ports in place. Where the plan goes by more,
/// whether no port has.
pub(super) fn is_full(head: &[u8]) -> bool {
    let full = |port: &u8| ports::is_full(Link::Ethernet(*port));
    let plan = plan();
    match plan.picks_by_ports(head) {
        Some(port) => full(&port),
        None => plan.ports().iter().all(full),
    }
}

/// Whether each port that carries gathers a frame from a head and fragments, which goes by
/// one of them.
pub(super) fn gathers() -> bool {
    let plan = plan();
    plan.is_single() && plan.ports().iter().all(|port| ports::gathers(Link::Ethernet(*port)))
}

/// The largest frame that each segments in one request.
pub(super) fn tso_max_frame() -> Option<usize> {
    plan().ports().iter().map(|port| ports::tso_max_frame(Link::Ethernet(*port))).min()?
}

pub(super) fn transmit_fragments(
    head: &[u8],
    fragments: &Fragments,
    offload: Option<TxOffload>,
) -> Result<(), OffloadError> {
    let plan = plan();
    let [port] = *plan.picks(head, || TURN.fetch_add(1, Ordering::Relaxed)) else {
        return Err(OffloadError::Unsupported("Not one port carries"));
    };
    let port = Link::Ethernet(port);
    let sent = ports::transmit_fragments(port, head, fragments, offload);
    if sent.is_ok() {
        super::count_sent(port, head.len() + fragments.len(), true);
    }
    sent
}

// ---------------------------------------------------------------------------
// Changes by an administrator

const NONE: Refused = (ENODEV, "There is no such bond");

/// Make the bond, down and without ports, with this name or `bond0`, and with `options`.
pub(super) fn make(name: &Name, options: &[Change]) -> Result<Link, Refused> {
    let _one = ADMIN.lock();
    if ports::count() == 0 {
        return Err((EOPNOTSUPP, "The machine has no network card for a bond"));
    }
    // One that is not made has changed nothing.
    let mut mac = [0; 6];
    crate::random::fill(&mut mac);
    // Its own until it has a port: administered here, and of one station.
    mac[0] = mac[0] & !1 | 2;
    let mut bond = Bond::new(mac);
    options.iter().try_for_each(|option| bond.change(*option, 0))?;
    let link = with_table(|table| table.add_bond(name)).map_err(|errno| match errno {
        EEXIST => (EEXIST, "There is a link with this name"),
        EOPNOTSUPP => (EOPNOTSUPP, "There can be one bond here"),
        errno => (errno, ""),
    })?;
    static STARTED: AtomicBool = AtomicBool::new(false);
    ports::set_bond(link, true);
    publish(&mut bond);
    *BOND.lock() = Some(bond);
    dhcp::resume(link);
    if STARTED.swap(true, Ordering::AcqRel) {
        super::wake_dhcp_worker(link);
    } else {
        rx_poll::start_worker(link);
    }
    Ok(link)
}

/// Change the options of the bond `link`, all or, when one is refused, those before it.
pub(super) fn change(link: Link, options: &[Change]) -> Result<(), Refused> {
    let _one = ADMIN.lock();
    is_bond(link)?;
    act(|bond, now| options.iter().try_for_each(|option| bond.change(*option, now))).ok_or(NONE)?
}

fn is_bond(link: Link) -> Result<(), Refused> {
    if self::link() == Some(link) { Ok(()) } else { Err((EOPNOTSUPP, "That link is no bond")) }
}

/// Release its ports and take the bond `link` away.
pub(super) fn remove(link: Link) -> Result<(), Refused> {
    let _one = ADMIN.lock();
    is_bond(link)?;
    for port in ports::links().filter(|port| ports::is_bonded(*port)) {
        release(port);
    }
    // Down in the table too, which is what ends its IPv6, while it is still among the ports.
    with_table(Table::down_bond);
    ports::set_up(link, false);
    dhcp::hold_static(link);
    dhcp::forget_lease(link);
    arp::flush(link);
    proxies::forget(link);
    inet6::forget_set(link);
    inet6::refresh();
    *BOND.lock() = None;
    ADDRESS.store(0, Ordering::Release);
    PLAN.store(0, Ordering::Release);
    with_table(Table::remove_bond);
    ports::set_bond(link, false);
    Ok(())
}

/// Give the bond `bond` the port `port`, or, with none, release `port` from its bond.
pub(super) fn set_master(port: Link, bond: Option<Link>) -> Result<(), Refused> {
    let _one = ADMIN.lock();
    let Some(bond) = bond else {
        if ports::is_bonded(port) {
            release(port);
        }
        return Ok(());
    };
    is_bond(bond)?;
    if ports::is_bonded(port) {
        return Ok(());
    }
    with_table(|table| table.may_join(port)).map_err(|errno| match errno {
        EBUSY => (EBUSY, "A link joins a bond only while it is down"),
        _ => (EINVAL, "Only the port of a network card joins a bond"),
    })?;
    let (Some(number), Some(mac)) = (port.port(), ports::mac(port)) else { return Err((ENODEV, "")) };
    // The administrator's word ends its DHCP client, also in the middle of an exchange.
    dhcp::hold_static(port);
    dhcp::forget_lease(port);
    arp::flush(port);
    proxies::forget(port);
    inet6::forget_set(port);
    with_table(|table| table.join(port));
    ports::set_bonded(port, true);
    ports::set_up(port, true);
    act(|held, now| held.add(number as u8, mac, ports::linked(port), now)).ok_or(NONE)??;
    settle(port, bond);
    Ok(())
}

/// Have `port`, of the bond until now, stand for itself, down as after a boot without it.
fn release(port: Link) {
    let Some(number) = port.port() else { return };
    act(|bond, now| bond.remove(number as u8, now));
    with_table(|table| table.part(port));
    ports::set_up(port, false);
    ports::set_bonded(port, false);
    dhcp::resume(port);
    settle(port, port);
}

/// Tell the rest of the stack that `port` came to the bond or left it.
fn settle(port: Link, other: Link) {
    super::apply_multicast_filter();
    inet6::refresh();
    super::wake_dhcp_worker(port);
    super::wake_dhcp_worker(other);
}

// ---------------------------------------------------------------------------
// What is shown

/// What rtnetlink and sysfs tell of `link`, as the bond or as a port of it.
pub fn shown(link: Link) -> Option<Shown> {
    let number = link.port()? as u8;
    Some(BOND.lock().as_ref()?.shown(number, plan().ports().contains(&number)))
}

/// Its name, in /proc/net/bonding/.
pub fn name() -> Option<Name> {
    let link = link()?;
    Some(*control::names().get(link))
}

/// /proc/net/bonding/ of the bond. ENODEV without one.
pub fn proc_net_bonding() -> Result<String, i32> {
    // The lock masks interrupts, so the copy and the text are made without it.
    let bond = BOND.lock().clone().ok_or(ENODEV)?;
    let names = control::names();
    let mut text = String::new();
    text.try_reserve(2048 + bond.members().count() * 1024).map_err(|_| ENOMEM)?;
    let rate = |port: Option<u8>| port.map_or_else(speed, port_speed);
    bond.show(&mut text, carries(), &|port| *names.get(Link::Ethernet(port)), &rate).map_err(|_| ENOMEM)?;
    Ok(text)
}
