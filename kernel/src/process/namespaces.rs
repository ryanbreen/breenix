//! The namespaces of a process (namespaces(7)): which it is in, making new ones
//! for unshare(2) and clone(2), and their end.
//!
//! Each row of the process table has its own `Namespaces`, which fork, clone,
//! and spawn copy and the row's exit gives up. A process in the initial
//! namespaces holds nothing: the mount table, the names in `procfs::sysctl`,
//! and the IPC tables of the boot. A created namespace is reference counted,
//! and lives while a process, an open namespace file, or a bind mount of one
//! holds it. The user namespace is with the row's credentials, whose IDs and
//! capabilities it gives their meaning (`process::user_ns`), and the PID namespace
//! that the row itself is in never changes (`Process::pid_ns`): here is the one that
//! its children start in.
//!
//! Each created namespace is owned by the user namespace that its maker was in, or
//! by the new one made in the same call, and rights over it are asked for there.
//!
//! The last reference can go anywhere, under PROCESS_MANAGER too, so dropping
//! it does no more than queue the namespace's contents, in room reserved when
//! it was made. A kernel thread, started with the first namespace, unmounts
//! and frees them with no lock held. It ends the detached mounts too, once
//! nobody uses them (`vfs::unmount`).

use super::namespace::{Kind, Link};
use super::credentials::ProcessCredentials;
use super::ns_limits;
use super::pid_ns::{self, PidNs};
use super::privilege::Operation;
use super::process::Process;
use super::user_ns::{self, Over, UserNs};
use crate::fs::procfs::sysctl::{Names, INITIAL_NAMES};
use crate::fs::vfs::{mount, mount_table::MountPin, unmount};
use crate::ipc::namespace::{Ipc, Tables};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::syscall::errno::{EINVAL, ENOENT, ENOMEM, ENOSPC, EPERM, ESRCH};
use crate::task::{kthread::kthread_run, park, waitqueue::WaitQueue};
use alloc::boxed::Box;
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

/// Whether `ENDED` holds something, or a detached mount has lost its last user, that the
/// reaper has not seen.
static WAITING: AtomicBool = AtomicBool::new(false);

static REAPER: WaitQueue = WaitQueue::new();
static REAPER_RUNS: AtomicBool = AtomicBool::new(false);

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
        mount_idle();
    }
}

/// Have the reaper look, from under any lock.
pub fn mount_idle() {
    WAITING.store(true, Ordering::Release);
    crate::task::process_task::release_deferred();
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
        REAPER.notify_all();
    }
}

fn reap() {
    // SAFETY: a kernel thread starts with interrupts masked, and holds no lock
    // here.
    unsafe { crate::arch_enable_interrupts() };
    let mut refused = 0;
    loop {
        // Cleared first: what is queued after the last take is seen below.
        WAITING.store(false, Ordering::Release);
        loop {
            let next = ENDED.lock().queue.pop_front();
            match next {
                Some(Remains::Mounts(space)) => mount::detach_space(space),
                Some(Remains::Ipc(tables)) => drop(tables),
                None => break,
            }
        }
        // A filesystem whose disk takes no writes now is asked again, later each time:
        // after a second, and after a minute in the end.
        refused = if unmount::end_idle() { refused + 1 } else { 0 };
        let again = (refused != 0).then(|| {
            let (seconds, nanos) = crate::time::get_monotonic_time_ns();
            (seconds + (1u64 << (refused - 1).min(6)).min(60)).saturating_mul(1_000_000_000).saturating_add(nanos)
        });
        let idle = || !WAITING.load(Ordering::Acquire);
        if let Ok(park::WaitEnd::NoMemory) = park::wait(&REAPER, idle, again, park::WaitMode::Uninterruptible) {
            park::retry_pause();
        }
    }
}

pub fn start_reaper() -> Result<(), u64> {
    if REAPER_RUNS.load(Ordering::Acquire) {
        return Ok(());
    }
    // Two first callers can each start one, and then two share the work.
    kthread_run(reap, "namespaces").map_err(|_| ENOMEM as u64)?;
    REAPER_RUNS.store(true, Ordering::Release);
    Ok(())
}

