//! Who has a USB device's interfaces, and what programs have asked of it.
//! Pure: `tests/usb_programs.rs` runs it.
//!
//! The programs ask, and the xHCI worker does it: it takes `next`, says what `ended`, asks
//! what is `cut`, and forgets the files that were closed (`settle`). Nothing here waits,
//! and what leaves the desk is returned, for the caller to finish once its lock is open.

use alloc::collections::{TryReserveError, VecDeque};
use alloc::vec::Vec;

/// The requests of a device that wait or run, those of all programs together.
pub const MOST: usize = 64;
/// The longest that one transfer carries.
pub const LONGEST: usize = 16384;
/// The longest data stage of a control transfer.
pub const LONGEST_CONTROL: usize = 4096;
/// The files that can be open on one device.
pub const FILES: usize = 64;

const EBUSY: i32 = 16;
const ENODEV: i32 = 19;
const EINVAL: i32 = 22;
const EMFILE: i32 = 24;
const EPERM: i32 = 1;
const ENOENT: i32 = 2;
const ENOMEM: i32 = 12;

/// Why a request ends before the device has answered it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// Its program took it back, let go of the interface, or closed the file.
    Discarded,
    /// Its time is up.
    Late,
}

/// The answer to one who wants an interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    New,
    /// It has it already.
    Held,
    /// A file that was closed had it, and the worker has not taken it back yet.
    Soon,
}

struct Item<R> {
    file: u64,
    /// The endpoint's address, and 0 for a request by EP0.
    endpoint: u8,
    due: Option<u64>,
    discarded: bool,
    request: R,
}

struct Hold {
    interface: u8,
    file: u64,
}

pub struct Desk<R> {
    plugged: bool,
    last: u64,
    /// The open files, and whether each was closed since.
    files: Vec<(u64, bool)>,
    holds: Vec<Hold>,
    waiting: VecDeque<Item<R>>,
    /// What the controller has: one for each endpoint at most.
    running: Vec<Item<R>>,
}

impl<R> Desk<R> {
    /// With room for all that there can be, so that nothing here needs memory later.
    pub fn new(interfaces: usize) -> Result<Self, TryReserveError> {
        let mut desk = Self {
            plugged: true,
            last: 0,
            files: Vec::new(),
            holds: Vec::new(),
            waiting: VecDeque::new(),
            running: Vec::new(),
        };
        desk.files.try_reserve_exact(FILES)?;
        desk.holds.try_reserve_exact(interfaces)?;
        desk.waiting.try_reserve_exact(MOST)?;
        desk.running.try_reserve_exact(MOST)?;
        Ok(desk)
    }

    pub fn plugged(&self) -> bool {
        self.plugged
    }

    fn there(&self, file: u64) -> Result<(), i32> {
        if self.plugged && self.files.contains(&(file, false)) { Ok(()) } else { Err(ENODEV) }
    }

    /// A new open file's number, which no other had.
    pub fn open(&mut self) -> Result<u64, i32> {
        if !self.plugged {
            return Err(ENODEV);
        }
        if self.files.len() == FILES {
            return Err(EMFILE);
        }
        self.last += 1;
        self.files.push((self.last, false));
        Ok(self.last)
    }

    /// The file is closed, and what it had is given back. While something of it still waits
    /// or runs, which this returns, that is the worker's to do, by `settle`.
    pub fn close(&mut self, file: u64) -> bool {
        self.discard(|other, _, _| other == file);
        let runs = self.has(|other, _, _| other == file);
        if runs {
            self.files.iter_mut().filter(|(number, _)| *number == file).for_each(|(_, closed)| *closed = true);
        } else {
            self.files.retain(|(number, _)| *number != file);
            self.holds.retain(|hold| hold.file != file);
        }
        runs
    }

    /// `interfaces` was the count of them at `new`, and `interface` is one of them.
    pub fn claim(&mut self, file: u64, interface: u8) -> Result<Claim, i32> {
        self.there(file)?;
        let holder = self.holds.iter().find(|hold| hold.interface == interface).map(|hold| hold.file);
        match holder {
            Some(other) if other == file => Ok(Claim::Held),
            Some(other) if self.files.contains(&(other, true)) => Ok(Claim::Soon),
            Some(_) => Err(EBUSY),
            None if self.holds.len() == self.holds.capacity() => Err(ENOMEM),
            None => {
                self.holds.push(Hold { interface, file });
                Ok(Claim::New)
            }
        }
    }

