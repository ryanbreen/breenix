//! Linux's asynchronous I/O (aio(7), io_setup(2), io_submit(2), io_getevents(2)):
//! requests handed in together, and what became of each, taken out later.
//!
//! `io_submit` does each request before it returns, by the way of preadv2(2),
//! pwritev2(2), and fsync(2), as Linux does for one that it cannot put off. So a
//! request that was handed in is done, and io_cancel(2) finds none to end.
//!
//! The events are in a ring that the program has mapped, at the address that names the
//! context, because programs take them out there without a call (qemu-img does). A
//! program that spoils its ring loses its own events. The memory is the context's own,
//! which the kernel uses by itself and not by that address: a program that unmaps it, and
//! has something else there, finds that untouched. The ring's form is as Linux shows
//! it to a program (`scripts/metal/linux-calls.rs`, "the ring at a context's address").
use super::errno::{EAGAIN, EBADF, EFAULT, EINTR, EINVAL, EISDIR, ENOMEM, EOPNOTSUPP, ESPIPE, RESTART_CALL};
use super::eventfd::EventFd;
use super::userptr::{copy_from_user, copy_to_user};
use super::{iovec, multiplex, SyscallResult};
use crate::ipc::fd::FdKind;
use crate::ipc::wait::{wait_on, IpcDeadline, WaitEnd};
use crate::memory::address_space::{self, AddressSpace, Mapping};
use crate::signal::types::Again;
use crate::sync::SleepLock;
use crate::task::{thread::ThreadState, waitqueue::WaitQueue};
use crate::window::mem::{self, Mem};
use alloc::sync::Arc;
use core::mem::{offset_of, size_of};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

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
}

/// struct io_event: the request's data and address, its result, and a second result, 0.
type Event = [u64; 4];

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

/// A context's part of `HELD`, 0 once it is given back.
struct Share(AtomicU64);

impl Share {
    fn take(events: u64) -> Result<Self, u64> {
        HELD.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |held| (held + events <= MOST).then_some(held + events))
            .map(|_| Self(AtomicU64::new(events)))
            .map_err(|_| EAGAIN as u64)
    }

    fn give_back(&self) {
        HELD.fetch_sub(self.0.swap(0, Ordering::Relaxed), Ordering::Relaxed);
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.give_back();
    }
}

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
    /// Its ring's. The context's name is the address where the program has it.
    memory: Arc<Mem>,
    /// The places of the ring.
    places: u32,
    share: Share,
    ring: SleepLock<Ring>,
    /// Requests that are being done, each of which keeps a place. It changes with `ring`
    /// locked.
    moving: AtomicU32,
    /// How many events there have been, for one that looks for another.
    told: AtomicU32,
    ended: AtomicBool,
    waits: WaitQueue,
}

struct Ring {
    tail: u32,
}

impl Context {
    /// No thread is left in its address space, whose memory may go later than the
    /// process is seen to end: its events are free for others now.
    pub fn left(&self) {
        self.share.give_back();
    }
}

fn space() -> Result<Arc<AddressSpace>, u64> {
    address_space::current().ok_or(ENOMEM as u64)
}

fn context(id: u64) -> Result<Arc<Context>, u64> {
    let space = space()?;
    let mapping = space.read();
    find(&mapping, id).map(|place| mapping.asynchronous[place].clone())
}

/// The place in `asynchronous` of the context whose ring is mapped at `id`.
fn find(mapping: &Mapping, id: u64) -> Result<usize, u64> {
    let named = |context: &Arc<Context>| mem::starts_at(&context.memory, id, &mapping.vmas);
    mapping.asynchronous.iter().position(named).ok_or(EINVAL as u64)
}

pub fn sys_io_setup(most: u32, at: u64) -> SyscallResult {
    result(setup(most, at))
}

fn setup(most: u32, at: u64) -> Result<u64, u64> {
    if copy_from_user(at as *const u64)? != 0 || most == 0 {
        return Err(EINVAL as u64);
    }
    let most = u64::from(most);
    let share = Share::take(most)?;
    let memory = Mem::new(HEADER + (most + 1) * size_of::<Event>() as u64).map_err(|errno| errno as u64)?;
    let places = ((memory.len() - HEADER) / size_of::<Event>() as u64) as u32;
    for (word, value) in (0..).zip([0, places, 0, 0, MAGIC, 1, 0, HEADER as u32]) {
        memory.word(word * 4).store(value, Ordering::Relaxed);
    }
    let context = Context {
        memory: memory.clone(),
        places,
        share,
        ring: SleepLock::new(Ring { tail: 0 }),
        moving: AtomicU32::new(0),
        told: AtomicU32::new(0),
        ended: AtomicBool::new(false),
        waits: WaitQueue::new(),
    };
    let id = mem::share(&memory).map_err(|errno| errno as u64)?;
    if let Err(errno) = keep(context) {
        mem::unmap(&memory, id);
        return Err(errno);
    }
    copy_to_user(at as *mut u64, &id).inspect_err(|_| {
        let _ = destroy(id);
    })?;
    Ok(0)
}

