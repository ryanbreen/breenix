//! Linux's asynchronous I/O (aio(7), io_setup(2), io_submit(2), io_getevents(2)):
//! requests handed in together, and what became of each, taken out later.
//!
//! `io_submit` does each request before it returns, by the way of preadv2(2),
//! pwritev2(2), and fsync(2), as Linux does for one that it cannot put off. So a
//! request that was handed in is done, and io_cancel(2) finds none to end.
//!
//! The events are in the program's memory, in a ring at the address that names the
//! context, because programs take them out there without a call (qemu-img does). A
//! program that spoils its ring loses its own events. The ring's form is as Linux shows
//! it to a program (`scripts/metal/linux-calls.rs`, "the ring at a context's address").
use super::errno::{EAGAIN, EBADF, EFAULT, EINTR, EINVAL, EISDIR, ENOMEM, EOPNOTSUPP, ESPIPE, RESTART_CALL};
use super::eventfd::EventFd;
use super::userptr::{cmpxchg_user_u32, copy_from_user, copy_to_user, read_user_u32};
use super::{iovec, multiplex, SyscallResult};
use crate::ipc::fd::FdKind;
use crate::ipc::wait::{wait_on, IpcDeadline, WaitEnd};
use crate::memory::address_space::{self, AddressSpace};
use crate::signal::types::Again;
use crate::sync::SleepLock;
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use core::mem::{offset_of, size_of};
use core::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, Ordering};

/// struct iocb of <linux/aio_abi.h>, for a machine that is little-endian.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    data: u64,
    key: u32,
    rw_flags: u32,
    opcode: u16,
    priority: i16,
    fd: u32,
    buffer: u64,
    length: u64,
    offset: i64,
    reserved: u64,
    flags: u32,
    eventfd: u32,
}
super::plain_data::plain_data! {
    Request { data, key, rw_flags, opcode, priority, fd, buffer, length, offset, reserved, flags, eventfd }
    Event { data, request, result, second }
}

/// struct io_event.
#[repr(C)]
#[derive(Clone, Copy)]
struct Event {
    data: u64,
    request: u64,
    result: i64,
    second: i64,
}

const _: () = {
    assert!(size_of::<Request>() == 64 && size_of::<Event>() == 32);
    assert!(offset_of!(Request, rw_flags) == 12 && offset_of!(Request, fd) == 20);
    assert!(offset_of!(Request, buffer) == 24 && offset_of!(Request, eventfd) == 60);
    // Its buffer is a struct iovec, so one read or write takes the way of several.
    assert!(offset_of!(Request, length) == offset_of!(Request, buffer) + 8);
};

const PREAD: u16 = 0;
const PWRITE: u16 = 1;
const FSYNC: u16 = 2;
const FDSYNC: u16 = 3;
const PREADV: u16 = 7;
const PWRITEV: u16 = 8;
const HAS_EVENTFD: u32 = 1;

/// The events that all contexts may hold together: Linux's /proc/sys/fs/aio-max-nr.
const MOST: u64 = 65536;
static HELD: AtomicU64 = AtomicU64::new(0);

const PAGE: u64 = 4096;

/// The ring's header is eight words: 0, the number of places, the head, the tail, the
/// magic number, features that a reader may ignore, others, and the header's length. The
/// events follow it. The place at the tail is always empty.
const HEADER: u64 = 32;
const HEAD: u64 = 8;
const TAIL: u64 = 12;
const MAGIC: u32 = 0xa10a_10a1;

/// A context of io_setup(2). It ends with the address space that it was made in, and a
/// child of fork(2) has none.
pub struct Context {
    /// The address of its ring, which nothing else can have.
    id: u64,
    /// The places of the ring, and the length of its memory.
    places: u32,
    length: u64,
    /// What it counts for in `HELD`.
    most: u64,
    ring: SleepLock<Ring>,
    /// How many events there have been, for one that looks for another.
    told: AtomicU32,
    ended: AtomicBool,
    waits: WaitQueue,
}

struct Ring {
    tail: u32,
    /// Requests that are being done. Each keeps a place.
    moving: u32,
}

impl Drop for Context {
    fn drop(&mut self) {
        HELD.fetch_sub(self.most, Ordering::Relaxed);
    }
}

