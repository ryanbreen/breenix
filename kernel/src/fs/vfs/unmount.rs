//! umount2(2), once it is known which mount it takes, and the end of a mount
//! namespace.
//!
//! Whoever touches a mount holds a counted use of it, from the moment in which its path was
//! looked up to the last access: an open file, a mapping, a working or root directory, a
//! running program, a system call that is under way (`mount_table::MountPin`), and a mount on
//! top of it. An ordinary unmount takes the mount away only when nobody but the table holds
//! one, asked and done under the table's lock (`MountTable::take`). The kernel's own look at a
//! filesystem (`mount::InUse`) is no user: an unmount waits until it is over.
//! MNT_DETACH takes the names away at once and nothing else: each mount ends when its last
//! user goes. A filesystem ends with its last mount, whichever that was, with everything
//! written first. While it ends the mount keeps its place and takes nothing new, and only who
//! names it waits to see whether it goes: a walk that comes there, and another unmount of it.
//!
//! When the disk refuses, an ordinary unmount tells the error, and the mount stays. A detached
//! mount's filesystem is asked again until it can. One that has stopped for good
//! (`FileSystem::failure`) can write nothing more: it ends all the same with MNT_FORCE, with
//! the last user of a detached mount, and as the machine stops (`shutdown`), and the
//! kernel's log says so.
//!
//! Also builds in tools/vfs-host-tests.
use super::{mount as registry, FileSystem};
use crate::fs::errno::Errno;
use crate::syscall::errno::{EAGAIN, EBUSY, EINTR, EIO, ENOMEM, EOPNOTSUPP, ETIMEDOUT};
use registry::Taken;

pub const MNT_FORCE: u64 = 1;
pub const MNT_DETACH: u64 = 2;

/// umount2(2) of mount `id`.
pub fn unmount(id: usize, flags: u64) -> Result<(), Errno> {
    if flags & MNT_DETACH != 0 {
        kernel::ready()?;
        registry::detach(id)?;
        kernel::clear(id);
        return Ok(());
    }
    if flags & MNT_FORCE != 0 && registry::is_user(id) {
        return force(id);
    }
    let gives_up = flags & MNT_FORCE != 0;
    // What is dirty can take long, and a filesystem on a loop device waits for the one its
    // file is on, which can be frozen. That is here, with the mount as it was for everybody,
    // and a kill ends it. What is left for the end has a deadline.
    if let Some(fs) = settled(id, registry::would_end)? {
        write_out(&**fs, gives_up)?;
    }
    let taken = settled(id, registry::take)?;
    end(id, taken, gives_up).inspect_err(|error| refuse(id, error.0))
}

/// What `ask` says of mount `id`: again while a program that has ended still gives up what it
/// used, and once another unmount of it, or a look of the kernel's, is over. After an unmount
/// that took it the answer is EINVAL.
fn settled<T>(id: usize, ask: impl Fn(usize) -> Result<T, Errno>) -> Result<T, Errno> {
    loop {
        let answer = match ask(id) {
            Err(Errno(EBUSY)) => kernel::settle(|| ask(id)),
            answer => answer,
        };
        match answer {
            Err(Errno(EAGAIN)) => kernel::wait_held_up(id)?,
            answer => return answer,
        }
    }
}

/// MNT_FORCE for a daemon's filesystem: it ends at once with its last mount, and what is
/// open there fails (ENOTCONN). One of several mounts loses its name only.
fn force(id: usize) -> Result<(), Errno> {
    match registry::force(id)? {
        Some(taken) => end(id, taken, true),
        None => unmount(id, MNT_DETACH),
    }
}

/// Do what is left for mount `id`, which `registry::take` took. After an error the caller
/// says `refuse`. With `gives_up` a filesystem that has stopped for good ends too.
fn end(id: usize, taken: Taken, gives_up: bool) -> Result<(), Errno> {
    let (fs, staged) = match taken {
        Taken::Nothing => return Ok(()),
        Taken::Served(bridge) => {
            kernel::served_no_more(bridge);
            return Ok(());
        }
        Taken::Ending { fs, staged } => (fs, staged),
    };
    if staged {
        fs.end_staged()?;
        registry::finish(id)?;
        kernel::ended();
        return Ok(());
    }
    stop(id, &*fs, gives_up)?;
    let extent = fs.extent();
    kernel::leaves(extent);
    if let Err(error) = registry::finish(id) {
        kernel::left(extent);
        let _ = fs.init_service();
        return Err(error);
    }
    fs.unmounted();
    // Writers that a freeze held go on, and find the filesystem closed.
    let _ = fs.thaw();
    drop(fs);
    kernel::left(extent);
    kernel::ended();
    kernel::closed(extent);
    Ok(())
}