    pub fn holder(&self, interface: u8) -> Option<u64> {
        self.holds.iter().find(|hold| hold.interface == interface).map(|hold| hold.file)
    }

    /// Let go of an interface. What was asked of its endpoints is the caller's to discard
    /// before, so that the next holder finds them quiet.
    pub fn release(&mut self, file: u64, interface: u8) -> Result<(), i32> {
        let at = self.holds.iter().position(|hold| hold.interface == interface && hold.file == file).ok_or(EINVAL)?;
        self.holds.swap_remove(at);
        Ok(())
    }

    /// Ask for something. `interface` is that of the endpoint, which the file has to have.
    pub fn submit(
        &mut self, file: u64, interface: Option<u8>, endpoint: u8, due: Option<u64>, request: R,
    ) -> Result<(), i32> {
        self.there(file)?;
        if interface.is_some_and(|interface| self.holder(interface) != Some(file)) {
            return Err(EBUSY);
        }
        if self.waiting.len() + self.running.len() >= MOST {
            return Err(ENOMEM);
        }
        self.waiting.push_back(Item { file, endpoint, due, discarded: false, request });
        Ok(())
    }

    /// The first request whose endpoint has nothing else to do, and that `can` begin. It
    /// runs from now on.
    pub fn next(&mut self, can: impl Fn(&R) -> bool) -> Option<&R> {
        let running = &self.running;
        let free = |item: &Item<R>| {
            !item.discarded && can(&item.request) && running.iter().all(|other| other.endpoint != item.endpoint)
        };
        let at = self.waiting.iter().position(free)?;
        let item = self.waiting.remove(at)?;
        self.running.push(item);
        self.running.last().map(|item| &item.request)
    }

    /// The request that ran at `endpoint` is over.
    pub fn ended(&mut self, endpoint: u8) -> Option<R> {
        let at = self.running.iter().position(|item| item.endpoint == endpoint)?;
        Some(self.running.swap_remove(at).request)
    }

    /// The first request that waits for `endpoint`.
    pub fn take_waiting(&mut self, endpoint: u8) -> Option<R> {
        let at = self.waiting.iter().position(|item| item.endpoint == endpoint)?;
        self.waiting.remove(at).map(|item| item.request)
    }

    /// Take back what `is` says of the file, the endpoint, and the request. Returns
    /// whether there was any.
    pub fn discard(&mut self, mut is: impl FnMut(u64, u8, &R) -> bool) -> bool {
        let mut any = false;
        for item in self.waiting.iter_mut().chain(&mut self.running) {
            if !item.discarded && is(item.file, item.endpoint, &item.request) {
                item.discarded = true;
                any = true;
            }
        }
        any
    }

    /// Whether a request that `is` says is still here.
    pub fn has(&self, mut is: impl FnMut(u64, u8, &R) -> bool) -> bool {
        self.waiting.iter().chain(&self.running).any(|item| is(item.file, item.endpoint, &item.request))
    }

    fn cut(item: &Item<R>, now: u64) -> Option<Cut> {
        if item.discarded {
            Some(Cut::Discarded)
        } else {
            item.due.filter(|due| *due <= now).map(|_| Cut::Late)
        }
    }

    /// A request that waits no longer, for the caller to finish. Ask until there is none.
    pub fn cut_waiting(&mut self, now: u64) -> Option<(R, Cut)> {
        let at = self.waiting.iter().position(|item| Self::cut(item, now).is_some())?;
        let item = self.waiting.remove(at)?;
        let cut = Self::cut(&item, now)?;
        Some((item.request, cut))
    }

    /// The endpoint of one that runs no longer. The controller is to give it back, and
    /// `ended` then says that it did.
    pub fn cut_running(&self, now: u64) -> Option<(u8, Cut)> {
        self.running.iter().find_map(|item| Some((item.endpoint, Self::cut(item, now)?)))
    }

    /// When the next one's time is up.
    pub fn due(&self) -> Option<u64> {
        self.waiting.iter().chain(&self.running).filter_map(|item| item.due).min()
    }