fn space() -> Result<Arc<AddressSpace>, u64> {
    address_space::current().ok_or(ENOMEM as u64)
}

fn context(id: u64) -> Result<Arc<Context>, u64> {
    let space = space()?;
    let mapping = space.read();
    mapping.asynchronous.iter().find(|context| context.id == id).cloned().ok_or(EINVAL as u64)
}

pub fn sys_io_setup(most: u32, at: u64) -> SyscallResult {
    result(setup(most, at))
}

fn setup(most: u32, at: u64) -> Result<u64, u64> {
    if copy_from_user(at as *const u64)? != 0 || most == 0 {
        return Err(EINVAL as u64);
    }
    let most = u64::from(most);
    HELD.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |held| (held + most <= MOST).then_some(held + most))
        .map_err(|_| EAGAIN as u64)?;
    let length = (HEADER + (most + 1) * size_of::<Event>() as u64).next_multiple_of(PAGE);
    let mut context = Context {
        id: 0,
        places: ((length - HEADER) / size_of::<Event>() as u64) as u32,
        length,
        most,
        ring: SleepLock::new(Ring { tail: 0, moving: 0 }),
        told: AtomicU32::new(0),
        ended: AtomicBool::new(false),
        waits: WaitQueue::new(),
    };
    const READ_WRITE: u32 = 3;
    const PRIVATE_ANONYMOUS: u32 = 0x22;
    context.id = match super::mmap::sys_mmap(0, length, READ_WRITE, PRIVATE_ANONYMOUS, -1, 0) {
        SyscallResult::Ok(id) => id,
        SyscallResult::Err(errno) => return Err(errno),
    };
    let id = context.id;
    let made = copy_to_user(id as *mut [u32; 8], &[0, context.places, 0, 0, MAGIC, 1, 0, HEADER as u32])
        .and_then(|()| keep(context));
    if let Err(errno) = made {
        super::mmap::sys_munmap(id, length);
        return Err(errno);
    }
    copy_to_user(at as *mut u64, &id).inspect_err(|_| {
        let _ = destroy(id);
    })?;
    Ok(0)
}

fn keep(context: Context) -> Result<(), u64> {
    let id = context.id;
    let context = Arc::try_new(context).map_err(|_| ENOMEM as u64)?;
    let space = space()?;
    let gone = {
        let mut mapping = space.write();
        mapping.asynchronous.try_reserve(1).map_err(|_| ENOMEM as u64)?;
        // One whose page the program has unmapped, and which could no longer be told
        // from this one.
        let old = mapping.asynchronous.iter().position(|old| old.id == id);
        let gone = old.map(|place| mapping.asynchronous.swap_remove(place));
        mapping.asynchronous.push(context);
        gone
    };
    if let Some(gone) = gone {
        gone.end();
    }
    Ok(())
}

pub fn sys_io_destroy(id: u64) -> SyscallResult {
    result(destroy(id).map(|()| 0))
}

fn destroy(id: u64) -> Result<(), u64> {
    let space = space()?;
    let context = {
        let mut mapping = space.write();
        let place = mapping.asynchronous.iter().position(|context| context.id == id).ok_or(EINVAL as u64)?;
        mapping.asynchronous.swap_remove(place)
    };
    context.end();
    super::mmap::sys_munmap(id, context.length);
    Ok(())
}

/// io_submit(2): how many of the `count` requests were taken, or the error of the first.
pub fn sys_io_submit(id: u64, count: i64, requests: u64) -> SyscallResult {
    result(context(id).and_then(|context| {
        let count = u64::try_from(count).map_err(|_| EINVAL as u64)?;
        for place in 0..count {
            let taken = place.checked_mul(8).and_then(|bytes| requests.checked_add(bytes)).ok_or(EFAULT as u64)
                .and_then(|at| copy_from_user(at as *const u64))
                .and_then(|at| Ok((at, copy_from_user(at as *const Request)?)))
                .and_then(|(at, request)| context.take(at, &request));
            match taken {
                Ok(()) => {}
                Err(errno) if place == 0 => return Err(errno),
                Err(_) => return Ok(place),
            }
        }
        Ok(count)
    }))
}

