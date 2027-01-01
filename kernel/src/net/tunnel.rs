//! `/dev/net/tun`: a program's end of a tunnel device, an interface whose packets go
//! to that program instead of to a wire. What it writes comes in by the interface as
//! a card's packets do, through the firewall and the routes, and what the stack
//! sends there waits for it to read. `docs/networking.md` says what the requests do.
//!
//! `interface::tunnel_table` has the devices' settings, says who may take one, and says
//! which open file has it: a device's row names the file, and a file keeps nothing of its
//! device. So a file whose device was taken away has none, whichever comes next.
//! `DEVICES` has what carries their packets. Both, and the reader of a device's queue,
//! change in one step under the locks of both.
//!
//! Lock order: `DEVICES`, the interface table, and a device's queue. `net_lock_guard`
//! comes before `DEVICES`, because its end can run deferred work that sends here.

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use super::counters::{self, Interface, Mib};
use super::ethernet::{self, EthernetFrame};
use super::firewall::Pass;
use super::interface::{self, information, written, Asker, Kind, Link, Name, Tunnel, INFORMATION, MAX_TUNNELS};
use super::ipv4::{self, Handled, Ipv4Packet};
use super::{arp, inet6, link_layer, netdevice, proxies};
use crate::fs::attrs::Kgid;
use crate::fs::permissions::Credentials;
use crate::ipc::object::{Deliver, IpcFile};
use crate::ipc::poll::events::{POLLERR, POLLIN, POLLOUT};
use crate::process::privilege::{allowed, Operation};
use crate::socket::object::Socket;
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{EAGAIN, EBADFD, EBUSY, EINTR, EINVAL, EIO, ENOMEM};
use crate::syscall::userptr::{copy_from_user, copy_to_user};
use crate::task::park::{self, WaitEnd, WaitMode};
use crate::task::waitqueue::WaitQueue;

// The requests (Documentation/networking/tuntap, and the libc crate).
const TUNSETIFF: u64 = 0x4004_54ca;
const TUNSETPERSIST: u64 = 0x4004_54cb;
const TUNSETOWNER: u64 = 0x4004_54cc;
const TUNSETLINK: u64 = 0x4004_54cd;
const TUNSETGROUP: u64 = 0x4004_54ce;
const TUNGETFEATURES: u64 = 0x8004_54cf;
const TUNGETIFF: u64 = 0x8004_54d2;

/// The most bytes that wait for a program, beside `Kind::queue`'s packets.
const MOST_WAITING: usize = 4 * 1024 * 1024;
/// The most one write takes, and the longest packet in it that is looked at: a frame
/// with a VLAN's tag around the longest IP packet.
const MOST_WRITTEN: usize = 256 * 1024;
const LONGEST: usize = 65_535 + ethernet::ETHERNET_HEADER_SIZE + 4;

/// An open file of `/dev/net/tun`, as its device knows it.
struct Holder {
    /// The file's number, which no other ever has (`Tunnel::holder`).
    number: u64,
    /// Its last descriptor was closed, and `sweep` is to let its device go.
    closed: AtomicBool,
    waits: Arc<WaitQueue>,
}

/// What waits for the program that has a device.
struct Queue {
    packets: VecDeque<Vec<u8>>,
    bytes: usize,
    /// Who has the device. While nobody has it, its packets are lost.
    holder: Option<Arc<Holder>>,
    /// Whether the device is up. While it is not, its packets are lost too.
    up: bool,
}

pub(super) struct Device {
    pub(super) link: Link,
    kind: Kind,
    counted: Interface,
    queue: IrqSpinLock<Queue>,
    /// The packets that were ever put in the queue.
    arrivals: AtomicU64,
    /// It was taken away, and another may have its link.
    gone: AtomicBool,
}

static DEVICES: IrqSpinLock<[Option<Arc<Device>>; MAX_TUNNELS]> = IrqSpinLock::new([const { None }; MAX_TUNNELS]);
/// The files of `/dev/net/tun` that were ever opened.
static OPENED: AtomicU64 = AtomicU64::new(0);
/// A file was closed where its device could not be let go.
static CLOSED: AtomicBool = AtomicBool::new(false);

