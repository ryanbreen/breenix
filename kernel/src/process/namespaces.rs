//! The mount, UTS, and IPC namespaces of a process (namespaces(7)): which it
//! is in, making new ones for unshare(2) and clone(2), and their end.
//!
//! Each row of the process table has its own `Namespaces`, which fork, clone,
//! and spawn copy and the row's exit gives up. A process in the initial
//! namespaces holds nothing: the mount table, the names in `procfs::sysctl`,
//! and the IPC tables of the boot. A created namespace is reference counted,
//! and lives while a process, an open namespace file, or a bind mount of one
//! holds it.
//!
//! The last reference can go anywhere, under PROCESS_MANAGER too, so dropping
//! it does no more than queue the namespace's contents, in room reserved when
//! it was made. A kernel thread, started with the first namespace, unmounts
//! and frees them with no lock held.

use super::namespace::Kind;
use super::privilege::{require, Operation};
use crate::fs::namei::SharedWorkingDir;
use crate::fs::procfs::sysctl::{Names, INITIAL_NAMES};
use crate::fs::vfs::{mount, mount_ops};
use crate::ipc::namespace::{Ipc, Tables};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::syscall::errno::{ENOENT, ENOMEM, ESRCH};
use crate::task::kthread::{kthread_park_if, kthread_run, kthread_unpark, KthreadHandle};
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The first inode number after those Linux gives its initial namespaces.
static NEXT_INODE: AtomicU64 = AtomicU64::new(4026532000);

/// Whether a namespace was ever created. Until then each process is in the
/// initial ones, and nothing looks a process up to learn that.
static CREATED: AtomicBool = AtomicBool::new(false);

/// What an ended namespace leaves to be cleared away.
enum Remains {
    Mounts(usize),
    Ipc(Arc<Tables>),
}

struct Ended {
    queue: VecDeque<Remains>,
    /// Namespaces that will each queue their contents once. The queue has
    /// room for all of them.
    live: usize,
}

/// A leaf lock: nothing else is taken while it is held.
static ENDED: IrqSafeMutex<Ended> = IrqSafeMutex::new(Ended { queue: VecDeque::new(), live: 0 });

/// Whether `ENDED` holds something the reaper has not been told of.
static WAITING: AtomicBool = AtomicBool::new(false);

static REAPER: IrqSafeMutex<Option<KthreadHandle>> = IrqSafeMutex::new(None);

/// A place in `ENDED` for one namespace.
struct Room;

impl Room {
    fn reserve() -> Result<Self, u64> {
        let mut ended = ENDED.lock();
        let live = ended.live + 1;
        ended.queue.try_reserve(live).map_err(|_| ENOMEM as u64)?;
        ended.live = live;
        Ok(Self)
    }

    fn fill(&self, remains: Remains) {
        crate::memory::kmem::push_back_reserved(&mut ENDED.lock().queue, remains);
        WAITING.store(true, Ordering::Release);
        crate::task::process_task::release_deferred();
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        ENDED.lock().live -= 1;
    }
}

/// Have the reaper clear away the namespaces that have ended. Called with no
/// lock held where a last reference may just have gone; the idle drain calls
/// it for the rest.
pub fn kick() {
    if WAITING.load(Ordering::Acquire) {
        let reaper = REAPER.lock().clone();
        if let Some(reaper) = reaper {
            kthread_unpark(&reaper);
        }
    }
}

fn reap() {
    // SAFETY: a kernel thread starts with interrupts masked, and holds no lock
    // here.
    unsafe { crate::arch_enable_interrupts() };
    loop {
        // Cleared first: what is queued after the last take is seen below.
        WAITING.store(false, Ordering::Release);
        loop {
            let next = ENDED.lock().queue.pop_front();
            match next {
                Some(Remains::Mounts(space)) => mount_ops::teardown(space),
                Some(Remains::Ipc(tables)) => drop(tables),
                None => break,
            }
        }
        kthread_park_if(|| !WAITING.load(Ordering::Acquire));
    }
}

fn start_reaper() -> Result<(), u64> {
    if REAPER.lock().is_some() {
        return Ok(());
    }
    // Two first callers can each start one. The second goes on as a spare,
    // which nothing wakes.
    let started = kthread_run(reap, "namespaces").map_err(|_| ENOMEM as u64)?;
    REAPER.lock().get_or_insert(started);
    Ok(())
}

/// A created mount namespace, by its number in the mount table.
pub struct MountNamespace {
    space: usize,
    inode: u64,
    room: Room,
}

