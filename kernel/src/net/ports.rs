//! The ports of the machine's network cards, of which each is an interface
//! (`Link::Ethernet`), with or without a cable: which card each is of, whether it
//! is up and has a link, and what it carried. The rest of the stack names an
//! interface, and this gives the work to the driver, or to the bond of several ports
//! (`bond.rs`), which is one more port behind them.

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use spin::Once;

use super::bond;
use super::counters::Interface;
use super::ethtool::{self, Driver, Features, Settings};
use super::interface::{Link, CARDS, MAX_PORTS};
use super::mii::{self, Change, Fault, Keeper, Phy, Speed, Turn};
use super::netlink::Refusal;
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
use crate::sync::{IrqSpinLock, SleepLock};
use crate::task::nudge;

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
    /// The features of `CHANGE` that an administrator wants used.
    wanted: AtomicU32,
    /// How many of its send queues have no room (`note_full`).
    full: AtomicUsize,
    traffic: Interface,
}

/// The features that can be left unused. A device cuts segments only with their
/// checksums.
const CHANGE: u32 = ethtool::CHECKSUMS | ethtool::SEGMENTS;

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
        wanted: AtomicU32::new(CHANGE),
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
        doubt(link);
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
        doubt(link);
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

/// The largest frame the port segments in one request, unless it is not to.
pub(super) fn tso_max_frame(link: Link) -> Option<usize> {
    if port(link)?.wanted.load(Ordering::Relaxed) == CHANGE { segments(link) } else { None }
}

/// The same, whatever is wanted.
fn segments(link: Link) -> Option<usize> {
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

// ---------------------------------------------------------------------------
// What the drivers know, for ethtool(8)

/// The address of a card itself.
pub fn own_mac(link: Link) -> Option<[u8; 6]> {
    if card(link)? == Card::Bond { None } else { mac(link) }
}

/// The PHY of a port's card.
struct Copper {
    /// Held for each use of the PHY but the BCM5720's own, whose thread also reads the
    /// status. It sleeps, since a PHY takes a while to answer.
    keeper: SleepLock<Keeper>,
    /// What the keeper knows, for who only asks, who never waits for the PHY.
    known: IrqSpinLock<Known>,
    /// A setting has still to bring a link.
    on_trial: AtomicBool,
    /// The link may be another than at that reading.
    doubt: AtomicBool,
    /// When the port's thread has something to do for the PHY, or `NEVER`.
    due: AtomicU64,
}

struct Known {
    /// The last reading that settled.
    phy: Option<Phy>,
    /// The speed that the port is set to without negotiation.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))] // For the BCM5720.
    set: Option<Speed>,
    /// The last good settings go back, so `set` says nothing.
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))] // For the BCM5720.
    going_back: bool,
}

const NEVER: u64 = u64::MAX;

static COPPER: [Copper; CARDS] = [const {
    Copper {
        keeper: SleepLock::new(Keeper::new()),
        known: IrqSpinLock::new(Known { phy: None, set: None, going_back: false }),
        on_trial: AtomicBool::new(false),
        doubt: AtomicBool::new(true),
        due: AtomicU64::new(NEVER),
    }
}; CARDS];

fn copper(link: Link) -> Option<&'static Copper> {
    COPPER.get(link.port()?)
}

/// The link of a port may have changed: its thread looks at the PHY again.
pub fn doubt(link: Link) {
    if let Some(copper) = copper(link) {
        copper.doubt.store(true, Ordering::Release);
    }
}

/// The speed that a port is set to without negotiation, from who holds its PHY: as an
/// administrator set it, or as the PHY itself says while the last good settings go back.
#[cfg(target_arch = "x86_64")]
pub fn set_speed(link: Link, phy: &mut dyn mii::Registers) -> Result<Option<Speed>, &'static str> {
    let known = copper(link).map(|copper| {
        let known = copper.known.lock();
        (known.set, known.going_back)
    });
    match known {
        Some((_, true)) => mii::forced_speed(phy),
        known => Ok(known.and_then(|(set, _)| set)),
    }
}