fn device(link: Link) -> Option<Arc<Device>> {
    let devices = DEVICES.lock();
    let device = devices.iter().flatten().find(|device| device.link == link);
    device.cloned()
}

/// What a device held when it was let go, to be freed once no lock is held.
type Left = (Option<Arc<Holder>>, VecDeque<Vec<u8>>);

impl Device {
    fn new(holder: Arc<Holder>) -> Self {
        let queue = Queue { packets: VecDeque::new(), bytes: 0, holder: Some(holder), up: false };
        Self {
            link: Link::Loopback,
            kind: Kind::Tun,
            counted: Interface::new(),
            queue: IrqSpinLock::new(queue),
            arrivals: AtomicU64::new(0),
            gone: AtomicBool::new(false),
        }
    }

    /// Queue `packet` for the program. False when it is lost.
    fn queue(&self, packet: Vec<u8>) -> bool {
        let holder = {
            let mut queue = self.queue.lock();
            let Some(holder) = queue.holder.clone().filter(|_| queue.up) else { return false };
            let full = queue.packets.len() >= self.kind.queue() as usize || queue.bytes + packet.len() > MOST_WAITING;
            if full || queue.packets.try_reserve(1).is_err() {
                return false;
            }
            queue.bytes += packet.len();
            queue.packets.push_back(packet);
            self.arrivals.fetch_add(1, Ordering::Release);
            holder
        };
        holder.waits.notify_all();
        true
    }

    fn take(&self) -> Option<Vec<u8>> {
        let mut queue = self.queue.lock();
        let packet = queue.packets.pop_front()?;
        queue.bytes -= packet.len();
        Some(packet)
    }

    fn waits(&self) -> bool {
        !self.queue.lock().packets.is_empty()
    }

    /// Nobody has the device any more, and what waits in it is nobody's.
    fn let_go(&self) -> Left {
        let mut queue = self.queue.lock();
        queue.bytes = 0;
        (queue.holder.take(), core::mem::take(&mut queue.packets))
    }

    /// The number of the file that has it, if that was closed.
    fn closed(&self) -> Option<u64> {
        let queue = self.queue.lock();
        queue.holder.as_ref().filter(|holder| holder.closed.load(Ordering::SeqCst)).map(|holder| holder.number)
    }
}

/// Give what `link`'s device sends, a packet of a TUN's or a frame of a TAP's, to its
/// program. The packet sockets but `sender` see it go. One that finds no room is
/// lost, as on a wire.
pub(super) fn give(link: Link, packet: Vec<u8>, sender: Option<&Socket>) -> Result<(), &'static str> {
    let device = device(link).ok_or("no such device")?;
    crate::socket::packet::tap_link(link, &packet, true, sender);
    let bytes = packet.len();
    device.counted.sent(bytes, device.queue(packet));
    Ok(())
}

/// `give`, for a frame that its sender keeps.
pub(super) fn send(link: Link, frame: &[u8], sender: Option<&Socket>) -> Result<(), &'static str> {
    give(link, copy(frame).ok_or("no memory")?, sender)
}

/// `give`, for a packet socket.
pub(crate) fn give_from(link: Link, packet: Vec<u8>, sender: &Socket) -> Result<(), &'static str> {
    give(link, packet, Some(sender))
}

fn copy(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).ok()?;
    copy.extend_from_slice(bytes);
    Some(copy)
}

