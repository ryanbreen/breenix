//! umount2(2), once it is known which mount it takes, and the end of a mount
//! namespace.
//!
//! Whoever touches a mount holds a counted use of it (`mount_table::MountPin`), from the step
//! of the path walk that enters it to the last access: an open file, a mapping, a working or
//! root directory, a running program, and a system call that is under way. A mount on top of
//! it counts too. An ordinary unmount takes the mount away only when nobody but the table holds
//! one, asked and done under the table's lock (`MountTable::take`). The kernel's own use of a
//! filesystem (`mount::InUse`) refuses no unmount: that waits until the use is over, and the
//! drop of the last one wakes it.
//! MNT_DETACH takes the names away at once and nothing else: each mount ends when its last
//! user goes. A filesystem ends with its last mount, whichever that was, with everything
//! written first. While it ends the mount keeps its place and takes nothing new, and only who
//! names it waits to see whether it goes: a walk that comes there, and another unmount of it.
//!
//! When a filesystem cannot write now but may later, an ordinary unmount tells the error, and
//! the mount stays. A detached mount's filesystem is asked again until it can. One that has
//! stopped for good (`FileSystem::failure`) can write nothing more: every unmount ends it, and
//! the kernel's log says so. The unmount is EIO all the same when nobody was told of the
//! failure before it began (`mount::heard`), which one that comes while it writes never was:
//! it is the last call that can say it. After MNT_DETACH, and at the end of the machine
//! (`shutdown`), only the log can.
//!
//! Also builds in tools/vfs-host-tests.
use super::{mount as registry, FileSystem};
use crate::fs::errno::Errno;
use crate::syscall::errno::{EAGAIN, EBUSY, EINTR, EIO, ENOMEM, EOPNOTSUPP, ETIMEDOUT};
use alloc::{string::String, sync::Arc, vec::Vec};
use core::sync::atomic::{AtomicI32, Ordering};
use registry::Taken;

pub const MNT_FORCE: u64 = 1;
pub const MNT_DETACH: u64 = 2;
/// A target that is a symbolic link is not followed, and so is no mount.
pub const UMOUNT_NOFOLLOW: u64 = 8;

/// umount2(2) of mount `id`.
pub fn unmount(id: usize, flags: u64) -> Result<(), Errno> {
    // One that goes along can be left to the thread too (`MountTable::take`).
    kernel::ready()?;
    if flags & MNT_DETACH != 0 {
        registry::detach(id)?;
        kernel::clear(id);
        return Ok(());
    }
    if flags & MNT_FORCE != 0 && registry::is_user(id) {
        return force(id);
    }
    // A failure from here on is this unmount's to tell, whoever else hears of it too.
    let told = registry::was_told(id);
    // What is dirty can take long, and a filesystem on a loop device waits for the one its
    // file is on, which can be frozen. That is here, with the mount as it was for everybody,
    // and a kill ends it. What is left for the end has a deadline.
    if let Some(fs) = settled(id, registry::would_end)? {
        write_out(&**fs)?;
    }
    let taken = settled(id, registry::take)?;
    match end(id, taken).inspect_err(|error| refuse(id, error.0))? {
        End::Failed if !told => Err(Errno(EIO)),
        _ => Ok(()),
    }
}

/// What `ask` says of mount `id`: again while a program that has ended still gives up what it
/// used, and once another unmount of it, or a use of the kernel's, is over. After an unmount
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
        Some(taken) => end(id, taken).map(|_| ()),
        None => unmount(id, MNT_DETACH),
    }
}

/// How a filesystem that has ended was.
enum End {
    /// Nothing is lost, or it goes on in another mount.
    Whole,
    /// It had stopped for good, and what it had not written is lost.
    Failed,
}