/// Whether a setting of the port has still to bring a link.
pub(super) fn on_trial(link: Link) -> bool {
    copper(link).is_some_and(|copper| copper.on_trial.load(Ordering::Acquire))
}

/// Run `f` on the PHY of a card that has one, and on what is kept of it.
fn with_keeper<R>(link: Link, f: impl FnOnce(&mut Keeper, &mut dyn mii::Registers) -> R) -> Option<R> {
    let copper = copper(link)?;
    let mut keeper = copper.keeper.lock();
    with_phy(link, |phy| {
        let done = f(&mut keeper, phy);
        *copper.known.lock() = Known { phy: keeper.settled(), set: keeper.set(), going_back: keeper.going_back() };
        copper.on_trial.store(keeper.on_trial(), Ordering::Release);
        copper.due.store(keeper.due().unwrap_or(NEVER), Ordering::Release);
        done
    })
}

/// Have the PHY of a port do what `order` says of what it does now. True when that is
/// something. `failed` words why it cannot. None for a port without a PHY.
pub(super) fn change_phy(
    link: Link,
    order: impl FnOnce(&Phy) -> Result<Option<Change>, Refusal>,
    failed: impl Fn(Fault) -> Refusal,
) -> Option<Result<bool, Refusal>> {
    let done = with_keeper(link, |keeper, phy| {
        let up = keeper.ready(phy, nudge::now_ns()).map_err(&failed)?;
        let does = keeper.look(phy).map_err(|error| failed(error.into()))?;
        let Some(change) = order(&does)? else { return Ok(false) };
        let linked = up || linked(link);
        keeper.change(phy, change, linked, nudge::now_ns()).map_err(|error| failed(error.into()))?;
        Ok(true)
    });
    // The thread sees to it that the link comes back.
    super::wake_dhcp_worker(link);
    done
}

/// Give the PHY of a port a turn: look at it where the link may have changed, and take
/// back a change that cost the link. Returns when the next is due. From the port's
/// thread.
pub fn tend(link: Link) -> Option<u64> {
    let copper = copper(link)?;
    let now = nudge::now_ns();
    let doubt = copper.doubt.swap(false, Ordering::AcqRel);
    if doubt || copper.due.load(Ordering::Acquire) <= now {
        match with_keeper(link, |keeper, phy| keeper.turn(phy, linked(link), doubt, now))? {
            Turn::Nothing => {}
            Turn::PutBack => {
                crate::serial_println!("[net] {}: its last good settings are back, after a change that failed or brought no link", Label(link));
                super::genetlink::put_back(link);
            }
            Turn::Stuck(error) => {
                crate::serial_println!("[net] {}: its last good settings do not go back yet: {error}", Label(link));
            }
        }
    }
    Some(copper.due.load(Ordering::Acquire)).filter(|due| *due != NEVER)
}

/// Run `f` on the PHY of a card that has one, whose keeper the caller holds.
fn with_phy<R>(link: Link, f: impl FnOnce(&mut dyn mii::Registers) -> R) -> Option<R> {
    match card(link)? {
        #[cfg(target_arch = "x86_64")]
        Card::Bcm5720(slot) => bcm5720::with_phy(slot.into(), f),
        #[cfg(target_arch = "x86_64")]
        Card::Rtl8139(unit) => rtl8139::with_phy(unit.into(), f),
        Card::E1000(unit) => e1000::with_phy(unit.into(), f),
        _ => None,
    }
}

