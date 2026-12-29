//! umount2(2), once it is known which mount it takes, and the end of a mount
//! namespace.
//!
//! Every user of a mount holds a counted reference to it from the moment in which its path
//! was looked up: an open file, a mapping, a working or root directory, a running program,
//! and a mount on top of it. An ordinary unmount takes the mount away only when nobody but
//! the table holds one, asked and done under the table's lock (`MountTable::take`).
//! MNT_DETACH takes the names away at once and nothing else: each mount ends when its last
//! user goes. A filesystem ends with its last mount, whichever that was, with everything
//! written first. An ordinary unmount tells an error of that, and the mount is back where it
//! was. A detached mount's filesystem is asked again until it can: only MNT_FORCE on a
//! daemon's filesystem gives data up.
//!
//! Also builds in tools/vfs-host-tests.
use super::{mount as registry, FileSystem};
use crate::fs::errno::Errno;
use crate::syscall::errno::{EBUSY, EINTR, EOPNOTSUPP};
use registry::Taken;

pub const MNT_FORCE: u64 = 1;
pub const MNT_DETACH: u64 = 2;

/// umount2(2) of mount `id`.
pub fn unmount(id: usize, flags: u64) -> Result<(), Errno> {
    if flags & MNT_DETACH != 0 {
        kernel::ready()?;
        registry::detach(id)?;
        end_idle();
        return Ok(());
    }
    if flags & MNT_FORCE != 0 && registry::is_user(id) {
        return force(id);
    }
    let taken = match registry::take(id) {
        Err(Errno(EBUSY)) => kernel::settle(|| registry::take(id))?,
        taken => taken?,
    };
    end(id, taken).inspect_err(|_| {
        registry::put_back(id);
        kernel::ended();
    })
}

/// MNT_FORCE for a daemon's filesystem: it ends at once with its last mount, and what is
/// open there fails (ENOTCONN). One of several mounts loses its name only.
fn force(id: usize) -> Result<(), Errno> {
    if registry::is_shared(id) {
        return unmount(id, MNT_DETACH);
    }
    let bridge = registry::bridge(id as u64);
    registry::unmount(id, true)?;
    if let Some(bridge) = bridge {
        kernel::served_no_more(bridge);
    }
    Ok(())
}

/// Do what is left for mount `id`, which `registry::take` took. After an error the caller
/// puts the mount back.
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
    registry::finish(id);
    fs.unmounted();
    // Writers that a freeze held go on, and find the filesystem closed.
    let _ = fs.thaw();
    let extent = fs.extent();
    drop(fs);
    kernel::ended();
    kernel::closed(extent);
    Ok(())
}

/// Write out what is dirty and stop. A freeze (fsfreeze(8)) holds through this: a refusal
/// leaves the filesystem frozen.
fn stop(fs: &dyn FileSystem) -> Result<(), Errno> {
    // What is dirty can take longer than the shutdown may, and a filesystem on
    // a loop device waits for the one its file is on, which can be frozen. That
    // wait is here, where it has no deadline and a kill ends it with the mount
    // as it was. The shutdown tells any other error.
    if fs.sync() == Err(Errno(EINTR)) {
        return Err(Errno(EINTR));
    }
    match fs.shutdown("umount", kernel::deadline()) {
        // One that the boot mounted and that never stops.
        Err(Errno(EOPNOTSUPP)) => fs.sync(),
        stopped => stopped,
    }
}

/// End the detached mounts that nobody uses any more. Whether one is left whose filesystem
/// could not end.
pub fn end_idle() -> bool {
    let (mut after, mut left) = (0, false);
    while let Some(id) = registry::idle(after) {
        after = id;
        // Another caller can have taken it since.
        let Ok(taken) = registry::take(id) else { continue };
        if let Err(Errno(error)) = end(id, taken) {
            left = true;
            if registry::put_back(id) {
                kernel::refused(id, error);
            }
            kernel::ended();
        }
    }
    left
}

#[cfg(not(test))]
pub use kernel::{last_user_gone, wait_ended};
#[cfg(test)]
pub fn last_user_gone() {}

/// What the end of a mount needs of the rest of the kernel.
#[cfg(not(test))]
mod kernel {
    use super::{registry, Errno};
    use crate::block::{claims::Extent, loops};
    use crate::process::namespaces;
    use crate::syscall::errno::EBUSY;
    use crate::memory::process_memory::mappings_leave;
    use crate::task::{park, waitqueue::WaitQueue};

    /// Woken when a filesystem has ended, or goes on.
    static ENDS: WaitQueue = WaitQueue::new();

    /// Have the thread that ends what is detached run. ENOMEM before anything has changed.
    pub fn ready() -> Result<(), Errno> {
        namespaces::start_reaper().map_err(|errno| Errno(errno as i32))
    }

    pub fn last_user_gone() {
        namespaces::mount_idle();
    }

    fn now_ns() -> u64 {
        let (seconds, nanos) = crate::time::get_monotonic_time_ns();
        seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
    }

    /// Ten seconds from now, for a filesystem's shutdown.
    pub fn deadline() -> u64 {
        now_ns().saturating_add(10_000_000_000)
    }

    /// Ask again while a program that has ended still gives up what it used, which it does a
    /// little after its parent can know: for a second at most.
    pub fn settle<T>(mut ask: impl FnMut() -> Result<T, Errno>) -> Result<T, Errno> {
        const PAUSE_NS: u64 = 10_000_000;
        let until = now_ns().saturating_add(1_000_000_000);
        while mappings_leave() && now_ns() < until && !park::kill_pending() {
            let pause = Some(now_ns().saturating_add(PAUSE_NS));
            let _ = park::wait(&ENDS, || true, pause, park::WaitMode::Uninterruptible);
            match ask() {
                Err(Errno(EBUSY)) => {}
                done => return done,
            }
        }
        ask()
    }

    pub fn ended() {
        ENDS.notify_all();
    }

    /// Wait while the filesystem of mount `id` ends: false if it does not. EINTR for a caller
    /// that is killed.
    pub fn wait_ended(id: usize) -> Result<bool, Errno> {
        use crate::syscall::errno::EINTR;
        let mut waited = false;
        while registry::is_ending(id) {
            waited = true;
            match park::wait(&ENDS, || registry::is_ending(id), None, park::WaitMode::Killable) {
                Ok(park::WaitEnd::Killed) | Err(_) => return Err(Errno(EINTR)),
                Ok(park::WaitEnd::NoMemory) => park::retry_pause(),
                Ok(_) => {}
            }
        }
        Ok(waited)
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
    pub fn deadline() -> u64 {
        u64::MAX
    }
    pub fn settle<T>(mut ask: impl FnMut() -> Result<T, Errno>) -> Result<T, Errno> {
        ask()
    }
    pub fn ended() {}
    pub fn closed(_: Option<Extent>) {}
    pub fn served_no_more(bridge: u64) {
        SERVED_NO_MORE.with_borrow_mut(|ended| ended.push(bridge));
    }
    pub fn refused(_: usize, _: i32) {}
}