impl Drop for MountNamespace {
    fn drop(&mut self) {
        self.room.fill(Remains::Mounts(self.space));
    }
}

/// A created UTS namespace.
pub struct UtsNamespace {
    names: Names,
    inode: u64,
}

/// A created IPC namespace.
pub struct IpcNamespace {
    tables: Arc<Tables>,
    inode: u64,
    room: Room,
}

impl Drop for IpcNamespace {
    fn drop(&mut self) {
        self.room.fill(Remains::Ipc(self.tables.clone()));
    }
}

/// One namespace, held.
#[derive(Clone)]
pub enum Namespace {
    Initial(Kind),
    Mnt(Arc<MountNamespace>),
    Uts(Arc<UtsNamespace>),
    Ipc(Arc<IpcNamespace>),
}

impl Namespace {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Initial(kind) => *kind,
            Self::Mnt(_) => Kind::Mnt,
            Self::Uts(_) => Kind::Uts,
            Self::Ipc(_) => Kind::Ipc,
        }
    }

    /// The inode number that names it (namespaces(7)).
    pub fn inode(&self) -> u64 {
        match self {
            Self::Initial(kind) => kind.inode(),
            Self::Mnt(namespace) => namespace.inode,
            Self::Uts(namespace) => namespace.inode,
            Self::Ipc(namespace) => namespace.inode,
        }
    }

    /// A mount namespace's number in the mount table.
    pub fn space(&self) -> Option<usize> {
        match self {
            Self::Initial(Kind::Mnt) => Some(mount::INITIAL),
            Self::Mnt(namespace) => Some(namespace.space),
            _ => None,
        }
    }
}

impl core::fmt::Debug for Namespace {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}:[{}]", self.kind().name(), self.inode())
    }
}

/// The namespaces a row is in, the initial one of a kind being none.
#[derive(Clone, Default)]
pub struct Namespaces {
    space: usize,
    mnt: Option<Arc<MountNamespace>>,
    uts: Option<Arc<UtsNamespace>>,
    ipc: Option<Arc<IpcNamespace>>,
    /// The row is exiting and has given them up.
    released: bool,
}

impl Namespaces {
    /// The mount namespace's number in the mount table. An exiting row keeps
    /// the number, whose mounts can go.
    pub fn space(&self) -> usize {
        self.space
    }

    /// The IPC objects the row's calls name.
    pub fn ipc(&self) -> Ipc {
        Ipc::of(self.ipc.as_ref().map(|namespace| namespace.tables.clone()))
    }

    /// The row's namespace of `kind`: ENOENT for a row that has given it up,
    /// as for the link of an ended process.
    pub fn get(&self, kind: Kind) -> Result<Namespace, u64> {
        let created = match kind {
            Kind::Mnt | Kind::Uts | Kind::Ipc if self.released => return Err(ENOENT as u64),
            Kind::Mnt => self.mnt.clone().map(Namespace::Mnt),
            Kind::Uts => self.uts.clone().map(Namespace::Uts),
            Kind::Ipc => self.ipc.clone().map(Namespace::Ipc),
            _ => None,
        };
        Ok(created.unwrap_or(Namespace::Initial(kind)))
    }

    /// Move the row to `namespace` (setns(2)).
    pub fn join(&mut self, namespace: &Namespace) {
        match namespace {
            Namespace::Initial(Kind::Mnt) => (self.space, self.mnt) = (mount::INITIAL, None),
            Namespace::Initial(Kind::Uts) => self.uts = None,
            Namespace::Initial(Kind::Ipc) => self.ipc = None,
            Namespace::Initial(_) => {}
            Namespace::Mnt(to) => (self.space, self.mnt) = (to.space, Some(to.clone())),
            Namespace::Uts(to) => self.uts = Some(to.clone()),
            Namespace::Ipc(to) => self.ipc = Some(to.clone()),
        }
    }

    /// Move the row to the namespaces in `fresh`, and its directories, `cwd`,
    /// which no other row shares, to the copies of their mounts.
    pub fn enter(&mut self, fresh: &Fresh, cwd: &SharedWorkingDir) {
        for namespace in [&fresh.mnt, &fresh.uts, &fresh.ipc].into_iter().flatten() {
            self.join(namespace);
        }
        cwd.remap(&fresh.copies);
    }

    /// Give the namespaces up, for an exiting row. They are returned so the
    /// caller can drop them after the process manager.
    pub fn release(&mut self) -> Self {
        let held = core::mem::replace(self, Self { space: self.space, released: true, ..Self::default() });
        held
    }
}