/// Receive `data`, which the program of `device` wrote. It is as untrusted as what a wire
/// brings, and goes through the same checks. `Retry` is `ipv4`'s.
pub(super) fn receive(device: &Device, data: &[u8], pass: &mut Pass) -> Handled {
    let (link, kind) = (device.link, device.kind);
    if device.gone.load(Ordering::Acquire) || !super::config().is_up(link) {
        return Handled::Done;
    }
    super::no_packet_src_mac();
    if kind == Kind::Tun {
        return match data.first().map(|byte| byte >> 4) {
            Some(4) => receive4(link, data, false, pass),
            Some(6) => inet6::receive_from(link, &[0; 6], data, pass),
            _ => Handled::Done,
        };
    }
    let Some(frame) = EthernetFrame::parse(data) else { return Handled::Done };
    let to_many = frame.dst_mac[0] & 1 != 0;
    if !to_many && super::link_mac(link) != Some(frame.dst_mac) {
        return Handled::Done;
    }
    match frame.ethertype {
        ethernet::ETHERTYPE_ARP => {
            if let Some(packet) = arp::ArpPacket::parse(frame.payload) {
                arp::handle_arp(link, &frame, &packet);
            }
            Handled::Done
        }
        ethernet::ETHERTYPE_IPV4 => receive4(link, frame.payload, to_many, pass),
        ethernet::ETHERTYPE_IPV6 => inet6::receive_from(link, &frame.dst_mac, frame.payload, pass),
        _ => Handled::Done,
    }
}

fn receive4(link: Link, data: &[u8], to_many: bool, pass: &mut Pass) -> Handled {
    let Some(ip) = Ipv4Packet::parse(data) else {
        counters::count(Mib::IpInReceives);
        counters::count(Mib::IpInHdrErrors);
        return Handled::Done;
    };
    ipv4::handle_from_tunnel(&Ipv4Packet { link, ..ip }, to_many, pass)
}

/// What a device has carried, given to `show`. None once it is gone.
pub(super) fn counted<R>(link: Link, show: impl FnOnce(&Interface) -> R) -> Option<R> {
    device(link).map(|device| show(&device.counted))
}

/// A setting of the device was changed by an interface request, which took it `down` or did
/// not. What waits in a device that goes down is lost, also when it is up again by now.
pub(super) fn changed(link: Link, down: bool) {
    let left: Left = {
        let _guard = super::net_lock_guard();
        let devices = DEVICES.lock();
        let table = super::INTERFACES.lock();
        let Some(device) = devices.iter().flatten().find(|device| device.link == link) else { return };
        let mut queue = device.queue.lock();
        queue.up = table.is_up(link);
        let lost = if down || !queue.up {
            queue.bytes = 0;
            core::mem::take(&mut queue.packets)
        } else {
            VecDeque::new()
        };
        (queue.holder.clone(), lost)
    };
    tell(left);
}

/// Wake who waits for the device, and free what waited in it.
fn tell((holder, _): Left) {
    if let Some(holder) = holder {
        holder.waits.notify_all();
    }
}

/// Take the device away, whoever has it (ip-link(8)'s delete). ENODEV for a link that
/// is none.
pub(super) fn remove(link: Link) -> Result<(), i32> {
    let gone = {
        let _guard = super::net_lock_guard();
        let mut devices = DEVICES.lock();
        let mut table = super::INTERFACES.lock();
        table.remove_tunnel(link)?;
        let slot = devices.iter_mut().find(|slot| slot.as_ref().is_some_and(|device| device.link == link));
        slot.and_then(Option::take).map(|device| {
            device.gone.store(true, Ordering::Release);
            (device.let_go(), device)
        })
    };
    if let Some((left, _)) = gone {
        tell(left);
    }
    forget(link);
    Ok(())
}

/// The device is gone: so are its neighbors and its IPv6.
fn forget(link: Link) {
    arp::flush(link);
    proxies::forget(link);
    inet6::refresh();
}