/// Do what is left for mount `id`, which `registry::take` took. After an error the caller
/// says `refuse`.
fn end(id: usize, taken: Taken) -> Result<End, Errno> {
    let (fs, staged) = match taken {
        Taken::Nothing => return Ok(End::Whole),
        Taken::Served(bridge) => {
            kernel::served_no_more(bridge);
            return Ok(End::Whole);
        }
        Taken::Ending { fs, staged } => (fs, staged),
    };
    if staged {
        fs.end_staged()?;
        registry::finish(id)?;
        kernel::ended();
        return Ok(End::Whole);
    }
    let how = stop(id, &*fs)?;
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
    Ok(how)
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

/// Write out what is dirty. What one that has stopped for good says comes at the end (`End`).
fn write_out(fs: &dyn FileSystem) -> Result<(), Errno> {
    match fs.sync() {
        Err(_) if fs.failure().is_some() => Ok(()),
        written => written,
    }
}

/// Write out what is dirty and stop. A freeze (fsfreeze(8)) holds through this: a refusal
/// leaves the filesystem frozen.
fn stop(id: usize, fs: &dyn FileSystem) -> Result<End, Errno> {
    // Without this nothing is shut down: BreenFS drops what it could not write as it stops,
    // and calls that a success (`teardown_result`).
    write_out(fs)?;
    match fs.shutdown("umount", kernel::deadline()) {
        // One that the boot mounted and that never stops.
        Err(Errno(EOPNOTSUPP)) => Ok(End::Whole),
        // It can work again.
        Err(Errno(error @ (EAGAIN | EBUSY | EINTR | ENOMEM | ETIMEDOUT))) => Err(Errno(error)),
        // It did before, or as it stopped.
        _ if fs.failure().is_some() => {
            kernel::given_up(id);
            Ok(End::Failed)
        }
        stopped => stopped.map(|()| End::Whole),
    }
}

/// End the detached mounts that nobody uses any more. When one that could not end is to be
/// asked again (`MountTable::put_back`). The caller takes no lock of a filesystem and waits
/// for no disk: what ends a filesystem has a thread of its own.
pub fn end_idle() -> Option<u64> {
    let mut after = 0;
    while let Some(id) = registry::idle(after, kernel::now()) {
        after = id;
        match registry::take_idle(id) {
            Ok(taken @ Taken::Ending { .. }) => kernel::apart(id, taken),
            Ok(taken) => end_detached(id, taken),
            // Another caller took it since, or the kernel uses it, and the end of that is told.
            Err(Errno(EAGAIN)) => {}
            Err(_) => registry::put_off(id, kernel::now()),
        }
    }
    registry::next_idle()
}

fn end_detached(id: usize, taken: Taken) {
    match end(id, taken) {
        Ok(_) => kernel::ended(),
        Err(Errno(error)) => refuse(id, error),
    }
}

/// A filesystem as the machine stops.
struct Stopping {
    one: registry::Mounted,
    /// The one of the others that the file of its disk is on, if that is known.
    on: Option<usize>,
    /// The end of its time, from its turn on.
    until: Option<u64>,
    /// A thread stops it.
    asked: bool,
    answer: Arc<Answer>,
    over: bool,
}

/// What the thread that stops a filesystem shares with who waits for it.
struct Answer {
    /// `Mounted::name`, for when no mount shows it any more.
    name: String,
    /// The error, 0 for none, and `RUNS` before the end.
    said: AtomicI32,
}

const RUNS: i32 = -1;

impl Stopping {
    /// Whether its last data goes into a file that is, or may be, on `below`. What is on
    /// another filesystem was mounted after it.
    fn writes_to(&self, below: &Stopping) -> bool {
        self.one.fs.stacked() && self.one.number > below.one.number
            && self.on.is_none_or(|on| on == below.one.number)
    }

    /// Its turn has come: have a thread of its own stop it, since neither a disk that is slow
    /// nor one that never answers keeps the others from being written. Without the memory for
    /// a thread it is asked again, as long as it has time.
    fn ask(&mut self) {
        /// More than a loop device's worker waits for memory (`loop_channel`).
        const LOOP_SECONDS: u64 = 40;
        let seconds = if self.one.fs.stacked() { LOOP_SECONDS } else { 10 };
        let until = *self.until.get_or_insert_with(|| kernel::later(seconds));
        let (one, answer) = (self.one.clone(), self.answer.clone());
        self.asked = kernel::in_a_thread(move || {
            let said = stop_for_good(&one, &answer.name, until).map_or_else(|error| error.0, |()| 0);
            drop(one);
            answer.said.store(said, Ordering::Release);
            kernel::ended();
        });
    }

    /// What it said, or that its time is over: how that went, or None while it has some left.
    fn answer(&self) -> Option<Result<(), i32>> {
        match self.answer.said.load(Ordering::Acquire) {
            RUNS if self.gives_up().is_none_or(|end| !kernel::past(end)) => None,
            RUNS => Some(Err(ETIMEDOUT)),
            0 => Some(Ok(())),
            error => Some(Err(error)),
        }
    }

    /// When nobody waits for its answer any more: a BreenFS on a loop device takes up to ten
    /// seconds more than its time to end its last pass.
    fn gives_up(&self) -> Option<u64> {
        let more = if self.asked { 15_000_000_000 } else { 0 };
        self.until.map(|until| until.saturating_add(more))
    }
}

/// Stop every filesystem, for a restart or a power-off: by filesystem and not by mount, each
/// held here, so that what becomes of its mounts meanwhile changes nothing. From the moment in
/// which they are listed nobody else ends one (`MountTable::stop`), and one that was ending
/// already is waited for like the others. Each has a time of its own, and they stop side by
/// side, but for one whose data another writes to: it is asked when that one is over. What a
/// disk still refuses at the end of its time is given up, with a line in the log, and the
/// machine goes on. Only threads of their own wait for a disk, never this one, which has the
/// time of all. An error comes from a machine without the memory to begin, which goes on as it
/// was.
pub fn shutdown() -> Result<(), Errno> {
    let mut all = list_stopping().inspect_err(|_| {
        registry::go_on();
        last_user_gone();
    })?;
    // The last commit of a filesystem on a loop device writes the file that its device is on,
    // so a frozen one is thawed before any stops. One that is not frozen refuses that, and none
    // waits for a disk with it.
    for this in &all {
        let _ = this.one.fs.thaw();
    }
    while all.iter().any(|this| !this.over) {
        for at in 0..all.len() {
            let waits = |above: &Stopping| !above.over && above.writes_to(&all[at]);
            if !all[at].asked && !all[at].over && !all.iter().any(waits) {
                all[at].ask();
            }
        }
        let runs = |this: &&Stopping| !this.over && this.until.is_some();
        // One that has its turn and no thread yet is asked again soon.
        let soon = all.iter().any(|this| runs(&this) && !this.asked).then(kernel::soon);
        let first = all.iter().filter(runs).filter_map(Stopping::gives_up).chain(soon).min();
        kernel::wait_while(|| all.iter().filter(runs).all(|this| this.answer().is_none()), first);
        for this in all.iter_mut().filter(|this| !this.over) {
            let Some(answer) = this.answer() else { continue };
            this.over = true;
            if let Err(error) = answer {
                kernel::lost(&this.answer.name, error);
            }
        }
    }
    Ok(())
}

fn list_stopping() -> Result<Vec<Stopping>, Errno> {
    let listed = registry::stop()?;
    let mut all = Vec::new();
    all.try_reserve_exact(listed.len()).map_err(|_| Errno(ENOMEM))?;
    for one in &listed {
        let on = kernel::file_on(one).and_then(registry::filesystem_of);
        let on = on.filter(|on| listed.iter().any(|other| other.number == *on));
        let answer = Answer { name: one.name(), said: AtomicI32::new(RUNS) };
        let answer = Arc::try_new(answer).map_err(|_| Errno(ENOMEM))?;
        all.push(Stopping { one: one.clone(), on, until: None, asked: false, answer, over: false });
    }
    Ok(all)
}

/// Ask a filesystem to stop, and again after an error that may pass, as often as that comes:
/// only the time `until` ends that.
fn stop_for_good(one: &registry::Mounted, name: &str, until: u64) -> Result<(), Errno> {
    // An unmount that was under way writes the data itself, and can leave it after an error.
    kernel::wait_while(|| registry::ends_now(one.number) == Some(true), Some(until));
    match registry::ends_now(one.number) {
        None => return Ok(()),
        Some(true) => return Err(Errno(EBUSY)),
        Some(false) => {}
    }
    loop {
        match one.fs.requested_shutdown(name, until) {
            Err(Errno(EAGAIN | EBUSY | ENOMEM)) if kernel::pause(until) => {}
            stopped => return stopped,
        }
    }
}

pub use kernel::wait_ended;
#[cfg(not(test))]
pub use kernel::{ends, last_user_gone, unused, wait_left};
#[cfg(test)]
pub fn last_user_gone() {}
#[cfg(test)]
pub fn unused() {
    kernel::UNUSED.fetch_add(1, Ordering::AcqRel);
}

/// What the end of a mount needs of the rest of the kernel.
#[cfg(not(test))]
mod kernel {
    use super::{end_detached, refuse, registry, Errno, Taken};
    use crate::block::{claims::Extent, loops};
    use crate::process::namespaces;
    use crate::syscall::errno::{EBUSY, EINTR, ENOMEM};
    use crate::memory::process_memory::mappings_leave;
    use crate::sync::SpinLock;
    use crate::task::{kthread::kthread_run, park::{self, WaitMode}, waitqueue::WaitQueue};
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

    pub fn later(seconds: u64) -> u64 {
        now().saturating_add(seconds.saturating_mul(1_000_000_000))
    }

    /// Ten seconds from now, for a filesystem's shutdown.
    pub fn deadline() -> u64 {
        later(10)
    }

    pub fn past(time: u64) -> bool {
        now() >= time
    }

    /// When a thread that could not be made is asked for again.
    pub fn soon() -> u64 {
        now().saturating_add(10_000_000)
    }

    /// Let others run for a moment, unless it is `until` already.
    pub fn pause(until: u64) -> bool {
        let goes_on = !past(until);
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

    /// The kernel has given back its last use of a filesystem that somebody was told of,
    /// wherever that was, as `last_user_gone`.
    pub fn unused() {
        ended();
        namespaces::mount_idle();
    }

    /// Wait while another unmount of mount `id`, or a use of its filesystem by the kernel, is
    /// under way. EINTR for a caller that is killed.
    pub fn wait_held_up(id: usize) -> Result<(), Errno> {
        wait(|| registry::is_held_up(id), None, WaitMode::Killable).map(|_| ())
    }

    /// Wait while `goes_on`, until the time `until`, also in a caller that is killed.
    pub fn wait_while(goes_on: impl Fn() -> bool, until: Option<u64>) {
        let _ = wait(goes_on, until, WaitMode::Uninterruptible);
    }

    /// What the file of `one`'s disk is on, for a loop device (`VNode::mount`).
    pub fn file_on(one: &registry::Mounted) -> Option<usize> {
        one.fs.extent().and_then(|extent| loops::number_of(extent.disk)).and_then(loops::file_mount)
    }

    /// Run `work` in a kernel thread. False without the memory for one.
    pub fn in_a_thread(work: impl FnOnce() + Send + 'static) -> bool {
        let run = move || {
            // SAFETY: a kernel thread starts with interrupts masked, and holds no lock here.
            unsafe { crate::arch_enable_interrupts() };
            work();
        };
        kthread_run(run, "unmount").is_ok()
    }

    /// Wait while `ends`, until the time `until`. Whether it waited at all. EINTR for a caller
    /// that is killed.
    fn wait(ends: impl Fn() -> bool, until: Option<u64>, mode: WaitMode) -> Result<bool, Errno> {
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
        wait(|| registry::is_ending(id), None, WaitMode::Killable)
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
        Ok(wait(|| shown.is_some_and(registry::is_ending) || leaving(), None, WaitMode::Killable)? || ends() != seen)
    }

    /// Have what `registry::detach(id)` left without a user end, and give it a second: mostly
    /// the disk is free when the caller goes on. The caller may be the one that thaws what
    /// such a filesystem waits for, so it does not wait for longer.
    pub fn clear(id: usize) {
        namespaces::mount_idle();
        namespaces::kick();
        let _ = wait(|| registry::is_clearing(id), Some(later(1)), WaitMode::Killable);
    }

    /// `end_detached` in a thread of its own.
    pub fn apart(id: usize, taken: Taken) {
        if !in_a_thread(move || end_detached(id, taken)) {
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
    use std::sync::{atomic::{AtomicU32, AtomicU64, Ordering::SeqCst}, Mutex};

    /// The time of a shutdown, which only a test moves on.
    pub static CLOCK: AtomicU64 = AtomicU64::new(1 << 62);
    /// How often a filesystem is still asked again as the machine stops.
    pub static PAUSES: AtomicU32 = AtomicU32::new(0);
    /// How often the end of a filesystem was told.
    pub static ENDED: AtomicU32 = AtomicU32::new(0);
    /// How often no thread can be made.
    pub static NO_THREADS: AtomicU32 = AtomicU32::new(0);
    /// How often the end of the kernel's last use of a filesystem was told.
    pub static UNUSED: AtomicU32 = AtomicU32::new(0);
    /// Filesystems on a loop device, each with the one that the device's file is on.
    pub static FILES_ON: Mutex<std::vec::Vec<(usize, usize)>> = Mutex::new(std::vec::Vec::new());

    std::thread_local! {
        /// The daemons whose filesystem this test ended.
        pub static SERVED_NO_MORE: core::cell::RefCell<std::vec::Vec<u64>> = const { core::cell::RefCell::new(std::vec::Vec::new()) };
        /// What the kernel's log says of data that is given up: the filesystem and the error.
        pub static LOST: core::cell::RefCell<std::vec::Vec<(std::string::String, i32)>> = const { core::cell::RefCell::new(std::vec::Vec::new()) };
        /// The mounts whose filesystem got a thread of its own to end in.
        pub static APART: core::cell::RefCell<std::vec::Vec<usize>> = const { core::cell::RefCell::new(std::vec::Vec::new()) };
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
    pub fn clear(_: usize) {
        super::end_idle();
    }
    pub fn apart(id: usize, taken: super::Taken) {
        APART.with_borrow_mut(|apart| apart.push(id));
        super::end_detached(id, taken);
    }
    pub fn ended() {
        ENDED.fetch_add(1, SeqCst);
    }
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
    pub fn later(seconds: u64) -> u64 {
        CLOCK.load(SeqCst) + seconds * 1_000_000_000
    }
    pub fn past(time: u64) -> bool {
        CLOCK.load(SeqCst) >= time
    }
    pub fn soon() -> u64 {
        CLOCK.load(SeqCst)
    }
    pub fn pause(_: u64) -> bool {
        PAUSES.fetch_update(SeqCst, SeqCst, |left| left.checked_sub(1)).is_ok()
    }
    pub fn wait_while(goes_on: impl Fn() -> bool, until: Option<u64>) {
        while goes_on() && !until.is_some_and(past) {
            std::thread::yield_now();
        }
    }
    pub fn file_on(one: &super::registry::Mounted) -> Option<usize> {
        FILES_ON.lock().unwrap().iter().find(|(above, _)| *above == one.number).map(|(_, below)| *below)
    }
    pub fn in_a_thread(work: impl FnOnce() + Send + 'static) -> bool {
        let refused = NO_THREADS.fetch_update(SeqCst, SeqCst, |left| left.checked_sub(1)).is_ok();
        if !refused {
            std::thread::spawn(work);
        }
        !refused
    }
}