/// io_cancel(2): no request waits.
pub fn sys_io_cancel(id: u64, request: u64) -> SyscallResult {
    result(copy_from_user(request as *const Request).and_then(|_| context(id)).and(Err(EINVAL as u64)))
}

/// io_getevents(2): at least `least` and at most `most` events, until the time at `time`
/// has passed.
pub fn sys_io_getevents(id: u64, least: i64, most: i64, events: u64, time: u64) -> SyscallResult {
    result(relative(time).and_then(|deadline| get(id, least, most, events, deadline)))
}

/// io_pgetevents(2): io_getevents with the mask of signals of the struct at `mask`.
pub fn sys_io_pgetevents(id: u64, least: i64, most: i64, events: u64, time: u64, mask: u64) -> SyscallResult {
    let wait = || {
        let deadline = relative(time)?;
        let [set, size] = if mask == 0 { [0, 0] } else { copy_from_user(mask as *const [u64; 2])? };
        multiplex::with_mask(set, size, || get(id, least, most, events, deadline))
    };
    result(wait())
}

/// The end of a wait of the timespec at `time`. Linux checks neither part of it: a time
/// below zero never ends.
fn relative(time: u64) -> Result<IpcDeadline, u64> {
    if time == 0 {
        return Ok(IpcDeadline::Never);
    }
    let [seconds, nanoseconds] = copy_from_user(time as *const [i64; 2])?;
    let time = i128::from(seconds) * 1_000_000_000 + i128::from(nanoseconds);
    Ok(u64::try_from(time).map_or(IpcDeadline::Never, |time| {
        IpcDeadline::Monotonic(crate::ipc::wait::monotonic_ns().saturating_add(time))
    }))
}

fn get(id: u64, least: i64, most: i64, events: u64, deadline: IpcDeadline) -> Result<u64, u64> {
    let context = context(id)?;
    if least < 0 || least > most {
        return Err(EINVAL as u64);
    }
    let (least, most) = (least as u64, most as u64);
    let mut got = 0;
    loop {
        let told = context.told.load(Ordering::Acquire);
        while got < most {
            let at = got.checked_mul(size_of::<Event>() as u64).and_then(|bytes| events.checked_add(bytes));
            match context.give(at.ok_or(EFAULT as u64)?) {
                Ok(true) => got += 1,
                Ok(false) => break,
                Err(errno) if got == 0 => return Err(errno),
                Err(_) => return Ok(got),
            }
        }
        if got >= least {
            return Ok(got);
        }
        let end = wait_on(&context.waits, &deadline, || {
            context.told.load(Ordering::Acquire) == told && !context.ended.load(Ordering::Acquire)
        });
        if context.ended.load(Ordering::Acquire) {
            return if got > 0 { Ok(got) } else { Err(EINVAL as u64) };
        }
        match end {
            WaitEnd::Woken => {}
            WaitEnd::TimedOut => return Ok(got),
            WaitEnd::Interrupted(_) if got > 0 => return Ok(got),
            WaitEnd::Interrupted(errno) => {
                // A handler ends it even with SA_RESTART (signal(7)).
                if errno == RESTART_CALL as u64 {
                    if let Some(thread) = crate::task::thread::current_thread_signals() {
                        thread.set_again(Again::NoHandler);
                    }
                }
                return Err(errno);
            }
        }
    }
}