/// Let go of the devices whose files are closed.
fn sweep() {
    loop {
        // Freed once no lock is held.
        let (link, gone, _left, _device) = {
            let _guard = super::net_lock_guard();
            let mut devices = DEVICES.lock();
            let mut table = super::INTERFACES.lock();
            let closed = |slot: &mut Option<Arc<Device>>| Some((slot.as_ref()?.closed()?, slot.clone()?));
            let Some((number, device)) = devices.iter_mut().find_map(closed) else { return };
            let gone = table.detach(number).is_some_and(|(_, gone)| gone);
            if gone {
                device.gone.store(true, Ordering::Release);
                let of = |slot: &&mut Option<Arc<Device>>| slot.as_ref().is_some_and(|other| Arc::ptr_eq(other, &device));
                devices.iter_mut().find(of).map(Option::take);
            }
            (device.link, gone, device.let_go(), device)
        };
        if gone {
            forget(link);
        } else {
            super::notices::changed();
        }
    }
}

/// `sweep`, if a file was closed where that could not be done.
pub(crate) fn drain_abandoned() {
    if CLOSED.swap(false, Ordering::SeqCst) {
        sweep();
    }
}

/// Take or make the device that `ifreq` names for the file `own`, and put its name there.
/// EEXIST when the file has one.
fn attach(ifreq: &mut [u8; netdevice::IFREQ_SIZE], own: &Arc<Holder>) -> Result<(), i32> {
    let cred = Credentials::current(false).map_err(|errno| errno as i32)?;
    let in_group = |group| cred.in_group(Kgid::stored(group));
    let root = allowed(&cred, Operation::NetAdmin);
    let who = Asker { file: own.number, root, user: cred.euid.number(), in_group: &in_group };
    let (name, flags) = ifreq.split_first_chunk_mut::<{ interface::IFNAMSIZ }>().ok_or(EINVAL)?;
    let flags = u16::from_ne_bytes([flags[0], flags[1]]);
    // An address of its own maker's (IEEE 802's local bit), to one host.
    let [first, mac @ .., _, _] = crate::random::next_u64().to_ne_bytes();
    let mac = [first & !1 | 2, mac[0], mac[1], mac[2], mac[3], mac[4]];
    // One that was closed is free for the next.
    sweep();
    let mut fresh = Some(Arc::try_new(Device::new(own.clone())).map_err(|_| ENOMEM)?);
    let new = {
        let _guard = super::net_lock_guard();
        let mut devices = DEVICES.lock();
        let mut table = super::INTERFACES.lock();
        let (link, new) = table.attach(name, flags, mac, &who)?;
        *name = *table.names().get(link);
        if let Some(there) = devices.iter().flatten().find(|device| device.link == link) {
            there.queue.lock().holder = Some(own.clone());
        } else if let (Some(mut device), Some(settings)) = (fresh.take(), table.tunnel(link)) {
            if let Some(device) = Arc::get_mut(&mut device) {
                (device.link, device.kind) = (link, settings.kind);
            }
            // As many as the table has.
            if let Some(free) = devices.iter_mut().find(|slot| slot.is_none()) {
                *free = Some(device);
            }
        }
        new
    };
    if new {
        inet6::refresh();
    } else {
        super::notices::changed();
    }
    Ok(())
}

/// An open file of `/dev/net/tun`. Its device is the one TUNSETIFF gave it, for as
/// long as the device is there.
pub struct File {
    own: Arc<Holder>,
}

/// A file's device, its settings, and its name.
struct Held {
    device: Arc<Device>,
    settings: Tunnel,
    name: Name,
}

impl core::fmt::Debug for File {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("tunnel")
    }
}

impl File {
    pub fn open() -> Result<Arc<dyn IpcFile>, u64> {
        let waits = Arc::try_new(WaitQueue::new()).map_err(|_| ENOMEM as u64)?;
        let number = OPENED.fetch_add(1, Ordering::Relaxed);
        let own = Arc::try_new(Holder { number, closed: AtomicBool::new(false), waits }).map_err(|_| ENOMEM as u64)?;
        Ok(Arc::try_new(Self { own }).map_err(|_| ENOMEM as u64)?)
    }

