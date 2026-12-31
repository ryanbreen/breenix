//! `/dev/hidraw<N>`: the reports of a USB HID interface as they are, for programs
//! that know the device, such as ssh with a security key. A keyboard and a mouse
//! have none (`hid_boot::raw`). `docs/devices/hidraw.md` has the interface.
//!
//! Source authority: the kernel's hidraw document (Documentation/hid/hidraw), for
//! read(2), write(2), and the requests. Where it says nothing the choice is ours:
//! the reports that wait, what a program is told of a device that was pulled out,
//! and that the seat's owner may open one beside root.
//!
//! The xHCI worker plugs a device in, gives it the reports that come, takes those
//! that go out, and pulls it out. It waits for nobody here. A lock here is taken
//! with interrupts off, because a file's last reference can drop in the scheduler,
//! and nothing is freed under it.

use crate::fs::devfs::seat::Admission;
use crate::fs::devfs::{self, DeviceType};
use crate::ipc::object::{Deliver, IpcFile};
use crate::ipc::poll::events::{POLLERR, POLLHUP, POLLIN, POLLOUT};
use crate::sync::IrqSpinLock;
use crate::syscall::errno::{EAGAIN, EINTR, EINVAL, EIO, ENODEV, ENOMEM, ENOTTY};
use crate::syscall::userptr::{copy_from_user, copy_to_user};
use crate::task::park::{self, WaitEnd, WaitMode};
use crate::task::waitqueue::WaitQueue;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// The devices there can be at once.
pub const MOST: usize = 16;
/// The major number: one of those the kernel's list of devices leaves to local use.
pub const MAJOR: u32 = 241;
/// The reports that wait in an open file: more than the 129 of a security key's
/// longest message. The next ones are lost.
const WAITING: usize = 256;
/// The longest report a program sends.
pub const LONGEST: usize = 4096;
/// How long a program waits for the worker to say what became of its report. The
/// worker gives a device less.
const PATIENCE_NS: u64 = 10_000_000_000;

// The requests: 'H', with the size of what they fill in (asm-generic's _IOR).
const HIDIOCGRDESCSIZE: u64 = 0x8004_4801;
const HIDIOCGRDESC: u64 = 0x9004_4802;
const HIDIOCGRAWINFO: u64 = 0x8008_4803;
const HIDIOCGRAWNAME: u64 = 0x04;
const HIDIOCGRAWPHYS: u64 = 0x05;
const HIDIOCGRAWUNIQ: u64 = 0x08;
/// The room for the descriptor in HIDIOCGRDESC's structure, behind its length.
const DESCRIPTOR_ROOM: usize = 4096;
/// BUS_USB, in HIDIOCGRAWINFO's answer.
pub const BUS_USB: u32 = 3;

/// What a device says of itself.
#[derive(Debug, Default)]
pub struct About {
    pub vendor: u16,
    pub product: u16,
    /// The root port and the interface.
    pub port: u8,
    pub interface: u8,
    /// Its maker's and its own names, and its serial number.
    pub name: String,
    pub serial: String,
    pub descriptor: Vec<u8>,
}

impl About {
    /// Where it is, as HIDIOCGRAWPHYS and `HID_PHYS` tell it.
    pub fn place(&self) -> Result<String, i32> {
        use core::fmt::Write;
        let mut place = String::new();
        place.try_reserve_exact(24).map_err(|_| ENOMEM)?;
        write!(place, "usb-xhci-{}/input{}", self.port, self.interface).map_err(|_| ENOMEM)?;
        Ok(place)
    }
}

pub struct Device {
    pub number: u8,
    /// Which of the devices since the boot it is.
    pub instance: u32,
    pub about: About,
    state: IrqSpinLock<State>,
}

struct State {
    plugged: bool,
    readers: Vec<Arc<Reader>>,
    outgoing: VecDeque<Arc<Transfer>>,
}

/// An open file's reports.
struct Reader {
    reports: IrqSpinLock<VecDeque<Arc<Vec<u8>>>>,
    arrivals: AtomicU64,
    waits: Arc<WaitQueue>,
}

