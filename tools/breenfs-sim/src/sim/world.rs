//! A mounted BreenFS in the kernel's mount table and the syscalls bbench
//! makes, mirroring the kernel's syscall layer (kernel/src/syscall/fs.rs,
//! handlers.rs, regular_read.rs) over the real namei, path cache and VFS
//! adapter. Each syscall is timed natively as foreground work, with the
//! modeled entry and exit; the commit worker's passes run between syscalls.
use super::{costs, disk::SimDisk, engine};
use crate::block::cache::{bound_for_memory, BufferCache, Wait};
use crate::breenfs::vfs::{measurement, BreenFs};
use crate::fs::attrs::{InodeAttrs, MountFlags};
use crate::fs::errno::Errno;
use crate::fs::native_namei as namei;
use crate::fs::vfs::{self, file::OpenFile, mount, FileSystem, NewNode, NodeKind, WriteAt, WriteReq};
use crate::permissions::Credentials;
use std::collections::HashMap;
use std::sync::Arc;

pub struct YieldWait;
impl Wait for YieldWait {
    fn generation(&self) -> u64 {
        0
    }
    fn wait(&self, _: u64) {
        park();
    }
    fn wake_all(&self) {}
}

std::thread_local! {
    static PARK: std::cell::RefCell<Option<Box<dyn FnMut()>>> = const { std::cell::RefCell::new(None) };
    static PARKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// While set, a foreground that parks runs `hook` (crash mode: one pass of
/// the mount's commit worker, which the kernel's worker thread would run
/// while the caller sleeps). Unset, a park yields.
pub fn on_park(hook: Option<Box<dyn FnMut()>>) {
    PARK.with(|slot| *slot.borrow_mut() = hook);
    PARKS.with(|n| n.set(0));
}

/// Parks since the last `reset_parks`; a wait past 100000 parks is a livelock.
pub fn reset_parks() {
    PARKS.with(|n| n.set(0));
}

pub fn park() {
    // Overlapped: the other thread's turn (engine::contend).
    if engine::contend() {
        return;
    }
    let parks = PARKS.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    assert!(parks < 100_000, "livelock: 100000 parks in one operation");
    // A park inside the hook's own pass yields instead of recursing.
    match PARK.with(|slot| slot.borrow_mut().take()) {
        Some(mut hook) => {
            hook();
            PARK.with(|slot| {
                let mut slot = slot.borrow_mut();
                if slot.is_none() {
                    *slot = Some(hook);
                }
            });
        }
        None => std::thread::yield_now(),
    }
}
pub type Fs = BreenFs<YieldWait>;

pub const O_WRONLY: u32 = 1;
pub const O_RDONLY: u32 = 0;
pub const O_CREAT: u32 = 0o100;
pub const O_EXCL: u32 = 0o200;
pub const O_TRUNC: u32 = 0o1000;
pub const O_APPEND: u32 = 0o2000;
pub const O_DIRECTORY: u32 = 0o200000;
pub const O_NOFOLLOW: u32 = 0o400000;
pub const O_CLOEXEC: u32 = 0o2000000;

const EEXIST: u64 = 17;
const ENOENT: u64 = 2;
const EISDIR: u64 = 21;
const ENOTDIR: u64 = 20;
const EINVAL: u64 = 22;
const EBADF: u64 = 9;
const ELOOP: u64 = 40;
const EAGAIN: u64 = 11;

/// The workload's buffer as a direct read's target: host memory the
/// simulated caller has already touched, so the kernel's direct copy reaches
/// each of its pages (the kernel's `UserPages`).
struct UserBuffer<'a>(&'a mut [u8]);

impl vfs::ReadTarget for UserBuffer<'_> {
    fn wanted(&self) -> usize {
        self.0.len()
    }
    unsafe fn put(&mut self, at: usize, src: *const u8, count: usize) {
        // SAFETY: the method's contract.
        unsafe { self.0.put(at, src, count) }
    }
    fn zero(&mut self, at: usize, count: usize) {
        self.0.zero(at, count)
    }
}

fn errno(error: Errno) -> u64 {
    error.0 as u64
}

/// names::entry_dir, which the kernel compiles outside host builds.
fn entry_dir(
    resolved: &namei::Resolved<Vec<u8>>,
) -> Result<(Arc<dyn FileSystem>, Arc<vfs::VNode>, vfs::NodeAttrs), u64> {
    let parent = resolved.entry_dir().ok_or(ENOENT)?.clone();
    let fs = parent.filesystem.clone();
    let attrs = fs.getattr(parent.ino).map_err(errno)?;
    Ok((fs, parent, attrs))
}

