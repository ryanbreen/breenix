//! umount2(2), once it is known which mount it takes, and the end of a mount
//! namespace.
//!
//! Every user of a mount holds a counted reference to it from the moment in which its path
//! was looked up: an open file, a mapping, a working or root directory, a running program,
//! and a mount on top of it. An ordinary unmount takes the mount away only when nobody but
//! the table holds one, asked and done under the table's lock (`MountTable::take`).
//! MNT_DETACH takes the names away at once and nothing else: each mount ends when its last
//! user goes. A filesystem ends with its last mount, whichever that was, with everything
//! written first. While it ends the mount keeps its place, and a walk that comes there waits
//! to see whether it goes. An ordinary unmount tells an error of that, and the mount stays. A
//! detached mount's filesystem is asked again until it can, by the kernel and not by the
//! caller: only MNT_FORCE on a daemon's filesystem gives data up.
//!
//! Also builds in tools/vfs-host-tests.
use super::{mount as registry, FileSystem};
use crate::fs::errno::Errno;
use crate::syscall::errno::{EBUSY, EIO, EOPNOTSUPP};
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
    // What is dirty can take long, and a filesystem on a loop device waits for the one its
    // file is on, which can be frozen. That is here, with the mount as it was for everybody,
    // and a kill ends it. What is left for the end has a deadline.
    if let Some(fs) = settled(|| registry::would_end(id))? {
        fs.sync()?;
    }
    let taken = settled(|| registry::take(id))?;
    end(id, taken).inspect_err(|error| refuse(id, error.0))
}

/// `ask`, and again while a program that has ended still gives up what it used.
fn settled<T>(ask: impl Fn() -> Result<T, Errno>) -> Result<T, Errno> {
    match ask() {
        Err(Errno(EBUSY)) => kernel::settle(ask),
        answer => answer,
    }
}

/// MNT_FORCE for a daemon's filesystem: it ends at once with its last mount, and what is
/// open there fails (ENOTCONN). One of several mounts loses its name only.
fn force(id: usize) -> Result<(), Errno> {
    match registry::force(id)? {
        Some(taken) => end(id, taken),
        None => unmount(id, MNT_DETACH),
    }
}

/// Do what is left for mount `id`, which `registry::take` took. After an error the caller
/// says `refuse`.
fn end(id: usize, taken: Taken) -> Result<(), Errno> {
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
        registry::finish(id);
        kernel::ended();
        return Ok(());
    }
    stop(&*fs)?;
    let extent = fs.extent();
    kernel::leaves(extent);
    registry::finish(id);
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

/// Write out what is dirty and stop. A freeze (fsfreeze(8)) holds through this: a refusal
/// leaves the filesystem frozen.
fn stop(fs: &dyn FileSystem) -> Result<(), Errno> {
    // Without this nothing is shut down: BreenFS drops what it could not write as it stops,
    // and calls that a success (`teardown_result`), which it is for a machine going down.
    fs.sync()?;
    let failed = fs.failure().is_some();
    match fs.shutdown("umount", kernel::deadline()) {
        // One that the boot mounted and that never stops.
        Err(Errno(EOPNOTSUPP)) => Ok(()),
        // It failed as it stopped, in the same way.
        Ok(()) if !failed && fs.failure().is_some() => {
            let _ = fs.init_service();
            Err(Errno(EIO))
        }
        stopped => stopped,
    }
}

/// End the detached mounts that nobody uses any more. When one that could not end is to be
/// asked again (`MountTable::put_back`).
pub fn end_idle() -> Option<u64> {
    let mut after = 0;
    while let Some(id) = registry::idle(after, kernel::now()) {
        after = id;
        // Another caller can have taken it since.
        let Ok(taken) = registry::take(id) else { continue };
        match &taken {
            // It waits for as long as the filesystem that its device's file is on is frozen.
            Taken::Ending { fs, .. } if fs.stacked() => kernel::apart(id, taken),
            _ => end_detached(id, taken),
        }
    }
    registry::next_idle()
}

fn end_detached(id: usize, taken: Taken) {
    match end(id, taken) {
        Ok(()) => kernel::ended(),
        Err(Errno(error)) => refuse(id, error),
    }
}