/// The filesystem of mount `id` goes on, after an `error`.
fn refuse(id: usize, error: i32) {
    if let Some(refusals) = registry::put_back(id, kernel::now()) {
        if refusals == 1 {
            kernel::refused(id, error);
        }
        // It can have been detached while an ordinary unmount asked, when `end_idle` passed
        // over it.
        last_user_gone();
    }
    kernel::ended();
}

/// Write out what is dirty. With `gives_up`, one that has stopped for good has nothing to say.
fn write_out(fs: &dyn FileSystem, gives_up: bool) -> Result<(), Errno> {
    match fs.sync() {
        Err(_) if gives_up && fs.failure().is_some() => Ok(()),
        written => written,
    }
}

/// Write out what is dirty and stop. A freeze (fsfreeze(8)) holds through this: a refusal
/// leaves the filesystem frozen.
fn stop(id: usize, fs: &dyn FileSystem, gives_up: bool) -> Result<(), Errno> {
    // Without this nothing is shut down: BreenFS drops what it could not write as it stops,
    // and calls that a success (`teardown_result`), which it is for who gives it up.
    write_out(fs, gives_up)?;
    let failed = fs.failure().is_some();
    match fs.shutdown("umount", kernel::deadline()) {
        // One that the boot mounted and that never stops.
        Err(Errno(EOPNOTSUPP)) => Ok(()),
        // It can work again.
        Err(Errno(error @ (EAGAIN | EBUSY | EINTR | ENOMEM | ETIMEDOUT))) => Err(Errno(error)),
        _ if gives_up && fs.failure().is_some() => {
            kernel::given_up(id);
            Ok(())
        }
        // It failed as it stopped, in the same way.
        Ok(()) if !failed && fs.failure().is_some() => {
            let _ = fs.init_service();
            Err(Errno(EIO))
        }
        stopped => stopped,
    }
}

/// End the detached mounts that nobody uses any more. When one that could not end is to be
/// asked again (`MountTable::put_back`). The caller takes no lock of a filesystem and waits
/// for no disk: what ends a filesystem has a thread of its own.
pub fn end_idle() -> Option<u64> {
    loop {
        let mut after = 0;
        while let Some(id) = registry::idle(after, kernel::now()) {
            after = id;
            // Another caller can have taken it since.
            match registry::take_idle(id) {
                Ok(taken @ Taken::Ending { .. }) => kernel::apart(id, taken),
                Ok(taken) => end_detached(id, taken),
                Err(_) => {}
            }
        }
        // One that the kernel looks at is asked when that is over, unless it was just now.
        if !registry::looked_idle() || kernel::await_looks(registry::looked_idle) {
            return registry::next_idle();
        }
    }
}

fn end_detached(id: usize, taken: Taken) {
    match end(id, taken, true) {
        Ok(()) => kernel::ended(),
        Err(Errno(error)) => refuse(id, error),
    }
}

/// Stop every filesystem, for a restart or a power-off: by filesystem and not by mount, each
/// held here, so that what becomes of its mounts meanwhile changes nothing. First those on loop
/// devices, the last one mounted first, since its file can be on another of them, and then
/// those that their files are on. What a disk still refuses at the end of its time is given up,
/// with a line in the log, and the machine goes on. An error comes from a machine without the
/// memory to begin.
pub fn shutdown() -> Result<(), Errno> {
    /// More than a loop device's worker waits for memory (`loop_channel`).
    const LOOP_SECONDS: u64 = 40;
    // The last commit of a filesystem on a loop device writes the file that its device is on,
    // so a frozen one is thawed before any stops. One that is not frozen refuses that.
    for one in registry::filesystems()? {
        let _ = one.fs.thaw();
    }
    // One that is being unmounted writes its own data.
    kernel::wait_none_ends(kernel::later(LOOP_SECONDS));
    if let Some(id) = registry::an_ending() {
        kernel::lost(&registry::described(id), EBUSY);
    }
    let mut all = registry::filesystems()?;
    all.sort_unstable_by_key(|one| (one.fs.stacked(), one.storage));
    // The others share their time.
    let mut others = None;
    while let Some(one) = all.pop() {
        let until = match one.fs.stacked() {
            true => kernel::later(LOOP_SECONDS),
            false => *others.get_or_insert_with(|| kernel::later(10)),
        };
        if let Err(Errno(error)) = kernel::in_time(&one, until) {
            kernel::lost(&one.name, error);
        }
    }
    Ok(())
}

