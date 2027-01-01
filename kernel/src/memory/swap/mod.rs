//! Swap: private anonymous pages on a block device (docs/devices/swap.md).
//!
//! This file holds the areas and turns them on and off. `paging` moves pages,
//! and `daemon` decides when.
//!
//! Lock order: an address space's mapping lock, its page-table lock, then
//! `AREAS`, which is a leaf. No lock is held across device I/O.

pub(crate) mod areas;
mod daemon;
pub(crate) mod header;
mod paging;
pub(crate) mod report;
pub(crate) mod shadow;
pub(crate) mod slots;

pub(crate) use daemon::{ask, ANY_ZONE};
pub(crate) use paging::{bring_back, look, page_out_current, Failed, Found, SwapIn};

use self::areas::{Areas, Entry, Usage};
use self::slots::Slots;
use super::address_space::AddressSpace;
#[cfg(target_arch = "aarch64")]
use super::arch_stub::{PhysAddr, PhysFrame};
use crate::block::claims::Claim;
use crate::block::{BlockDevice, BlockError};
use crate::fs::devfs::entries::NodeName;
use crate::fs::vfs::{held_names::HeldName, swap_files::Kept};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::process::ProcessId;
use crate::syscall::errno::{EBUSY, EINTR, EINVAL, ENOMEM, EPERM};
use crate::task::park::{self, WaitEnd, WaitMode};
use crate::task::scheduler::pressure::{Delay, Stall};
use crate::task::waitqueue::WaitQueue;
use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
#[cfg(target_arch = "x86_64")]
use x86_64::{structures::paging::PhysFrame, PhysAddr};

const PAGE: u64 = header::PAGE as u64;

/// What swapon(2) was given.
#[derive(Clone)]
pub(crate) enum Place {
    /// The node keeps this name while the claim stands: neither a table that
    /// has a claimed partition nor a loop device that is claimed changes.
    Device(NodeName),
    /// A file, by its mount and inode, which is on a loop device of its own.
    File { mount: usize, inode: u64, name: Option<Arc<HeldName>> },
}

impl PartialEq for Place {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Device(name), Self::Device(other)) => name == other,
            (Self::File { mount, inode, .. }, Self::File { mount: on, inode: other, .. }) => (mount, inode) == (on, other),
            _ => false,
        }
    }
}

/// The device an area is on. The claim keeps mounts, writers, and other areas
/// off its sectors until the area is off.
struct Backing {
    place: Place,
    device: Arc<Box<dyn BlockDevice>>,
    _claim: Claim,
    /// Keeps a file's names, so that swapoff(2) finds it.
    _kept: Option<Kept>,
}

// Interrupts stay off while it is held: a page table's teardown gives entries
// up wherever the table is retired.
static AREAS: IrqSafeMutex<Areas<Backing>> = IrqSafeMutex::new(Areas::new());

/// The areas that are on.
static ON: AtomicUsize = AtomicUsize::new(0);

/// The frames set aside for the way to swap while an area is a file behind a
/// loop device: 4 MiB. A page then goes out only once the filesystem of that file
/// has committed it, and the commit needs memory that no other can give
/// (docs/devices/swap.md). 1.2 MiB of it is for data, of which a commit holds one
/// run of 1 MiB and what it has yet to write of those before. The rest is for the
/// metadata, which stays in memory until it is durable.
const FOR_THE_WAY: u64 = 4 * 1024 * 1024 / PAGE;

/// The most that is set aside for a commit that was refused with that.
const MOST_FOR_THE_WAY: u64 = 16 * FOR_THE_WAY;

/// The frames that are set aside now: none without an area in a file.
static WAY: AtomicU64 = AtomicU64::new(0);

/// Whether an area is a file behind a loop device.
static IN_A_FILE: AtomicBool = AtomicBool::new(false);

/// Pages read from and written to swap since boot (proc_vmstat(5) pswpin and
/// pswpout).
static PAGES_IN: AtomicU64 = AtomicU64::new(0);
static PAGES_OUT: AtomicU64 = AtomicU64::new(0);

/// Whether any page may be in swap: the one test the fault path and fork make
/// while no area is on. Read it under the address space's mapping lock. A page
/// goes to swap with that lock held alone, after the count was raised, so
/// whoever takes the lock next sees both.
#[inline]
pub(crate) fn on() -> bool {
    ON.load(Ordering::Relaxed) != 0
}