pub use kernel::wait_ended;
#[cfg(not(test))]
pub use kernel::{ends, last_user_gone, wait_left};
#[cfg(test)]
pub fn last_user_gone() {}

/// What the end of a mount needs of the rest of the kernel.
#[cfg(not(test))]
mod kernel {
    use super::{end_detached, refuse, registry, Errno, Taken};
    use crate::block::{claims::Extent, loops};
    use crate::process::namespaces;
    use crate::syscall::errno::{EBUSY, EINTR, ENOMEM};
    use crate::memory::process_memory::mappings_leave;
    use crate::sync::SpinLock;
    use crate::task::{kthread::kthread_run, park, waitqueue::WaitQueue};
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicU64, Ordering};

    /// Woken when a filesystem has ended, or goes on.
    static ENDS: WaitQueue = WaitQueue::new();
    /// How often that was. Who waits reads it before the table, and then waits for a change.
    static ENDED: AtomicU64 = AtomicU64::new(0);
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

    /// Ten seconds from now, for a filesystem's shutdown.
    pub fn deadline() -> u64 {
        now().saturating_add(10_000_000_000)
    }

    /// Ask again while a program that has ended still gives up what it used, which it does a
    /// little after its parent can know: for a second at most.
    pub fn settle<T>(ask: impl Fn() -> Result<T, Errno>) -> Result<T, Errno> {
        const PAUSE_NS: u64 = 10_000_000;
        let until = now().saturating_add(1_000_000_000);
        while mappings_leave() && now() < until && !park::kill_pending() {
            // Asleep, since on one CPU nobody else gives anything up before this thread stops.
            let pause = Some(now().saturating_add(PAUSE_NS));
            let _ = park::wait(&ENDS, || false, pause, park::WaitMode::Uninterruptible);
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

    /// Wait while `ends`, until the time `until`. Whether it waited at all. EINTR for a caller
    /// that is killed.
    fn wait_while(ends: impl Fn() -> bool, until: Option<u64>) -> Result<bool, Errno> {
        let mut waited = false;
        loop {
            // Read first: an end after this one is a change, whenever it comes.
            let seen = ENDED.load(Ordering::Acquire);
            if !ends() || until.is_some_and(|until| now() >= until) {
                return Ok(waited);
            }
            waited = true;
            match park::wait(&ENDS, || ENDED.load(Ordering::Acquire) != seen, until, park::WaitMode::Killable) {
                Ok(park::WaitEnd::Killed) | Err(_) => return Err(Errno(EINTR)),
                Ok(park::WaitEnd::NoMemory) => park::retry_pause(),
                Ok(_) => {}
            }
        }
    }

    /// Wait while the filesystem of mount `id` ends: false if it does not. EINTR for a caller
    /// that is killed.
    pub fn wait_ended(id: usize) -> Result<bool, Errno> {
        wait_while(|| registry::is_ending(id), None)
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
        Ok(wait_while(|| shown.is_some_and(registry::is_ending) || leaving(), None)? || ends() != seen)
    }

    /// Have what `registry::detach(id)` left without a user end, and give it a second: mostly
    /// the disk is free when the caller goes on. The caller may be the one that thaws what
    /// such a filesystem waits for, so it does not wait for longer.
    pub fn clear(id: usize) {
        namespaces::mount_idle();
        namespaces::kick();
        let _ = wait_while(|| registry::is_clearing(id), Some(now().saturating_add(1_000_000_000)));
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
        log::warn!("mount {id}: its last data cannot be written (error {error}); trying again");
    }
}

#[cfg(test)]
pub mod kernel {
    use super::Errno;
    use crate::block::claims::Extent;

    std::thread_local! {
        /// The daemons whose filesystem this test ended.
        pub static SERVED_NO_MORE: core::cell::RefCell<std::vec::Vec<u64>> = const { core::cell::RefCell::new(std::vec::Vec::new()) };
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
    pub fn clear(_: usize) {
        super::end_idle();
    }
    pub fn apart(id: usize, taken: super::Taken) {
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
}
