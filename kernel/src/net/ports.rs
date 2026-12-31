//! The ports of the machine's network cards, of which each is an interface
//! (`Link::Ethernet`), with or without a cable: which card each is of, whether it
//! is up and has a link, and what it carried. The rest of the stack names an
//! interface, and this gives the work to the driver, or to the bond of several ports
//! (`bond.rs`), which is one more port behind them.

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use spin::Once;

use super::bond;
use super::counters::Interface;
use super::interface::{Link, CARDS, MAX_PORTS};
use super::packet::Fragments;
#[cfg(target_arch = "x86_64")]
use crate::drivers::virtio::net_legacy as virtio;
#[cfg(target_arch = "aarch64")]
use crate::drivers::virtio::net_mmio as virtio;
use crate::drivers::virtio::net_offload::{OffloadError, TxOffload};
#[cfg(target_arch = "aarch64")]
use crate::drivers::virtio::net_pci;
#[cfg(target_arch = "x86_64")]
use crate::drivers::{bcm5720, rtl8139};
use crate::drivers::e1000;

/// A port, as its driver counts its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Card {
    #[cfg(target_arch = "x86_64")]
    Bcm5720(u8),
    /// Parallels' cards.
    #[cfg(target_arch = "aarch64")]
    VirtioPci(u8),
    #[cfg(target_arch = "aarch64")]
    VirtioMmio(u8),
    E1000(u8),
    #[cfg(target_arch = "x86_64")]
    VirtioPci(u8),
    #[cfg(target_arch = "x86_64")]
    Rtl8139(u8),
    /// None: it is the bond.
    Bond,
}

struct Port {
    card: Once<Card>,
    /// Whether the interface is up (netdevice(7) IFF_UP), and whether it has a
    /// link: the interface table's flags, kept where the receive and transmit
    /// paths read them without the table's lock.
    up: AtomicBool,
    linked: AtomicBool,
    /// It belongs to the bond.
    bonded: AtomicBool,
    /// How many of its send queues have no room (`note_full`).
    full: AtomicUsize,
    traffic: Interface,
}

/// How many ports there are, and whether one of them gathers a frame from a head and
/// fragments: found once, and asked for each packet.
static COUNT: AtomicUsize = AtomicUsize::new(0);
static GATHERS: AtomicBool = AtomicBool::new(false);
/// How many send queues have no room, of all ports.
static FULL: AtomicUsize = AtomicUsize::new(0);

static PORTS: [Port; MAX_PORTS] = [const {
    Port {
        card: Once::new(),
        up: AtomicBool::new(true),
        linked: AtomicBool::new(false),
        bonded: AtomicBool::new(false),
        full: AtomicUsize::new(0),
        traffic: Interface::new(),
    }
}; MAX_PORTS];

/// Every port that the drivers found, in the order of the interfaces' numbers.
fn found() -> impl Iterator<Item = Card> {
    #[cfg(target_arch = "x86_64")]
    let found = (0..bcm5720::count())
        .map(|slot| Card::Bcm5720(slot as u8))
        .chain((0..e1000::count()).map(|unit| Card::E1000(unit as u8)))
        .chain((0..virtio::count()).map(|unit| Card::VirtioPci(unit as u8)))
        .chain((0..rtl8139::count()).map(|unit| Card::Rtl8139(unit as u8)));
    #[cfg(target_arch = "aarch64")]
    let found = (0..net_pci::count())
        .map(|unit| Card::VirtioPci(unit as u8))
        .chain((0..virtio::count()).map(|unit| Card::VirtioMmio(unit as u8)))
        .chain((0..e1000::count()).map(|unit| Card::E1000(unit as u8)));
    found
}

/// Number the ports. Called once, after the drivers have looked for them, and
/// before anything uses an interface.
pub(super) fn find() {
    let mut count = 0;
    for (port, card) in PORTS[..CARDS].iter().zip(found()) {
        port.card.call_once(|| card);
        count += 1;
    }
    COUNT.store(count, Ordering::Release);
    GATHERS.store(links().any(gathers), Ordering::Release);
    {
        let _guard = super::net_lock_guard();
        super::INTERFACES.lock().set_ports(count);
    }
    for link in links() {
        let linked = driver_link_up(link);
        note_link(link, linked);
        if let (Some(card), Some([a, b, c, d, e, f])) = (card(link), mac(link)) {
            crate::serial_println!(
                "[net] {} is {card:?}, {a:02x}:{b:02x}:{c:02x}:{d:02x}:{e:02x}:{f:02x}, {}",
                Label(link),
                if linked { "with a link" } else { "without a link yet" },
            );
        }
    }
}

/// The bond is the port `link` now, down and without a link, or there is none any more.
/// Its ports are not its own then.
pub(super) fn set_bond(link: Link, there: bool) {
    let Some(port) = port(link) else { return };
    port.card.call_once(|| Card::Bond);
    port.up.store(false, Ordering::Release);
    port.linked.store(false, Ordering::Release);
    COUNT.store(link.port().unwrap_or(0) + usize::from(there), Ordering::Release);
}

