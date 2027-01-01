//! User filesystem mounts and the record-oriented daemon channel.
//!
//! The mount owns request state independently of the endpoint. Descriptor close
//! publishes death even when an in-flight read retains the endpoint. The close
//! hook links an owned wake record; reclaim delivers it outside PROCESS_MANAGER.

mod args;
pub mod file;
mod io_split;
pub(crate) mod mounts_line;
mod node_gates;
pub mod path;
pub mod table;

use crate::fs::attrs::MountFlags;
use crate::fs::vfs::{disk_mount, mount_ops, mount_request, mount_table::copy_bytes};
use crate::ipc::object::{Deliver, IpcFile};
use crate::ipc::wait::{wait_on, IpcDeadline, WaitEnd};
use crate::process::privilege::{require, Operation};
use crate::syscall::{errno::*, synced::OnSignal, userptr, SyscallResult};
use crate::task::waitqueue::WaitQueue;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};
use spin::Mutex;
use table::{Error, RequestTable};

type Answer = Result<Vec<u8>, u64>;
struct Pending {
    answer: Mutex<Option<Answer>>,
}

struct State {
    requests: RequestTable<Vec<u8>, Arc<Pending>, Answer>,
    dead: bool,
    detached: bool,
    releases: Option<alloc::boxed::Box<Release>>,
}

struct Release {
    bytes: Vec<u8>,
    pending: Arc<Pending>,
    next: Option<alloc::boxed::Box<Release>>,
}

/// The id is stable for the mount's lifetime, including daemon death.
pub struct Mount {
    pub id: u64,
    state: Mutex<State>,
    readers: Arc<WaitQueue>,
    callers: WaitQueue,
    deferred_next: Mutex<Option<Arc<Mount>>>,
    deferred_queued: AtomicBool,
    mutations: Mutex<node_gates::NodeGates<file::Gate>>,
}

static MOUNTS: Mutex<Vec<Arc<Mount>>> = Mutex::new(Vec::new());
// Enqueueing a wake on this owned list needs no allocation or scheduler access.
static DEFERRED: Mutex<Option<Arc<Mount>>> = Mutex::new(None);

fn now_ns() -> u64 {
    let (sec, ns) = crate::time::get_monotonic_time_ns();
    sec.saturating_mul(1_000_000_000).saturating_add(ns)
}

fn table_errno(error: Error) -> u64 {
    match error {
        Error::Full => EAGAIN as u64,
        Error::Eio => EIO as u64,
        Error::Enotconn => ENOTCONN as u64,
    }
}

fn finish((pending, answer): (Arc<Pending>, Result<Answer, Error>)) {
    *pending.answer.lock() = Some(answer.unwrap_or_else(|e| Err(table_errno(e))));
}

impl State {
    fn expire(&mut self) {
        self.requests.expire(now_ns(), |pending| finish((pending, Err(Error::Eio))));
    }

    /// The daemon is gone. A close can come here under the process manager's
    /// lock, so `Mount::finish_ended` answers the waiting requests later.
    fn disconnect(&mut self) {
        self.dead = true;
        self.requests.end();
    }

    fn ended(&self) -> bool {
        self.dead || self.detached
    }
}

impl Mount {
    fn mutation_gate(&self, node: u64) -> Result<Arc<file::Gate>, u64> {
        self.mutations.lock().get_or_insert(node,
            || Arc::try_new(file::Gate::new(())).map_err(|_| ENOMEM as u64), ENOMEM as u64)
    }
    fn defer(self: &Arc<Self>) {
        let mut head = DEFERRED.lock();
        if !self.deferred_queued.swap(true, Ordering::AcqRel) {
            *self.deferred_next.lock() = head.take();
            *head = Some(self.clone());
        }
        drop(head);
        crate::task::process_task::release_deferred();
    }
    fn wake(&self) {
        self.callers.notify_all();
        self.readers.notify_all();
    }

    /// Fail the requests that the daemon's end left, and wake who waits. This
    /// frees memory, so no close hook calls it.
    fn finish_ended(&self) {
        let ended = self.state.lock().requests.take_ended();
        for pending in ended {
            finish((pending, Err(Error::Enotconn)));
        }
        self.wake();
    }
}

pub fn get(id: u64) -> Result<Arc<Mount>, u64> {
    let made_as = |id: u64| MOUNTS.lock().iter().find(|m| m.id == id).cloned();
    // A copy of the mount in another namespace has a number of its own.
    made_as(id)
        .or_else(|| made_as(crate::fs::vfs::mount::bridge(id)?))
        .ok_or(ENOTCONN as u64)
}