/// vm.swappiness: of 200 pages that memory pressure takes, those that go to
/// swap while clean file pages are left. With 0 there are none.
static SWAPPINESS: AtomicU8 = AtomicU8::new(0);

pub(crate) fn swappiness() -> u8 {
    SWAPPINESS.load(Ordering::Relaxed)
}

pub(crate) fn set_swappiness(share: u8) {
    SWAPPINESS.store(share, Ordering::Relaxed);
}

/// Whether pages go to swap through a filesystem, so that its commit must not
/// wait for memory for good. `block::loops::serves_swap` says which one.
pub(crate) fn in_a_file() -> bool {
    IN_A_FILE.load(Ordering::Relaxed)
}

/// Whether loop device `number` is an area that is on.
pub(crate) fn is_loop_area(number: u8) -> bool {
    let extent = crate::block::loops::extent(number);
    AREAS.lock().iter().any(|(_, area)| area.device.device.extent().overlaps(&extent))
}

/// After an area came or went: set memory aside for the way, or give it back.
/// The caller is the only one (`Changing`).
fn set_aside() {
    let in_a_file = AREAS.lock().iter().any(|(_, area)| area.device.device.stacked());
    if IN_A_FILE.swap(in_a_file, Ordering::Relaxed) != in_a_file {
        WAY.store(if in_a_file { FOR_THE_WAY } else { 0 }, Ordering::SeqCst);
        apply_way();
    }
}

/// Give the zones what `WAY` says. Of two callers at a time, the last to look at it
/// gives them its last value.
fn apply_way() {
    loop {
        let frames = WAY.load(Ordering::SeqCst);
        super::frame_allocator::set_aside_for_paging(frames);
        if WAY.load(Ordering::SeqCst) == frames {
            return;
        }
    }
}

/// A commit that swap waits for was refused memory: it needs more than is set aside.
/// Set twice as much aside, so that what comes free is kept for it before any other
/// request takes it. A zone gives a sixteenth of itself at most.
pub(crate) fn set_more_aside() {
    let more = |way| (way != 0 && way < MOST_FOR_THE_WAY).then_some(way * 2);
    if WAY.fetch_update(Ordering::SeqCst, Ordering::SeqCst, more).is_ok() {
        apply_way();
    }
}

/// That commit went through: set aside what is enough for the others.
pub(crate) fn set_enough_aside() {
    let less = |way| (way > FOR_THE_WAY).then_some(FOR_THE_WAY);
    if WAY.fetch_update(Ordering::SeqCst, Ordering::SeqCst, less).is_ok() {
        apply_way();
    }
}

/// One page of `device`, at the direct map's `bytes`.
fn blocks(device: &dyn BlockDevice, page: u64) -> (u64, usize) {
    let each = header::PAGE / device.block_size();
    (page * each as u64, each)
}

pub(crate) fn read_page(device: &dyn BlockDevice, page: u64, bytes: &mut [u8; header::PAGE]) -> Result<(), BlockError> {
    let _paging = park::Paging::new();
    let _stall = Stall::new(Delay::SwapIn);
    let (first, count) = blocks(device, page);
    device.read_blocks(first, count, bytes)
}

fn write_page(device: &dyn BlockDevice, page: u64, bytes: &[u8; header::PAGE]) -> Result<(), BlockError> {
    let (first, count) = blocks(device, page);
    device.write_blocks(first, count, bytes)
}

fn frame_at(number: u64) -> PhysFrame {
    PhysFrame::containing_address(PhysAddr::new(number * PAGE))
}

/// Whether a page table or another slot has the frame too.
fn is_shared(number: u64) -> bool {
    super::frame_metadata::frame_is_shared(frame_at(number))
}

/// Free a frame a slot gave up, unless it is shared.
fn free(number: u64) {
    super::process_memory::ProcessPageTable::release_owned_frame(frame_at(number));
}

/// Give up a reference to a slot: a page table's, for a page it no longer has.
pub(crate) fn release(entry: Entry) {
    release_frame(entry);
}

/// `release`, and whether that freed a frame.
pub(crate) fn release_frame(entry: Entry) -> bool {
    let frame = AREAS.lock().release(entry);
    if let Some(frame) = frame {
        free(frame);
    }
    frame.is_some()
}

/// Take another reference to a slot.
fn hold(entry: Entry) -> bool {
    AREAS.lock().hold(entry)
}