/// A report on its way out.
pub struct Transfer {
    /// Its number, and 0 for a device whose reports have none.
    pub number: u8,
    /// Its bytes, the number among them if it has one.
    pub data: Vec<u8>,
    end: IrqSpinLock<Option<Result<(), i32>>>,
    waits: WaitQueue,
}

static DEVICES: IrqSpinLock<[Option<Arc<Device>>; MOST]> = IrqSpinLock::new([const { None }; MOST]);
static INSTANCES: AtomicU32 = AtomicU32::new(0);

/// The devices that are there now.
pub fn devices() -> [Option<Arc<Device>>; MOST] {
    DEVICES.lock().clone()
}

/// A device was plugged in: it has the lowest number that is free. ENODEV when
/// there is none.
pub fn plug(about: About) -> Result<Arc<Device>, i32> {
    let instance = INSTANCES.fetch_add(1, Ordering::Relaxed) + 1;
    let state = IrqSpinLock::new(State { plugged: true, readers: Vec::new(), outgoing: VecDeque::new() });
    let mut device = Arc::try_new(Device { number: 0, instance, about, state }).map_err(|_| ENOMEM)?;
    {
        let mut devices = DEVICES.lock();
        let number = devices.iter().position(Option::is_none).ok_or(ENODEV)?;
        if let Some(device) = Arc::get_mut(&mut device) {
            device.number = number as u8;
        }
        devices[number] = Some(device.clone());
    }
    if let Err(errno) = devfs::add(DeviceType::HidRaw(device.number), MAJOR, u32::from(device.number)) {
        device.pull_out();
        return Err(errno);
    }
    Ok(device)
}

/// The seat has another owner: its last one's programs are told so.
pub fn seat_revoked() {
    devices().iter().flatten().for_each(|device| device.each_reader(|reader| reader.waits.notify_all()));
}

impl Device {
    /// The device is gone. Whoever reads it or writes to it is told ENODEV.
    pub fn pull_out(&self) {
        devfs::remove(DeviceType::HidRaw(self.number));
        let place = {
            let mut devices = DEVICES.lock();
            let place = &mut devices[usize::from(self.number)];
            if place.as_ref().is_some_and(|there| there.instance == self.instance) { place.take() } else { None }
        };
        let outgoing = {
            let mut state = self.state.lock();
            state.plugged = false;
            core::mem::take(&mut state.outgoing)
        };
        outgoing.iter().for_each(|transfer| transfer.finish(Err(ENODEV)));
        self.each_reader(|reader| reader.waits.notify_all());
        drop(place);
    }

    /// Do `f` for each open file. The files that open meanwhile are not among them.
    fn each_reader(&self, mut f: impl FnMut(&Reader)) {
        let mut next = 0;
        loop {
            let reader = self.state.lock().readers.get(next).cloned();
            let Some(reader) = reader else { return };
            f(&reader);
            next += 1;
        }
    }

    /// The device sent a report.
    pub fn received(&self, report: &[u8]) {
        if report.is_empty() || self.state.lock().readers.is_empty() {
            return;
        }
        let Some(report) = copy(report).and_then(|report| Arc::try_new(report).ok()) else { return };
        self.each_reader(|reader| {
            {
                // Room for all that may wait was made at the open.
                let mut reports = reader.reports.lock();
                if reports.len() == WAITING {
                    return;
                }
                reports.push_back(report.clone());
                reader.arrivals.fetch_add(1, Ordering::Release);
            }
            reader.waits.notify_all();
        });
    }

    /// The next report for the device, which the worker finishes.
    pub fn next_to_send(&self) -> Option<Arc<Transfer>> {
        self.state.lock().outgoing.pop_front()
    }
}

impl Transfer {
    /// Tell the program that wrote it what became of it.
    pub fn finish(&self, end: Result<(), i32>) {
        *self.end.lock() = Some(end);
        self.waits.notify_all();
    }

    fn end(&self) -> Option<Result<(), i32>> {
        *self.end.lock()
    }
}

