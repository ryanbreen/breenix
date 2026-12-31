//! `/dev/bus/usb/001/NNN`: a USB device's interfaces that the kernel does not drive, for
//! programs that know the device, such as gpg with a reader for smart cards.
//! `docs/devices/usb.md` has the interface.
//!
//! Source authority: the kernel's USB document (Documentation/driver-api/usb/usb), its
//! chapter on the USB character device nodes, for the requests; USB 2.0, chapter 9, for
//! control transfers. The numbers and the layouts were printed by a C program compiled on
//! Debian 13. Where the document says nothing the choice is ours: the limits, what a
//! program is told of a device that was pulled out, and that the seat's owner may open a
//! reader for smart cards beside root.
//!
//! A program's own thread copies its bytes, in and out, and holds no lock then. The xHCI
//! worker does what was asked (`drivers::xhci::programs`) and waits for nobody here. A
//! lock here is taken with interrupts off, because a file's last reference can drop in the
//! scheduler, and nothing is freed under it. `desk` has the lists.

mod desk;

use super::usb_config::{self, Endpoint, Kind, SMART_CARDS};
use super::usb_inventory::UsbDevice;
use crate::drivers::xhci;
use crate::fs::devfs::seat::Admission;
use crate::ipc::object::{Deliver, IpcFile};
use crate::ipc::poll::events::{POLLERR, POLLHUP, POLLOUT};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{
    EACCES, EAGAIN, EBUSY, EFAULT, EINTR, EINVAL, ENODATA, ENODEV, ENOENT, ENOMEM, ENOTTY, EPERM, ETIMEDOUT,
};
use crate::syscall::userptr::{read_user_bytes, write_user_bytes};
use crate::task::park::{self, WaitEnd, WaitMode};
use crate::task::waitqueue::WaitQueue;
use crate::window::events::now_ns;
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
pub use desk::{Cut, LONGEST, LONGEST_CONTROL};
use desk::{interface_of, screen, Claim, Desk, Needs, Setup, FILES, MOST};

/// The nodes' major number. The minor numbers count from 0 on each bus.
const MAJOR: u32 = 189;
const NS_PER_MS: u64 = 1_000_000;
/// The longest that EP0 is a program's: the kernel's own requests wait behind it.
const CONTROL_NS: u64 = 10_000 * NS_PER_MS;
/// For a request that waits behind another one of its endpoint.
const CLEAR_NS: u64 = 10_000 * NS_PER_MS;

const CONTROL: u64 = 0xc018_5500;
const BULK: u64 = 0xc018_5502;
const RESETEP: u64 = 0x8004_5503;
const SETCONFIGURATION: u64 = 0x8004_5505;
const GETDRIVER: u64 = 0x4104_5508;
const SUBMITURB: u64 = 0x8038_550a;
const DISCARDURB: u64 = 0x550b;
const REAPURB: u64 = 0x4008_550c;
const REAPURBNDELAY: u64 = 0x4008_550d;
const CLAIMINTERFACE: u64 = 0x8004_550f;
const RELEASEINTERFACE: u64 = 0x8004_5510;
const CONNECTINFO: u64 = 0x4008_5511;
const CLEAR_HALT: u64 = 0x8004_5515;
const GET_CAPABILITIES: u64 = 0x8004_551a;

/// The capability ZERO_PACKET. REAP_AFTER_DISCONNECT is not there: an URB of a device that is
/// gone gives nothing any more.
const CAPABILITIES: u32 = 0x01;
/// The room for a name in GETDRIVER's structure, behind the interface.
const NAME: usize = 256;

const URB_INTERRUPT: u8 = 1;
const URB_CONTROL: u8 = 2;
const URB_BULK: u8 = 3;
const SHORT_NOT_OK: u32 = 0x01;
const ZERO_PACKET: u32 = 0x40;
const NO_INTERRUPT: u32 = 0x80;
/// Where an URB has its status, and its actual length.
const URB_STATUS: u64 = 4;
const URB_ACTUAL: u64 = 28;
/// EREMOTEIO, the status of a short transfer with SHORT_NOT_OK.
const SHORT: i32 = 121;

/// The major and minor numbers of a device's node.
pub fn numbers(address: u8) -> (u32, u32) {
    (MAJOR, u32::from(address).saturating_sub(1))
}

/// The status of a device's node, which is root's.
pub fn fill_stat(st: &mut crate::syscall::fs::Stat, address: u8) {
    let (major, minor) = numbers(address);
    st.st_dev = crate::fs::vfs::mount::PROCFS_DEVICE;
    st.st_ino = crate::fs::procfs::bus::Node::Descriptors(address).inode();
    let attrs = attrs();
    (st.st_mode, st.st_uid, st.st_gid) = (attrs.mode, attrs.uid, attrs.gid);
    st.st_nlink = 1;
    st.st_rdev = crate::fs::devfs::disks::rdev(major, minor);
}