/// Ask a filesystem to stop, and again until the time `until` after an error that may pass.
fn stop_for_good(one: &registry::Mounted, until: u64) -> Result<(), Errno> {
    loop {
        match one.fs.requested_shutdown(&one.name, until) {
            Err(Errno(EAGAIN | EBUSY | ENOMEM)) if kernel::pause(until) => {}
            stopped => return stopped,
        }
    }
}

pub use kernel::wait_ended;
#[cfg(not(test))]
pub use kernel::{ends, last_user_gone, look_ended, wait_left};
#[cfg(test)]
pub fn last_user_gone() {}
#[cfg(test)]
pub fn look_ended() {}

/// What the end of a mount needs of the rest of the kernel.
#[cfg(not(test))]
mod kernel {
    use super::{end_detached, refuse, registry, stop_for_good, Errno, Taken};
    use crate::block::{claims::Extent, loops};
    use crate::process::namespaces;
    use crate::syscall::errno::{EBUSY, EINTR, ENOMEM, ETIMEDOUT};
    use crate::memory::process_memory::mappings_leave;
    use crate::sync::SpinLock;
    use crate::task::{kthread::kthread_run, park::{self, WaitMode}, waitqueue::WaitQueue};
    use alloc::{sync::Arc, vec::Vec};
    use core::sync::atomic::{fence, AtomicBool, AtomicI32, AtomicU64, Ordering};

    /// Woken when a filesystem has ended, or goes on.
    static ENDS: WaitQueue = WaitQueue::new();
    /// How often that was. Who waits reads it before the table, and then waits for a change.
    static ENDED: AtomicU64 = AtomicU64::new(0);
    /// Somebody waits for the end of a look (`mount::InUse`).
    static LOOKS_AWAITED: AtomicBool = AtomicBool::new(false);
    /// The sectors of filesystems that no mount shows any more and that still have their
    /// device.
    static LEAVING: SpinLock<Vec<Extent>> = SpinLock::new(Vec::new());

    /// Have the thread that ends what is detached run. ENOMEM before anything has changed.
    pub fn ready() -> Result<(), Errno> {
        namespaces::start_reaper().map_err(|errno| Errno(errno as i32))
    }

    pub fn last_user_gone() {
        namespaces::mount_idle();
    }

    /// Nanoseconds since the boot.
    pub fn now() -> u64 {
        let (seconds, nanos) = crate::time::get_monotonic_time_ns();
        seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
    }

    pub fn later(seconds: u64) -> u64 {
        now().saturating_add(seconds.saturating_mul(1_000_000_000))
    }

    /// Ten seconds from now, for a filesystem's shutdown.
    pub fn deadline() -> u64 {
        later(10)
    }

    /// Let others run for a moment, unless it is `until` already.
    pub fn pause(until: u64) -> bool {
        let goes_on = now() < until;
        if goes_on {
            park::retry_pause();
        }
        goes_on
    }

    /// Ask again while a program that has ended still gives up what it used, which it does a
    /// little after its parent can know: for a second at most.
    pub fn settle<T>(ask: impl Fn() -> Result<T, Errno>) -> Result<T, Errno> {
        const PAUSE_NS: u64 = 10_000_000;
        let until = now().saturating_add(1_000_000_000);
        while mappings_leave() && now() < until && !park::kill_pending() {
            // Asleep, since on one CPU nobody else gives anything up before this thread stops.
            let pause = Some(now().saturating_add(PAUSE_NS));
            let _ = park::wait(&ENDS, || false, pause, WaitMode::Uninterruptible);
            match ask() {
                Err(Errno(EBUSY)) => {}
                done => return done,
            }
        }
        ask()
    }

    pub fn ended() {
        ENDED.fetch_add(1, Ordering::AcqRel);
        ENDS.notify_all();
    }

    /// The kernel has given a use of a filesystem back, wherever that was, as
    /// `last_user_gone`. Each path walk comes here, so it costs one load when nobody waits.
    pub fn look_ended() {
        // The count went down before this reads, and `await_looks` stores before it counts.
        fence(Ordering::SeqCst);
        if LOOKS_AWAITED.load(Ordering::Relaxed) && LOOKS_AWAITED.swap(false, Ordering::AcqRel) {
            ended();
            namespaces::mount_idle();
        }
    }