/// `get` for an open, which holds the mount by its descriptor or its working directory.
fn serving(id: u64) -> Result<Arc<Mount>, u64> {
    let mount = get(id)?;
    let ended = mount.state.lock().ended();
    if ended { Err(ENOTCONN as u64) } else { Ok(mount) }
}

/// EROFS for a change through read-only mount `id` (mount(2), MS_RDONLY).
pub fn may_write(id: u64) -> Result<(), u64> {
    Ok(crate::fs::vfs::mount::may_write(id as usize)?)
}

/// `wait_on` until the monotonic time `deadline`, for an operation that cannot
/// be made again: a signal that a handler catches does not end it. SIGKILL, or
/// the end of the process, does, with EINTR.
fn wait_held(q: &WaitQueue, deadline: u64, cond: impl Fn() -> bool) -> WaitEnd {
    use crate::task::park::{self, WaitEnd as End, WaitMode};
    match park::wait(q, || !cond(), Some(deadline), WaitMode::Killable) {
        Ok(End::Killed) | Err(_) => WaitEnd::Interrupted(EINTR as u64),
        Ok(End::Timeout) => WaitEnd::TimedOut,
        Ok(End::NoMemory) => {
            // Not queued: let others run before the caller looks again.
            park::retry_pause();
            if now_ns() >= deadline { WaitEnd::TimedOut } else { WaitEnd::Woken }
        }
        Ok(_) => WaitEnd::Woken,
    }
}

/// Submit a framed operation; the table assigns its id, ignoring the input id.
/// A caller that finds the table full waits for room, which counts toward the
/// request's time. `signal` says how long a signal ends the wait.
/// No process, namespace or filesystem guard may be held across this call.
pub(crate) fn call(id: u64, request: ufs_abi::Request<'_>, signal: OnSignal) -> Answer {
    let mount = get(id)?;
    if request.payload.len() > ufs_abi::MAX_DATA {
        return Err(EINVAL as u64);
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(ufs_abi::REQUEST_HEADER + request.payload.len())
        .map_err(|_| ENOMEM as u64)?;
    bytes.resize(ufs_abi::REQUEST_HEADER + request.payload.len(), 0);
    request.encode(&mut bytes).map_err(|_| EINVAL as u64)?;
    let pending = Arc::try_new(Pending {
        answer: Mutex::new(None),
    })
    .map_err(|_| ENOMEM as u64)?;
    let deadline = now_ns().saturating_add(ufs_abi::payload::REQUEST_TIMEOUT_MS * 1_000_000);
    // Whether a signal no longer ends the wait.
    let mut held = !signal.ends(false);
    let wait = |held: bool, cond: &dyn Fn() -> bool| match held {
        true => wait_held(&mount.callers, deadline, cond),
        false => wait_on(&mount.callers, &IpcDeadline::Monotonic(deadline), cond),
    };
    let submitted = loop {
        {
            let mut state = mount.state.lock();
            state.expire();
            if state.ended() {
                break Err(ENOTCONN as u64);
            }
            if state.requests.has_capacity() {
                break state
                    .requests
                    .submit(bytes, pending.clone(), deadline)
                    .map_err(table_errno);
            }
        }
        match wait(held, &|| {
            let state = mount.state.lock();
            !state.ended() && !state.requests.has_capacity()
        }) {
            WaitEnd::Woken => {}
            WaitEnd::TimedOut => break Err(EIO as u64),
            WaitEnd::Interrupted(errno) => return Err(errno),
        }
    };
    mount.wake();
    let request_id = submitted?;
    loop {
        if let Some(answer) = pending.answer.lock().take() {
            return answer;
        }
        match wait(held, &|| pending.answer.lock().is_none()) {
            WaitEnd::Woken => {}
            WaitEnd::TimedOut => {
                mount.state.lock().expire();
                mount.wake();
            }
            WaitEnd::Interrupted(errno) => {
                {
                    let mut state = mount.state.lock();
                    if !held && !signal.ends(state.requests.is_taken(request_id)) {
                        held = true;
                        continue;
                    }
                    state.requests.cancel(request_id);
                }
                mount.wake();
                return pending.answer.lock().take().unwrap_or(Err(errno));
            }
        }
    }
}

/// An unbound open description, bound at most once by mount(2).
pub struct Endpoint {
    binding: Mutex<Option<Arc<Mount>>>,
    readers: Arc<WaitQueue>,
    read_serial: file::Gate,
}

impl core::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("UfsEndpoint")
    }
}