/// A namespace's place in the counts of `ns_limits`.
type Charge = Box<dyn Send + Sync>;

/// A created mount namespace, by its number in the mount table.
pub struct MountNamespace {
    space: usize,
    inode: u64,
    owner: UserNs,
    room: Room,
    _charge: Charge,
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
    owner: UserNs,
    _charge: Charge,
}

/// A created IPC namespace.
pub struct IpcNamespace {
    tables: Arc<Tables>,
    inode: u64,
    owner: UserNs,
    room: Room,
    _charge: Charge,
}

impl Drop for IpcNamespace {
    fn drop(&mut self) {
        self.room.fill(Remains::Ipc(self.tables.clone()));
    }
}

/// One namespace, held.
#[derive(Clone)]
pub enum Namespace {
    /// The initial one of a kind other than user and PID.
    Initial(Kind),
    User(UserNs),
    Pid(PidNs),
    Mnt(Arc<MountNamespace>),
    Uts(Arc<UtsNamespace>),
    Ipc(Arc<IpcNamespace>),
}

impl Namespace {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Initial(kind) => *kind,
            Self::User(_) => Kind::User,
            Self::Pid(_) => Kind::Pid,
            Self::Mnt(_) => Kind::Mnt,
            Self::Uts(_) => Kind::Uts,
            Self::Ipc(_) => Kind::Ipc,
        }
    }

    /// The inode number that names it (namespaces(7)).
    pub fn inode(&self) -> u64 {
        match self {
            Self::Initial(kind) => kind.inode(),
            Self::User(namespace) => namespace.inode(),
            Self::Pid(namespace) => namespace.inode(),
            Self::Mnt(namespace) => namespace.inode,
            Self::Uts(namespace) => namespace.inode,
            Self::Ipc(namespace) => namespace.inode,
        }
    }

    /// The user namespace that owns it (user_namespaces(7), "Interaction of user
    /// namespaces and other types of namespaces"): for a user namespace its parent.
    /// None for the first user namespace.
    pub fn owner(&self) -> Option<UserNs> {
        Some(match self {
            Self::Initial(_) => UserNs::FIRST,
            Self::User(namespace) => return namespace.parent().cloned(),
            Self::Pid(namespace) => namespace.owner(),
            Self::Mnt(namespace) => namespace.owner.clone(),
            Self::Uts(namespace) => namespace.owner.clone(),
            Self::Ipc(namespace) => namespace.owner.clone(),
        })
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
    /// The PID namespace that the row's children start in.
    pub children: PidNs,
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

    /// The user namespace that owns the mount namespace.
    pub fn space_owner(&self) -> UserNs {
        self.mnt.as_ref().map_or(UserNs::FIRST, |namespace| namespace.owner.clone())
    }

    /// The user namespace that owns the UTS namespace.
    fn names_owner(&self) -> UserNs {
        self.uts.as_ref().map_or(UserNs::FIRST, |namespace| namespace.owner.clone())
    }

    /// The user namespace that owns the IPC namespace.
    pub fn ipc_owner(&self) -> UserNs {
        self.ipc.as_ref().map_or(UserNs::FIRST, |namespace| namespace.owner.clone())
    }

    /// The row's namespace of `kind`, which is one of those kept here: ENOENT for a
    /// row that has given it up, as for the link of an ended process.
    fn get(&self, kind: Kind) -> Result<Namespace, u64> {
        let created = match kind {
            _ if self.released => return Err(ENOENT as u64),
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
            // The user namespace is the credentials' (`Process::join`).
            Namespace::Initial(_) | Namespace::User(_) => {}
            Namespace::Pid(to) => self.children = to.clone(),
            Namespace::Mnt(to) => (self.space, self.mnt) = (to.space, Some(to.clone())),
            Namespace::Uts(to) => self.uts = Some(to.clone()),
            Namespace::Ipc(to) => self.ipc = Some(to.clone()),
        }
    }

    /// Give the namespaces up, for an exiting row. They are returned so the
    /// caller can drop them after the process manager.
    pub fn release(&mut self) -> Self {
        let children = self.children.clone();
        let held = core::mem::replace(self, Self { space: self.space, children, released: true, ..Self::default() });
        held
    }
}