    /// Have the end of the next look wake who waits, and say whether there still is one that
    /// `looked` sees.
    pub fn await_looks(looked: impl Fn() -> bool) -> bool {
        LOOKS_AWAITED.store(true, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        looked()
    }

    /// Wait while another unmount of mount `id`, or a look at its filesystem, is under way.
    /// EINTR for a caller that is killed.
    pub fn wait_held_up(id: usize) -> Result<(), Errno> {
        wait_while(|| await_looks(|| registry::is_held_up(id)), None, WaitMode::Killable).map(|_| ())
    }

    /// Wait until no filesystem ends, or until the time `until`.
    pub fn wait_none_ends(until: u64) {
        let _ = wait_while(|| registry::an_ending().is_some(), Some(until), WaitMode::Uninterruptible);
    }

    /// `stop_for_good` in a thread of its own, since a disk that never answers must not keep the
    /// machine up: ETIMEDOUT for one.
    pub fn in_time(one: &registry::Mounted, until: u64) -> Result<(), Errno> {
        const RUNS: i32 = -1;
        let Ok(said) = Arc::try_new(AtomicI32::new(RUNS)) else { return stop_for_good(one, until) };
        let stop = {
            let (one, said) = (one.clone(), said.clone());
            move || {
                // SAFETY: a kernel thread starts with interrupts masked, and holds no lock here.
                unsafe { crate::arch_enable_interrupts() };
                let stopped = stop_for_good(&one, until);
                drop(one);
                said.store(stopped.map_or_else(|error| error.0, |()| 0), Ordering::Release);
                ended();
            }
        };
        if kthread_run(stop, "unmount").is_err() {
            return stop_for_good(one, until);
        }
        // A BreenFS on a loop device takes up to ten seconds more to end its last pass.
        let until = until.saturating_add(15_000_000_000);
        let _ = wait_while(|| said.load(Ordering::Acquire) == RUNS, Some(until), WaitMode::Uninterruptible);
        match said.load(Ordering::Acquire) {
            0 => Ok(()),
            RUNS => Err(Errno(ETIMEDOUT)),
            error => Err(Errno(error)),
        }
    }

    /// Wait while `ends`, until the time `until`. Whether it waited at all. EINTR for a caller
    /// that is killed.
    fn wait_while(ends: impl Fn() -> bool, until: Option<u64>, mode: WaitMode) -> Result<bool, Errno> {
        let mut waited = false;
        loop {
            // Read first: an end after this one is a change, whenever it comes.
            let seen = ENDED.load(Ordering::Acquire);
            if !ends() || until.is_some_and(|until| now() >= until) {
                return Ok(waited);
            }
            waited = true;
            match park::wait(&ENDS, || ENDED.load(Ordering::Acquire) != seen, until, mode) {
                Ok(park::WaitEnd::Killed) | Err(_) => return Err(Errno(EINTR)),
                Ok(park::WaitEnd::NoMemory) => park::retry_pause(),
                Ok(_) => {}
            }
        }
    }

    /// Wait while the filesystem of mount `id` ends: false if it does not. EINTR for a caller
    /// that is killed.
    pub fn wait_ended(id: usize) -> Result<bool, Errno> {
        wait_while(|| registry::is_ending(id), None, WaitMode::Killable)
    }

    /// The filesystem on `extent` gives its device back next.
    pub fn leaves(extent: Option<Extent>) {
        let mut leaving = LEAVING.lock();
        // Without memory for it, a mount of the disk at this very moment is EBUSY.
        if let (Some(extent), Ok(())) = (extent, leaving.try_reserve(1)) {
            leaving.push(extent);
        }
    }

    /// It has.
    pub fn left(extent: Option<Extent>) {
        let mut leaving = LEAVING.lock();
        if let Some(at) = leaving.iter().position(|held| Some(*held) == extent) {
            leaving.swap_remove(at);
        }
        // With the lock held, for `wait_left`.
        ENDED.fetch_add(1, Ordering::AcqRel);
    }

    /// How often a filesystem has ended, or went on.
    pub fn ends() -> u64 {
        ENDED.load(Ordering::Acquire)
    }

    /// Wait while the filesystem on `extent`, which mount `shown` showed, ends and gives its
    /// device back. Whether one has since `ends` was `seen`, so that who was refused asks again.
    pub fn wait_left(extent: Extent, shown: Option<usize>, seen: u64) -> Result<bool, Errno> {
        let leaving = || LEAVING.lock().iter().any(|held| held.overlaps(&extent));
        Ok(wait_while(|| shown.is_some_and(registry::is_ending) || leaving(), None, WaitMode::Killable)? || ends() != seen)
    }

    /// Have what `registry::detach(id)` left without a user end, and give it a second: mostly
    /// the disk is free when the caller goes on. The caller may be the one that thaws what
    /// such a filesystem waits for, so it does not wait for longer.
    pub fn clear(id: usize) {
        namespaces::mount_idle();
        namespaces::kick();
        let _ = wait_while(|| registry::is_clearing(id), Some(later(1)), WaitMode::Killable);
    }

    /// `end_detached` in a thread of its own.
    pub fn apart(id: usize, taken: Taken) {
        let end = move || {
            // SAFETY: a kernel thread starts with interrupts masked, and holds no lock here.
            unsafe { crate::arch_enable_interrupts() };
            end_detached(id, taken);
        };
        if kthread_run(end, "unmount").is_err() {
            refuse(id, ENOMEM);
        }
    }

    /// The filesystem of a loop device's file can be unmounted once the device has closed it.
    pub fn closed(extent: Option<Extent>) {
        if let Some(number) = extent.and_then(|extent| loops::number_of(extent.disk)) {
            loops::wait_closed(number, park::kill_pending);
        }
    }

    pub fn served_no_more(bridge: u64) {
        crate::fs::ufs::unmounted(bridge);
    }

    pub fn refused(id: usize, error: i32) {
        let name = registry::described(id);
        log::warn!("{name}: its last data cannot be written (error {error}); trying again");
    }

    pub fn given_up(id: usize) {
        let name = registry::described(id);
        log::error!("{name}: unmounted after an error that stopped it; what it had not written is lost");
    }

    pub fn lost(name: &str, error: i32) {
        log::error!("[shutdown] {name}: its disk still refuses (error {error}); uncommitted changes may be lost");
    }
}

#[cfg(test)]
pub mod kernel {
    use super::Errno;
    use crate::block::claims::Extent;