    /// The file's device: EBADFD before TUNSETIFF, and once the device was taken away.
    fn held(&self) -> Result<Held, i32> {
        let _guard = super::net_lock_guard();
        let devices = DEVICES.lock();
        let table = super::INTERFACES.lock();
        let settings = *table.held(self.own.number).ok_or(EBADFD)?;
        let link = Link::Tunnel(settings.index);
        let device = devices.iter().flatten().find(|device| device.link == link).ok_or(EBADFD)?.clone();
        Ok(Held { device, settings, name: *table.names().get(link) })
    }

    pub fn ioctl(&self, request: u64, arg: u64) -> Result<u64, u64> {
        self.request(request, arg).map(|()| 0).map_err(|errno| errno as u64)
    }

    fn request(&self, request: u64, arg: u64) -> Result<(), i32> {
        let fault = |errno: u64| errno as i32;
        let ifreq = arg as *mut [u8; netdevice::IFREQ_SIZE];
        match request {
            TUNGETFEATURES => {
                return copy_to_user(arg as *mut u32, &u32::from(interface::FEATURES)).map_err(fault);
            }
            TUNSETIFF => {
                let mut asked = copy_from_user(ifreq.cast_const()).map_err(fault)?;
                attach(&mut asked, &self.own)?;
                return copy_to_user(ifreq, &asked).map_err(fault);
            }
            _ => {}
        }
        let Held { settings, name: named, .. } = self.held()?;
        let cred = || Credentials::current(false).map_err(fault);
        let change = |change: &dyn Fn(&mut Tunnel)| {
            let admin = allowed(&cred()?, Operation::NetAdmin);
            let _guard = super::net_lock_guard();
            let mut table = super::INTERFACES.lock();
            table.change_held(self.own.number, admin, change)
        };
        // An ID of the caller's user namespace.
        let id = u32::try_from(arg & 0xffff_ffff).ok().filter(|id| *id != u32::MAX).ok_or(EINVAL);
        match request {
            TUNSETPERSIST => change(&|tunnel| tunnel.persists = arg as u32 != 0),
            TUNSETOWNER => {
                let owner = cred()?.user_ns.user(id?).ok_or(EINVAL)?.number();
                change(&|tunnel| tunnel.owner = Some(owner))
            }
            TUNSETGROUP => {
                let group = cred()?.user_ns.group(id?).ok_or(EINVAL)?.number();
                change(&|tunnel| tunnel.group = Some(group))
            }
            // A device is of its own kind alone here.
            TUNSETLINK if settings.up => Err(EBUSY),
            TUNSETLINK => {
                let own = if settings.kind == Kind::Tun { link_layer::ARPHRD_NONE } else { link_layer::ARPHRD_ETHER };
                if arg as u32 == u32::from(own) { Ok(()) } else { Err(EINVAL) }
            }
            TUNGETIFF => {
                let mut answer = [0; netdevice::IFREQ_SIZE];
                let (name, flags) = answer.split_at_mut(interface::IFNAMSIZ);
                name.copy_from_slice(&named);
                flags[..2].copy_from_slice(&settings.flags().to_ne_bytes());
                copy_to_user(ifreq, &answer).map_err(fault)
            }
            _ => Err(EINVAL),
        }
    }

    fn receive(&self, bytes: &[u8]) -> Result<u64, i32> {
        let Held { device, settings, .. } = self.held()?;
        let (ethertype, start) = written(settings.kind, settings.informs, bytes)?;
        if !settings.up {
            return Err(EIO);
        }
        let packet = &bytes[start..];
        // What says that it is another thing than it is goes nowhere, and so does
        // what no interface can carry.
        let version = packet.first().map(|byte| byte >> 4);
        let sound = settings.kind == Kind::Tap
            || matches!((ethertype, version), (ethernet::ETHERTYPE_IPV4, Some(4)) | (ethernet::ETHERTYPE_IPV6, Some(6)));
        if sound && packet.len() <= LONGEST {
            let data = copy(packet).ok_or(ENOMEM)?;
            crate::socket::packet::tap_link(device.link, packet, false, None);
            let to = if settings.kind == Kind::Tap { packet.first_chunk() } else { None };
            device.counted.received(packet.len(), to.unwrap_or(&[0; 6]));
            // Full, the queue loses it, as a wire can.
            let _ = super::enqueue_received(data, device);
            super::drain_loopback_queue();
        }
        Ok(bytes.len() as u64)
    }
}