impl Process {
    /// The namespace that the link of `/proc/<pid>/ns` names: ENOENT for a process
    /// that has given it up, and for the PID namespace of children that has no first
    /// process yet (pid_namespaces(7)).
    pub fn namespace(&self, link: Link) -> Result<Namespace, u64> {
        match link {
            _ if self.namespaces.released => Err(ENOENT as u64),
            Link::User => Ok(Namespace::User(self.cred.user_ns.clone())),
            Link::Pid => Ok(Namespace::Pid(self.pid_ns.clone())),
            Link::PidForChildren => {
                self.namespaces.children.init().ok_or(ENOENT as u64)?;
                Ok(Namespace::Pid(self.namespaces.children.clone()))
            }
            link => self.namespaces.get(link.kind()),
        }
    }

    /// Move to `namespace` (setns(2)): to a user namespace with every capability in
    /// it, and to a PID namespace with the children to come.
    pub fn join(&mut self, namespace: &Namespace) {
        if let Namespace::User(to) = namespace {
            self.cred.enter(to.clone());
            self.cpu.enter_user_ns();
            // What is sent to it from now on, and by it, is of another user namespace.
            self.publish_identity();
        }
        self.namespaces.join(namespace);
    }

    /// Move to the namespaces in `fresh`, and the directories, which no other row
    /// shares, to the copies of their mounts.
    pub fn enter(&mut self, fresh: &Fresh) {
        for namespace in [&fresh.user, &fresh.pid, &fresh.mnt, &fresh.uts, &fresh.ipc].into_iter().flatten() {
            self.join(namespace);
        }
        self.cwd.remap(&fresh.copies);
    }
}

/// Namespaces made for a process that is about to enter them.
pub struct Fresh {
    user: Option<Namespace>,
    pid: Option<Namespace>,
    mnt: Option<Namespace>,
    /// Each mount of the namespace that was copied, with its copy.
    copies: Vec<(usize, MountPin)>,
    uts: Option<Namespace>,
    ipc: Option<Namespace>,
}

impl Fresh {
    /// The PID namespace among them.
    pub fn pids(&self) -> Option<&PidNs> {
        match &self.pid {
            Some(Namespace::Pid(pids)) => Some(pids),
            _ => None,
        }
    }