/// The process's memory as the kernel's pathname copy reads it.
struct HostUser;
impl crate::syscall::user_path::UserSource for HostUser {
    fn valid(&self, _addr: u64, _len: usize) -> bool {
        true
    }
    unsafe fn read(&mut self, dst: *mut u8, addr: u64, len: usize) -> Result<(), u64> {
        // SAFETY: `addr` is the address of a live buffer `copy_in` owns,
        // with at least `len` readable bytes (it is longer than one run).
        unsafe { core::ptr::copy_nonoverlapping(addr as *const u8, dst, len) };
        Ok(())
    }
}

/// A pathname argument: the caller's C string, as std builds it on its
/// stack (a copy and a check for an interior NUL), then the kernel's copy
/// in (syscall/user_path.rs, the real code).
fn path_argument(path: &[u8]) -> Result<[u8; 512], u64> {
    let mut c = [0u8; 512];
    if path.len() >= 384 || path.contains(&0) {
        return Err(EINVAL);
    }
    c[..path.len()].copy_from_slice(path);
    Ok(c)
}

fn copy_in(path: &[u8]) -> Result<Vec<u8>, u64> {
    let c = path_argument(path)?;
    // The kernel's copy runs untimed and is charged at the guest's cost, with
    // the credential snapshot each path syscall takes (costs.rs).
    let copied = engine::untimed(|| crate::syscall::user_path::copy_path(&mut HostUser, c.as_ptr() as u64, 4096));
    engine::charge(costs::PATH_COPY_IN_NS + costs::CREDS_SNAPSHOT_NS);
    copied
}

fn copy_in_inline<'a>(
    path: &[u8],
    inline: &'a mut [u8; crate::syscall::user_path::RUN],
) -> Result<std::borrow::Cow<'a, [u8]>, u64> {
    let c = path_argument(path)?;
    let copied = engine::untimed(|| {
        crate::syscall::user_path::copy_path_inline(&mut HostUser, c.as_ptr() as u64, 4096, inline)
    });
    engine::charge(costs::PATH_COPY_IN_NS + costs::CREDS_SNAPSHOT_NS);
    copied
}

/// newfstatat's copy of the stat structure out to the caller.
fn copy_out_stat(attrs: &vfs::NodeAttrs) -> u64 {
    let mut stat = [0u64; 16];
    stat[1] = attrs.ino;
    stat[2] = attrs.nlink;
    stat[3] = u64::from(attrs.attrs.mode);
    stat[6] = attrs.size;
    stat[8] = attrs.blocks;
    let user = std::hint::black_box(stat);
    user[6]
}

struct Fd {
    open: OpenFile,
    pos: u64,
    append: bool,
}

pub struct World {
    pub fs: Arc<Fs>,
    pub mount_id: usize,
    fds: HashMap<i32, Fd>,
    cred: Credentials,
    pub syscalls: u64,
    _others: Vec<(Arc<Fs>, Arc<SimDisk>)>,
    kbuf: Vec<u8>,
    sequential_profile: bool,
    overlap: Option<OverlapWorker>,
    pub vfs_pieces: Option<VfsPieces>,
}

#[derive(Clone, Debug, Default)]
pub struct VfsPieces {
    pub open_namei_ns: u64,
    pub cached_stat_ns: u64,
    pub cached_stats: u64,
}

/// Whether rows run the commit worker on its own host thread, overlapping
/// the foreground (engine::overlap). `BREENFS_SIM_OVERLAP=0` runs its passes
/// between syscalls instead, as the simulator did before.
pub fn overlap_mode() -> bool {
    std::env::var("BREENFS_SIM_OVERLAP").map_or(true, |value| value != "0")
}

/// The overlapped commit worker's host thread. Dropping it lets a pass in
/// flight finish, then stops the thread.
struct OverlapWorker {
    thread: Option<std::thread::JoinHandle<()>>,
}

impl OverlapWorker {
    fn start(fs: Arc<Fs>) -> Self {
        use engine::overlap::{self, Job};
        {
            let mut state = overlap::STATE.lock().unwrap();
            assert!(!state.active, "one overlapped worker at a time");
            state.active = true;
            state.worker = overlap::Worker::Idle;
        }
        measurement::host_worker(&fs, true);
        measurement::sync_waits_for_worker(&fs, true);
        let thread = std::thread::Builder::new()
            .name("breenfs-commit".into())
            .spawn(move || {
                engine::install_thread();
                overlap::mark_worker_thread();
                loop {
                    match overlap::wait_job() {
                        Job::Exit => {
                            overlap::job_done();
                            return;
                        }
                        Job::Pass(start) => {
                            worker_passes(&fs, start);
                            overlap::set_worker(overlap::Worker::Idle);
                            super::counters::drain_thread();
                            overlap::job_done();
                        }
                    }
                }
            })
            .expect("spawn the worker thread");
        Self { thread: Some(thread) }
    }
}