/// Whether the port `link` belongs to the bond, which speaks for it.
pub fn is_bonded(link: Link) -> bool {
    port(link).is_some_and(|port| port.bonded.load(Ordering::Acquire))
}

pub(super) fn set_bonded(link: Link, bonded: bool) {
    if let Some(port) = port(link) {
        port.bonded.store(bonded, Ordering::Release);
    }
}

/// The first name of a port, as the log has it.
pub struct Label(pub Link);

impl fmt::Display for Label {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match card(self.0) {
            Some(Card::Bond) => f.write_str("the bond"),
            _ => write!(f, "eth{}", self.0.port().unwrap_or(0)),
        }
    }
}

/// How many ports there are. The interface table has one even without a card.
pub fn count() -> usize {
    COUNT.load(Ordering::Acquire)
}

/// A send queue of `card` has no room for another frame now, or has room again. Only a
/// driver whose card interrupts for the frames it has sent says so, and NetRx follows
/// each time that there is room again: TCP waits for it.
pub fn note_full(card: Card, full: bool) {
    let Some(port) = of(card).and_then(port) else { return };
    for count in [&port.full, &FULL] {
        if full {
            count.fetch_add(1, Ordering::SeqCst);
        } else {
            count.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

/// Whether a send queue of any port has no room.
pub(super) fn any_full() -> bool {
    FULL.load(Ordering::SeqCst) != 0
}

/// Whether one of the port `link` has none. The bond's are those of its ports
/// (`bond::is_full`).
pub(super) fn is_full(link: Link) -> bool {
    port(link).is_some_and(|port| port.full.load(Ordering::SeqCst) != 0)
}

/// Whether any port gathers.
pub(super) fn any_gathers() -> bool {
    GATHERS.load(Ordering::Acquire)
}

pub fn links() -> impl Iterator<Item = Link> {
    (0..count() as u8).map(Link::Ethernet)
}

/// The interface of `card`.
pub fn of(card: Card) -> Option<Link> {
    let at = PORTS.iter().position(|port| port.card.get() == Some(&card))?;
    Some(Link::Ethernet(at as u8))
}

fn port(link: Link) -> Option<&'static Port> {
    PORTS.get(link.port()?)
}

pub fn card(link: Link) -> Option<Card> {
    port(link)?.card.get().copied()
}

pub fn mac(link: Link) -> Option<[u8; 6]> {
    match card(link)? {
        #[cfg(target_arch = "x86_64")]
        Card::Bcm5720(slot) => bcm5720::mac_address(slot.into()),
        #[cfg(target_arch = "x86_64")]
        Card::VirtioPci(unit) => virtio::mac_address(unit.into()),
        #[cfg(target_arch = "x86_64")]
        Card::Rtl8139(unit) => rtl8139::mac_address(unit.into()),
        #[cfg(target_arch = "aarch64")]
        Card::VirtioPci(unit) => net_pci::mac_address(unit.into()),
        #[cfg(target_arch = "aarch64")]
        Card::VirtioMmio(unit) => virtio::mac_address(unit.into()),
        Card::E1000(unit) => e1000::mac_address(unit.into()),
        Card::Bond => bond::mac(),
    }
}

pub fn is_up(link: Link) -> bool {
    port(link).is_some_and(|port| port.up.load(Ordering::Acquire))
}

pub(super) fn set_up(link: Link, up: bool) {
    if let Some(port) = port(link) {
        port.up.store(up, Ordering::Release);
    }
}

/// Whether the port has a link, as its thread last saw it.
pub fn linked(link: Link) -> bool {
    port(link).is_some_and(|port| port.linked.load(Ordering::Acquire))
}

/// What the driver says of the port's link now. The BCM5720's thread filters
/// what it reads, and tells it by `set_linked`.
pub(super) fn driver_link_up(link: Link) -> bool {
    let Some(card) = card(link) else { return false };
    match card {
        #[cfg(target_arch = "x86_64")]
        Card::Bcm5720(_) => linked(link),
        #[cfg(target_arch = "x86_64")]
        Card::VirtioPci(unit) => virtio::link_up(unit.into()),
        #[cfg(target_arch = "x86_64")]
        Card::Rtl8139(unit) => rtl8139::link_up(unit.into()),
        #[cfg(target_arch = "aarch64")]
        Card::VirtioPci(unit) => net_pci::link_up(unit.into()),
        #[cfg(target_arch = "aarch64")]
        Card::VirtioMmio(unit) => virtio::link_up(unit.into()),
        Card::E1000(unit) => e1000::link_up(unit.into()),
        Card::Bond => bond::carries(),
    }
}

/// Put down whether the port has a link. True when that is new.
fn note_link(link: Link, linked: bool) -> bool {
    let Some(port) = port(link) else { return false };
    let changed = port.linked.swap(linked, Ordering::AcqRel) != linked;
    {
        let _guard = super::net_lock_guard();
        super::INTERFACES.lock().set_linked(link, linked);
    }
    bond::look(link);
    changed
}

/// The port has a link now, or has none: what the stack sends goes another way,
/// if there is one, and whoever watches the interfaces learns of it. From a
/// port's thread.
pub fn set_linked(link: Link, linked: bool) {
    if self::linked(link) != linked && note_link(link, linked) {
        crate::serial_println!(
            "[net] {}: link {}",
            Label(link),
            if linked { "up" } else { "down" },
        );
        super::inet6::refresh();
        super::notices::changed();
    }
}

/// An interrupt says that the link of `card` may have changed. Its thread looks.
pub fn link_changed(card: Card) {
    if let Some(link) = of(card) {
        super::wake_dhcp_worker(link);
    }
}

/// What the port has carried.
pub fn traffic(link: Link) -> Option<&'static Interface> {
    port(link).map(|port| &port.traffic)
}

pub(super) fn transmit(link: Link, frame: &[u8]) -> Result<(), &'static str> {
    match card(link).ok_or("no network device")? {
        #[cfg(target_arch = "x86_64")]
        Card::Bcm5720(slot) => bcm5720::transmit(slot.into(), frame),
        #[cfg(target_arch = "x86_64")]
        Card::VirtioPci(unit) => virtio::transmit(unit.into(), frame),
        #[cfg(target_arch = "x86_64")]
        Card::Rtl8139(unit) => rtl8139::transmit(unit.into(), frame),
        #[cfg(target_arch = "aarch64")]
        Card::VirtioPci(unit) => net_pci::transmit(unit.into(), frame),
        #[cfg(target_arch = "aarch64")]
        Card::VirtioMmio(unit) => virtio::transmit(unit.into(), frame),
        Card::E1000(unit) if !e1000::link_up(unit.into()) => Err("e1000 link down"),
        Card::E1000(unit) => e1000::transmit(unit.into(), frame),
        Card::Bond => bond::transmit(frame),
    }
}