    /// A new namespace of each kind in `kinds`, a mask of CLONE_NEW* flags,
    /// copied from the caller's: its mounts and its names, and no IPC object.
    /// Called with no lock held. EPERM without the privilege, which a new user
    /// namespace in the same call gives: it is made first, and owns the others.
    pub fn create(kinds: u32) -> Result<Self, u64> {
        let mut fresh = Self { user: None, pid: None, mnt: None, copies: Vec::new(), uts: None, ipc: None };
        if kinds == 0 {
            return Ok(fresh);
        }
        let inode = || NEXT_INODE.fetch_add(1, Ordering::Relaxed);
        let oom = |_| ENOMEM as u64;
        let errno = |errno: i32| errno as u64;
        let asked = |kind: Kind| kinds & kind.flag() != 0;
        // The caller's own, held for as long as they are copied.
        let own = current(Clone::clone)?;
        let cred = super::privilege::current_identity()?;
        let owner = if asked(Kind::User) {
            let user = Self::user(&cred, inode())?;
            fresh.user = Some(Namespace::User(user.clone()));
            user
        } else {
            if !cred.has(Operation::NewNamespace.capability(), Over::Own) {
                return Err(Operation::NewNamespace.errno());
            }
            cred.user_ns.clone()
        };
        let charge = |kind: Kind| ns_limits::charge(&owner, cred.euid, kind.slot());
        if asked(Kind::Pid) {
            let parent = &own.children;
            // Its owner is within the owner of the one it is in, and the caller has not
            // asked for another before (unshare(2)).
            if !owner.is_within(&parent.owner()) || *parent != crate::task::thread::current_pid_ns() {
                return Err(EINVAL as u64);
            }
            if parent.level() >= pid_ns::MAX_LEVEL {
                return Err(ENOSPC as u64);
            }
            let charge = charge(Kind::Pid)?;
            fresh.pid = Some(Namespace::Pid(PidNs::new(parent, owner.clone(), inode(), Some(charge)).map_err(errno)?));
        }
        if asked(Kind::Mnt) || asked(Kind::Ipc) {
            start_reaper()?;
        }
        if kinds & Kind::Mnt.flag() != 0 {
            let (room, charge) = (Room::reserve()?, charge(Kind::Mnt)?);
            // "Less privileged" than the one it is a copy of (mount_namespaces(7)).
            let less = owner != own.space_owner();
            let (space, copies) = mount::copy_space(own.space, less)?;
            let namespace = MountNamespace { space, inode: inode(), owner: owner.clone(), room, _charge: charge };
            let namespace = Arc::try_new(namespace).map_err(oom)?;
            (fresh.mnt, fresh.copies) = (Some(Namespace::Mnt(namespace)), copies);
        }
        if kinds & Kind::Uts.flag() != 0 {
            let names = own.uts.as_ref().map_or(&INITIAL_NAMES, |namespace| &namespace.names).copy();
            let charge = charge(Kind::Uts)?;
            let namespace = UtsNamespace { names, inode: inode(), owner: owner.clone(), _charge: charge };
            let namespace = Arc::try_new(namespace).map_err(oom)?;
            fresh.uts = Some(Namespace::Uts(namespace));
        }
        if kinds & Kind::Ipc.flag() != 0 {
            let (room, charge) = (Room::reserve()?, charge(Kind::Ipc)?);
            let tables = Arc::try_new(Tables::new()).map_err(oom)?;
            let namespace = IpcNamespace { tables, inode: inode(), owner: owner.clone(), room, _charge: charge };
            let namespace = Arc::try_new(namespace).map_err(oom)?;
            fresh.ipc = Some(Namespace::Ipc(namespace));
        }
        CREATED.store(true, Ordering::Release);
        Ok(fresh)
    }

    /// A new user namespace for a caller with `cred` (user_namespaces(7)): EPERM for one
    /// whose own effective IDs have no mapping there, or in a chroot, and ENOSPC
    /// past 32 levels.
    fn user(cred: &ProcessCredentials, inode: u64) -> Result<UserNs, u64> {
        let parent = &cred.user_ns;
        if parent.level() >= user_ns::MAX_LEVEL {
            return Err(ENOSPC as u64);
        }
        let charge = ns_limits::charge(parent, cred.euid, Kind::User.slot())?;
        if !parent.has_user(cred.euid) || !parent.has_group(cred.egid) || !crate::fs::namei::at_namespace_root()? {
            return Err(EPERM as u64);
        }
        let set_file_capabilities = cred.has(super::capability::SETFCAP, Over::Own);
        let processes = super::limits::callers_processes();
        UserNs::new(parent, (cred.euid, cred.egid), set_file_capabilities, processes, inode, Some(charge))
            .map_err(|errno| errno as u64)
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

/// The PID namespace that the calling row's children start in.
pub fn children() -> Result<PidNs, u64> {
    current(|own| own.children.clone())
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

/// The user namespace of the caller, by which its calls' IDs are read. It is the first
/// one at once for a process that was never in another.
pub fn user_ns() -> UserNs {
    if !crate::syscall::leaf::in_user_ns() {
        return UserNs::FIRST;
    }
    let Some(tid) = crate::task::scheduler::current_thread_id() else { return UserNs::FIRST };
    let guard = super::manager();
    let own = guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid));
    own.map_or(UserNs::FIRST, |(_, process)| process.cred.user_ns.clone())
}

/// `require` for an operation on the names of the caller's UTS namespace.
pub fn require_names(operation: Operation) -> Result<(), u64> {
    super::privilege::require_over(operation, &current(Namespaces::names_owner)?)
}

/// The user namespace that owns the caller's mount namespace, over which mount(2) and its
/// relatives ask for CAP_SYS_ADMIN.
pub fn space_owner() -> UserNs {
    current(Namespaces::space_owner).unwrap_or(UserNs::FIRST)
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