fn copy(bytes: &[u8]) -> Option<Vec<u8>> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).ok()?;
    copy.extend_from_slice(bytes);
    Some(copy)
}

/// An open `/dev/hidraw<N>`.
pub struct File {
    device: Arc<Device>,
    reader: Arc<Reader>,
    admission: Admission,
}

impl core::fmt::Debug for File {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "hidraw{}", self.device.number)
    }
}

impl File {
    pub fn open(number: u8, admission: Admission) -> Result<Arc<dyn IpcFile>, u64> {
        let no_memory = |_| ENOMEM as u64;
        let device = DEVICES.lock().get(usize::from(number)).cloned().flatten().ok_or(ENODEV as u64)?;
        let mut reports = VecDeque::new();
        reports.try_reserve_exact(WAITING).map_err(|_| ENOMEM as u64)?;
        let waits = Arc::try_new(WaitQueue::new()).map_err(no_memory)?;
        let reader = Reader { reports: IrqSpinLock::new(reports), arrivals: AtomicU64::new(0), waits };
        let reader = Arc::try_new(reader).map_err(no_memory)?;
        let file = Arc::try_new(Self { device, reader, admission }).map_err(no_memory)?;
        let mut state = file.device.state.lock();
        if !state.plugged {
            drop(state);
            return Err(ENODEV as u64);
        }
        let room = state.readers.try_reserve(1);
        if room.is_ok() {
            state.readers.push(file.reader.clone());
        }
        drop(state);
        room.map_err(|_| ENOMEM as u64)?;
        Ok(file)
    }

    /// ENODEV once the device was pulled out, or the seat it was opened for has
    /// another owner.
    fn there(&self) -> Result<(), i32> {
        if self.admission.holds() && self.device.state.lock().plugged { Ok(()) } else { Err(ENODEV) }
    }

    fn send(&self, bytes: &[u8]) -> Result<u64, i32> {
        let number = *bytes.first().ok_or(EINVAL)?;
        // Without a number the device is not sent the byte for it.
        let data = if number == 0 { &bytes[1..] } else { bytes };
        if data.is_empty() || data.len() > LONGEST {
            return Err(EINVAL);
        }
        self.there()?;
        let transfer = Transfer {
            number,
            data: copy(data).ok_or(ENOMEM)?,
            end: IrqSpinLock::new(None),
            waits: WaitQueue::new(),
        };
        let transfer = Arc::try_new(transfer).map_err(|_| ENOMEM)?;
        {
            let mut state = self.device.state.lock();
            if !state.plugged {
                return Err(ENODEV);
            }
            state.outgoing.try_reserve(1).map_err(|_| ENOMEM)?;
            state.outgoing.push_back(transfer.clone());
        }
        crate::drivers::xhci::reports_wait();
        // The device may have the report by now, so a signal does not end this.
        let until = crate::window::events::now_ns() + PATIENCE_NS;
        let _ = park::wait(&transfer.waits, || transfer.end().is_some(), Some(until), WaitMode::Uninterruptible);
        if transfer.end().is_none() {
            // The worker has ended: nothing sends it any more.
            let mut state = self.device.state.lock();
            let at = state.outgoing.iter().position(|other| Arc::ptr_eq(other, &transfer));
            let taken = at.and_then(|at| state.outgoing.remove(at));
            drop(state);
            drop(taken);
        }
        transfer.end().unwrap_or(Err(EIO)).map(|()| bytes.len() as u64)
    }