impl Drop for File {
    fn drop(&mut self) {
        // The device's own reference tells `sweep`, whoever makes it.
        self.own.closed.store(true, Ordering::SeqCst);
        if crate::socket::object::release_may_run_here() {
            return sweep();
        }
        CLOSED.store(true, Ordering::SeqCst);
        crate::task::process_task::release_deferred();
    }
}

impl IpcFile for File {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        let device = crate::fs::devfs::DeviceType::Tunnel;
        if let Some(node) = crate::fs::devfs::lookup_by_inode(device.inode()) {
            crate::syscall::fs::fill_device_stat(st, device, node.rdev());
        }
    }

    fn describe(&self, out: &mut dyn core::fmt::Write) -> core::fmt::Result {
        let name = self.held().map(|held| held.name).unwrap_or_default();
        writeln!(out, "iff:\t{}", core::str::from_utf8(interface::text(&name)).unwrap_or(""))
    }

    fn poll_events(&self) -> i16 {
        match self.held() {
            Err(_) => POLLERR,
            Ok(held) if !held.settings.up => 0,
            Ok(held) if held.device.waits() => POLLIN | POLLOUT,
            Ok(_) => POLLOUT,
        }
    }

    fn poll_queue(&self) -> Option<Arc<WaitQueue>> {
        Some(self.own.waits.clone())
    }

    fn changes(&self) -> Option<(u64, u64)> {
        let arrivals = self.held().map_or(0, |held| held.device.arrivals.load(Ordering::Acquire));
        Some((arrivals, 0))
    }

    fn write_buffer_size(&self, requested: usize) -> usize {
        requested.min(MOST_WRITTEN)
    }

    fn write(&self, bytes: &[u8], _append: bool) -> Result<u64, u64> {
        self.receive(bytes).map_err(|errno| errno as u64)
    }

    fn has_records(&self) -> bool {
        true
    }

    fn answers_empty_read(&self) -> bool {
        false
    }

    /// One packet, cut to `count` bytes: what does not fit is lost.
    fn read_records(&self, count: usize, nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        loop {
            let Held { device, settings, .. } = self.held().map_err(|errno| errno as u64)?;
            let ahead = if settings.informs { INFORMATION } else { 0 };
            let room = count.checked_sub(ahead).ok_or(EINVAL as u64)?;
            if let Some(packet) = Some(&device).filter(|_| settings.up).and_then(|device| device.take()) {
                let shown = &packet[..packet.len().min(room)];
                if settings.informs {
                    deliver(&information(shown.len() < packet.len(), ethertype(settings.kind, &packet)))?;
                }
                deliver(shown)?;
                return Ok((ahead + shown.len()) as u64);
            }
            if nonblocking {
                return Err(EAGAIN as u64);
            }
            let ready = || self.poll_events() & (POLLIN | POLLERR) != 0;
            match park::wait(&self.own.waits, ready, None, WaitMode::Interruptible) {
                Ok(WaitEnd::Interrupted(errno)) => return Err(errno as u64),
                Ok(WaitEnd::NoMemory) => return Err(ENOMEM as u64),
                Ok(WaitEnd::Killed) | Err(_) => return Err(EINTR as u64),
                Ok(_) => {}
            }
        }
    }
}

/// The Ethernet type of a packet that a device sends.
fn ethertype(kind: Kind, packet: &[u8]) -> u16 {
    match kind {
        Kind::Tap => packet.get(12..14).map_or(0, |bytes| u16::from_be_bytes([bytes[0], bytes[1]])),
        Kind::Tun if packet.first().is_some_and(|byte| byte >> 4 == 6) => ethernet::ETHERTYPE_IPV6,
        Kind::Tun => ethernet::ETHERTYPE_IPV4,
    }
}