/// Namespaces made for a process that is about to enter them.
pub struct Fresh {
    mnt: Option<Namespace>,
    /// Each mount of the namespace that was copied, with its copy.
    copies: Vec<(usize, usize)>,
    uts: Option<Namespace>,
    ipc: Option<Namespace>,
}

impl Fresh {
    /// A new namespace of each kind in `kinds`, a mask of CLONE_NEW* flags,
    /// copied from the caller's: its mounts and its names, and no IPC object.
    /// Called with no lock held. EPERM without privilege.
    pub fn create(kinds: u32) -> Result<Self, u64> {
        let mut fresh = Self { mnt: None, copies: Vec::new(), uts: None, ipc: None };
        if kinds == 0 {
            return Ok(fresh);
        }
        require(Operation::NewNamespace)?;
        start_reaper()?;
        let inode = || NEXT_INODE.fetch_add(1, Ordering::Relaxed);
        let oom = |_| ENOMEM as u64;
        // The caller's own, held for as long as they are copied.
        let own = current(Clone::clone)?;
        if kinds & Kind::Mnt.flag() != 0 {
            let room = Room::reserve()?;
            let (space, copies) = mount::copy_space(own.space)?;
            let namespace = Arc::try_new(MountNamespace { space, inode: inode(), room }).map_err(oom)?;
            (fresh.mnt, fresh.copies) = (Some(Namespace::Mnt(namespace)), copies);
        }
        if kinds & Kind::Uts.flag() != 0 {
            let names = own.uts.as_ref().map_or(&INITIAL_NAMES, |namespace| &namespace.names).copy();
            let namespace = Arc::try_new(UtsNamespace { names, inode: inode() }).map_err(oom)?;
            fresh.uts = Some(Namespace::Uts(namespace));
        }
        if kinds & Kind::Ipc.flag() != 0 {
            let room = Room::reserve()?;
            let tables = Arc::try_new(Tables::new()).map_err(oom)?;
            let namespace = Arc::try_new(IpcNamespace { tables, inode: inode(), room }).map_err(oom)?;
            fresh.ipc = Some(Namespace::Ipc(namespace));
        }
        CREATED.store(true, Ordering::Release);
        Ok(fresh)
    }

    /// What clone(2)'s `flags` ask for, or none.
    pub fn for_clone(flags: u64) -> Result<Option<Arc<Self>>, u64> {
        let kinds = crate::syscall::namespace_rules::clone(flags).map_err(|errno| errno as u64)?;
        if kinds == 0 {
            return Ok(None);
        }
        Arc::try_new(Self::create(kinds)?).map(Some).map_err(|_| ENOMEM as u64)
    }
}

/// Whether a namespace was ever created. While none was, each process is in
/// the initial ones.
pub fn any_created() -> bool {
    CREATED.load(Ordering::Acquire)
}

/// `read` of the calling row's namespaces; the initial ones for a kernel
/// thread, or boot code before its thread is registered.
fn current<T>(read: impl FnOnce(&Namespaces) -> T) -> Result<T, u64> {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return Ok(read(&Namespaces::default()));
    };
    {
        let guard = super::manager();
        if let Some((_, process)) = guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid)) {
            return Ok(read(&process.namespaces));
        }
    }
    if crate::task::scheduler::thread_is_user(tid) {
        Err(ESRCH as u64)
    } else {
        Ok(read(&Namespaces::default()))
    }
}

/// What tells the UTS and IPC namespaces a generated text can depend on from
/// others: their inode numbers, of which none is given twice. `Credentials`
/// has the mount namespace.
pub fn view() -> Result<[u64; 2], u64> {
    if !any_created() {
        return Ok([Kind::Uts.inode(), Kind::Ipc.inode()]);
    }
    current(|own| {
        [
            own.uts.as_ref().map_or(Kind::Uts.inode(), |namespace| namespace.inode),
            own.ipc.as_ref().map_or(Kind::Ipc.inode(), |namespace| namespace.inode),
        ]
    })
}

/// The IPC objects the caller's calls name.
pub fn current_ipc() -> Ipc {
    if !any_created() {
        return Ipc::INITIAL;
    }
    current(Namespaces::ipc).unwrap_or(Ipc::INITIAL)
}

/// `f` of the host and domain names of the caller's UTS namespace.
pub fn with_names<T>(f: impl FnOnce(&Names) -> T) -> T {
    let own = if any_created() { current(|own| own.uts.clone()).ok().flatten() } else { None };
    f(own.as_ref().map_or(&INITIAL_NAMES, |namespace| &namespace.names))
}