    pub fn ioctl(&self, request: u64, arg: u64) -> Result<u64, u64> {
        self.there().map_err(|errno| errno as u64)?;
        let about = &self.device.about;
        let descriptor = &about.descriptor[..about.descriptor.len().min(DESCRIPTOR_ROOM)];
        match request {
            HIDIOCGRDESCSIZE => copy_to_user(arg as *mut u32, &(descriptor.len() as u32)).map(|()| 0),
            HIDIOCGRDESC => {
                let asked = copy_from_user(arg as *const u32)? as usize;
                put(arg.wrapping_add(4), &descriptor[..descriptor.len().min(asked)]).map(|()| 0)
            }
            HIDIOCGRAWINFO => {
                let ([a, b], [c, d]) = (about.vendor.to_ne_bytes(), about.product.to_ne_bytes());
                let [e, f, g, h] = BUS_USB.to_ne_bytes();
                put(arg, &[e, f, g, h, a, b, c, d]).map(|()| 0)
            }
            _ => {
                // _IOC(_IOC_READ, 'H', number, length)
                let (which, room) = (request & 0xff, (request >> 16 & 0x3fff) as usize);
                if request & 0xc000_ff00 != 0x8000_4800 || request >> 32 != 0 {
                    return Err(ENOTTY as u64);
                }
                match which {
                    HIDIOCGRAWNAME => string(arg, room, &about.name),
                    HIDIOCGRAWPHYS => string(arg, room, &about.place().map_err(|errno| errno as u64)?),
                    HIDIOCGRAWUNIQ => string(arg, room, &about.serial),
                    _ => Err(ENOTTY as u64),
                }
            }
        }
    }
}

fn put(to: u64, bytes: &[u8]) -> Result<(), u64> {
    crate::syscall::userptr::write_user_bytes(to, bytes.as_ptr(), bytes.len())
}

/// Give `text` and its NUL, cut to `room` bytes, and return how many that were.
fn string(to: u64, room: usize, text: &str) -> Result<u64, u64> {
    let length = text.len().min(room);
    put(to, &text.as_bytes()[..length])?;
    if length < room {
        put(to.wrapping_add(length as u64), &[0])?;
    }
    Ok((length + 1).min(room) as u64)
}

impl Drop for File {
    fn drop(&mut self) {
        let mut state = self.device.state.lock();
        let at = state.readers.iter().position(|reader| Arc::ptr_eq(reader, &self.reader));
        // Not its last reference, which is this file's.
        at.map(|at| state.readers.swap_remove(at));
    }
}

impl IpcFile for File {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        let device = DeviceType::HidRaw(self.device.number);
        crate::syscall::fs::fill_device_stat(st, device, devfs::disks::rdev(MAJOR, u32::from(self.device.number)));
    }

    fn poll_events(&self) -> i16 {
        if self.there().is_err() {
            return POLLERR | POLLHUP;
        }
        if self.reader.reports.lock().is_empty() { POLLOUT } else { POLLIN | POLLOUT }
    }

    fn poll_queue(&self) -> Option<Arc<WaitQueue>> {
        Some(self.reader.waits.clone())
    }

    fn changes(&self) -> Option<(u64, u64)> {
        Some((self.reader.arrivals.load(Ordering::Acquire), 0))
    }

    fn write_buffer_size(&self, requested: usize) -> usize {
        // One more than there can be, so that a longer one is refused.
        requested.min(LONGEST + 2)
    }

    fn write(&self, bytes: &[u8], _append: bool) -> Result<u64, u64> {
        self.send(bytes).map_err(|errno| errno as u64)
    }

    fn has_records(&self) -> bool {
        true
    }

    /// One report, cut to `count` bytes: what does not fit is lost.
    fn read_records(&self, count: usize, nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        loop {
            self.there().map_err(|errno| errno as u64)?;
            let report = self.reader.reports.lock().pop_front();
            if let Some(report) = report {
                let shown = &report[..report.len().min(count)];
                deliver(shown)?;
                return Ok(shown.len() as u64);
            }
            if nonblocking {
                return Err(EAGAIN as u64);
            }
            let ready = || self.poll_events() & (POLLIN | POLLERR) != 0;
            match park::wait(&self.reader.waits, ready, None, WaitMode::Interruptible) {
                Ok(WaitEnd::Interrupted(errno)) => return Err(errno as u64),
                Ok(WaitEnd::NoMemory) => return Err(ENOMEM as u64),
                Ok(WaitEnd::Killed) | Err(_) => return Err(EINTR as u64),
                Ok(_) => {}
            }
        }
    }
}