impl Endpoint {
    pub fn open() -> Result<Arc<Self>, u64> {
        let readers = Arc::try_new(WaitQueue::new()).map_err(|_| ENOMEM as u64)?;
        Arc::try_new(Self {
            binding: Mutex::new(None),
            readers,
            read_serial: file::Gate::new(()),
        })
        .map_err(|_| ENOMEM as u64)
    }

    fn disconnect(&self) {
        let Some(mount) = self.binding.lock().clone() else {
            return;
        };
        {
            let mut state = mount.state.lock();
            if state.dead {
                return;
            }
            state.disconnect();
        }
        mount.defer();
    }

    fn read_record(&self, count: usize, nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        if count == 0 {
            return Ok(0);
        }
        loop {
            let mount = self.binding.lock().clone();
            if let Some(mount) = mount {
                // Serialize readers while allowing timeout, close and replies to
                // proceed during a potentially faulting userspace copy.
                let serial = self.read_serial.enter()?;
                let record = (|| {
                    let mut state = mount.state.lock();
                    state.expire();
                    // Daemon reads move preallocated close records into the
                    // request table; the close hook only links these records.
                    while !state.dead && !state.detached && state.requests.has_capacity() {
                        let Some(mut release) = state.releases.take() else { break; };
                        state.releases = release.next.take();
                        let deadline = now_ns().saturating_add(ufs_abi::payload::REQUEST_TIMEOUT_MS * 1_000_000);
                        let _ = state.requests.submit(release.bytes, release.pending, deadline);
                    }
                    if state.detached {
                        return Ok(Some((0, Vec::new())));
                    }
                    if state.dead {
                        return Err(ENOTCONN as u64);
                    }
                    if state.requests.peek_next().is_some_and(|(_, bytes)| count < bytes.len()) {
                        return Err(EMSGSIZE as u64);
                    }
                    // Taken before the first byte is copied: a caller that a
                    // signal ends asks whether the daemon can have it.
                    Ok(state.requests.take_next())
                })();
                mount.callers.notify_all();
                if let Some((id, mut bytes)) = record? {
                    if let Some(place) = bytes.get_mut(..8) {
                        place.copy_from_slice(&id.to_le_bytes());
                    }
                    if let Err(error) = deliver(&bytes) {
                        mount.state.lock().requests.give_back(id, bytes);
                        mount.readers.notify_all();
                        return Err(error);
                    }
                    return Ok(bytes.len() as u64);
                }
                drop(serial);
            }
            if nonblocking {
                return Err(EAGAIN as u64);
            }
            match wait_on(&self.readers, &IpcDeadline::Never, || {
                self.poll_events() & 1 == 0
            }) {
                WaitEnd::Interrupted(errno) => return Err(errno),
                WaitEnd::Woken | WaitEnd::TimedOut => {}
            }
        }
    }
}