fn keep(context: Context) -> Result<(), u64> {
    let context = Arc::try_new(context).map_err(|_| ENOMEM as u64)?;
    let space = space()?;
    let gone = {
        let mut mapping = space.write();
        mapping.asynchronous.try_reserve(1).map_err(|_| ENOMEM as u64)?;
        // One whose ring the program has unmapped, and which it can no longer name.
        let old = mapping.asynchronous.iter().position(|old| !old.memory.is_mapped());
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
        let place = find(&mapping, id)?;
        mapping.asynchronous.swap_remove(place)
    };
    context.end();
    context.settle();
    mem::unmap(&context.memory, id);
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
            let ring = self.ring.lock();
            if self.ended.load(Ordering::Acquire) {
                return Err(EINVAL as u64);
            }
            let head = self.memory.word(HEAD).load(Ordering::Acquire) % self.places;
            let waiting = (ring.tail + self.places - head) % self.places;
            let moving = self.moving.load(Ordering::Relaxed);
            if waiting + moving + 1 >= self.places {
                return Err(EAGAIN as u64);
            }
            self.moving.store(moving + 1, Ordering::Relaxed);
        }
        let done = perform(at, request);
        let mut ring = self.ring.lock();
        self.moving.fetch_sub(1, Ordering::Release);
        let result = match done {
            Ok(count) => Ok(count as i64),
            // What Linux finds before it starts.
            Err(errno) if [EBADF, EINVAL, EOPNOTSUPP].contains(&(errno as i32)) => Err(errno),
            // A signal ended its wait, and it is not made again.
            Err(errno) if errno == RESTART_CALL as u64 => Ok(-i64::from(EINTR)),
            Err(errno) => Ok(-(errno as i64)),
        };
        if let Ok(result) = result {
            self.put(&mut ring, [request.data, at, result as u64, 0]);
        }
        drop(ring);
        self.told.fetch_add(1, Ordering::Release);
        // Also for `settle`, which waits for a request that has no event too.
        self.waits.notify_all();
        result?;
        if let Some(object) = told {
            // One whose count is at its most is readable already.
            let _ = object.write_with_status(&1u64.to_ne_bytes(), false, true);
        }
        Ok(())
    }

    /// Put `event` at the tail of `ring`.
    fn put(&self, ring: &mut Ring, event: Event) {
        for (place, word) in (0..).zip(event) {
            self.memory.write(place_of(ring.tail) + place * 8, &word.to_ne_bytes());
        }
        ring.tail = (ring.tail + 1) % self.places;
        // A program that sees the tail move sees the event.
        self.memory.word(TAIL).store(ring.tail, Ordering::Release);
    }

    /// Move the first event to `at` in the program's memory, and say whether there was
    /// one. It stays when it cannot be written there.
    fn give(&self, at: u64) -> Result<bool, u64> {
        let ring = self.ring.lock();
        loop {
            let seen = self.memory.word(HEAD).load(Ordering::Acquire);
            let head = seen % self.places;
            if head == ring.tail {
                return Ok(false);
            }
            let mut event = [0u8; size_of::<Event>()];
            self.memory.read(place_of(head), &mut event);
            copy_to_user(at as *mut [u8; size_of::<Event>()], &event)?;
            // Not so when the program has just taken it out itself.
            let next = (head + 1) % self.places;
            if self.memory.word(HEAD).compare_exchange(seen, next, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                return Ok(true);
            }
        }
    }

    /// Take no request, and end the waits for events.
    fn end(&self) {
        let ring = self.ring.lock();
        self.ended.store(true, Ordering::Release);
        drop(ring);
        self.waits.notify_all();
    }

    /// Wait until no request of a context that has ended is being done: from then on the
    /// program's buffers are its own (io_destroy(2)). Only a signal that kills ends this.
    fn settle(&self) {
        let moves = || self.moving.load(Ordering::Acquire) != 0;
        while moves() && !super::fatal_signal_pending() {
            let outcome = self.waits.begin_wait_if(ThreadState::BlockedOnIO, None, moves);
            if super::blocking_io::wait_prepared_killable(&self.waits, outcome).is_err() {
                crate::task::scheduler::yield_current();
            }
        }
    }
}

/// Where the place `number` of a ring is in its memory.
fn place_of(number: u32) -> u64 {
    HEADER + u64::from(number) * size_of::<Event>() as u64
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
    // The two tries are for one open file, whatever its number stands for by then.
    let entry = super::metadata::io_entry(fd)?;
    let transfer = |offset| iovec::transfer2(&entry, vectors, count, offset, request.rw_flags, write);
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