/// The settings of a port's link, as its thread last read them. None for what is no port,
/// and for a card whose thread has not started it.
pub(super) fn settings(link: Link) -> Option<Settings> {
    match card(link)? {
        Card::Bond => Some(Settings::Plain(bond::speed())),
        #[cfg(target_arch = "aarch64")]
        Card::VirtioPci(_) | Card::VirtioMmio(_) => Some(Settings::Plain(None)),
        #[cfg(target_arch = "x86_64")]
        Card::VirtioPci(_) => Some(Settings::Plain(None)),
        _ => copper(link)?.known.lock().phy.map(Settings::Copper),
    }
}

/// How many entries the rings of a port have, for receiving and for sending.
pub(super) fn rings(link: Link) -> Option<(u32, u32)> {
    match card(link)? {
        #[cfg(target_arch = "x86_64")]
        Card::Bcm5720(_) => Some(bcm5720::RINGS),
        #[cfg(target_arch = "x86_64")]
        Card::VirtioPci(unit) => virtio::rings(unit.into()),
        #[cfg(target_arch = "aarch64")]
        Card::VirtioPci(unit) => net_pci::rings(unit.into()),
        #[cfg(target_arch = "aarch64")]
        Card::VirtioMmio(unit) => virtio::rings(unit.into()),
        Card::E1000(_) => Some(e1000::RINGS),
        // Its received frames lie one behind the other in one buffer.
        #[cfg(target_arch = "x86_64")]
        Card::Rtl8139(_) => None,
        Card::Bond => None,
    }
}

pub(super) fn features(link: Link) -> Features {
    let Some(port) = port(link) else { return Features::default() };
    let gathers = if gathers(link) { ethtool::GATHERS } else { 0 };
    let can = if segments(link).is_some() { CHANGE } else { 0 };
    let wanted = port.wanted.load(Ordering::Relaxed) & can;
    // The device makes checksums for the segments that it cuts, and for nothing else.
    let used = if wanted == CHANGE { CHANGE } else { 0 };
    Features { can, wanted: gathers | wanted, active: gathers | used }
}

/// Have the features of `asked` used, and not the others that can change, as `features`
/// said before. From who holds the lock of changes.
pub(super) fn want(link: Link, asked: u32, before: &Features) {
    if let Some(port) = port(link) {
        port.wanted.store(before.want(port.wanted.load(Ordering::Relaxed), asked), Ordering::Relaxed);
    }
}

/// The driver of a port, and where its device is. None for what has no device.
pub(super) fn driver(link: Link) -> Option<Driver> {
    let (name, unit) = match card(link)? {
        #[cfg(target_arch = "x86_64")]
        Card::Bcm5720(slot) => ("bcm5720", slot),
        #[cfg(target_arch = "x86_64")]
        Card::Rtl8139(unit) => ("rtl8139", unit),
        Card::VirtioPci(unit) => ("virtio-net", unit),
        #[cfg(target_arch = "aarch64")]
        Card::VirtioMmio(unit) => {
            let base = virtio::base(unit.into())?;
            return Some(Driver { name: "virtio-net", at: text(format_args!("{base:x}.virtio_mmio")) });
        }
        Card::E1000(unit) => ("e1000", unit),
        Card::Bond => return None,
    };
    let at = crate::drivers::pci::address_of(name, unit.into())
        .map_or([0; ethtool::TEXT], |(bus, device, function)| text(format_args!("0000:{bus:02x}:{device:02x}.{function}")));
    Some(Driver { name, at })
}

/// `words`, as far as they fit before a NUL.
fn text(words: fmt::Arguments<'_>) -> [u8; ethtool::TEXT] {
    struct Text([u8; ethtool::TEXT], usize);
    impl fmt::Write for Text {
        fn write_str(&mut self, part: &str) -> fmt::Result {
            let end = self.1 + part.len();
            self.0[..ethtool::TEXT - 1].get_mut(self.1..end).ok_or(fmt::Error)?.copy_from_slice(part.as_bytes());
            self.1 = end;
            Ok(())
        }
    }
    let mut text = Text([0; ethtool::TEXT], 0);
    let _ = fmt::write(&mut text, words);
    text.0
}