impl Drop for OverlapWorker {
    fn drop(&mut self) {
        use engine::overlap::{self, Job, Worker};
        while overlap::worker() != Worker::Idle {
            overlap::hand(false);
        }
        overlap::post(Job::Exit);
        overlap::hand(false);
        if let Some(thread) = self.thread.take() {
            thread.join().expect("worker thread");
        }
        overlap::STATE.lock().unwrap().active = false;
    }
}

/// The kernel worker's loop from a start time: a pass, then another at once
/// if the epoch moved during it, else a sleep until its deadline.
fn worker_passes(fs: &Arc<Fs>, mut start: u64) {
    loop {
        let observed = measurement::worker_epoch(fs);
        let (_, end) = engine::worker_pass(start, |begin| measurement::service_at(fs, begin));
        let epoch = measurement::worker_epoch(fs);
        if epoch != observed {
            start = end;
            continue;
        }
        let deadline = measurement::worker_deadline(fs, end);
        engine::with(|engine| {
            engine.epoch = epoch;
            engine.pending = None;
            engine.timer = deadline.max(end + 1);
        });
        break;
    }
}

/// One directory entry as getdents64 delivered it.
pub struct Entry {
    pub name: Vec<u8>,
    pub dir: bool,
}

impl World {
    /// Mount `disk`'s default root writable as `/`, as the kernel's boot
    /// does (`mount_writable_cached`, root 1), with the rig guest's cache
    /// bound and dirtyable frames.
    pub fn mount(disk: Arc<SimDisk>) -> Result<Self, Errno> {
        let cache = Arc::new(BufferCache::with_capacity(YieldWait, bound_for_memory(costs::GUEST_MEMORY as usize)));
        let id = mount::allocate_id()?;
        let fs = Fs::mount_writable(disk.clone(), cache, id, 1)?;
        let sequential_profile = costs::sequential_profile();
        let dirtyable = if sequential_profile {
            costs::SEQUENTIAL_DIRTYABLE_FRAMES
        } else {
            costs::DIRTYABLE_FRAMES
        };
        measurement::fix_dirtyable(&fs, dirtyable);
        // As the kernel's limits do (dirty_pool.rs CachedLimits): dirty pages
        // hold frames that are neither free nor clean cache.
        measurement::dirtyable_follows_charge(&fs, true);
        if sequential_profile {
            // The worker's private copies hold extra frames while the
            // frozen cache pages remain charged. Both reduce dirtyable RAM.
            let frames = Arc::new(std::sync::atomic::AtomicU64::new(0));
            measurement::follow_checkpoint_frames(&fs, frames.clone());
            engine::with(|engine| engine.checkpoint_frames = Some(frames));
        }
        let factor = |name| std::env::var(name).map_or(1, |value| value.parse().expect(name));
        let limit_multiplier = factor("BREENFS_SIM_DIRTY_LIMIT_MULTIPLIER");
        let background_divisor = factor("BREENFS_SIM_BACKGROUND_DIVISOR");
        if limit_multiplier != 1 || background_divisor != 1 {
            measurement::set_dirty_limit_factors(&fs, limit_multiplier, background_divisor);
        }
        // The historical mixed workload assumes a busy volatile mount. In
        // the isolated profile only the root issues workload writes. Do not
        // hold an artificial dirty page for the entire sequential sample.
        let writer_mounts = if sequential_profile { 1 } else { costs::WRITER_MOUNTS };
        let mut others = Vec::new();
        for _ in 1..writer_mounts {
            let image = super::image::mkfs(64 << 20).map_err(|_| Errno(5))?;
            let disk = Arc::new(SimDisk::from_bytes(&image));
            let cache = Arc::new(BufferCache::with_capacity(YieldWait, bound_for_memory(64 << 20)));
            let other = Fs::mount_writable(disk.clone(), cache, mount::allocate_id()?, 1)?;
            measurement::share_dirty_pool(&fs, &other);
            let dir = FileSystem::root(other.as_ref())?;
            let mut node = None;
            other.create_open(dir, b"run.log", NodeKind::Regular, &|_| Ok(InodeAttrs::new(0o644, 0, 0)), &mut |n| {
                node = Some(n);
                Ok(())
            })?;
            let req = WriteReq { at: WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
            other.write(&node.expect("created"), req, b"x").map_err(|e| e.errno())?;
            others.push((other, disk));
        }
        let root = FileSystem::root(fs.as_ref())?;
        let dynfs: Arc<dyn FileSystem> = fs.clone();
        mount::register(mount::MountPoint::new(
            id,
            b"/".to_vec(),
            "breenfs",
            MountFlags::default(),
            mount::Backend::Fs(dynfs),
            root,
            None,
            None,
        ).unwrap())?;
        let probe = fs.clone();
        engine::with(|engine| {
            engine.epoch = measurement::worker_epoch(&probe);
            engine.state_lock = Some(measurement::state_lock(&fs));
            engine.epoch_probe = Some(Box::new(move || measurement::worker_epoch(&probe)));
            let waiters = fs.clone();
            engine.waiter_probe = Some((measurement::waiter_signal(&fs), Box::new(move || measurement::waiter_epoch(&waiters))));
        });
        // `BREENFS_SIM_REPLAY_SHARES=1`: N+1's replay in holders' shares
        // under the mount lock, as before design 6.1 (the A/B switch).
        if std::env::var("BREENFS_SIM_REPLAY_SHARES").is_ok_and(|value| value == "1") {
            measurement::set_replay_mode(&fs, measurement::ReplayMode::Shares);
        }
        let overlap = overlap_mode().then(|| OverlapWorker::start(fs.clone()));
        Ok(Self {
            fs,
            mount_id: id,
            fds: HashMap::new(),
            cred: Credentials::kernel(),
            syscalls: 0,
            _others: others,
            kbuf: Vec::new(),
            sequential_profile,
            overlap,
            vfs_pieces: None,
        })
    }

    /// Leave the mount table; the mount's state stays with `self.fs`.
    pub fn unmount(mut self) {
        // A pass in flight finishes before the mount leaves the table.
        drop(self.overlap.take());
        engine::with(|engine| {
            engine.epoch_probe = None;
            engine.waiter_probe = None;
            engine.state_lock = None;
        });
        let _ = mount::unmount(self.mount_id, true);
    }

    /// Run the commit worker's passes that are due at the foreground's
    /// current time: a wake the foreground made, or the worker's deadline.
    /// Overlapped, a pass starts on the worker thread and the foreground
    /// gives it each turn whose resume time it has passed.
    pub fn service(&mut self) {
        use engine::overlap::{self, Job, Worker};
        if self.overlap.is_some() {
            loop {
                engine::catch_up();
                if overlap::worker() != Worker::Idle {
                    return;
                }
                let now = engine::fg_now();
                let Some(start) = engine::worker_due(now) else { return };
                overlap::set_worker(Worker::Scheduled(start));
                overlap::post(Job::Pass(start));
                if start > now {
                    return;
                }
            }
        }
        loop {
            let now = engine::fg_now();
            let Some(start) = engine::worker_due(now) else { return };
            engine::with(|engine| engine.pending = None);
            worker_passes(&self.fs, start);
        }
    }

    /// One syscall: modeled entry and exit, the body timed natively, then
    /// the worker passes it made due.
    fn sys_l<R>(&mut self, label: &'static str, body: impl FnOnce(&mut Self) -> R) -> R {
        self.service();
        self.syscalls += 1;
        reset_parks();
        super::counters::syscall_start();
        let start = engine::fg_now();
        engine::charge(costs::SYSCALL_NS);
        let result = engine::foreground(|| body(self));
        super::counters::add_syscall(label, engine::fg_now() - start);
        super::counters::settle_handoffs();
        self.service();
        result
    }

    /// One part of a syscall: its foreground virtual time as
    /// `sys.<label>` (a part of the syscall that contains it).
    fn part<R>(label: &'static str, body: impl FnOnce() -> R) -> R {
        let start = engine::fg_now();
        let result = body();
        super::counters::add_syscall(label, engine::fg_now() - start);
        result
    }

    fn lowest_fd(&self) -> i32 {
        (3..).find(|fd| !self.fds.contains_key(fd)).unwrap()
    }

    pub fn open(&mut self, path: &[u8], flags: u32, mode: u32) -> Result<i32, u64> {
        self.sys_l("open", |world| world.open_body(path, flags, mode))
    }

    // sys_open_from for a native filesystem target.
    fn open_body(&mut self, path: &[u8], flags: u32, mode: u32) -> Result<i32, u64> {
        let mut inline = [0; crate::syscall::user_path::RUN];
        let path = &copy_in_inline(path, &mut inline)?;
        let want_creat = flags & O_CREAT != 0;
        let want_excl = flags & O_EXCL != 0;
        let follow = flags & O_NOFOLLOW == 0 && !(want_creat && want_excl);
        let mut races = 0;
        let mut probe = want_creat && !want_excl && flags & O_DIRECTORY == 0;
        loop {
            let topology = vfs::path_cache::topology();
            let start = engine::fg_now();
            let resolved = if want_creat && want_excl {
                namei::resolve_attrs_from(path, follow, None, &self.cred)
            } else if !want_creat && flags & O_DIRECTORY != 0 {
                namei::resolve_directory_open_from(path, follow, None, &self.cred)
            } else if probe {
                namei::resolve_open_create_from(path, follow, None, &self.cred)
            } else {
                namei::resolve_from(path, follow, None, &self.cred)
            };
            let namei_ns = engine::fg_now() - start;
            super::counters::add_syscall("open.namei", namei_ns);
            if let Some(pieces) = &mut self.vfs_pieces {
                pieces.open_namei_ns += namei_ns;
            }
            let resolved = resolved?;
            let _flags = resolved.mount_flags();
            if vfs::path_cache::topology() != topology {
                continue;
            }
            if want_creat && want_excl && matches!(resolved.target, namei::Target::Inode { .. }) {
                return Err(EEXIST);
            }
            if matches!(resolved.target, namei::Target::Absent { .. }) {
                if !want_creat {
                    return Err(ENOENT);
                }
                if resolved.trailing_slash {
                    return Err(EISDIR);
                }
                if flags & O_DIRECTORY != 0 {
                    return Err(ENOTDIR);
                }
                let parent = resolved.lookup_parent().ok_or(ENOENT)?.clone();
                let fs = parent.filesystem.clone();
                let mut entry = None;
                let created = Self::part("open.create", || fs.create_open(parent.ino, resolved.final_name(), NodeKind::Regular, &|_parent| {
                    Ok(InodeAttrs::new(mode & 0o7777 & !0o022, 0, 0))
                }, &mut |node| {
                    entry = Some(OpenFile::new(fs.clone(), node));
                    Ok(())
                }));
                match created {
                    Ok(()) => {}
                    Err(Errno(17)) if core::mem::take(&mut probe) => continue,
                    Err(Errno(17)) if !want_excl && races < 8 => {
                        races += 1;
                        continue;
                    }
                    Err(Errno(17)) if !want_excl => return Err(EAGAIN),
                    Err(error) => return Err(errno(error)),
                }
                return Ok(self.install(entry.expect("create_open prepared"), flags));
            }
            let node = resolved.handle().ok_or(ENOENT)?.clone();
            let fs = node.filesystem.clone();
            let attrs = match resolved.terminal_attrs {
                Some((_, attrs)) => attrs,
                None => fs.getattr(node.ino).map_err(errno)?,
            };
            let is_dir = attrs.kind == NodeKind::Directory;
            if attrs.kind == NodeKind::Symlink {
                return Err(ELOOP);
            }
            if is_dir && flags & 3 != O_RDONLY {
                return Err(EISDIR);
            }
            if !is_dir && flags & O_DIRECTORY != 0 {
                return Err(ENOTDIR);
            }
            let open = OpenFile::new(fs.clone(), node.clone());
            if attrs.kind == NodeKind::Regular && flags & O_TRUNC != 0 {
                FileSystem::resize(fs.as_ref(), &node, 0, false, &|_| Ok(())).map_err(errno)?;
            }
            return Ok(self.install(open, flags));
        }
    }

    fn install(&mut self, open: OpenFile, flags: u32) -> i32 {
        engine::charge(costs::FD_INSTALL_NS);
        let fd = self.lowest_fd();
        self.fds.insert(fd, Fd { open, pos: 0, append: flags & O_APPEND != 0 });
        fd
    }

    pub fn close(&mut self, fd: i32) -> Result<(), u64> {
        self.sys_l("close", |world| {
            engine::charge(costs::FD_CLOSE_NS);
            let entry = world.fds.remove(&fd).ok_or(EBADF)?;
            drop(entry);
            Ok(())
        })
    }

    pub fn write(&mut self, fd: i32, buf: &[u8]) -> Result<usize, u64> {
        self.sys_l("write", |world| {
            // copy_from_user into a kernel buffer the world keeps: a fresh
            // host allocation per call (1 MiB in sequential, page-faulted
            // on each touch) is host work the guest's write does not do.
            let mut kernel = core::mem::take(&mut world.kbuf);
            kernel.clear();
            if world.sequential_profile {
                engine::untimed(|| kernel.extend_from_slice(buf));
                engine::charge(buf.len() as u64 * costs::GUEST_WRITE_STAGING_NS_PER_MIB / (1 << 20));
            } else {
                kernel.extend_from_slice(buf);
            }
            let result = (|| {
                let entry = world.fds.get_mut(&fd).ok_or(EBADF)?;
                // As the system call does (`may_write_contents`).
                if !entry.open.fs.write_checks_flags() {
                    entry.open.fs.getattr(entry.open.node.ino).map_err(errno)?;
                }
                let req = WriteReq {
                    at: if entry.append { WriteAt::Append } else { WriteAt::Offset(entry.pos) },
                    limit: u64::MAX,
                    clear_setid: false,
                };
                let written =
                    entry.open.fs.write(&entry.open.node, req, &kernel).map_err(|error| error.errno().0 as u64)?;
                entry.pos = written.offset + written.bytes as u64;
                Ok(written.bytes)
            })();
            world.kbuf = kernel;
            result
        })
    }

    pub fn pwrite(&mut self, fd: i32, buf: &[u8], offset: u64) -> Result<usize, u64> {
        self.fds.get_mut(&fd).ok_or(EBADF)?.pos = offset;
        self.write(fd, buf)
    }

    pub fn read(&mut self, fd: i32, out: &mut [u8]) -> Result<usize, u64> {
        self.sys_l("read", |world| {
            let entry = world.fds.get_mut(&fd).ok_or(EBADF)?;
            let (fs, node) = (&entry.open.fs, &entry.open.node);
            let length = out.len();
            let out = core::cell::RefCell::new(out);
            let mut staged = 0usize;
            let read = crate::regular_read::read(
                entry.pos,
                length,
                crate::regular_read::CHUNK,
                |offset, at, len| {
                    let mut out = out.borrow_mut();
                    let mut target = UserBuffer(&mut out[at..at + len]);
                    Some(fs.read_direct(node, offset, &mut target)?.map(|read| match read.blocked {
                        true => crate::regular_read::Direct::Blocked(read.bytes),
                        false => crate::regular_read::Direct::Done(read.bytes),
                    }))
                },
                |offset, buffer| fs.read(node, offset, buffer),
                |at, bytes| {
                    engine::untimed(|| out.borrow_mut()[at..at + bytes.len()].copy_from_slice(bytes));
                    staged += bytes.len();
                    bytes.len()
                },
            )
            .map_err(|failure| match failure {
                crate::regular_read::Failure::Backend(error) => errno(error),
                _ => 12,
            })?;
            entry.pos += read as u64;
            // A copy through the kernel buffer to user is syscall-layer
            // work: its host copy ran untimed above and the guest's cost per
            // page is charged. The copy out of the cached page, into the
            // buffer or straight into the caller's pages
            // (docs/plans/seq-read-zero-copy-20261207.md), is cache code and
            // runs natively, like the rest of the page cache.
            engine::charge((staged as f64 / 4096.0 * costs::READ_TO_USER_PAGE_NS as f64) as u64);
            Ok(read)
        })
    }

    /// `land-once`: ask the worker for a checkpoint without waiting, then
    /// let it run until it has frozen the open generation. Returns the
    /// durable generation the freeze started from.
    pub fn freeze_in_background(&mut self) -> u64 {
        let (durable, _, _) = measurement::publication(&self.fs);
        // The serial engine runs the worker's off-lock replay in one turn
        // once the foreground's clock has passed it, so the case holds the
        // window open: the worker leaves N+1's replay to its next pass
        // (`ReplayMode::Deferred`) and a later wake of the worker runs it.
        measurement::set_replay_mode(&self.fs, measurement::ReplayMode::Deferred);
        measurement::request_checkpoint(&self.fs);
        for _ in 0..100_000 {
            if measurement::publication(&self.fs).1 {
                return durable;
            }
            engine::idle(10_000);
            self.service();
        }
        panic!("the worker did not freeze the open generation");
    }

    /// `land-once`: park on the mount's commit signal, as sync(2) waiting
    /// for N's receipt does, until the durable generation passes `durable`,
    /// then remove the empty directory `path` at once, as the teardown's
    /// first rmdir after that sync does. The install's wake also wakes the
    /// worker, whose next pass runs the replay the case left (`Deferred`);
    /// the rmdir runs before that pass, inside the window between the
    /// install and the replay's swap. Returns whether the window was open
    /// when the rmdir started.
    pub fn rmdir_after_install(&mut self, durable: u64, path: &[u8]) -> bool {
        self.sys_l("rmdir-after-install", |world| {
            for _ in 0..100_000 {
                let observed = measurement::waiter_epoch(&world.fs);
                if measurement::publication(&world.fs).0 > durable {
                    let open = measurement::landing_open(&world.fs);
                    world.rmdir_body(path).expect("rmdir after install");
                    return open;
                }
                measurement::await_waiters(&world.fs, observed).expect("commit wait");
            }
            panic!("the frozen generation did not install");
        })
    }

    /// `land-once`: the open generation's replay records.
    pub fn replay_records(&self) -> usize {
        measurement::publication(&self.fs).2
    }

    /// `land-once`: later publications replay as the kernel's do.
    pub fn replay_away_again(&self) {
        measurement::set_replay_mode(&self.fs, measurement::ReplayMode::Away);
    }

    /// sync(2): the mount's `FileSystem::sync`, as `sys_sync` calls it for
    /// each storage mount (bbench's `settle`).
    pub fn sync(&mut self) -> Result<(), u64> {
        self.sys_l("sync", |world| FileSystem::sync(world.fs.as_ref()).map_err(errno))
    }

    pub fn fsync(&mut self, fd: i32) -> Result<(), u64> {
        self.sys_l("fsync", |world| {
            let entry = world.fds.get(&fd).ok_or(EBADF)?;
            entry.open.fsync(false).map_err(errno)
        })
    }

    /// newfstatat: the cached fast path, else a full attribute walk.
    pub fn stat(&mut self, path: &[u8]) -> Result<u64, u64> {
        self.sys_l("stat", |world| {
            let mut inline = [0; crate::syscall::user_path::RUN];
            let path = &copy_in_inline(path, &mut inline)?;
            let mut room = core::mem::MaybeUninit::uninit();
            let start = engine::fg_now();
            let cached = namei::cached_stat_from(path, true, None, &world.cred, &mut room);
            let cached_ns = engine::fg_now() - start;
            super::counters::add_syscall("stat.cached", cached_ns);
            if let Some((_, attrs)) = cached {
                if let Some(pieces) = &mut world.vfs_pieces {
                    pieces.cached_stat_ns += cached_ns;
                    pieces.cached_stats += 1;
                }
                return Ok(copy_out_stat(attrs));
            }
            let resolved = namei::resolve_attrs_from(path, true, None, &world.cred)?;
            if matches!(resolved.target, namei::Target::Absent { .. }) {
                return Err(ENOENT);
            }
            let attrs = match resolved.terminal_attrs {
                Some((_, attrs)) => attrs,
                None => {
                    let node = resolved.handle().ok_or(ENOENT)?;
                    node.filesystem.getattr(node.ino).map_err(errno)?
                }
            };
            Ok(copy_out_stat(&attrs))
        })
    }

    pub fn unlink(&mut self, path: &[u8]) -> Result<(), u64> {
        self.sys_l("unlink", |world| {
            let path = &copy_in(path)?;
            let walk = engine::fg_now();
            let resolved = namei::unlink_from(path, None, &world.cred, &|parent, name| {
                // The walk to the terminal entry: the prefix's lookups.
                super::counters::add_syscall("unlink.walk", engine::fg_now() - walk);
                Self::part("unlink.fs", || parent.filesystem.unlink_file(parent.ino, name, &|_, _| Ok(())))
            })?;
            let Some(resolved) = resolved else { return Ok(()) };
            if matches!(resolved.target, namei::Target::Absent { .. }) {
                return Err(ENOENT);
            }
            let (fs, parent, attrs) = entry_dir(&resolved)?;
            let ino = fs.lookup(parent.ino, resolved.final_name()).map_err(errno)?;
            let victim = fs.getattr(ino).map_err(errno)?;
            if victim.kind == NodeKind::Directory {
                return Err(EISDIR);
            }
            fs.remove(parent.ino, resolved.final_name(), vfs::Remove {
                directory: false,
                expected: ino,
                owner: victim.attrs.uid,
                parent: attrs.attrs,
            })
            .map_err(errno)
        })
    }

    pub fn mkdir(&mut self, path: &[u8], mode: u32) -> Result<(), u64> {
        self.sys_l("mkdir", |world| {
            let path = &copy_in(path)?;
            let resolved = namei::resolve_create_from(path, None, &world.cred)?;
            if !matches!(resolved.target, namei::Target::Absent { .. }) {
                return Err(EEXIST);
            }
            let parent = resolved.lookup_parent().or(resolved.entry_dir()).ok_or(ENOENT)?.clone();
            let attrs = InodeAttrs::new(mode & !0o022, 0, 0);
            parent.filesystem.create(parent.ino, resolved.final_name(), NewNode::Directory { attrs }).map_err(errno)?;
            Ok(())
        })
    }

    pub fn rmdir(&mut self, path: &[u8]) -> Result<(), u64> {
        self.sys_l("rmdir", |world| world.rmdir_body(path))
    }

    fn rmdir_body(&mut self, path: &[u8]) -> Result<(), u64> {
        let path = &copy_in(path)?;
        let resolved = namei::resolve_entry_from(path, None, &self.cred)?;
        let (fs, parent, attrs) = entry_dir(&resolved)?;
        let ino = fs.lookup(parent.ino, resolved.final_name()).map_err(errno)?;
        let victim = fs.getattr(ino).map_err(errno)?;
        fs.remove(parent.ino, resolved.final_name(), vfs::Remove {
            directory: true,
            expected: ino,
            owner: victim.attrs.uid,
            parent: attrs.attrs,
        })
        .map_err(errno)
    }

    /// getdents64 into a buffer of `count` bytes; the entries it holds.
    pub fn getdents(&mut self, fd: i32, count: usize) -> Result<Vec<Entry>, u64> {
        self.sys_l("getdents", |world| {
            let entry = world.fds.get_mut(&fd).ok_or(EBADF)?;
            let mut buffer = vec![0u8; count];
            let mut used = 0usize;
            let mut entries = Vec::new();
            let end = entry.open.dirents(entry.pos, &mut |dirent, next| {
                let len = (19 + dirent.name.len() + 1 + 7) & !7;
                if used + len > count {
                    return Ok(false);
                }
                let record = &mut buffer[used..used + len];
                record[..8].copy_from_slice(&dirent.ino.to_ne_bytes());
                record[8..16].copy_from_slice(&next.to_ne_bytes());
                record[16..18].copy_from_slice(&(len as u16).to_ne_bytes());
                record[18] = if dirent.kind == NodeKind::Directory { 4 } else { 8 };
                record[19..19 + dirent.name.len()].copy_from_slice(&dirent.name);
                record[19 + dirent.name.len()..].fill(0);
                used += len;
                entries.push(Entry { dir: dirent.kind == NodeKind::Directory, name: dirent.name });
                Ok(true)
            });
            let end = end.map_err(errno)?;
            if entries.is_empty() && end != entry.pos {
                return Err(EINVAL);
            }
            entry.pos = end;
            Ok(entries)
        })
    }

    /// The filesystem's part of mmap(PROT_READ, MAP_PRIVATE) of a whole
    /// file (syscall/mmap.rs map_file with no eager population): the
    /// transfer lease, and its publication around the binding.
    pub fn mmap_fs_part(&mut self, fd: i32, force_transfer: bool) -> Result<bool, u64> {
        self.sys_l("mmap_fs_part", |world| {
            let entry = world.fds.get(&fd).ok_or(EBADF)?;
            let node = &entry.open.node;
            let mut bind = |_append_only| Ok(());
            if !force_transfer && entry.open.fs.try_publish_lazy_private(node, &mut bind).map_err(errno)? {
                return Ok(true);
            }
            entry.open.fs.mapping_io(node).map_err(errno)?.publish(&mut bind).map_err(errno)?;
            Ok(false)
        })
    }

    /// Create each missing directory of `path` (untimed setup helper; it
    /// still makes the syscalls, so it advances the clock).
    pub fn mkdir_all(&mut self, path: &[u8]) {
        let mut at = Vec::new();
        for part in path.split(|&b| b == b'/').filter(|p| !p.is_empty()) {
            at.push(b'/');
            at.extend_from_slice(part);
            match self.mkdir(&at, 0o755) {
                Ok(()) | Err(EEXIST) => {}
                Err(error) => panic!("mkdir {}: errno {error}", String::from_utf8_lossy(&at)),
            }
        }
    }

    /// Remove `path` and everything under it, as std's remove_dir_all does.
    pub fn remove_all(&mut self, path: &[u8]) -> Result<(), u64> {
        let fd = self.open(path, O_RDONLY | O_DIRECTORY | O_CLOEXEC, 0)?;
        let mut children = Vec::new();
        loop {
            let entries = self.getdents(fd, 8192)?;
            if entries.is_empty() {
                break;
            }
            children.extend(entries.into_iter().filter(|e| e.name != b"." && e.name != b".."));
        }
        self.close(fd)?;
        for child in children {
            let mut full = path.to_vec();
            full.push(b'/');
            full.extend_from_slice(&child.name);
            if child.dir {
                self.remove_all(&full)?;
            } else {
                self.unlink(&full)?;
            }
        }
        self.rmdir(path)
    }
}