    /// Forget each closed file of which nothing is left, and give back its interfaces.
    /// Returns whether there was one.
    pub fn settle(&mut self) -> bool {
        let Self { files, holds, waiting, running, .. } = self;
        let before = files.len();
        files.retain(|(file, closed)| {
            let done = *closed && waiting.iter().chain(running.iter()).all(|item| item.file != *file);
            if done {
                holds.retain(|hold| hold.file != *file);
            }
            !done
        });
        files.len() != before
    }

    /// The device is gone. `take_any` then gives all that was asked.
    pub fn pull_out(&mut self) {
        self.plugged = false;
    }

    pub fn take_any(&mut self) -> Option<R> {
        self.waiting.pop_front().or_else(|| self.running.pop()).map(|item| item.request)
    }
}

/// What a control request needs before it may go to the device (USB 2.0, 9.3 and 9.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Needs {
    Nothing,
    /// The device has no interface that the kernel drives.
    WholeDevice,
    /// The file has this interface.
    Interface(u8),
    /// The file has the interface of this endpoint.
    Endpoint(u8),
    /// It is CLEAR_HALT of this endpoint: the controller has to do its part too.
    ClearHalt(u8),
}

/// The bytes that a control transfer's setup packet begins with.
pub type Setup = [u8; 8];

/// Look at a control request of a program. What changes the address, the configuration, or
/// an interface's setting is refused, because the kernel's own state would no longer be
/// the device's, and so is a test mode, which ends only when the device is unplugged. A
/// device can do these whatever direction, length, or recipient the packet names, so none of
/// them saves a request from the list. Everybody may read what is known to change nothing,
/// and the direction says that something is read only with a length (9.3.1).
pub fn screen(setup: Setup) -> Result<Needs, i32> {
    const GET_STATUS: u8 = 0;
    const CLEAR_FEATURE: u8 = 1;
    const SET_FEATURE: u8 = 3;
    const SET_ADDRESS: u8 = 5;
    const GET_DESCRIPTOR: u8 = 6;
    const SET_DESCRIPTOR: u8 = 7;
    const GET_CONFIGURATION: u8 = 8;
    const SET_CONFIGURATION: u8 = 9;
    const GET_INTERFACE: u8 = 10;
    const SET_INTERFACE: u8 = 11;
    const SYNCH_FRAME: u8 = 12;
    const ENDPOINT_HALT: u8 = 0;
    const TEST_MODE: u8 = 2;
    let [kind, request, feature, _, index, _, low, high] = setup;
    let length = u16::from_le_bytes([low, high]);
    let (class, to) = (kind >> 5 & 3, kind & 0x1f);
    if usize::from(length) > LONGEST_CONTROL || class == 3 || to > 3 {
        return Err(EINVAL);
    }
    let known = match (class, request) {
        (0, SET_ADDRESS | SET_DESCRIPTOR | SET_CONFIGURATION | SET_INTERFACE) => return Err(EPERM),
        (0, SET_FEATURE) if feature == TEST_MODE => return Err(EPERM),
        (0, CLEAR_FEATURE) if to == 2 && feature == ENDPOINT_HALT && index & 15 != 0 => {
            return Ok(Needs::ClearHalt(index & 0x8f));
        }
        // A hub has these two as requests of its class.
        (0 | 1, GET_STATUS | GET_DESCRIPTOR) => true,
        (0, GET_CONFIGURATION | GET_INTERFACE | SYNCH_FRAME) => true,
        _ => false,
    };
    let reads = known && kind & 0x80 != 0 && length != 0;
    match to {
        1 => Ok(Needs::Interface(index)),
        2 if index & 15 != 0 => Ok(Needs::Endpoint(index & 0x8f)),
        // EP0 is the device's own, and "other" is a hub's port.
        _ if reads => Ok(Needs::Nothing),
        _ => Ok(Needs::WholeDevice),
    }
}

/// The interface that a file has to have for a request to `endpoint`.
pub fn interface_of(endpoints: &[super::Endpoint], address: u8) -> Result<u8, i32> {
    endpoints.iter().find(|own| own.address == address).map(|own| own.interface).ok_or(ENOENT)
}