    std::thread_local! {
        /// The daemons whose filesystem this test ended.
        pub static SERVED_NO_MORE: core::cell::RefCell<std::vec::Vec<u64>> = const { core::cell::RefCell::new(std::vec::Vec::new()) };
        /// What the kernel's log says of data that is given up: the filesystem and the error.
        pub static LOST: core::cell::RefCell<std::vec::Vec<(std::string::String, i32)>> = const { core::cell::RefCell::new(std::vec::Vec::new()) };
        /// The mounts whose filesystem got a thread of its own to end in.
        pub static APART: core::cell::RefCell<std::vec::Vec<usize>> = const { core::cell::RefCell::new(std::vec::Vec::new()) };
        /// How often a filesystem is still asked again as the machine stops.
        pub static PAUSES: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
    }

    pub fn ready() -> Result<(), Errno> {
        Ok(())
    }
    /// Later than any time at which a filesystem is to be asked again.
    pub fn now() -> u64 {
        u64::MAX
    }
    pub fn deadline() -> u64 {
        u64::MAX
    }
    pub fn settle<T>(ask: impl Fn() -> Result<T, Errno>) -> Result<T, Errno> {
        ask()
    }
    pub fn wait_ended(id: usize) -> Result<bool, Errno> {
        let mut waited = false;
        while super::registry::is_ending(id) {
            waited = true;
            std::thread::yield_now();
        }
        Ok(waited)
    }
    pub fn wait_held_up(id: usize) -> Result<(), Errno> {
        while super::registry::is_held_up(id) {
            std::thread::yield_now();
        }
        Ok(())
    }
    pub fn await_looks(_: impl Fn() -> bool) -> bool {
        true
    }
    pub fn clear(_: usize) {
        super::end_idle();
    }
    pub fn apart(id: usize, taken: super::Taken) {
        APART.with_borrow_mut(|apart| apart.push(id));
        super::end_detached(id, taken);
    }
    pub fn ended() {}
    pub fn leaves(_: Option<Extent>) {}
    pub fn left(_: Option<Extent>) {}
    pub fn closed(_: Option<Extent>) {}
    pub fn served_no_more(bridge: u64) {
        SERVED_NO_MORE.with_borrow_mut(|ended| ended.push(bridge));
    }
    pub fn refused(_: usize, _: i32) {}
    pub fn given_up(id: usize) {
        lost(&super::registry::described(id), 0);
    }
    pub fn lost(name: &str, error: i32) {
        LOST.with_borrow_mut(|lost| lost.push((name.into(), error)));
    }
    pub fn later(_: u64) -> u64 {
        u64::MAX
    }
    pub fn pause(_: u64) -> bool {
        PAUSES.replace(PAUSES.get().saturating_sub(1)) != 0
    }
    pub fn wait_none_ends(_: u64) {
        while super::registry::an_ending().is_some() {
            std::thread::yield_now();
        }
    }
    pub fn in_time(one: &super::registry::Mounted, until: u64) -> Result<(), Errno> {
        super::stop_for_good(one, until)
    }
}