/// Take a reference to a slot for a fork's child. Refused while swapoff(2) is
/// emptying the area. A child would have the page to bring back after its parent
/// has, and processes that fork fast enough would keep the area on.
pub(crate) fn share(entry: Entry) -> Result<(), shadow::NoMemory> {
    let mut areas = AREAS.lock();
    if areas.draining() == Some(entry.area()) {
        refuse_fork();
        return Err(shadow::NoMemory);
    }
    areas.hold(entry).then_some(()).ok_or(shadow::NoMemory)
}

/// The forks that failed for a page in swap that the parent is to have back
/// first.
static FORKS_REFUSED: AtomicU64 = AtomicU64::new(0);

/// The fork that is running fails for a page in swap: `forking` is to bring it
/// back.
pub(crate) fn refuse_fork() {
    FORKS_REFUSED.fetch_add(1, Ordering::Relaxed);
}

/// Run `fork`, and again each time it was refused for a page in swap, once
/// that is back: one in an area that is being emptied, or the one that holds
/// the word `child_tid`, where the fork stores the child's ID. One that ran out
/// of memory while another was refused is made again too, and fails again.
pub(crate) fn forking<T: PartialEq>(
    child_tid: Option<u64>,
    failed: impl Fn(u64) -> T,
    mut fork: impl FnMut() -> T,
) -> T {
    loop {
        let refused = FORKS_REFUSED.load(Ordering::Relaxed);
        let result = fork();
        if result != failed(ENOMEM as u64) || FORKS_REFUSED.load(Ordering::Relaxed) == refused {
            return result;
        }
        let leaving = AREAS.lock().draining();
        let back = match (leaving, super::address_space::current()) {
            (Some(index), Some(space)) => bring_all_back(&space, index, park::kill_pending),
            _ => Ok(()),
        };
        let word = child_tid.map_or(Ok(false), bring_back);
        if back.is_err() || word.is_err() || park::kill_pending() {
            return result;
        }
    }
}

/// swapon(2) and swapoff(2) one at a time, so an area keeps its place in the
/// list while either works on it.
struct Changing;

static CHANGING: AtomicBool = AtomicBool::new(false);
static CHANGED: WaitQueue = WaitQueue::new();

impl Changing {
    fn enter() -> Result<Self, u64> {
        let free = || !CHANGING.swap(true, Ordering::Acquire);
        loop {
            if free() {
                return Ok(Self);
            }
            let idle = || !CHANGING.load(Ordering::Relaxed);
            match park::wait(&CHANGED, idle, None, WaitMode::Interruptible) {
                Ok(WaitEnd::Condition | WaitEnd::Woken | WaitEnd::Timeout) => {}
                Ok(WaitEnd::NoMemory) => return Err(ENOMEM as u64),
                Ok(WaitEnd::Interrupted(_) | WaitEnd::Killed) | Err(_) => return Err(EINTR as u64),
            }
        }
    }
}

impl Drop for Changing {
    fn drop(&mut self) {
        CHANGING.store(false, Ordering::Release);
        CHANGED.notify_all();
    }
}

/// swapon(2): use `device`, whose sectors `claim` holds, through its slots.
pub(crate) fn turn_on(
    place: Place,
    kept: Option<Kept>,
    device: Box<dyn BlockDevice>,
    claim: Claim,
    slots: Slots,
    priority: Option<i32>,
) -> Result<(), u64> {
    let _changing = Changing::enter()?;
    daemon::start()?;
    let backing = Backing {
        place,
        device: Arc::try_new(device).map_err(|_| ENOMEM as u64)?,
        _claim: claim,
        _kept: kept,
    };
    ON.fetch_add(1, Ordering::Relaxed);
    let added = AREAS.lock().add(backing, slots, priority);
    set_aside();
    // swapon(2): EPERM when the most areas there can be are on.
    added.map(|_| ()).map_err(|_refused| {
        ON.fetch_sub(1, Ordering::Relaxed);
        daemon::rest();
        EPERM as u64
    })
}

/// swapoff(2): bring back each page that is in `place`, and stop using it. On
/// an error the area is on as before. The answer is the loop device it was on.
pub(crate) fn turn_off(place: &Place) -> Result<Option<u8>, u64> {
    let _changing = Changing::enter()?;
    let index = {
        let mut areas = AREAS.lock();
        let found = areas.iter().find(|(_, area)| area.device.place == *place).map(|(index, _)| index);
        let index = found.ok_or(EINVAL as u64)?;
        areas.set_draining(index, true);
        index
    };
    let emptied = empty(index);
    if emptied.is_err() {
        AREAS.lock().set_draining(index, false);
        // The pages that came back to a frame for several processes are on the
        // device too, and memory may be what was missing.
        let mut from = 0;
        loop {
            let (frame, more) = AREAS.lock().unfill(index, &mut from);
            frame.map(free);
            if !more {
                break;
            }
        }
    }
    emptied
}