pub fn attrs() -> crate::fs::attrs::InodeAttrs {
    crate::fs::attrs::InodeAttrs::new(0o020600, 0, 0)
}

/// What the worker does for a program.
#[derive(Clone, Copy, Debug)]
pub enum Work {
    /// A control transfer with this setup packet.
    Control(Setup),
    /// A transfer by a bulk or interrupt endpoint. With `zero` a packet of no bytes
    /// follows one that ends with a full packet.
    Pipe { endpoint: Endpoint, zero: bool },
    /// Clear an endpoint's halt, in the device and in the controller.
    ClearHalt(Endpoint),
}

/// How a request ended: 0 or an errno, and the bytes that went or came.
#[derive(Clone, Copy, Debug, Default)]
pub struct End {
    pub errno: i32,
    pub actual: usize,
}

pub struct Request {
    pub work: Work,
    /// The bytes that go, or that may come.
    pub length: usize,
    /// The interface that its file has to have.
    interface: Option<u8>,
    state: IrqSpinLock<State>,
    waits: WaitQueue,
    urb: Option<Urb>,
}

struct State {
    data: Vec<u8>,
    end: Option<End>,
}

/// What came with an URB, for the one who reaps it.
struct Urb {
    session: Weak<Session>,
    /// Where the program has the URB and its buffer.
    at: u64,
    buffer: u64,
    flags: u32,
    _owed: Owed,
}

/// One of the URBs that a device's programs have submitted and not reaped.
struct Owed(Arc<AtomicUsize>);

impl Owed {
    fn new(count: &Arc<AtomicUsize>) -> Result<Self, i32> {
        let add = |count| (count < MOST).then_some(count + 1);
        count.fetch_update(Ordering::AcqRel, Ordering::Acquire, add).map_err(|_| ENOMEM)?;
        Ok(Self(count.clone()))
    }
}

impl Drop for Owed {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Request {
    fn new(
        work: Work, interface: Option<u8>, length: usize, data: Vec<u8>, urb: Option<Urb>,
    ) -> Result<Arc<Self>, i32> {
        let state = IrqSpinLock::new(State { data, end: None });
        Arc::try_new(Self { work, length, interface, state, waits: WaitQueue::new(), urb }).map_err(|_| ENOMEM)
    }

    /// The endpoint that it uses, and 0 for a control transfer.
    pub fn endpoint(&self) -> u8 {
        match self.work {
            Work::Control(_) => 0,
            Work::Pipe { endpoint, .. } | Work::ClearHalt(endpoint) => endpoint.address,
        }
    }

    /// Whether bytes come. A control transfer without a data stage has no direction, whatever
    /// its first byte says (USB 2.0, 9.3.1).
    pub fn is_in(&self) -> bool {
        match self.work {
            Work::Control(setup) => setup[0] & 0x80 != 0 && self.length != 0,
            _ => self.endpoint() & 0x80 != 0,
        }
    }

    /// The bytes that go to the device, or the room for those that come. They are the
    /// worker's until it gives them back with the end.
    pub fn take_data(&self) -> Vec<u8> {
        core::mem::take(&mut self.state.lock().data)
    }

    /// Say how it ended. `data` has the bytes that came, if there were any. Its end and its
    /// place among the finished ones are seen in one step, so that one who saw the end, or
    /// who does not find it at the desk any more, can reap it. The desk is locked, and the
    /// rest is `Ended::tell`'s.
    fn finish(self: Arc<Self>, data: Option<Vec<u8>>, end: End) -> Ended {
        let session = self.urb.as_ref().and_then(|urb| urb.session.upgrade());
        let mut finished = session.as_ref().map(|session| session.finished.lock());
        let mut state = self.state.lock();
        state.end = Some(End { actual: end.actual.min(self.length), ..end });
        let old = data.map(|data| core::mem::replace(&mut state.data, data));
        drop(state);
        if let Some(finished) = finished.as_mut().filter(|finished| !finished.over) {
            // Room for all that may be owed was made at the open.
            finished.list.push_back(self.clone());
        }
        drop(finished);
        Ended { request: self, session, _old: old }
    }