impl IpcFile for Endpoint {
    fn takes_offset(&self) -> bool {
        true
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn on_close(&self, _pid: crate::process::ProcessId) {
        self.disconnect();
    }
    fn fill_stat(&self, st: &mut crate::syscall::fs::Stat) {
        let device = crate::fs::devfs::DeviceType::Ufs;
        let rdev = crate::fs::devfs::lookup_by_inode(device.inode()).map_or(0, |node| node.rdev());
        crate::syscall::fs::fill_device_stat(st, device, rdev);
        st.st_blksize = ufs_abi::MAX_MESSAGE as _;
    }
    fn statfs_magic(&self) -> u64 {
        ufs_abi::payload::MAGIC as u64
    }
    fn poll_queue(&self) -> Option<Arc<WaitQueue>> {
        Some(self.readers.clone())
    }
    fn poll_events(&self) -> i16 {
        let binding = self.binding.lock();
        let Some(mount) = binding.as_ref() else {
            return 0;
        };
        let state = mount.state.lock();
        if state.detached || state.dead {
            return 1 | 0x10;
        } // POLLIN | POLLHUP
        4 | if state.requests.peek_next().is_some() || (state.releases.is_some() && state.requests.has_capacity()) {
            1
        } else {
            0
        } // POLLOUT
    }
    fn changes(&self) -> Option<(u64, u64)> {
        // Binding, a request, and the end each change what a read gives.
        let binding = self.binding.lock();
        let Some(mount) = binding.as_ref() else {
            return Some((0, 0));
        };
        let state = mount.state.lock();
        if state.releases.is_some() {
            // A release can be read once a request has ended, which nothing counts.
            return None;
        }
        let ended = u64::from(state.detached) + u64::from(state.dead);
        Some((state.requests.arrivals().wrapping_add(ended).wrapping_add(1), 1))
    }
    fn read(&self, buf: u64, count: usize) -> Result<u64, u64> {
        self.read_with_status(buf, count, false)
    }
    fn read_with_status(&self, buf: u64, count: usize, nonblocking: bool) -> Result<u64, u64> {
        self.read_record(count, nonblocking, &mut |bytes| userptr::write_user_bytes(buf, bytes.as_ptr(), bytes.len()))
    }
    fn read_at(&self, count: usize, _offset: u64, nonblocking: bool, deliver: &mut Deliver) -> Result<u64, u64> {
        self.read_record(count, nonblocking, deliver)
    }
    fn write_buffer_size(&self, requested: usize) -> usize {
        requested.min(ufs_abi::MAX_MESSAGE + 1)
    }
    fn write(&self, bytes: &[u8], _append: bool) -> Result<u64, u64> {
        let reply = ufs_abi::Reply::decode(bytes).map_err(|_| EINVAL as u64)?;
        if !(-4095..=0).contains(&reply.errno) || (reply.errno != 0 && !reply.payload.is_empty()) {
            return Err(EINVAL as u64);
        }
        let mount = self.binding.lock().clone().ok_or(ENOTCONN as u64)?;
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(reply.payload.len())
            .map_err(|_| ENOMEM as u64)?;
        payload.extend_from_slice(reply.payload);
        let answer = if reply.errno == 0 {
            Ok(payload)
        } else {
            Err((-reply.errno) as u64)
        };
        let result = {
            let mut state = mount.state.lock();
            state.expire();
            if state.dead || state.detached {
                Err(ENOTCONN as u64)
            } else {
                if let Some(completion) = state.requests.complete(reply.id, answer) {
                    finish(completion);
                }
                Ok(bytes.len() as u64)
            }
        };
        mount.wake();
        result
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.disconnect();
    }
}

/// Called by the reclaim path after refusing PM/scheduler contexts. The list
/// retains even a detached mount until its final close notifications run.
pub fn wake_deferred() {
    let mut next = DEFERRED.lock().take();
    while let Some(mount) = next {
        next = mount.deferred_next.lock().take();
        mount.deferred_queued.store(false, Ordering::Release);
        mount.finish_ended();
    }
}

fn mount(source: u64, target: u64, fstype: u64, flags: u64, data: u64) -> Result<(), u64> {
    let cred = crate::fs::permissions::Credentials::current(false)?;
    require(Operation::Mount)?;
    let (disk, flags) = mount_request::disk_flags(flags);
    let request = mount_request::parse(flags)?;
    let words = mount_request::disk_words(disk)?;
    if request.operation != mount_request::Operation::New {
        return mount_ops::call(request, &words, source, target, data, &cred);
    }
    let fstype = userptr::copy_path_bytes_from_user(fstype)?;
    let flags = request.flags;
    // What a user namespace's own capability mounts, and what takes the first one's: a
    // filesystem that reads a disk, or a daemon's (user_namespaces(7), "Restrictions").
    match &fstype[..] {
        b"tmpfs" if disk == 0 => return mount_ops::tmpfs(source, target, flags, data, &cred),
        b"proc" if disk == 0 => return mount_ops::procfs(source, target, flags, data, &cred),
        b"tmpfs" | b"proc" => return Err(EINVAL as u64),
        b"breenfs" | b"ufs" => require(Operation::Administer)?,
        kind if disk_mount::kind(kind).is_some() => require(Operation::Administer)?,
        _ => {}
    }
    if let Some(kind) = disk_mount::kind(&fstype) {
        return disk_mount::mount(kind, source, target, flags, &words, data, &cred);
    }
    if &fstype[..] == b"breenfs" {
        return crate::fs::breenfs::mount::mount(source, target, flags, &words, data, &cred);
    }
    if disk != 0 {
        return Err(EINVAL as u64);
    }
    match &fstype[..] {
        b"ufs" => {}
        // mount(2): "filesystemtype not configured in the kernel".
        _ => return Err(ENODEV as u64),
    }
    // Validate the flags before touching the filesystem-specific pointer. A
    // mount can be read-only, and has no other option.
    let read_only = MountFlags { read_only: true, ..MountFlags::default() };
    if flags != read_only && flags != MountFlags::default() {
        return Err(EINVAL as u64);
    }
    let fd = userptr::copy_from_user::<u32>(data as *const u32)?;
    let fd = args::parse(&fstype, &fd.to_ne_bytes())?;
    let entry = crate::syscall::metadata::descriptor_entry(fd)?;
    if !entry.readable() || !entry.writable() {
        return Err(EBADF as u64);
    }
    let crate::ipc::FdKind::Ipc(object) = entry.kind else {
        return Err(EINVAL as u64);
    };
    let endpoint = object
        .as_any()
        .downcast_ref::<Endpoint>()
        .ok_or(EINVAL as u64)?;
    let source = if source == 0 {
        copy_bytes(b"none")?
    } else {
        userptr::copy_path_bytes_from_user(source)?
    };
    let raw = userptr::copy_path_bytes_from_user(target)?;
    // The claim keeps rmdir(2) away until the mount is registered.
    let (point, cover, parent, _covering) = mount_ops::cover(raw, &cred)?;
    let mut binding = endpoint.binding.lock();
    if binding.is_some() {
        return Err(EBUSY as u64);
    }
    let mut mounts = MOUNTS.lock();
    mounts.try_reserve(1).map_err(|_| ENOMEM as u64)?;
    let id = crate::fs::vfs::mount::allocate_id().map_err(|e| e.0 as u64)? as u64;
    let mut table_entry = crate::fs::vfs::mount::MountPoint::new(
        id as usize, point.mount_path()?, "ufs", flags,
        crate::fs::vfs::mount::Backend::User(id), ufs_abi::payload::ROOT,
        Some(cover), Some(parent)).map_err(|e| e.0 as u64)?;
    table_entry.space = cred.space;
    table_entry.source = source;
    table_entry.custody = Some(Arc::try_new(point).map_err(|_| ENOMEM as u64)?);
    let mount = Arc::try_new(Mount {
        id,
        state: Mutex::new(State {
            requests: RequestTable::new(),
            dead: false,
            detached: false,
            releases: None,
        }),
        readers: endpoint.readers.clone(),
        callers: WaitQueue::new(),
        deferred_next: Mutex::new(None),
        deferred_queued: AtomicBool::new(false),
        mutations: Mutex::new(node_gates::NodeGates::new()),
    })
    .map_err(|_| ENOMEM as u64)?;
    crate::fs::vfs::mount::register_user(table_entry).map_err(|e| e.0 as u64)?;
    mounts.push(mount.clone());
    *binding = Some(mount);
    drop(mounts);
    drop(binding);
    endpoint.readers.notify_all();
    Ok(())
}

fn umount(target: u64, flags: u64) -> Result<(), u64> {
    use crate::fs::vfs::unmount::{MNT_DETACH, MNT_FORCE, UMOUNT_NOFOLLOW};
    let cred = crate::fs::permissions::Credentials::current(false)?;
    require(Operation::Mount)?;
    if flags & !(MNT_FORCE | MNT_DETACH | UMOUNT_NOFOLLOW) != 0 {
        return Err(EINVAL as u64);
    }
    let raw = userptr::copy_path_bytes_from_user(target)?;
    let follow = flags & UMOUNT_NOFOLLOW == 0;
    let point = crate::syscall::metadata::resolve_at(crate::syscall::at_path::AT_FDCWD, &raw, follow, &cred)?;
    mount_ops::unmount_at(point, flags, &cred)
}

/// The last mount of the daemon's filesystem `bridge` has gone. The daemon reads that as the
/// end, and what is open there, after MNT_FORCE, fails with ENOTCONN.
pub(crate) fn unmounted(bridge: u64) {
    let mount = {
        let mut mounts = MOUNTS.lock();
        let Some(index) = mounts.iter().position(|m| m.id == bridge) else { return };
        mounts.remove(index)
    };
    {
        let mut state = mount.state.lock();
        state.detached = true;
        state.disconnect();
    }
    mount.finish_ended();
}

pub fn sys_mount(source: u64, target: u64, fstype: u64, flags: u64, data: u64) -> SyscallResult {
    match mount(source, target, fstype, flags, data) {
        Ok(()) => SyscallResult::Ok(0),
        Err(e) => SyscallResult::Err(e),
    }
}

pub fn sys_umount2(target: u64, flags: u64) -> SyscallResult {
    match umount(target, u64::from(flags as u32)) {
        Ok(()) => SyscallResult::Ok(0),
        Err(e) => SyscallResult::Err(e),
    }
}