/// The unit of the driver that gathers a frame from a head and fragments, when
/// the port is of one that does.
fn gathering(link: Link) -> Option<usize> {
    match card(link)? {
        #[cfg(target_arch = "x86_64")]
        Card::VirtioPci(unit) => Some(usize::from(unit)).filter(|unit| virtio::gathers(*unit)),
        #[cfg(target_arch = "aarch64")]
        Card::VirtioMmio(unit) => Some(usize::from(unit)),
        _ => None,
    }
}

pub(super) fn gathers(link: Link) -> bool {
    if card(link) == Some(Card::Bond) { bond::gathers() } else { gathering(link).is_some() }
}

/// The largest frame the port segments in one request.
pub(super) fn tso_max_frame(link: Link) -> Option<usize> {
    if card(link) == Some(Card::Bond) {
        return bond::tso_max_frame();
    }
    virtio::tso_max_frame(gathering(link)?)
}

pub(super) fn transmit_fragments(
    link: Link,
    head: &[u8],
    fragments: &Fragments,
    offload: Option<TxOffload>,
) -> Result<(), OffloadError> {
    if card(link) == Some(Card::Bond) {
        return bond::transmit_fragments(head, fragments, offload);
    }
    let unit = gathering(link).ok_or(OffloadError::Unsupported("No device gathers"))?;
    virtio::transmit_fragments(unit, head, fragments, offload)
}

/// Have the port receive multicast frames to any group, and with `promiscuous`
/// the frames for other hosts, where the card filters.
pub(super) fn set_receive_filter(link: Link, all: bool, promiscuous: bool) {
    match card(link) {
        #[cfg(target_arch = "x86_64")]
        Some(Card::Bcm5720(slot)) => bcm5720::set_receive_filter(slot.into(), all, promiscuous),
        Some(Card::E1000(unit)) => e1000::set_receive_filter(unit.into(), all, promiscuous),
        #[cfg(target_arch = "x86_64")]
        Some(Card::Rtl8139(unit)) => rtl8139::set_receive_filter(unit.into(), all, promiscuous),
        _ => {}
    }
}

/// The next frame that the port received, copied into `buffer`.
#[cfg(target_arch = "x86_64")]
pub(super) fn receive(link: Link, buffer: &mut [u8]) -> Option<usize> {
    match card(link)? {
        Card::Bcm5720(slot) => bcm5720::receive(slot.into(), buffer),
        Card::VirtioPci(unit) => virtio::receive(unit.into(), buffer),
        Card::Rtl8139(unit) => rtl8139::receive(unit.into(), buffer),
        Card::E1000(unit) if !e1000::can_receive(unit.into()) => None,
        Card::E1000(unit) => e1000::receive(unit.into(), buffer).ok(),
        // What its ports receive is its own.
        Card::Bond => None,
    }
}