    fn end(&self) -> Option<End> {
        self.state.lock().end
    }
}

/// A request that has ended, for the time after the locks.
struct Ended {
    request: Arc<Request>,
    session: Option<Arc<Session>>,
    _old: Option<Vec<u8>>,
}

impl Ended {
    fn tell(self) {
        self.request.waits.notify_all();
        if let Some(session) = &self.session {
            session.tell();
        }
    }
}

/// An open file's own part, which outlives the file while the worker uses it.
struct Session {
    admission: Admission,
    finished: IrqSpinLock<Finished>,
    arrivals: AtomicU64,
    waits: Arc<WaitQueue>,
}

/// The URBs that ended, for REAPURB.
struct Finished {
    list: VecDeque<Arc<Request>>,
    /// The device is gone, or the seat is another's, and nothing comes here any more.
    over: bool,
}

impl Session {
    fn tell(&self) {
        self.arrivals.fetch_add(1, Ordering::Release);
        self.waits.notify_all();
    }

    /// The file is of no use any more. What it has not reaped yet goes, with the data.
    fn end(&self) {
        let _all = {
            let mut finished = self.finished.lock();
            finished.over = true;
            core::mem::take(&mut finished.list)
        };
        self.tell();
    }
}

pub struct Device {
    info: Arc<UsbDevice>,
    /// The endpoints of the interfaces that the kernel does not drive.
    endpoints: Vec<Endpoint>,
    desk: IrqSpinLock<Desk<Arc<Request>>>,
    sessions: IrqSpinLock<Vec<(u64, Arc<Session>)>>,
    owed: Arc<AtomicUsize>,
    /// Those who wait for an interface of a file that was closed.
    settled: WaitQueue,
}

static DEVICES: IrqSpinLock<[Option<Arc<Device>>; 128]> = IrqSpinLock::new([const { None }; 128]);

fn device(address: u8) -> Option<Arc<Device>> {
    DEVICES.lock().get(usize::from(address))?.clone()
}

/// All that a device needs here, before anybody knows of it. The kernel's drivers have what
/// they want of it.
pub fn prepare(info: Arc<UsbDevice>) -> Result<Arc<Device>, i32> {
    let mut endpoints = usb_config::endpoints(info.configuration(), info.speed).map_err(|_| ENOMEM)?;
    endpoints.retain(|endpoint| info.driver(endpoint.interface).is_none());
    let interfaces = usb_config::interfaces(info.configuration()).count();
    let mut sessions = Vec::new();
    sessions.try_reserve_exact(FILES).map_err(|_| ENOMEM)?;
    let device = Device {
        info,
        endpoints,
        desk: IrqSpinLock::new(Desk::new(interfaces).map_err(|_| ENOMEM)?),
        sessions: IrqSpinLock::new(sessions),
        owed: Arc::try_new(AtomicUsize::new(0)).map_err(|_| ENOMEM)?,
        settled: WaitQueue::new(),
    };
    Arc::try_new(device).map_err(|_| ENOMEM)
}

/// The device is there for programs. It has an address, 1 to 127.
pub fn plug(device: &Arc<Device>) {
    let _none = DEVICES.lock()[usize::from(device.info.address)].replace(device.clone());
}

/// Nobody serves the devices any more.
pub fn pull_all_out() {
    (1..=127).filter_map(device).for_each(|device| device.pull_out());
}

/// The seat has another owner: its last one's files are of no use, and what they had is
/// given back.
pub fn seat_revoked() {
    for device in (1..=127).filter_map(device) {
        device.each_session(|number, session| {
            if !session.admission.holds() {
                device.desk.lock().close(number);
                session.end();
            }
        });
        device.settled.notify_all();
    }
    xhci::programs_wait();
}

/// What the xHCI worker asks and says.
impl Device {
    pub fn endpoints(&self) -> &[Endpoint] {
        &self.endpoints
    }

    /// The next request that can begin. Those that need EP0 can when it is free.
    pub fn next(&self, ep0: bool) -> Option<Arc<Request>> {
        self.desk.lock().next(|request| ep0 || matches!(request.work, Work::Pipe { .. })).cloned()
    }

    /// End the request that `take` takes from the desk. False without one.
    fn end(
        &self, take: impl FnOnce(&mut Desk<Arc<Request>>) -> Option<(Arc<Request>, End)>, mut data: Option<Vec<u8>>,
    ) -> bool {
        let ended = {
            let mut desk = self.desk.lock();
            take(&mut desk).map(|(request, end)| request.finish(data.take(), end))
        };
        ended.map(Ended::tell).is_some()
    }

    /// The request that ran at `endpoint` has ended, and `data` came.
    pub fn ended(&self, endpoint: u8, data: Vec<u8>, end: End) {
        self.end(|desk| desk.ended(endpoint).map(|request| (request, end)), Some(data));
    }