/// How long `empty` goes on when it finds no page of the area in an address
/// space and slots stay in use: by a page table that is being built or taken down,
/// or a write on its way.
const PATIENCE_NS: u64 = 10_000_000_000;
const PAUSE_NS: u64 = 20_000_000;

fn empty(index: usize) -> Result<Option<u8>, u64> {
    static PAUSE: WaitQueue = WaitQueue::new();
    let mut progress = (0, now());
    loop {
        // A process made after the round began has its turn in the next.
        let last = last_process();
        let mut pid = 0;
        while let Some((found, space)) = next_space(pid, last) {
            pid = found + 1;
            bring_all_back(&space, index, || {
                park::kill_pending() || crate::syscall::check_signals_for_eintr().is_some()
            })?;
        }
        let (removed, used) = {
            let mut areas = AREAS.lock();
            let removed = areas.remove(index);
            (removed, areas.get(index).map_or(0, |area| area.usage().used))
        };
        if let Some(area) = removed {
            ON.fetch_sub(1, Ordering::Relaxed);
            daemon::rest();
            set_aside();
            // The claim, the device, and the slots go with no lock held.
            let device = crate::block::loops::number_of(area.device.device.extent().disk);
            drop(area);
            return Ok(device);
        }
        if used != progress.0 {
            progress = (used, now());
        } else if now() - progress.1 > PATIENCE_NS {
            return Err(EBUSY as u64);
        }
        match park::wait(&PAUSE, || false, Some(now() + PAUSE_NS), WaitMode::Interruptible) {
            Ok(WaitEnd::Interrupted(_) | WaitEnd::Killed) | Err(_) => return Err(EINTR as u64),
            Ok(WaitEnd::NoMemory) => return Err(ENOMEM as u64),
            Ok(WaitEnd::Condition | WaitEnd::Woken | WaitEnd::Timeout) => {}
        }
    }
}

/// Bring each page of `space` that is in area `index` back, until a signal
/// that ends the call, which `stop` looks for.
fn bring_all_back(space: &AddressSpace, index: usize, stop: impl Fn() -> bool) -> Result<(), u64> {
    let mut from = 0;
    loop {
        if stop() {
            return Err(EINTR as u64);
        }
        let Some(page) = SwapIn::next_of(space, &mut from, index)? else { return Ok(()) };
        page.run(space, &mut 0).map_err(Failed::errno)?;
    }
}

fn now() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    (seconds as u64).saturating_mul(1_000_000_000).saturating_add(nanos as u64)
}

/// The highest process ID there is.
fn last_process() -> u64 {
    crate::process::with_process_manager(|manager| manager.last_pid()).flatten().map_or(0, ProcessId::as_u64)
}

/// The process with the lowest ID from `pid` to `last` that has an address
/// space.
fn next_space(pid: u64, last: u64) -> Option<(u64, Arc<AddressSpace>)> {
    crate::process::with_process_manager(|manager| {
        manager
            .processes_from(ProcessId::new(pid))
            .take_while(|(id, _)| id.as_u64() <= last)
            .find_map(|(id, process)| Some((id.as_u64(), process.address_space.clone()?)))
    })
    .flatten()
}

/// The areas' places and use, for `/proc/swaps`.
pub(crate) fn list() -> Result<Vec<(Place, Usage)>, u64> {
    let mut list = Vec::new();
    list.try_reserve_exact(areas::MOST_AREAS).map_err(|_| ENOMEM as u64)?;
    list.extend(AREAS.lock().iter().map(|(_, area)| (area.device.place.clone(), area.usage())));
    Ok(list)
}

/// In pages: the size of swap, what is free, and what is on a device and in
/// memory too.
#[derive(Clone, Copy, Default)]
pub(crate) struct Totals {
    pub total: u64,
    pub free: u64,
    pub cached: u64,
}

pub(crate) fn totals() -> Totals {
    if !on() {
        return Totals::default();
    }
    let [total, used, cached] = AREAS.lock().totals();
    Totals { total, free: total - used, cached }
}

/// Pages read from swap and written to it since boot.
pub(crate) fn traffic() -> (u64, u64) {
    (PAGES_IN.load(Ordering::Relaxed), PAGES_OUT.load(Ordering::Relaxed))
}