impl Context {
    /// Do `request`, which is at `at` in the program's memory. One that cannot be
    /// started is refused with its error, and has no event.
    fn take(&self, at: u64, request: &Request) -> Result<(), u64> {
        if request.reserved != 0 || (request.length as i64) < 0 {
            return Err(EINVAL as u64);
        }
        let told = if request.flags & HAS_EVENTFD != 0 {
            match super::metadata::io_entry(request.eventfd as i32)?.kind {
                FdKind::Ipc(object) if object.as_any().is::<EventFd>() => Some(object),
                _ => return Err(EINVAL as u64),
            }
        } else {
            None
        };
        {
            let mut ring = self.ring.lock();
            let head = read_user_u32(self.id + HEAD)? % self.places;
            let waiting = (ring.tail + self.places - head) % self.places;
            if waiting + ring.moving + 1 >= self.places {
                return Err(EAGAIN as u64);
            }
            ring.moving += 1;
        }
        let done = perform(at, request);
        let mut ring = self.ring.lock();
        ring.moving -= 1;
        let result = match done {
            Ok(count) => count as i64,
            // What Linux finds before it starts.
            Err(errno) if [EBADF, EINVAL, EOPNOTSUPP].contains(&(errno as i32)) => return Err(errno),
            // A signal ended its wait, and it is not made again.
            Err(errno) if errno == RESTART_CALL as u64 => -i64::from(EINTR),
            Err(errno) => -(errno as i64),
        };
        self.put(&mut ring, &Event { data: request.data, request: at, result, second: 0 });
        drop(ring);
        self.told.fetch_add(1, Ordering::Release);
        self.waits.notify_all();
        if let Some(object) = told {
            // One whose count is at its most is readable already.
            let _ = object.write_with_status(&1u64.to_ne_bytes(), false, true);
        }
        Ok(())
    }

    fn place(&self, number: u32) -> u64 {
        self.id + HEADER + u64::from(number) * size_of::<Event>() as u64
    }

    /// Put `event` at the tail of `ring`. The memory of a context that has ended may be
    /// another mapping's by now.
    fn put(&self, ring: &mut Ring, event: &Event) {
        if self.ended.load(Ordering::Acquire) || copy_to_user(self.place(ring.tail) as *mut Event, event).is_err() {
            return;
        }
        ring.tail = (ring.tail + 1) % self.places;
        // A program that sees the tail move sees the event.
        fence(Ordering::SeqCst);
        while let Ok(false) =
            read_user_u32(self.id + TAIL).and_then(|tail| cmpxchg_user_u32(self.id + TAIL, tail, ring.tail))
        {}
    }

    /// Move the first event to `at` in the program's memory, and say whether there was
    /// one. It stays when it cannot be written there.
    fn give(&self, at: u64) -> Result<bool, u64> {
        let ring = self.ring.lock();
        loop {
            let seen = read_user_u32(self.id + HEAD)?;
            let head = seen % self.places;
            if head == ring.tail {
                return Ok(false);
            }
            let event = copy_from_user(self.place(head) as *const Event)?;
            copy_to_user(at as *mut Event, &event)?;
            // Not so when the program has just taken it out itself.
            if cmpxchg_user_u32(self.id + HEAD, seen, (head + 1) % self.places)? {
                return Ok(true);
            }
        }
    }

    fn end(&self) {
        let ring = self.ring.lock();
        self.ended.store(true, Ordering::Release);
        drop(ring);
        self.waits.notify_all();
    }
}

fn perform(at: u64, request: &Request) -> Result<u64, u64> {
    let fd = request.fd as i32;
    let write = matches!(request.opcode, PWRITE | PWRITEV);
    let (vectors, count) = match request.opcode {
        FSYNC | FDSYNC => {
            if request.buffer != 0 || request.length != 0 || request.offset != 0 || request.rw_flags != 0 {
                return Err(EINVAL as u64);
            }
            return match super::fs::sys_fsync(fd) {
                SyscallResult::Ok(done) => Ok(done),
                SyscallResult::Err(errno) => Err(errno),
            };
        }
        PREAD | PWRITE => (at + offset_of!(Request, buffer) as u64, 1),
        PREADV | PWRITEV => (request.buffer, u32::try_from(request.length).map_err(|_| EINVAL as u64)?),
        _ => return Err(EINVAL as u64),
    };
    if request.offset < 0 {
        return Err(EINVAL as u64);
    }
    let transfer = |offset| match iovec::sys_transfer2(fd, vectors, count, offset, request.rw_flags, write) {
        SyscallResult::Ok(moved) => Ok(moved),
        SyscallResult::Err(errno) => Err(errno),
    };
    match transfer(request.offset) {
        // A pipe or a socket has no place to look at.
        Err(errno) if errno == ESPIPE as u64 => transfer(-1),
        Err(errno) if errno == EISDIR as u64 => Err(EINVAL as u64),
        done => done,
    }
}

fn result(done: Result<u64, u64>) -> SyscallResult {
    match done {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno),
    }
}