    /// End all that waits for `endpoint`, which cannot be used.
    pub fn end_waiting(&self, endpoint: u8, errno: i32) {
        let end = End { errno, actual: 0 };
        while self.end(|desk| desk.take_waiting(endpoint).map(|request| (request, end)), None) {}
    }

    /// The endpoint of a request that is to run no longer, and why.
    pub fn cut_running(&self, now: u64) -> Option<(u8, Cut)> {
        self.desk.lock().cut_running(now)
    }

    /// End what waits no longer.
    pub fn cut_waiting(&self, now: u64) {
        let how = |cut| End { errno: cut_errno(cut), actual: 0 };
        while self.end(|desk| desk.cut_waiting(now).map(|(request, cut)| (request, how(cut))), None) {}
    }

    pub fn due(&self) -> Option<u64> {
        self.desk.lock().due()
    }

    /// Give back what closed files had, now that nothing of them runs.
    pub fn settle(&self) {
        if self.desk.lock().settle() {
            self.settled.notify_all();
        }
    }

    /// The device is gone, or nobody serves it. All that was asked of it ends.
    pub fn pull_out(self: &Arc<Self>) {
        let _device = {
            let mut devices = DEVICES.lock();
            let place = &mut devices[usize::from(self.info.address)];
            if place.as_ref().is_some_and(|there| Arc::ptr_eq(there, self)) { place.take() } else { None }
        };
        self.desk.lock().pull_out();
        self.each_session(|_, session| session.end());
        let gone = End { errno: ENODEV, actual: 0 };
        while self.end(|desk| desk.take_any().map(|request| (request, gone)), None) {}
        self.settled.notify_all();
    }

    /// Do `f` once for each open file.
    fn each_session(&self, mut f: impl FnMut(u64, &Session)) {
        let mut last = 0;
        loop {
            // They are in the order of their numbers.
            let next = self.sessions.lock().iter().find(|(number, _)| *number > last).cloned();
            let Some((number, session)) = next else { return };
            f(number, &session);
            last = number;
        }
    }

    fn interface(&self, number: u8) -> Option<&[u8]> {
        usb_config::interfaces(self.info.configuration()).find(|own| own[2] == number)
    }

    /// Whether the seat's owner may have the interface: that of a reader for smart cards.
    fn is_the_seats(&self, interface: &[u8]) -> bool {
        interface[5] == SMART_CARDS && self.info.driver(interface[2]).is_none()
    }
}

/// The errno of a request that was cut.
pub fn cut_errno(cut: Cut) -> i32 {
    match cut {
        Cut::Discarded => ENOENT,
        Cut::Late => ETIMEDOUT,
    }
}

/// An open `/dev/bus/usb/001/NNN`.
pub struct File {
    device: Arc<Device>,
    session: Arc<Session>,
    /// The file's number at the device's desk.
    number: u64,
    writes: bool,
    position: AtomicU64,
}

impl core::fmt::Debug for File {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "bus/usb/001/{:03}", self.device.info.address)
    }
}

fn copy_in(from: u64, length: usize) -> Result<Vec<u8>, i32> {
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(length).map_err(|_| ENOMEM)?;
    bytes.resize(length, 0);
    read_user_bytes(bytes.as_mut_ptr(), from, length).map_err(|_| EFAULT)?;
    Ok(bytes)
}

fn copy_out(to: u64, bytes: &[u8]) -> Result<(), i32> {
    write_user_bytes(to, bytes.as_ptr(), bytes.len()).map_err(|_| EFAULT)
}

fn read<const N: usize>(from: u64) -> Result<[u8; N], i32> {
    let mut bytes = [0; N];
    read_user_bytes(bytes.as_mut_ptr(), from, N).map_err(|_| EFAULT)?;
    Ok(bytes)
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn long(bytes: &[u8], at: usize) -> u64 {
    let mut own = [0; 8];
    own.copy_from_slice(&bytes[at..at + 8]);
    u64::from_ne_bytes(own)
}

/// When a time limit of a program ends, and never for 0.
fn due(ms: u32) -> Option<u64> {
    (ms != 0).then(|| now_ns().saturating_add(u64::from(ms) * NS_PER_MS))
}

/// The same for EP0.
fn control_due(ms: u32) -> Option<u64> {
    let limit = Some(u64::from(ms) * NS_PER_MS).filter(|limit| (1..CONTROL_NS).contains(limit));
    Some(now_ns().saturating_add(limit.unwrap_or(CONTROL_NS)))
}

impl File {
    pub fn open(address: u8, admission: Admission, writes: bool) -> Result<Arc<dyn IpcFile>, i32> {
        let device = device(address).ok_or(ENODEV)?;
        let is_the_seats = |interface: &[u8]| device.is_the_seats(interface);
        if !admission.root() && !usb_config::interfaces(device.info.configuration()).any(is_the_seats) {
            return Err(EACCES);
        }
        let mut finished = VecDeque::new();
        finished.try_reserve_exact(MOST).map_err(|_| ENOMEM)?;
        let session = Session {
            admission,
            finished: IrqSpinLock::new(Finished { list: finished, over: false }),
            arrivals: AtomicU64::new(0),
            waits: Arc::try_new(WaitQueue::new()).map_err(|_| ENOMEM)?,
        };
        let session = Arc::try_new(session).map_err(|_| ENOMEM)?;
        // 0 is no file's number.
        let file = Self { device, session, number: 0, writes, position: AtomicU64::new(0) };
        let mut file = Arc::try_new(file).map_err(|_| ENOMEM)?;
        // Nobody else has it yet.
        if let Some(file) = Arc::get_mut(&mut file) {
            // The desk has room for no more files than the list. A number that is later
            // than all others comes last.
            let mut sessions = file.device.sessions.lock();
            if sessions.len() == FILES {
                return Err(crate::syscall::errno::EMFILE);
            }
            file.number = file.device.desk.lock().open()?;
            sessions.push((file.number, file.session.clone()));
        }
        Ok(file)
    }

    /// ENODEV once the device was pulled out, or the seat it was opened for has another
    /// owner.
    fn there(&self) -> Result<(), i32> {
        if self.session.admission.holds() && self.device.desk.lock().plugged() { Ok(()) } else { Err(ENODEV) }
    }

    pub fn ioctl(&self, request: u64, arg: u64) -> Result<u64, i32> {
        self.there()?;
        match request {
            GETDRIVER => self.get_driver(arg).map(|()| 0),
            CONNECTINFO => {
                let mut info = [0; 8];
                info[..4].copy_from_slice(&u32::from(self.device.info.address).to_ne_bytes());
                info[4] = u8::from(self.device.info.speed == 1_500_000);
                copy_out(arg, &info).map(|()| 0)
            }
            GET_CAPABILITIES => copy_out(arg, &CAPABILITIES.to_ne_bytes()).map(|()| 0),
            CONTROL | BULK | RESETEP | SETCONFIGURATION | SUBMITURB | DISCARDURB | REAPURB | REAPURBNDELAY
            | CLAIMINTERFACE | RELEASEINTERFACE | CLEAR_HALT
                if !self.writes =>
            {
                Err(EPERM)
            }
            CONTROL => self.control(arg),
            BULK => self.bulk(arg),
            CLEAR_HALT | RESETEP => {
                let endpoint = u8::try_from(word(&read::<4>(arg)?, 0)).map_err(|_| EINVAL)?;
                self.clear_halt(endpoint).map(|()| 0)
            }
            CLAIMINTERFACE => self.claim(word(&read::<4>(arg)?, 0)).map(|()| 0),
            RELEASEINTERFACE => self.release(word(&read::<4>(arg)?, 0)).map(|()| 0),
            // The kernel's drivers, and other programs, count on the one that is set.
            SETCONFIGURATION => Err(EPERM),
            SUBMITURB => self.submit_urb(arg).map(|()| 0),
            DISCARDURB => self.discard_urb(arg).map(|()| 0),
            REAPURB => self.reap(arg, false).map(|()| 0),
            REAPURBNDELAY => self.reap(arg, true).map(|()| 0),
            _ => Err(ENOTTY),
        }
    }

    fn get_driver(&self, arg: u64) -> Result<(), i32> {
        let interface = u8::try_from(word(&read::<4>(arg)?, 0)).map_err(|_| ENODATA)?;
        let kernels = self.device.info.driver(interface);
        let holder = self.device.desk.lock().holder(interface);
        let name = kernels.or(holder.map(|_| "usbfs")).ok_or(ENODATA)?;
        let mut text = [0; NAME];
        text[..name.len()].copy_from_slice(name.as_bytes());
        copy_out(arg.wrapping_add(4), &text)
    }

    fn claim(&self, interface: u32) -> Result<(), i32> {
        let number = u8::try_from(interface).map_err(|_| ENOENT)?;
        let interface = self.device.interface(number).ok_or(ENOENT)?;
        if self.device.info.driver(number).is_some() {
            return Err(EBUSY);
        }
        if !self.session.admission.root() && !self.device.is_the_seats(interface) {
            return Err(EACCES);
        }
        let claim = || self.device.desk.lock().claim(self.number, number);
        while claim()? == Claim::Soon {
            let ready = || claim() != Ok(Claim::Soon);
            match park::wait(&self.device.settled, ready, None, WaitMode::Interruptible) {
                Ok(WaitEnd::Interrupted(errno)) => return Err(errno),
                Ok(WaitEnd::NoMemory) => return Err(ENOMEM),
                Ok(WaitEnd::Killed) | Err(_) => return Err(EINTR),
                Ok(_) => {}
            }
        }
        Ok(())
    }

    /// Let go of an interface, once what was asked of its endpoints has ended.
    fn release(&self, interface: u32) -> Result<(), i32> {
        let interface = u8::try_from(interface).map_err(|_| ENOENT)?;
        self.device.interface(interface).ok_or(ENOENT)?;
        let its = |file, request: &Arc<Request>| file == self.number && request.interface == Some(interface);
        loop {
            {
                let mut desk = self.device.desk.lock();
                if desk.holder(interface) != Some(self.number) {
                    return Err(EINVAL);
                }
                if !desk.has(|file, _, request| its(file, request)) {
                    return desk.release(self.number, interface);
                }
                desk.discard(|file, _, request| its(file, request));
            }
            xhci::programs_wait();
            let last = || {
                let mut last = None;
                self.device.desk.lock().has(|file, _, request| {
                    last = its(file, request).then(|| request.clone());
                    last.is_some()
                });
                last
            };
            if let Some(request) = last() {
                settle_down(&request);
            }
        }
    }

    /// Ask the worker for `request`.
    fn submit(&self, request: &Arc<Request>, due: Option<u64>) -> Result<(), i32> {
        self.there()?;
        let own = request.clone();
        let submitted = self.device.desk.lock().submit(self.number, own.interface, own.endpoint(), due, own);
        submitted?;
        xhci::programs_wait();
        Ok(())
    }

    /// Ask for `request` and wait for its end. A signal takes it back: the errno is then
    /// the signal's if nothing went or came.
    fn run(&self, request: &Arc<Request>, due: Option<u64>) -> Result<End, i32> {
        self.submit(request, due)?;
        let mut signal = None;
        while request.end().is_none() {
            let ended = || request.end().is_some();
            match park::wait(&request.waits, ended, None, WaitMode::Interruptible) {
                Ok(WaitEnd::Interrupted(errno)) => signal = Some(errno),
                Ok(WaitEnd::Killed | WaitEnd::NoMemory) | Err(_) => signal = Some(EINTR),
                Ok(_) => continue,
            }
            self.device.desk.lock().discard(|_, _, other| Arc::ptr_eq(other, request));
            xhci::programs_wait();
            settle_down(request);
        }
        let end = request.end().ok_or(ENODEV)?;
        // The device is gone, or the seat went to another meanwhile, and the file with it.
        self.there()?;
        match signal {
            Some(errno) if end.errno == ENOENT => {
                // Whether the device did what a control transfer asked is not known, so it
                // is not to be asked again by itself.
                let control = matches!(request.work, Work::Control(_));
                if end.actual != 0 { Ok(End { errno: 0, ..end }) } else { Err(if control { EINTR } else { errno }) }
            }
            _ => Ok(end),
        }
    }

    /// Run a transfer for BULK or CONTROL. What came goes to `to`.
    fn transfer(&self, request: &Arc<Request>, due: Option<u64>, to: u64) -> Result<u64, i32> {
        let end = self.run(request, due)?;
        if end.errno != 0 {
            return Err(end.errno);
        }
        if request.is_in() {
            let data = request.take_data();
            copy_out(to, data.get(..end.actual).ok_or(ENODEV)?)?;
        }
        Ok(end.actual as u64)
    }

    fn bulk(&self, arg: u64) -> Result<u64, i32> {
        let asked = read::<24>(arg)?;
        let address = u8::try_from(word(&asked, 0)).map_err(|_| EINVAL)?;
        let (length, buffer) = (word(&asked, 4) as usize, long(&asked, 16));
        let request = self.pipe(address, length, buffer, false, None)?;
        self.transfer(&request, due(word(&asked, 8)), buffer)
    }

    /// A transfer of `length` bytes by an endpoint of an interface that the file has.
    fn pipe(
        &self, address: u8, length: usize, buffer: u64, zero: bool, urb: Option<Urb>,
    ) -> Result<Arc<Request>, i32> {
        if length > LONGEST {
            return Err(EINVAL);
        }
        let interface = interface_of(&self.device.endpoints, address)?;
        self.holds(interface)?;
        let endpoint = *self.device.endpoints.iter().find(|own| own.address == address).ok_or(ENOENT)?;
        let data = if endpoint.is_in() { room(length)? } else { copy_in(buffer, length)? };
        let zero = zero && !endpoint.is_in() && endpoint.kind == Kind::Bulk;
        Request::new(Work::Pipe { endpoint, zero }, Some(interface), length, data, urb)
    }

    fn holds(&self, interface: u8) -> Result<(), i32> {
        if self.device.desk.lock().holder(interface) == Some(self.number) { Ok(()) } else { Err(EBUSY) }
    }

    fn control(&self, arg: u64) -> Result<u64, i32> {
        let asked = read::<24>(arg)?;
        let mut setup = [0; 8];
        setup.copy_from_slice(&asked[..8]);
        let (limit, buffer) = (control_due(word(&asked, 8)), long(&asked, 16));
        if let Needs::ClearHalt(endpoint) = screen(setup)? {
            return self.clear_halt(endpoint).map(|()| 0);
        }
        let request = self.control_request(setup, buffer, None)?;
        self.transfer(&request, limit, buffer)
    }

    /// The control transfer that `setup` begins, if the file may ask it.
    fn control_request(&self, setup: Setup, buffer: u64, urb: Option<Urb>) -> Result<Arc<Request>, i32> {
        let interface = match screen(setup)? {
            Needs::Nothing => None,
            Needs::WholeDevice if self.device.info.drivers.is_empty() => None,
            Needs::WholeDevice => return Err(EBUSY),
            Needs::Interface(interface) => {
                self.device.interface(interface).ok_or(ENOENT)?;
                Some(interface)
            }
            Needs::Endpoint(endpoint) => Some(interface_of(&self.device.endpoints, endpoint)?),
            // The controller's part is not a transfer's.
            Needs::ClearHalt(_) => return Err(EINVAL),
        };
        interface.map_or(Ok(()), |interface| self.holds(interface))?;
        let length = usize::from(u16::from_le_bytes([setup[6], setup[7]]));
        let data = if setup[0] & 0x80 != 0 { room(length)? } else { copy_in(buffer, length)? };
        Request::new(Work::Control(setup), interface, length, data, urb)
    }

    fn clear_halt(&self, address: u8) -> Result<(), i32> {
        let interface = interface_of(&self.device.endpoints, address)?;
        self.holds(interface)?;
        let endpoint = *self.device.endpoints.iter().find(|own| own.address == address).ok_or(ENOENT)?;
        let request = Request::new(Work::ClearHalt(endpoint), Some(interface), 0, Vec::new(), None)?;
        match self.run(&request, Some(now_ns().saturating_add(CLEAR_NS)))?.errno {
            0 => Ok(()),
            errno => Err(errno),
        }
    }

    fn submit_urb(&self, at: u64) -> Result<(), i32> {
        let asked = read::<56>(at)?;
        let (kind, address, flags, buffer) = (asked[0], asked[1], word(&asked, 8), long(&asked, 16));
        let length = usize::try_from(word(&asked, 24) as i32).map_err(|_| EINVAL)?;
        // No signal at the end, which is not offered.
        if flags & !(SHORT_NOT_OK | ZERO_PACKET | NO_INTERRUPT) != 0 || word(&asked, 44) != 0 {
            return Err(EINVAL);
        }
        let urb = |buffer| {
            let session = Arc::downgrade(&self.session);
            Owed::new(&self.device.owed).map(|_owed| Urb { session, at, buffer, flags, _owed })
        };
        let (request, limit) = match kind {
            URB_CONTROL if address & 0x7f == 0 && length >= 8 => {
                let setup: Setup = read(buffer)?;
                if usize::from(u16::from_le_bytes([setup[6], setup[7]])) > length - 8 {
                    return Err(EINVAL);
                }
                let data = buffer.wrapping_add(8);
                (self.control_request(setup, data, Some(urb(data)?))?, control_due(0))
            }
            URB_BULK | URB_INTERRUPT => {
                let own = self.device.endpoints.iter().find(|own| own.address == address).ok_or(ENOENT)?;
                if kind == URB_INTERRUPT && own.kind != Kind::Interrupt {
                    return Err(EINVAL);
                }
                (self.pipe(address, length, buffer, flags & ZERO_PACKET != 0, Some(urb(buffer)?))?, None)
            }
            _ => return Err(EINVAL),
        };
        self.submit(&request, limit)
    }

    /// Take an URB back. It has ended when this returns, and is there to be reaped.
    fn discard_urb(&self, at: u64) -> Result<(), i32> {
        let mut taken = None;
        self.device.desk.lock().discard(|file, _, request| {
            let is = taken.is_none()
                && file == self.number
                && request.urb.as_ref().is_some_and(|urb| urb.at == at);
            if is {
                taken = Some(request.clone());
            }
            is
        });
        let request = taken.ok_or(EINVAL)?;
        xhci::programs_wait();
        settle_down(&request);
        Ok(())
    }

    /// Give the program the next URB that ended, with what came and where it is.
    fn reap(&self, arg: u64, nonblocking: bool) -> Result<(), i32> {
        let next = || self.session.finished.lock().list.pop_front();
        let request = loop {
            if let Some(request) = next() {
                break request;
            }
            if nonblocking {
                return Err(EAGAIN);
            }
            let ready = || self.poll_events() != 0;
            match park::wait(&self.session.waits, ready, None, WaitMode::Interruptible) {
                Ok(WaitEnd::Interrupted(errno)) => return Err(errno),
                Ok(WaitEnd::NoMemory) => return Err(ENOMEM),
                Ok(WaitEnd::Killed) | Err(_) => return Err(EINTR),
                Ok(_) => self.there()?,
            }
        };
        self.there()?;
        let (Some(urb), Some(mut end)) = (&request.urb, request.end()) else { return Err(EINVAL) };
        if request.is_in() {
            let data = request.take_data();
            copy_out(urb.buffer, &data[..end.actual.min(data.len())])?;
            if urb.flags & SHORT_NOT_OK != 0 && end.errno == 0 && end.actual < request.length {
                end.errno = SHORT;
            }
        }
        copy_out(urb.at.wrapping_add(URB_STATUS), &(-end.errno).to_ne_bytes())?;
        copy_out(urb.at.wrapping_add(URB_ACTUAL), &(end.actual as i32).to_ne_bytes())?;
        copy_out(arg, &urb.at.to_ne_bytes())
    }

    /// The descriptors from `position` on, `count` bytes at most.
    fn descriptors(&self, position: u64, count: usize) -> Result<&[u8], i32> {
        self.there()?;
        let raw = &self.device.info.raw;
        let from = usize::try_from(position).map_or(raw.len(), |from| from.min(raw.len()));
        Ok(&raw[from..from + count.min(raw.len() - from)])
    }
}

/// An empty buffer with room for `length` bytes.
fn room(length: usize) -> Result<Vec<u8>, i32> {
    let mut data = Vec::new();
    data.try_reserve_exact(length).map_err(|_| ENOMEM)?;
    Ok(data)
}

/// Wait for the end of a request that was taken back, which the worker brings soon.
fn settle_down(request: &Request) {
    while request.end().is_none() {
        let _ = park::wait(&request.waits, || request.end().is_some(), None, WaitMode::Uninterruptible);
    }
}

impl Drop for File {
    fn drop(&mut self) {
        let runs = self.device.desk.lock().close(self.number);
        // Freed once the lock is not held.
        let _session = {
            let mut sessions = self.device.sessions.lock();
            let at = sessions.iter().position(|(number, _)| *number == self.number);
            at.map(|at| sessions.remove(at))
        };
        if runs {
            xhci::programs_closed();
        }
    }
}

impl IpcFile for File {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        fill_stat(st, self.device.info.address);
    }

    /// An URB waits to be reaped.
    fn poll_events(&self) -> i16 {
        let out = if self.session.finished.lock().list.is_empty() { 0 } else { POLLOUT };
        if self.there().is_err() { out | POLLERR | POLLHUP } else { out }
    }

    fn poll_queue(&self) -> Option<Arc<WaitQueue>> {
        Some(self.session.waits.clone())
    }

    fn changes(&self) -> Option<(u64, u64)> {
        Some((0, self.session.arrivals.load(Ordering::Acquire)))
    }

    fn read(&self, buf: u64, count: usize) -> Result<u64, u64> {
        let position = self.position.load(Ordering::Relaxed);
        let bytes = self.descriptors(position, count).map_err(|errno| errno as u64)?;
        copy_out(buf, bytes).map_err(|errno| errno as u64)?;
        self.position.store(position + bytes.len() as u64, Ordering::Relaxed);
        Ok(bytes.len() as u64)
    }

    fn takes_offset(&self) -> bool {
        true
    }

    fn read_at(&self, count: usize, offset: u64, _nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        let bytes = self.descriptors(offset, count).map_err(|errno| errno as u64)?;
        deliver(bytes)?;
        Ok(bytes.len() as u64)
    }

    fn seek(&self, offset: i64, whence: i32) -> Result<u64, u64> {
        let from = match whence {
            0 => 0,
            1 => self.position.load(Ordering::Relaxed) as i64,
            2 => self.device.info.raw.len() as i64,
            _ => return Err(EINVAL as u64),
        };
        let to = from.checked_add(offset).filter(|to| *to >= 0).ok_or(EINVAL as u64)? as u64;
        self.position.store(to, Ordering::Relaxed);
        Ok(to)
    }
}
