//! The window operations of system call 414 (sections 17 to 19), past argument copying.
//!
//! Each takes its argument structure, already copied in, and fills its output fields; the
//! system call copies them out. User memory an op reads or writes itself (a title, the LIST
//! array, events, capture destinations) is probed before any state changes, so an EFAULT has
//! no side effect.

use alloc::{sync::Arc, vec::Vec};

use breengel_abi::errno::{
    EAGAIN, EBUSY, EFAULT, EINVAL, EMFILE, ENOENT, ENOMEM, EPERM, ETIMEDOUT,
};
use breengel_abi::{
    event_kind, limits, Acquire, Capture, Claim, Commit, Create, Geometry, List, MapTree, Meta,
    NoChange, Plain, ReadEvents, Rect, Resize, Title, WinInfo, WindowEvent, WriteEvents, READ_EVENTS_BLOCK,
};

use crate::ipc::wait::{wait_on, IpcDeadline, WaitEnd};
use crate::task::waitqueue::WaitQueue;

use super::events::{kernel_event, now_ns, writable, Ring};
use super::mem::{self, Mem};
use crate::gpu::window_targets::Target;
use super::present::{Pin, WindowPresent};
use super::{
    who, BufState, Buffer, Caller, Claim as Held, Damage, Pending, Remnant, Waits, Window, REGISTRY,
};

fn deadline(timeout_ns: u64) -> IpcDeadline {
    if timeout_ns == u64::MAX {
        IpcDeadline::Never
    } else {
        IpcDeadline::Monotonic(now_ns().saturating_add(timeout_ns))
    }
}

/// Wait on `queue` while `pending` holds, until `deadline`; the caller looks again after Ok.
/// EINTR for a signal that is caught (whether or not its handler restarts calls) or ends the
/// process, ETIMEDOUT at the deadline. A stop is held here until SIGCONT, and the wait goes on.
fn wait(queue: &WaitQueue, deadline: &IpcDeadline, pending: impl FnOnce() -> bool) -> Result<(), i32> {
    match wait_on(queue, deadline, pending) {
        WaitEnd::Woken => Ok(()),
        WaitEnd::TimedOut => Err(ETIMEDOUT),
        WaitEnd::Interrupted(e) if e == crate::syscall::errno::RESTART_CALL as u64 =>
            crate::syscall::check_signals_for_wait().map_or(Ok(()), Err),
        WaitEnd::Interrupted(e) => Err(e as i32),
    }
}

/// Release a pin on buffer `uid` of window `window`: a retired buffer with no pin left returns
/// to its owner, and the window's acquirers are woken.
pub fn unpin(window: u64, uid: u64) {
    let waits = {
        let mut reg = REGISTRY.lock();
        let Some(w) = reg.windows.get_mut(&window) else {
            return;
        };
        let pending = w.pending.as_ref().is_some_and(|p| p.uid == uid);
        let Some(b) = w.buffer_mut(uid) else {
            return;
        };
        b.pins = b.pins.saturating_sub(1);
        if b.pins == 0 && !b.draining && b.state == BufState::Retired && !pending {
            b.state = BufState::Free;
            Some(w.waits.clone())
        } else {
            None
        }
    };
    if let Some(waits) = waits {
        waits.acquire.notify_all();
    }
}

fn valid_size(width: u32, height: u32) -> bool {
    (1..=limits::MAX_DIMENSION).contains(&width) && (1..=limits::MAX_DIMENSION).contains(&height)
}

/// Bytes of one buffer of a `width` x `height` window.
fn buffer_bytes(width: u32, height: u32) -> u64 {
    width as u64 * height as u64 * 4
}

/// One buffer, allocated and mapped into the caller, read-write or read-only. ENOMEM when the
/// mapping would pass `RLIMIT_AS` or memory runs out.
fn new_buffer(reg_uid: u64, width: u32, height: u32, writable: bool) -> Result<Buffer, i32> {
    let owner = Caller::current()?.tgid;
    let mem = Target::new(owner, width, height)?;
    mem.seal(!writable)?;
    let addr = mem.handle();
    crate::tracing::providers::window::count_buffer_alloc();
    Ok(Buffer {
        uid: reg_uid,
        write_incarnation: 0,
        draining: false,
        mem,
        addr,
        state: BufState::Free,
        acquired: false,
        replaying: false,
        committing: false,
        base: 0,
        pins: 0,
    })
}

/// ENOMEM when mapping `bytes` more would take the caller past its `RLIMIT_AS`, checked
/// before the memory is allocated, against the row that holds the caller's address space.
/// Mapping checks it again.
fn room_for(bytes: u64) -> Result<(), i32> {
    let bytes = bytes.div_ceil(4096) * 4096;
    let fits = crate::memory::address_space::current()
        .is_some_and(|space| crate::memory::address_space::fits_address_limit(&space, bytes));
    if fits {
        Ok(())
    } else {
        Err(ENOMEM)
    }
}

fn uids(n: usize) -> [u64; limits::MAX_BUFFERS as usize] {
    let mut reg = REGISTRY.lock();
    let mut ids = [0; limits::MAX_BUFFERS as usize];
    for id in &mut ids[..n] {
        *id = reg.uid();
    }
    ids
}

/// Undo mappings made for a window that will not exist.
fn unmap_all(buffers: &[Buffer], tree: Option<(&Mem, u64)>) {
    for b in buffers {
        b.mem.revoke();
    }
    if let Some((t, addr)) = tree {
        mem::unmap(t, addr);
    }
}

/// `CREATE`.
pub fn create(caller: &Caller, a: &mut Create) -> Result<u64, i32> {
    if a.reserved != 0 || !valid_size(a.width, a.height) {
        return Err(EINVAL);
    }
    if !(limits::MIN_BUFFERS..=limits::MAX_BUFFERS).contains(&a.buffers) {
        return Err(EINVAL);
    }
    let tree_kib = if a.tree_kib == 0 { limits::DEFAULT_TREE_KIB } else { a.tree_kib };
    if tree_kib > limits::MAX_TREE_KIB {
        return Err(EINVAL);
    }
    // Each buffer's tree page is sealed and opened with its buffer, by page: no two buffers
    // may share one, so a size is rounded up to whole pages (and reported back).
    let page_kib = (mem::PAGE_BYTES / 1024) as u32;
    let tree_kib = tree_kib.div_ceil(page_kib) * page_kib;
    sweep_dead_owners();
    let owned = |reg: &super::Registry| reg.windows.values().filter(|w| w.owner == caller.tgid).count();
    if owned(&REGISTRY.lock()) >= limits::MAX_WINDOWS_PER_PROCESS {
        return Err(EAGAIN);
    }
    let ring = Ring::new().ok_or(ENOMEM)?;
    let waits = Arc::try_new(Waits {
        acquire: WaitQueue::new(),
        events: Arc::try_new(WaitQueue::new()).map_err(|_| ENOMEM)?,
        gate: WaitQueue::new(),
    })
    .map_err(|_| ENOMEM)?;
    let count = a.buffers as usize;
    let tree_len = count as u64 * tree_kib as u64 * 1024;
    // Guest trees and GPU backing determine CREATE's reservation. The reader
    // counter is kernel bookkeeping; its requested projection is charged as a VMA.
    room_for(tree_len + count as u64 * crate::gpu::window_targets::backing_len(a.width,a.height))?;
    let tree_readers = Mem::new(mem::PAGE_BYTES)?;
    let keys = uids(count);
    let mut buffers: Vec<Buffer> = Vec::new();
    buffers.try_reserve_exact(count).map_err(|_| ENOMEM)?;
    for &uid in &keys[..count] {
        match new_buffer(uid, a.width, a.height, false) {
            Ok(b) => buffers.push(b),
            Err(e) => {
                unmap_all(&buffers, None);
                return Err(e);
            }
        }
    }
    let tree = match room_for(tree_len).and_then(|()| Mem::new(tree_len)) {
        Ok(t) => t,
        Err(e) => {
            unmap_all(&buffers, None);
            return Err(e);
        }
    };
    let tree_addr = match mem::map(&tree, true) {
        Ok(addr) => addr,
        Err(e) => {
            unmap_all(&buffers, None);
            return Err(e);
        }
    };
    // The commit point.
    let mut reg = REGISTRY.lock();
    if owned(&reg) >= limits::MAX_WINDOWS_PER_PROCESS {
        drop(reg);
        unmap_all(&buffers, Some((&tree, tree_addr)));
        return Err(EAGAIN);
    }
    let remnants = reg.windows.len() + 1;
    if reg.windows.try_reserve(1).is_err() || reg.remnants.try_reserve(remnants).is_err() {
        drop(reg);
        unmap_all(&buffers, Some((&tree, tree_addr)));
        return Err(ENOMEM);
    }
    let id = reg.next_window;
    reg.next_window += 1;
    a.id = id;
    a.stride = a.width * 4;
    a.buffer = [0; 3];
    for (i, b) in buffers.iter().enumerate() {
        a.buffer[i] = b.addr;
    }
    a.tree = tree_addr;
    a.tree_kib = tree_kib;
    reg.windows.insert_reserved(
        id,
        Window {
            id,
            owner: caller.tgid,
            registered: false,
            title: [0; limits::MAX_TITLE],
            title_len: 0,
            width: a.width,
            height: a.height,
            buffers,
            tree_pins: [0; limits::MAX_BUFFERS as usize],
            tree,
            tree_readers,
            tree_addr,
            tree_kib,
            front: None,
            commit_id: 0,
            accepted_id: 0,
            accepted_pixel_gen: 0,
            pending: None,
            acquire_error: false,
            failed_publications: 0,
            front_commit: 0,
            pixel_gen: 0,
            log: Default::default(),
            log_floor: 0,
            x: 0,
            y: 0,
            z: 0,
            geometry: 0,
            meta: Meta::ZERO,
            ring,
            waits,
            holder: None,
            gate: false,
            present: WindowPresent::new(),
        },
    );
    drop(reg);
    // Warm the next renderer while its first window is being initialized. A cache miss
    // leaves context creation to its ordinary path; CREATE's allocation result is unchanged.
    let _ = crate::gpu::prepare_window_renderer(caller.tgid, false);
    Ok(0)
}

/// Undo a `CREATE` whose output could not be copied out.
pub fn uncreate(caller: &Caller, id: u64) {
    let _ = destroy(caller, id);
}

/// `DESTROY`: remove the window and unmap its buffers from the owner.
pub fn destroy(caller: &Caller, id: u64) -> Result<u64, i32> {
    let mut w = {
        let mut reg = REGISTRY.lock();
        reg.window(id, caller, who::owner)?;
        let w = reg.windows.remove(&id).ok_or(ENOENT)?;
        super::pipeline::record(17, w.id, w.owner, 0);
        if w.registered { reg.geometry_changed(); }
        reg.present.uncover(w.present.shown);
        // A capture whose copy ends from here on waits for the frames.
        for b in &w.buffers { b.mem.let_go(); }
        w
    };
    unmap_all(&w.buffers, Some((&w.tree, w.tree_addr)));
    w.waits.acquire.notify_all();
    w.waits.events.notify_all();
    // A buffer no capture still copies is freed before DESTROY returns.
    release_targets(core::mem::take(&mut w.buffers))?;
    Ok(0)
}

/// Let go of buffers the window no longer has, which the caller marked let go while holding
/// the registry: each one's frames are free on return unless something else still reads it.
/// A capture still copying it frees them before it returns (section 17.3); a replay or
/// composite queues their release when it ends. EIO: the device's reset failed and it keeps
/// the frames.
fn release_targets(buffers: Vec<Buffer>) -> Result<(), i32> {
    crate::gpu::window_targets::release(buffers.into_iter().map(|b| b.mem))
}

/// Copy a title in and check it: at most 64 bytes of UTF-8.
fn title_in(t: &Title) -> Result<([u8; limits::MAX_TITLE], usize), i32> {
    if t.reserved != 0 || t.len as usize > limits::MAX_TITLE {
        return Err(EINVAL);
    }
    let mut title = [0u8; limits::MAX_TITLE];
    let len = t.len as usize;
    if len > 0 {
        crate::syscall::userptr::read_user_bytes(title.as_mut_ptr(), t.ptr, len).map_err(|_| EFAULT)?;
    }
    core::str::from_utf8(&title[..len]).map_err(|_| EINVAL)?;
    Ok((title, len))
}

/// `REGISTER` (`register` true) and `SET_TITLE`.
pub fn set_title(caller: &Caller, t: &Title, register: bool) -> Result<u64, i32> {
    let (title, len) = title_in(t)?;
    let mut reg = REGISTRY.lock();
    let w = reg.window(t.id, caller, who::owner)?;
    let newly_registered = register && !w.registered;
    if register {
        w.registered = true;
    }
    w.title = title;
    w.title_len = len;
    if newly_registered { reg.geometry_changed(); }
    Ok(0)
}

fn info(w: &Window, backend: u32) -> WinInfo {
    use breengel_abi::{geometry_flags as g, win_flags as f};
    let mut i = WinInfo::ZERO;
    i.id = w.id;
    i.owner = w.owner as u32;
    i.flags = (if w.registered { f::REGISTERED } else { 0 })
        | (if w.geometry & g::VISIBLE != 0 { f::VISIBLE } else { 0 })
        | (if w.geometry & g::MINIMIZED != 0 { f::MINIMIZED } else { 0 })
        | (if w.geometry & g::FOCUSED != 0 { f::FOCUSED } else { 0 })
        | (if w.geometry & g::COVERED != 0 { f::COVERED } else { 0 });
    i.width = w.width;
    i.height = w.height;
    i.x = w.x;
    i.y = w.y;
    i.z = w.z;
    i.title_len = w.title_len as u32;
    i.title = w.title;
    i.commit_id = w.commit_id;
    i.pixel_gen = w.pixel_gen;
    i.backend = backend;
    i
}

/// `LIST`: registered windows visible to the caller, and the count after filtering (B46).
/// The whole array of `capacity` entries is the output range, checked before anything else,
/// however many windows there are (section 17.5).
pub fn list(caller: &Caller, l: &List) -> Result<u64, i32> {
    publish_ready();
    if l.reserved != 0 {
        return Err(EINVAL);
    }
    mem::probe_writable(l.ptr, (l.capacity as u64).saturating_mul(core::mem::size_of::<WinInfo>() as u64))?;
    sweep_dead_owners();
    // Read current credentials outside the registry lock; a window does not retain the
    // uid its owner had at creation. Credential commits cover the thread group.
    // Each live thread group and its effective uid, which filters the list and fills each
    // entry's owner_uid.
    let uids: Vec<(u64, crate::fs::attrs::Kuid)> = crate::process::with_process_manager(|m| {
        let mut uids = Vec::new();
        for (pid, process) in m.iter_processes() {
            if !process.is_terminated() {
                uids.try_reserve(1).map_err(|_| ENOMEM)?;
                uids.push((process.thread_group_id.unwrap_or(pid.as_u64()), process.cred.euid));
            }
        }
        Ok::<_, i32>(uids)
    }).transpose()?.unwrap_or_default();
    let uid_of = |owner: u64| uids.iter().find(|&&(group, _)| group == owner).map(|&(_, uid)| uid);
    let own = crate::process::namespaces::user_ns();
    let backend = crate::gpu::window_targets::backend_code();
    let entries: Vec<WinInfo> = {
        let reg = REGISTRY.lock();
        let mut v = Vec::new();
        v.try_reserve_exact(reg.windows.len()).map_err(|_| ENOMEM)?;
        let any = caller.is_root() || reg.claim.is_some_and(|c| c.holder == caller.tgid);
        v.extend(reg.windows.values()
            .filter(|w| w.registered && (any || uid_of(w.owner) == Some(caller.euid)))
            .map(|w| {
                let mut i = info(w, backend);
                i.owner_uid = uid_of(w.owner).map_or(u32::MAX, |uid| own.uid(uid));
                i
            }));
        v
    };
    let n = entries.len().min(l.capacity as usize);
    let bytes = n * core::mem::size_of::<WinInfo>();
    // SAFETY: WinInfo is plain data without padding.
    let raw = unsafe { core::slice::from_raw_parts(entries.as_ptr() as *const u8, bytes) };
    mem::copy_out(l.ptr, raw)?;
    Ok(entries.len() as u64)
}

/// Pick a free buffer to hand out: one already holding the newest front first, else the
/// newest base.
fn pick_free(w: &Window) -> Option<usize> {
    w.buffers
        .iter()
        .enumerate()
        .filter(|(i, b)| {
            b.state == BufState::Free && !b.acquired && !b.replaying && !b.committing && w.tree_pins[*i] == 0
        })
        .max_by_key(|(_, b)| (b.base == w.front_commit && w.front.is_some(), b.base))
        .map(|(i, _)| i)
}

/// The damage of every pixel commit after `base` up to the front, or `Full` when `base` is none
/// or any of those commits has left the log.
fn since(w: &Window, base: u64) -> Result<Damage, i32> {
    if base == 0 || base < w.log_floor {
        return Ok(Damage::Full);
    }
    let mut d = Damage::none();
    for (id, damage) in w.log.iter() {
        if *id > base && *id <= w.front_commit {
            d.try_add(damage)?;
        }
    }
    Ok(d)
}

/// A pause inside the replay copy (`acquire-stall`), a capture copy (`capture-stall`) or a
/// composite (`composite-stall`): until
/// `release-stall` fires, a signal arrives or 1 s has passed.
static STALL: WaitQueue = WaitQueue::new();

pub(super) fn stall() {
    use breengel_abi::tc_point::RELEASE_STALL;
    let end = now_ns() + 1_000_000_000;
    while now_ns() < end {
        if crate::test_control::take(RELEASE_STALL, 0).is_some() {
            return;
        }
        let d = IpcDeadline::Monotonic(now_ns() + 2_000_000);
        if let WaitEnd::Interrupted(_) = wait_on(&STALL, &d, || true) {
            return;
        }
    }
}

/// Copy `rects` from `src` to `dst`: all of them in one submission, so one wait. When
/// `acquire-stall` is armed for `window`, the first is copied in two halves, with the pause
/// between them.
fn replay(window: u64, src: &Target, dst: &Target, rects: &[Rect]) -> Result<(), i32> {
    if crate::test_control::take(breengel_abi::tc_point::ACQUIRE_STALL, window).is_none() {
        return dst.copy_from(src, rects);
    }
    let mut rects = rects.iter().filter(|r| !r.is_empty());
    let Some(r) = rects.next() else { return Ok(()) };
    let half = r.h / 2;
    dst.copy_from(src, &[Rect::new(r.x, r.y, r.w, half)])?;
    stall();
    dst.copy_from(src, &[Rect::new(r.x, r.y + half, r.w, r.h - half)])?;
    rects.try_for_each(|&r| dst.copy_from(src, &[r]))
}

/// `ACQUIRE`: hand out a free buffer, replayed in the kernel to the newest front. The buffer
/// is taken as replaying, which no other ACQUIRE or COMMIT can use; it is made writable (its
/// pixels and its tree page) once the replay is copied, and only then handed out.
pub fn acquire(caller: &Caller, a: &mut Acquire) -> Result<u64, i32> {
    super::pipeline::record(5, a.id, 0, 0);
    if a.reserved != 0 {
        return Err(EINVAL);
    }
    publish_ready();
    let until = deadline(a.timeout_ns);
    // Take a buffer, compute its replay set and pin the front it copies from.
    let (index, uid, dst, base, set, source, width, height, tree, tree_addr, tree_len) = loop {
        publish_ready();
        let pool = {
            let mut reg = REGISTRY.lock();
            let w = reg.window(a.id, caller, who::owner)?;
            core::array::from_fn::<_, 3, _>(|i| w.buffers.get(i).map(|b| b.mem.clone()))
        };
        for target in pool.iter().flatten() { target.available()?; }
        let waits = {
            let mut reg = REGISTRY.lock();
            let w = reg.window(a.id, caller, who::owner)?;
            if core::mem::take(&mut w.acquire_error) { return Err(breengel_abi::errno::EIO); }
            if let Some(i) = pick_free(w).filter(|_| w.pending.is_none()) {
                let (width, height, front_commit) = (w.width, w.height, w.front_commit);
                let (tree, tree_addr, tree_len) = (w.tree.clone(), w.tree_addr, w.tree_len());
                let set = match w.front {
                    Some(_) if w.buffers[i].base != front_commit => since(w, w.buffers[i].base)?,
                    _ => Damage::none(),
                };
                let source = match (w.front, set.is_empty()) {
                    (Some(f), false) => {
                        let fb = &mut w.buffers[f];
                        fb.pins += 1;
                        Some(Pin::new(w.id, fb.uid, fb.mem.clone()))
                    }
                    _ => None,
                };
                let b = &mut w.buffers[i];
                b.replaying = true;
                b.write_incarnation += 1;
                let base = if source.is_some() || w.front.is_some() { front_commit } else { b.base };
                break (i, b.uid, b.mem.clone(), base, set, source, width, height, tree, tree_addr, tree_len);
            }
            w.waits.clone()
        };
        let id = a.id;
        wait(&waits.acquire, &until, || {
            REGISTRY
                .lock()
                .windows
                .get(&id)
                .is_some_and(|w| w.pending.is_some() || pick_free(w).is_none())
        })?;
    };
    let full = [Rect::new(0, 0, width as i32, height as i32)];
    let rects = match &set {
        Damage::Full => &full[..],
        Damage::Rects(rects) => rects.as_slice(),
    };
    let replayed = match source.as_ref() {
        Some(src) => replay(a.id, src.mem(), &dst, rects),
        None => Ok(()),
    };
    drop(source);
    let writable = replayed.and_then(|()| dst.seal(false))
        .and_then(|()| mem::protect_range(&tree, tree_addr, index as u64 * tree_len, tree_len, true));
    if writable.is_err() { let _ = dst.seal(true); }
    // Hand the buffer out with its new base, unless the window or the buffer went away during
    // the copy.
    let (alive, waits) = {
        let mut reg = REGISTRY.lock();
        match reg.windows.get_mut(&a.id) {
            Some(w) => {
                let waits = w.waits.clone();
                match w.buffer_mut(uid) {
                    Some(b) if b.replaying => {
                        b.replaying = false;
                        b.base = if writable.is_ok() { base } else { 0 };
                        b.acquired = writable.is_ok();
                        (true, Some(waits))
                    }
                    _ => (false, Some(waits)),
                }
            }
            None => (false, None),
        }
    };
    if let Err(e) = writable {
        if let Some(waits) = waits {
            waits.acquire.notify_all();
        }
        return Err(e);
    }
    if !alive {
        return Err(ENOENT);
    }
    a.buffer = index as u32;
    a.replay_full = matches!(set, Damage::Full) as u32;
    a.base = base;
    a.replay_count = rects.len().min(limits::MAX_DAMAGE) as u32;
    super::pipeline::record(6, a.id, base, 0);
    a.replay = [Rect::default(); 16];
    for (i, r) in rects.iter().take(limits::MAX_DAMAGE).enumerate() {
        a.replay[i] = *r;
    }
    Ok(0)
}

/// Give back buffer `index`, which `ACQUIRE` took, when its result could not be delivered:
/// it is read-only to the owner again, pixels and tree page, so it still holds exactly the
/// generation its base names.
pub fn unacquire_index(window: u64, index: u32) {
    let taken = {
        let mut reg = REGISTRY.lock();
        reg.windows.get_mut(&window).and_then(|w| {
            let (tree, tree_addr, tree_len) = (w.tree.clone(), w.tree_addr, w.tree_len());
            let b = w.buffers.get_mut(index as usize).filter(|b| b.acquired && !b.committing)?;
            // Committing marks it busy while its protection changes back.
            b.committing = true;
            Some((b.uid, b.mem.clone(), tree, tree_addr, tree_len))
        })
    };
    let Some((uid, buf, tree, tree_addr, tree_len)) = taken else {
        return;
    };
    let _ = buf.seal(true);
    let _ = mem::protect_range(&tree, tree_addr, index as u64 * tree_len, tree_len, false);
    let waits = {
        let mut reg = REGISTRY.lock();
        let Some(w) = reg.windows.get_mut(&window) else {
            return;
        };
        if let Some(b) = w.buffer_mut(uid) {
            b.committing = false;
            b.acquired = false;
        }
        w.waits.clone()
    };
    waits.acquire.notify_all();
}

/// A window's commit gate, held (`Window::gate`) until dropped.
struct Gate {
    window: u64,
    waits: Arc<Waits>,
}

impl Gate {
    /// Take window `id`'s commit gate for its owner, waiting while another commit or resize
    /// holds it or an accepted frame awaits publication. A signal ends the wait with EINTR.
    fn enter(id: u64, caller: &Caller) -> Result<Gate, i32> {
        loop {
            pending_decision(id, caller, who::owner, false)?;
            let waits = {
                let mut reg = REGISTRY.lock();
                let w = reg.window(id, caller, who::owner)?;
                if !w.gate && w.pending.is_none() {
                    w.gate = true;
                    return Ok(Gate { window: id, waits: w.waits.clone() });
                }
                w.waits.clone()
            };
            wait(&waits.gate, &IpcDeadline::Never, || {
                REGISTRY.lock().windows.get(&id).is_some_and(|w| w.gate || w.pending.is_some())
            })?;
        }
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        if let Some(w) = REGISTRY.lock().windows.get_mut(&self.window) {
            w.gate = false;
        }
        self.waits.gate.notify_all();
    }
}

/// Whether the byte ranges `[a, a + alen)` and `[b, b + blen)` overlap.
fn overlaps(a: u64, alen: u64, b: u64, blen: u64) -> bool {
    a < b.saturating_add(blen) && b < a.saturating_add(alen)
}

fn rect_in(r: &Rect, width: u32, height: u32) -> bool {
    r.w >= 0
        && r.h >= 0
        && r.x >= 0
        && r.y >= 0
        && r.x as i64 + r.w as i64 <= width as i64
        && r.y as i64 + r.h as i64 <= height as i64
}

/// `COMMIT`: publish an acquired buffer as the new front. `out` is where the caller's `Commit`
/// structure lies: inside the buffer or its tree page, which the commit makes read-only, its
/// output could not be written, so that is EFAULT before anything changes. Under the window's
/// commit gate the commit's id, damage and pixel generation are settled first and copied out
/// to `out`; only then is the buffer sealed and published.
pub fn commit(caller: &Caller, c: &mut Commit, meta: Meta, out: u64) -> Result<u64, i32> {
    super::pipeline::record(7, c.id, c.buffer as u64, meta.processed_serial);
    if c.reserved != 0 || c.damage_count as usize > limits::MAX_DAMAGE {
        return Err(EINVAL);
    }
    let given = &c.damage[..c.damage_count as usize];
    let out_len = core::mem::size_of::<Commit>() as u64;
    let gate = Gate::enter(c.id, caller)?;
    // Check, claim the buffer for this commit, and settle what it publishes.
    let (uid, buf_mem, tree, tree_page, tree_len, damage) = {
        let mut reg = REGISTRY.lock();
        let w = reg.window(c.id, caller, who::owner)?;
        let (width, height) = (w.width, w.height);
        if c.buffer as usize >= w.buffers.len() || !given.iter().all(|r| rect_in(r, width, height)) {
            return Err(EINVAL);
        }
        let (tree, tree_len) = (w.tree.clone(), w.tree_len());
        let tree_page = w.tree_addr + c.buffer as u64 * tree_len;
        let b = &w.buffers[c.buffer as usize];
        if !b.acquired || b.committing {
            return Err(EBUSY);
        }
        if overlaps(out, out_len, tree_page, tree_len) {
            return Err(EFAULT);
        }
        let base = b.base;
        let damage = if w.front.is_none() {
            Damage::Full
        } else {
            let mut rects = Vec::new();
            rects.try_reserve_exact(given.len()).map_err(|_| ENOMEM)?;
            rects.extend_from_slice(given);
            let mut damage = Damage::Rects(rects);
            if base != w.front_commit {
                damage.try_add(&since(w, base)?)?;
            }
            damage
        };
        if w.log.len() < limits::DAMAGE_LOG {
            w.log.try_reserve(1).map_err(|_| ENOMEM)?;
        }
        c.commit_id = w.accepted_id + 1;
        c.pixel_gen = w.accepted_pixel_gen + u64::from(!damage.is_empty());
        let b = &mut w.buffers[c.buffer as usize];
        b.committing = true;
        (b.uid, b.mem.clone(), tree, tree_page, tree_len, damage)
    };
    let release = |uid: u64| {
        let mut reg = REGISTRY.lock();
        if let Some(b) = reg.windows.get_mut(&c.id).and_then(|w| w.buffer_mut(uid)) {
            b.committing = false;
        }
    };
    let tree_addr = tree_page - c.buffer as u64 * tree_len;
    let offset = c.buffer as u64 * tree_len;
    if let Err(e) = mem::protect_range(&tree, tree_addr, offset, tree_len, false) {
        release(uid);
        return Err(e);
    }
    let seal = match buf_mem.seal_writes() {
        Ok(seal) => seal,
        Err(e) => {
            let _ = mem::protect_range(&tree, tree_addr, offset, tree_len, true);
            release(uid);
            return Err(e);
        }
    };
    let result = seal.outcome().unwrap_or(Ok(()))
        .and_then(|()| crate::syscall::window::copy_out(out, &*c));
    if let Err(e) = result {
        let _ = buf_mem.seal(false);
        let _ = mem::protect_range(&tree, tree_addr, offset, tree_len, true);
        release(uid);
        return Err(e);
    }
    {
        let mut reg = REGISTRY.lock();
        let w = reg.windows.get_mut(&c.id).ok_or(ENOENT)?;
        let b = w.buffer_mut(uid).ok_or(ENOENT)?;
        b.acquired = false;
        b.committing = false;
        b.state = BufState::Retired;
        w.accepted_id = c.commit_id;
        w.accepted_pixel_gen = c.pixel_gen;
        w.pending = Some(Pending { uid, commit_id: c.commit_id, pixel_gen: c.pixel_gen,
            damage, meta, seal });
        super::pipeline::record(45, c.id, c.commit_id, meta.processed_serial);
    }
    drop(gate);
    publish_ready();
    super::pipeline::record(8, c.id, c.commit_id, meta.processed_serial);
    Ok(0)
}

/// Called by kgpu outside its core lock and by window operations before observing publication.
/// Taking only metadata/Arcs here keeps registry, core and process locks unnested.
pub fn publish_ready() {
    use core::ops::Bound::Excluded;

    let mut cursor = 0;
    let mut decided = false;
    loop {
        let (id, pending, draining) = {
            let reg = REGISTRY.lock();
            let Some((&id, w)) = reg.windows.from_bound(Excluded(cursor)).next() else { break };
            let pending = w.pending.as_ref().and_then(|p| {
                w.buffers.iter().find(|b| b.uid == p.uid)
                    .map(|b| (p.uid, p.commit_id, p.seal.clone(), b.mem.clone()))
            });
            let draining = core::array::from_fn::<_, { limits::MAX_BUFFERS as usize }, _>(|i| {
                w.buffers.get(i).filter(|b| b.draining).map(|b| (b.uid, b.mem.clone()))
            });
            (id, pending, draining)
        };
        cursor = id;
        let publish = || {
            let (uid, commit_id, seal, target) = pending?;
            let outcome = seal.outcome()?.and_then(|()| target.identity().map(|_| ()));
            let mut reg = REGISTRY.lock();
            let w = reg.windows.get_mut(&id)?;
            if w.gate || !w.pending.as_ref().is_some_and(|p| p.uid == uid && p.commit_id == commit_id) {
                return None;
            }
            let index = w.buffers.iter().position(|b| b.uid == uid)?;
            let pending = w.pending.take().unwrap();
            super::pipeline::record(46, w.id, pending.commit_id, pending.meta.processed_serial);
            if outcome.is_err() {
                w.buffers[index].draining = true;
                w.buffers[index].base = 0;
                w.acquire_error = true;
                w.failed_publications += 1;
            } else {
                if let Some(f) = w.front.filter(|&f| f != index) {
                    let old = &mut w.buffers[f];
                    if old.pins == 0 {
                        old.state = BufState::Free;
                    } else {
                        old.state = BufState::Retired;
                    }
                }
                let b = &mut w.buffers[index];
                b.state = BufState::Front;
                b.base = pending.commit_id;
                w.front = Some(index);
                w.front_commit = pending.commit_id;
                w.commit_id = pending.commit_id;
                w.pixel_gen = pending.pixel_gen;
                w.meta = pending.meta;
                super::pipeline::record(14, w.id, w.commit_id, w.meta.processed_serial);
                if w.log.len() == limits::DAMAGE_LOG {
                    if let Some((evicted, _)) = w.log.pop_front() { w.log_floor = evicted; }
                }
                let rects = match &pending.damage {
                    Damage::Full => 1,
                    Damage::Rects(rects) => rects.iter().filter(|rect| !rect.is_empty()).count() as u64,
                };
                w.present.pending.add(&pending.damage);
                w.log.push_back((pending.commit_id, pending.damage));
                crate::tracing::providers::window::count_damage_rects(rects);
            }
            Some(w.waits.clone())
        };
        if let Some(waits) = publish() {
            decided = true;
            waits.gate.notify_all();
            waits.acquire.notify_all();
        }
        for (uid, target) in draining.into_iter().flatten() {
            if !target.idle() { continue; }
            let waits = {
                let mut reg = REGISTRY.lock();
                let Some(w) = reg.windows.get_mut(&id) else { continue; };
                if let Some(b) = w.buffer_mut(uid).filter(|b| b.draining) {
                    b.draining = false;
                    if b.pins == 0 { b.state = BufState::Free; }
                }
                w.waits.clone()
            };
            waits.acquire.notify_all();
        }
    }
    if decided {
        super::scene::changed();
    }
}

/// Called by kgpu after it reset the device: a front the reset took is nobody's to show, and
/// one such window would refuse every scene. Its window has no front from here on, and its
/// owner is asked for a frame of the size it has; `ACQUIRE` answers ESTALE until `RESIZE` has
/// made new buffers.
pub fn pools_lost() {
    use core::ops::Bound::Excluded;

    let mut cursor = 0;
    loop {
        let next = REGISTRY.lock().windows.from_bound(Excluded(cursor)).next().map(|(&id, _)| id);
        let Some(id) = next else { break };
        cursor = id;
        drop_lost_front(id);
    }
}

/// Take window `id`'s front from it when a device reset took the front's pixels, and ask its
/// owner to draw again. A window that never had a front asks for nothing.
fn drop_lost_front(id: u64) {
    let front = {
        let reg = REGISTRY.lock();
        reg.windows.get(&id).and_then(|w| w.front.map(|f| (w.buffers[f].uid, w.buffers[f].mem.clone())))
    };
    let Some((uid, target)) = front else { return };
    if target.available().is_ok() { return; }
    let (width, height) = {
        let mut reg = REGISTRY.lock();
        let Some(w) = reg.windows.get_mut(&id) else { return };
        // A resize meanwhile gave the window buffers of its own again.
        let Some(f) = w.front.filter(|&f| w.buffers[f].uid == uid) else { return };
        let lost = &mut w.buffers[f];
        if lost.pins == 0 {
            lost.state = BufState::Free;
        } else {
            lost.state = BufState::Retired;
        }
        lost.base = 0;
        w.front = None;
        w.present.pending.set_full();
        (w.width, w.height)
    };
    super::scene::changed();
    tell(id, |ev| {
        ev.kind = event_kind::RESIZE_REQUESTED;
        ev.width = width;
        ev.height = height;
    });
}

/// Wait for a publication decision without holding the registry or the GPU core lock.
fn pending_decision(id: u64, caller: &Caller, allow: fn(bool, bool, &Caller) -> bool, report_failure: bool) -> Result<(), i32> {
    let before = REGISTRY.lock().window(id, caller, allow)?.failed_publications;
    loop {
        publish_ready();
        let waits = {
            let mut reg = REGISTRY.lock();
            let w = reg.window(id, caller, allow)?;
            if report_failure && w.failed_publications != before { return Err(breengel_abi::errno::EIO); }
            if w.pending.is_none() { return Ok(()); }
            w.waits.clone()
        };
        match wait(&waits.gate, &deadline(10_000_000), ||
            REGISTRY.lock().windows.get(&id).is_some_and(|w| w.pending.is_some())) {
            Ok(()) | Err(ETIMEDOUT) => {},
            Err(e) => return Err(e),
        }
    }
}

/// `COMMIT_NO_CHANGE`: new metadata against the current front's pixels, its commit id copied
/// out to `out` before it is published.
pub fn no_change(caller: &Caller, n: &mut NoChange, meta: Meta, out: u64) -> Result<u64, i32> {
    if n.reserved != 0 {
        return Err(EINVAL);
    }
    let _gate = Gate::enter(n.id, caller)?;
    n.commit_id = REGISTRY.lock().window(n.id, caller, who::owner)?.accepted_id + 1;
    crate::syscall::window::copy_out(out, &*n)?;
    let mut reg = REGISTRY.lock();
    let w = reg.window(n.id, caller, who::owner)?;
    w.commit_id = n.commit_id;
    w.accepted_id = n.commit_id;
    w.meta = meta;
    super::pipeline::record(18, n.id, n.commit_id, meta.processed_serial);
    Ok(0)
}

/// Copy `height` rows of `width` BGRX pixels from `src` (`stride` bytes per row) to the user
/// at `dst`, with every X byte 0xFF, pausing before row `pause_at` when it is given.
fn pixels_out(src: Option<&Target>, width: u32, height: u32, dst: u64, pause_at: Option<u64>) -> Result<(), i32> {
    if let Some(target) = src { return target.read_to(dst,pause_at,stall); }
    let row_len = width as usize * 4;
    let mut row = Vec::new();
    row.try_reserve_exact(row_len).map_err(|_| ENOMEM)?;
    row.resize(row_len, 0);
    for px in row.chunks_exact_mut(4) { px[3] = 255; }
    for y in 0..height as u64 { mem::copy_out(dst+y*row_len as u64,&row)?; }
    Ok(())
}

/// Copy `len` bytes at `offset` of `src` to the user at `dst`.
fn bytes_out(src: &Mem, offset: u64, len: u64, dst: u64) -> Result<(), i32> {
    let mut chunk = [0u8; 512];
    let mut done = 0u64;
    while done < len {
        let n = (len - done).min(chunk.len() as u64) as usize;
        src.read(offset + done, &mut chunk[..n]);
        mem::copy_out(dst + done, &chunk[..n])?;
        done += n as u64;
    }
    Ok(())
}

/// A capture's hold on the tree page of buffer index `slot` of window `window` while it copies
/// the page (`Window::tree_pins`).
struct TreePin {
    window: u64,
    slot: usize,
}

impl Drop for TreePin {
    fn drop(&mut self) {
        let waits = {
            let mut reg = REGISTRY.lock();
            let Some(w) = reg.windows.get_mut(&self.window) else {
                return;
            };
            w.tree_pins[self.slot] = w.tree_pins[self.slot].saturating_sub(1);
            (w.tree_pins[self.slot] == 0).then(|| w.waits.clone())
        };
        if let Some(waits) = waits {
            waits.acquire.notify_all();
        }
    }
}

/// `CAPTURE`: a whole committed generation, and that same commit's tree page on request. The
/// front's buffer is pinned, and with a tree destination so is its index's tree page, until
/// the copy ends; `capture-stall` pauses the copy half way.
pub fn capture(caller: &Caller, c: &mut Capture) -> Result<u64, i32> {
    pending_decision(c.id, caller, who::owner_compositor_or_root, true)?;
    let (pin, tree_pin, tree, tree_offset, tree_len, width, height, commit_id) = {
        let mut reg = REGISTRY.lock();
        let w = reg.window(c.id, caller, who::owner_compositor_or_root)?;
        let tree_len = w.tree_kib as u64 * 1024;
        if c.dst_len < buffer_bytes(w.width, w.height) || (c.tree_dst != 0 && c.tree_len < tree_len) {
            return Err(EINVAL);
        }
        let (pin, tree_pin, tree_offset, commit_id) = match w.front {
            Some(f) => {
                let tree_pin = (c.tree_dst != 0).then(|| {
                    w.tree_pins[f] += 1;
                    TreePin { window: w.id, slot: f }
                });
                let b = &mut w.buffers[f];
                b.pins += 1;
                (Some(Pin::new(w.id, b.uid, b.mem.clone())), tree_pin, f as u64 * tree_len, w.front_commit)
            }
            None => (None, None, 0, 0),
        };
        (pin, tree_pin, w.tree.clone(), tree_offset, tree_len, w.width, w.height, commit_id)
    };
    let copied: Result<(), i32> = (|| {
        let need = buffer_bytes(width, height);
        mem::probe_writable(c.dst, need)?;
        if c.tree_dst != 0 {
            mem::probe_writable(c.tree_dst, tree_len)?;
        }
        let pause_at = crate::test_control::take(breengel_abi::tc_point::CAPTURE_STALL, c.id).map(|_| height as u64 / 2);
        pixels_out(pin.as_ref().map(|p| p.mem()), width, height, c.dst, pause_at)?;
        if c.tree_dst != 0 {
            bytes_out(&tree, tree_offset, tree_len, c.tree_dst)?;
        }
        Ok(())
    })();
    drop(tree_pin);
    // The copy has ended: a buffer its window let go of meanwhile is freed before the
    // capture returns, whether or not the copy succeeded.
    let finished = pin.map_or(Ok(()), |pin| pin.finish());
    copied?;
    finished?;
    c.commit_id = commit_id;
    c.width = width;
    c.height = height;
    Ok(0)
}

/// `CAPTURE_TREE`: copy only the published front's tree, without pinning or reading pixels.
pub fn capture_tree(caller: &Caller, c: &mut Capture) -> Result<u64, i32> {
    pending_decision(c.id, caller, who::owner_compositor_or_root, true)?;
    let (tree_pin, tree, tree_offset, tree_len, commit_id) = {
        let mut reg = REGISTRY.lock();
        let w = reg.window(c.id, caller, who::owner_compositor_or_root)?;
        let tree_len = w.tree_kib as u64 * 1024;
        if c.tree_dst == 0 || c.tree_len < tree_len {
            return Err(EINVAL);
        }
        let (tree_pin, tree_offset, commit_id) = match w.front {
            Some(f) => {
                w.tree_pins[f] += 1;
                (Some(TreePin { window: w.id, slot: f }), f as u64 * tree_len, w.front_commit)
            }
            None => (None, 0, 0),
        };
        (tree_pin, w.tree.clone(), tree_offset, tree_len, commit_id)
    };
    mem::probe_writable(c.tree_dst, tree_len)?;
    bytes_out(&tree, tree_offset, tree_len, c.tree_dst)?;
    drop(tree_pin);
    c.commit_id = commit_id;
    Ok(0)
}

/// `RESIZE`: new buffers of the new size, each holding the old front in the intersection.
/// A refusal tells the window `ResizeFailed` with the old size; success, `Resized` with the
/// new one, once the buffers have it. The new buffers are mapped read-only until `ACQUIRE`
/// hands one out, since each already holds the front's generation; the new front keeps the
/// old front's index, so it keeps its tree page. `out` is where the caller's `Resize` lies:
/// inside a buffer this resize unmaps, its output could not be written, so that is EFAULT
/// before anything changes. The resize holds the window's commit gate, and copies its output
/// to `out` before its commit point; when that copy fails nothing changes and no event is told.
pub fn resize(caller: &Caller, r: &mut Resize, out: u64) -> Result<u64, i32> {
    let (old_w, old_h, count) = {
        let mut reg = REGISTRY.lock();
        let w = reg.window(r.id, caller, who::owner)?;
        (w.width, w.height, w.buffers.len())
    };
    let refuse = |e: i32| {
        // A call that a signal ended is made again; it refused nothing.
        if e != breengel_abi::errno::EINTR {
            tell(r.id, |ev| {
                ev.kind = event_kind::RESIZE_FAILED;
                ev.width = old_w;
                ev.height = old_h;
            });
        }
        Err(e)
    };
    if r.reserved != 0 || !valid_size(r.width, r.height) {
        return refuse(EINVAL);
    }
    let _gate = Gate::enter(r.id, caller)?;
    if let Err(e)=room_for(count as u64 * crate::gpu::window_targets::backing_len(r.width,r.height)) { return refuse(e); }
    let keys = uids(count);
    let mut buffers: Vec<Buffer> = Vec::new();
    if buffers.try_reserve_exact(count).is_err() {
        return refuse(ENOMEM);
    }
    for &uid in &keys[..count] {
        match new_buffer(uid, r.width, r.height, false) {
            Ok(b) => buffers.push(b),
            Err(e) => {
                unmap_all(&buffers, None);
                return refuse(e);
            }
        }
    }
    drop_lost_front(r.id);
    // Copy the front, pinned so it cannot change under the copy, at the size it has now. A
    // commit landing meanwhile makes a newer front, and another resize replaces the front's
    // buffer (keeping its commit id): either way the copy is made again, from a cleared start.
    let mut copied = false;
    let (old, waits) = loop {
        let (front_commit, front, front_uid, source, src_w, src_h) = {
            let mut reg = REGISTRY.lock();
            let Some(w) = reg.windows.get_mut(&r.id) else {
                drop(reg);
                unmap_all(&buffers, None);
                return Err(ENOENT);
            };
            let source = w.front.map(|f| {
                let b = &mut w.buffers[f];
                b.pins += 1;
                Pin::new(w.id, b.uid, b.mem.clone())
            });
            let front_uid = w.front.map(|f| w.buffers[f].uid);
            (w.front_commit, w.front, front_uid, source, w.width, w.height)
        };
        let filled = (|| -> Result<(), i32> {
            if copied {
                for b in buffers.iter() {
                    b.mem.clear().map_err(|e| e as i32)?;
                }
            }
            if let Some(src) = source.as_ref() {
                let rect = Rect::new(0,0,src_w.min(r.width) as i32,src_h.min(r.height) as i32);
                for b in buffers.iter() { b.mem.copy_from(src.mem(), &[rect])?; }
                copied = true;
            }
            Ok(())
        })();
        drop(source);
        if let Err(e) = filled {
            unmap_all(&buffers, None);
            return refuse(e);
        }
        r.stride = r.width * 4;
        r.buffer = [0; 3];
        for (i, b) in buffers.iter().enumerate() {
            r.buffer[i] = b.addr;
        }
        if let Err(e) = crate::syscall::window::copy_out(out, &*r) {
            unmap_all(&buffers, None);
            return Err(e);
        }
        let mut reg = REGISTRY.lock();
        let Some(w) = reg.windows.get_mut(&r.id) else {
            drop(reg);
            unmap_all(&buffers, None);
            return Err(ENOENT);
        };
        if w.front_commit != front_commit || w.front.map(|f| w.buffers[f].uid) != front_uid {
            continue;
        }
        // The commit point. Without a front the new buffers hold no generation.
        for b in buffers.iter_mut() {
            b.base = if front.is_some() { front_commit } else { 0 };
        }
        if let Some(f) = front {
            buffers[f].state = BufState::Front;
            w.pixel_gen = w.accepted_pixel_gen + 1;
            w.accepted_pixel_gen = w.pixel_gen;
        }
        // A frame that failed late was in one of the old buffers.
        w.acquire_error = false;
        let old = core::mem::replace(&mut w.buffers, core::mem::take(&mut buffers));
        // A capture of a replaced buffer whose copy ends from here on waits for the frames.
        for b in &old { b.mem.let_go(); }
        w.front = front;
        w.width = r.width;
        w.height = r.height;
        w.log.clear();
        w.log_floor = w.front_commit;
        w.present.pending.set_full();
        let shown = w.present.shown;
        let mut ev = kernel_event(event_kind::RESIZED);
        ev.width = r.width;
        ev.height = r.height;
        w.ring.push(ev);
        let waits = w.waits.clone();
        reg.present.uncover(shown);
        break (old, waits);
    };
    unmap_all(&old, None);
    waits.acquire.notify_all();
    waits.events.notify_all();
    release_targets(old)?;
    Ok(0)
}

/// Queue a kernel-made event, filled by `fill`, on window `id`.
fn tell(id: u64, fill: impl FnOnce(&mut WindowEvent)) {
    let waits = {
        let mut reg = REGISTRY.lock();
        let Some(w) = reg.windows.get_mut(&id) else {
            return;
        };
        let mut ev = kernel_event(0);
        fill(&mut ev);
        w.ring.push(ev);
        w.waits.clone()
    };
    waits.events.notify_all();
}

/// `READ_EVENTS`: the owner takes up to `capacity` events, waiting for one when asked. A wait
/// that began under a compositor ends, with no events, when that compositor dies or releases
/// its claim (section 17.5).
pub fn read_events(caller: &Caller, r: &mut ReadEvents, out_arg: u64) -> Result<u64, i32> {
    if r.flags & !READ_EVENTS_BLOCK != 0 {
        return Err(EINVAL);
    }
    let size = core::mem::size_of::<WindowEvent>();
    let capacity = (r.capacity as usize).min(limits::EVENT_RING + 1);
    mem::probe_writable(r.ptr, (r.capacity as u64).saturating_mul(size as u64))?;
    let until = deadline(r.timeout_ns);
    let mut compositor: Option<Option<u64>> = None;
    loop {
        let mut out = Vec::new();
        out.try_reserve_exact(capacity).map_err(|_| ENOMEM)?;
        let (lost, waits, claim) = {
            let mut reg = REGISTRY.lock();
            let claim = reg.claim.map(|c| c.epoch);
            let w = reg.window(r.id, caller, who::owner)?;
            // A read already waiting under the departed claim returns empty
            // (17.5); leave its notification queued for the next read.
            if compositor.is_some_and(|began| began.is_some() && claim != began) {
                r.lost = 0;
                drop(reg);
                crate::syscall::window::copy_out(out_arg, &*r)?;
                return Ok(0);
            }
            (w.ring.take(&mut out, capacity), w.waits.clone(), claim)
        };
        let began = *compositor.get_or_insert(claim);
        if !out.is_empty() || capacity == 0 {
            // The events and the structure are both copied out before the read returns; when
            // either copy fails the events go back to the front of the ring, none consumed.
            r.lost = lost;
            // SAFETY: WindowEvent is plain data without padding.
            let raw = unsafe { core::slice::from_raw_parts(out.as_ptr() as *const u8, out.len() * size) };
            let copied = mem::copy_out(r.ptr, raw).and_then(|()| crate::syscall::window::copy_out(out_arg, &*r));
            if let Err(e) = copied {
                let mut reg = REGISTRY.lock();
                if let Some(w) = reg.windows.get_mut(&r.id) {
                    w.ring.untake(out, lost);
                }
                return Err(e);
            }
            for event in &out { super::pipeline::record(4, r.id, 0, event.serial); }
            return Ok(out.len() as u64);
        }
        if r.flags & READ_EVENTS_BLOCK == 0 {
            r.lost = 0;
            crate::syscall::window::copy_out(out_arg, &*r)?;
            return Ok(0);
        }
        let id = r.id;
        wait(&waits.events, &until, || {
            let reg = REGISTRY.lock();
            reg.claim.map(|c| c.epoch) == began && reg.windows.get(&id).is_some_and(|w| !w.ring.has_event())
        })?;
    }
}

/// The compositor claim has ended and the registry is published. Wake window event
/// readers and scanout observers, including those waiting for its first composite.
fn claim_ended(windows: Vec<Arc<Waits>>) {
    super::events::completed();
    for waits in windows {
        waits.events.notify_all();
    }
}

/// Every window's wait queues, for `claim_ended`. Registry lock held.
fn all_waits(reg: &super::Registry) -> Vec<Arc<Waits>> {
    let mut v = Vec::new();
    if v.try_reserve_exact(reg.windows.len()).is_ok() {
        v.extend(reg.windows.values().map(|w| w.waits.clone()));
    }
    v
}

/// Publish claim loss before waking readers; clients need not wait for a replacement. The
/// claim's grant ends with it: the holder's tree mappings made through the claim fault from now
/// on, and its presentation descriptors are refused (`mem::revoke_claim` removes the pages
/// already faulted in, once the registry lock is dropped).
fn end_claim(reg: &mut super::Registry) -> Vec<Arc<Waits>> {
    reg.claim = None;
    super::readers::grant_ended();
    reg.compositor_tree = None;
    reg.epoch += 1;
    for window in reg.windows.values_mut() {
        let mut event = kernel_event(event_kind::COMPOSITOR_CHANGED);
        event.epoch = reg.epoch;
        window.ring.push(event);
    }
    all_waits(reg)
}

/// `EVENT_FD` (the owner): a new descriptor that polls readable while the window has an event.
/// Window 0, for the compositor claimant: the scene descriptor, readable while the scene has
/// changed since it was last read.
pub fn event_fd(caller: &Caller, id: u64) -> Result<u64, i32> {
    let file: Arc<dyn crate::ipc::object::IpcFile> = if id == 0 {
        let queue = super::scene::changes_queue(caller)?;
        Arc::try_new(super::events::SceneFile::new(queue)).map_err(|_| ENOMEM)?
    } else {
        let queue = {
            let mut reg = REGISTRY.lock();
            reg.window(id, caller, who::owner)?.waits.events.clone()
        };
        Arc::try_new(super::events::EventFile::new(id, queue)).map_err(|_| ENOMEM)?
    };
    install_event_file(caller, file)
}

/// `PRESENTATION_FD` (root or the compositor). A descriptor the compositor opens as anyone but
/// root works only while its claim lives (#4279).
pub fn presentation_fd(caller: &Caller, id: u64) -> Result<u64, i32> {
    if id != 0 { return Err(EINVAL); }
    let grant = if caller.is_root() {
        0
    } else {
        REGISTRY.lock().claim.filter(|c| c.holder == caller.tgid).ok_or(EPERM)?.grant
    };
    let file = Arc::try_new(super::events::PresentationFile::new(grant)?).map_err(|_| ENOMEM)?;
    install_event_file(caller, file)
}

fn install_event_file(caller: &Caller, file: Arc<dyn crate::ipc::object::IpcFile>) -> Result<u64, i32> {
    use crate::ipc::fd::{FdKind, FileDescriptor};
    let entry = FileDescriptor::try_opened(FdKind::Ipc(file), 0).map_err(|_| ENOMEM)?;
    crate::process::with_process_manager(|manager| {
        let (_, process) = manager.find_process_by_thread_mut(caller.tid).ok_or(breengel_abi::errno::ESRCH)?;
        process.fd_table.alloc_with_entry(entry).map_err(|_| EMFILE)
    })
    .ok_or(breengel_abi::errno::ESRCH)?
    .map(|fd| fd as u64)
}

/// `WRITE_EVENTS` (compositor only): validate the batch, then admit the prefix that fits (B48).
pub fn write_events(caller: &Caller, wr: &WriteEvents) -> Result<u64, i32> {
    if wr.reserved != 0 {
        return Err(EINVAL);
    }
    REGISTRY.lock().window(wr.id, caller, who::compositor)?;
    let count = wr.count as usize;
    if count > 4 * limits::EVENT_RING {
        return Err(EINVAL);
    }
    let size = core::mem::size_of::<WindowEvent>();
    let raw = mem::copy_in(wr.ptr, count * size)?;
    let mut events = Vec::new();
    events.try_reserve_exact(count).map_err(|_| ENOMEM)?;
    for chunk in raw.chunks_exact(size) {
        // SAFETY: the chunk is exactly one WindowEvent of plain data.
        let e: WindowEvent = unsafe { core::ptr::read_unaligned(chunk.as_ptr() as *const WindowEvent) };
        if !writable(&e) {
            return Err(EINVAL);
        }
        events.push(e);
    }
    let (queued, waits) = {
        let mut reg = REGISTRY.lock();
        let w = reg.window(wr.id, caller, who::compositor)?;
        let queued = events.into_iter().take_while(|e| {
            let accepted = w.ring.try_push(*e);
            if accepted { super::pipeline::record(3, wr.id, 0, e.serial); }
            accepted
        }).count();
        (queued, w.waits.clone())
    };
    waits.events.notify_all();
    Ok(queued as u64)
}

/// `SET_GEOMETRY` (compositor only).
pub fn set_geometry(caller: &Caller, g: &Geometry) -> Result<u64, i32> {
    if g.flags & !0b1111 != 0 {
        return Err(EINVAL);
    }
    let mut reg = REGISTRY.lock();
    let w = reg.window(g.id, caller, who::compositor)?;
    let topology = breengel_abi::geometry_flags::VISIBLE | breengel_abi::geometry_flags::MINIMIZED;
    let changed = w.registered && (w.x, w.y, w.z, w.geometry & topology)
        != (g.x, g.y, g.z, g.flags & topology);
    w.x = g.x;
    w.y = g.y;
    w.z = g.z;
    w.geometry = g.flags;
    if changed { reg.geometry_changed(); }
    Ok(0)
}

/// Record an owner frame boundary without keeping REGISTRY during scheduler sampling.
pub fn frame_stage(caller: &Caller, sample: &breengel_abi::FrameStage) -> Result<u64, i32> {
    if sample.reserved != 0 || sample.stage > breengel_abi::frame_stage::PRESENT_END {
        return Err(EINVAL);
    }
    {
        let mut reg = REGISTRY.lock();
        reg.window(sample.id, caller, who::owner)?;
    }
    super::pipeline::frame_stage(sample);
    Ok(0)
}

/// `READ_META`: the published commit and watermark.
pub fn read_meta(caller: &Caller, id: u64) -> Result<(u64, Meta), i32> {
    publish_ready();
    let mut reg = REGISTRY.lock();
    let w = reg.window(id, caller, who::owner_compositor_or_root)?;
    super::pipeline::record(19, id, w.commit_id, w.meta.processed_serial);
    Ok((w.commit_id, w.meta))
}

/// `MAP_TREE` (owner, compositor or root): the window's tree pages, read-only. The mapping is
/// undone when the output cannot be copied to `out`.
pub fn map_tree(caller: &Caller, m: &mut MapTree, out: u64) -> Result<u64, i32> {
    if m.id == 0 {
        let (tree, readers, access) = {
            let reg = REGISTRY.lock();
            let held = reg.compositor_tree.as_ref().ok_or(EPERM)?;
            let access = super::compositor_tree::access(Some(held.holder), caller.tgid, caller.is_root())?;
            (held.page.clone(), held.readers.clone(), access)
        };
        m.addr = match access {
            super::compositor_tree::Access::Write => mem::map(&tree, true)?,
            super::compositor_tree::Access::Read => tree.map_reader(readers, 0)?,
        };
        m.len = tree.len();
        if let Err(e) = crate::syscall::window::copy_out(out, &*m) {
            mem::unmap(&tree, m.addr);
            return Err(e);
        }
        return Ok(0);
    }
    let (tree, readers, grant) = {
        let mut reg = REGISTRY.lock();
        let claim = reg.claim.filter(|c| c.holder == caller.tgid).map_or(0, |c| c.grant);
        let w = reg.window(m.id, caller, who::owner_compositor_or_root)?;
        // Neither the owner nor root: admitted only as the compositor, so the mapping lasts
        // only as long as this claim (#4279).
        let grant = if w.owner == caller.tgid || caller.is_root() { 0 } else { claim };
        (w.tree.clone(), w.tree_readers.clone(), grant)
    };
    if grant != 0 {
        super::readers::grant_use(grant);
    }
    m.addr = tree.map_reader(readers, grant)?;
    if grant != 0 && !super::readers::grant_live(grant) {
        // The claim ended while the mapping was made; its pages fault.
        mem::unmap(&tree, m.addr);
        return Err(EPERM);
    }
    m.len = tree.len();
    if let Err(e) = crate::syscall::window::copy_out(out, &*m) {
        mem::unmap(&tree, m.addr);
        return Err(e);
    }
    Ok(0)
}

/// Map the owner-visible reader counter without attaching another tree reader.
pub fn map_tree_readers(caller: &Caller, m: &mut MapTree, out: u64) -> Result<u64, i32> {
    let status = {
        let mut reg = REGISTRY.lock();
        if m.id == 0 {
            if !reg.is_compositor(caller) { return Err(EPERM); }
            reg.compositor_tree.as_ref().ok_or(EPERM)?.readers.clone()
        } else {
            reg.window(m.id, caller, who::owner)?.tree_readers.clone()
        }
    };
    m.addr = mem::map(&status, false)?;
    m.len = status.len();
    if let Err(e) = crate::syscall::window::copy_out(out, &*m) {
        mem::unmap(&status, m.addr);
        return Err(e);
    }
    Ok(0)
}

/// `CLAIM_COMPOSITOR` (root or the seat's owner, with no live claim): a new epoch, which each
/// window is told. The claim is held while its epoch is copied to `out`, and given up with its epoch
/// when that fails; only then is it told.
pub fn claim(caller: &Caller, c: &mut Claim, out: u64) -> Result<u64, i32> {
    let Some(admission) = crate::fs::devfs::seat::admit_current() else {
        return Err(EPERM);
    };
    let required = gpu_abi::context_flags::requirements(c.flags).ok_or(EINVAL as i32)?;
    if c.reserved != 0 {
        return Err(EINVAL);
    }
    sweep_dead_owners();
    // As much as a window's buffer has: the desktop's tree names the parts of each window.
    let tree = Mem::new(u64::from(limits::DEFAULT_TREE_KIB) * 1024)?;
    let tree_readers = Mem::new(mem::PAGE_BYTES)?;
    let epoch = {
        let mut reg = REGISTRY.lock();
        if reg.claim.is_some() {
            return Err(EBUSY);
        }
        // An assignment raises the seat's generation before it looks for the claim under this
        // lock, so a claim admitted before it either is found or is refused here.
        if !admission.holds() {
            return Err(EPERM);
        }
        reg.epoch += 1;
        reg.compositor_tree = Some(super::compositor_tree::ClaimTree::new(caller.tgid, tree, tree_readers));
        reg.claim = Some(Held {
            holder: caller.tgid,
            epoch: reg.epoch,
            ack: breengel_abi::CompositorAck::ZERO,
            first_serial: reg.present.serial,
            composites_base: super::status::completed(),
            grant: super::readers::grant_began(),
        });
        reg.epoch
    };
    c.epoch = epoch;
    if let Err(e) = crate::syscall::window::copy_out(out, &*c) {
        let ended = {
            let mut reg = REGISTRY.lock();
            let held = reg.claim.filter(|h| h.holder == caller.tgid && h.epoch == epoch);
            if held.is_some() {
                reg.claim = None;
                reg.compositor_tree = None;
                super::readers::grant_ended();
                if reg.epoch == epoch {
                    reg.epoch -= 1;
                }
            }
            held
        };
        // Another thread of the group may have mapped a tree or opened a presentation
        // descriptor through the claim meanwhile.
        if let Some(held) = ended {
            super::mem::revoke_claim(held.grant);
            super::events::completed();
        }
        return Err(e);
    }
    let woken = {
        let mut reg = REGISTRY.lock();
        // The new compositor's first composite covers the whole screen: what is on it now
        // was not composed by this claim.
        reg.present.request_full();
        let mut woken = Vec::new();
        let _ = woken.try_reserve_exact(reg.windows.len());
        for w in reg.windows.values_mut() {
            let mut ev = kernel_event(event_kind::COMPOSITOR_CHANGED);
            ev.epoch = epoch;
            w.ring.push(ev);
            woken.push(w.waits.clone());
        }
        woken
    };
    for waits in woken {
        waits.events.notify_all();
    }
    // Metadata authority and notifications do not depend on a renderer cache allocation.
    let _ = crate::gpu::prepare_window_renderer_for(caller.tgid, true, required);
    Ok(0)
}

/// The seat changed hands (`fs::devfs::seat`): a claim whose holder does not act as root ends, as
/// `RELEASE_COMPOSITOR` ends it, so each window is told `COMPOSITOR_CHANGED`.
pub fn seat_revoked() {
    // The registry lock is dropped before the process manager is taken.
    let Some(held) = REGISTRY.lock().claim else {
        return;
    };
    if crate::fs::devfs::seat::group_is_root(held.holder) {
        return;
    }
    let woken = {
        let mut reg = REGISTRY.lock();
        if !reg.claim.is_some_and(|c| c.holder == held.holder && c.epoch == held.epoch) {
            return;
        }
        end_claim(&mut reg)
    };
    super::mem::revoke_claim(held.grant);
    super::scene::invalidate(held.holder);
    claim_ended(woken);
}

/// `RELEASE_COMPOSITOR` (the compositor).
pub fn release(caller: &Caller) -> Result<u64, i32> {
    let (woken, grant) = {
        let mut reg = REGISTRY.lock();
        let Some(held) = reg.claim.filter(|c| c.holder == caller.tgid) else {
            return Err(EPERM);
        };
        (end_claim(&mut reg), held.grant)
    };
    super::mem::revoke_claim(grant);
    super::scene::invalidate(caller.tgid);
    claim_ended(woken);
    Ok(0)
}

/// `HOLD_EVIDENCE` (root, neither owner nor compositor): become the window's evidence holder.
pub fn hold_evidence(caller: &Caller, id: u64) -> Result<u64, i32> {
    let mut reg = REGISTRY.lock();
    let w = reg.window(id, caller, |owner, compositor, c| c.is_root() && !owner && !compositor)?;
    match w.holder {
        Some(h) if h != caller.tgid => Err(EBUSY),
        _ => {
            w.holder = Some(caller.tgid);
            Ok(0)
        }
    }
}

/// `READ_REMNANT` (the holder): the remnant's pixels and tree, as `CAPTURE` gives them.
pub fn read_remnant(caller: &Caller, c: &mut Capture) -> Result<u64, i32> {
    if !caller.is_root() {
        return Err(EPERM);
    }
    let (pixels, tree, tree_offset, tree_len, width, height, commit_id) = {
        let reg = REGISTRY.lock();
        let r = reg.remnants.get(&c.id).filter(|r| r.holder == caller.tgid).ok_or(ENOENT)?;
        (r.pixels.clone(), r.tree.clone(), r.tree_offset, r.tree_len, r.width, r.height, r.commit_id)
    };
    if c.dst_len < buffer_bytes(width, height) || (c.tree_dst != 0 && c.tree_len < tree_len) {
        return Err(EINVAL);
    }
    mem::probe_writable(c.dst, buffer_bytes(width, height))?;
    if c.tree_dst != 0 {
        mem::probe_writable(c.tree_dst, tree_len)?;
    }
    pixels_out(pixels.as_deref(), width, height, c.dst, None)?;
    if c.tree_dst != 0 {
        bytes_out(&tree, tree_offset, tree_len, c.tree_dst)?;
    }
    c.commit_id = commit_id;
    c.width = width;
    c.height = height;
    Ok(0)
}

/// `RELEASE_REMNANT` (the holder).
pub fn release_remnant(caller: &Caller, id: u64) -> Result<u64, i32> {
    if !caller.is_root() {
        return Err(EPERM);
    }
    let removed = {
        let mut reg = REGISTRY.lock();
        let removed = match reg.remnants.get(&id) {
            Some(r) if r.holder == caller.tgid => reg.remnants.remove(&id),
            _ => return Err(ENOENT),
        };
        // A capture of the remnant whose copy ends from here on waits for the frames.
        if let Some(p) = removed.as_ref().and_then(|r| r.pixels.as_ref()) { p.let_go(); }
        removed
    };
    if let Some(pixels) = removed.and_then(|r| r.pixels) {
        crate::gpu::window_targets::release([pixels])?;
    }
    Ok(0)
}

/// The thread group `tgid` has exited (`at_exit`) or exec'd: its windows go, kept as remnants
/// for their evidence holders on exit; its claim ends; on exit, the remnants it held and its
/// evidence registrations go too. A group with no part in the window system, as most are,
/// leaves the scene as it was, so the compositor is not woken to look at it.
pub fn group_gone(tgid: u64, at_exit: bool) {
    publish_ready();
    if !REGISTRY.lock().involves(tgid) {
        crate::gpu::window_targets::release_context(tgid);
        return;
    }
    super::scene::invalidate(tgid);
    let mut gone: [Option<Window>; limits::MAX_WINDOWS_PER_PROCESS] = [const { None }; limits::MAX_WINDOWS_PER_PROCESS];
    let mut freed: [Option<Remnant>; limits::MAX_REMNANTS] = [const { None }; limits::MAX_REMNANTS];
    let mut readers = None;
    let mut ended_grant = 0;
    // The room each evidence holder has under its `RLIMIT_AS`, read before the registry is
    // taken (the process manager is never taken under it). A remnant that does not fit is not
    // kept.
    let mut rooms = [(0, 0); limits::MAX_WINDOWS_PER_PROCESS];
    let mut holders = 0;
    if at_exit {
        {
            let reg = REGISTRY.lock();
            for holder in reg.windows.values().filter(|w| w.owner == tgid)
                .filter_map(|w| w.holder.filter(|&h| h != tgid))
            {
                if !rooms[..holders].iter().any(|&(known, _)| known == holder) {
                    rooms[holders].0 = holder;
                    holders += 1;
                }
            }
        }
        for (holder, room) in &mut rooms[..holders] {
            *room = room_of(*holder);
        }
    }
    {
        let mut reg = REGISTRY.lock();
        let mut slots = gone.iter_mut();
        loop {
            let id = reg.windows.values().find_map(|w| (w.owner == tgid).then_some(w.id));
            let Some(id) = id else { break; };
            if let Some(w) = reg.windows.remove(&id) {
                super::pipeline::record(17, w.id, w.owner, if at_exit { 1 } else { 2 });
                if w.registered { reg.geometry_changed(); }
                reg.present.uncover(w.present.shown);
                if at_exit {
                    if let Some(holder) = w.holder.filter(|&h| h != tgid) {
                        let kept = reg.remnants.values().filter(|r| r.holder == holder).count();
                        let pixels = w.front.map(|f| w.buffers[f].mem.clone());
                        let tree_len = w.tree_len();
                        let tree_offset = w.front.map_or(0, |f| f as u64 * tree_len);
                        let charge = pixels.as_ref().map_or(0, |m| m.len()) + w.tree.len();
                        let room = rooms[..holders].iter_mut().find(|(h, _)| *h == holder).map(|(_, room)| room);
                        if kept < limits::MAX_REMNANTS && room.as_ref().is_some_and(|room| charge <= **room) {
                            if let Some(room) = room {
                                *room -= charge;
                            }
                            let remnant = Remnant {
                                holder,
                                width: w.width,
                                height: w.height,
                                commit_id: w.front_commit,
                                pixels,
                                tree: w.tree.clone(),
                                tree_offset,
                                tree_len,
                                charge,
                            };
                            reg.remnants.insert_reserved(id, remnant);
                        }
                    }
                }
                *slots.next().expect("per-owner window limit") = Some(w);
            }
        }
        if let Some(held) = reg.claim.filter(|c| c.holder == tgid) {
            readers = Some(end_claim(&mut reg));
            ended_grant = held.grant;
        }
        if at_exit {
            let mut slots = freed.iter_mut();
            while let Some(id) = reg.remnants.iter().find(|(_, r)| r.holder == tgid).map(|(&id, _)| id) {
                *slots.next().expect("per-owner remnant limit") = reg.remnants.remove(&id);
            }
            for w in reg.windows.values_mut() {
                if w.holder == Some(tgid) {
                    w.holder = None;
                }
            }
        }
    }
    for w in gone.iter().flatten() {
        w.waits.acquire.notify_all();
        w.waits.events.notify_all();
    }
    // A process sharing the holder's address space outside its thread group keeps that space
    // after the holder exits or execs.
    if ended_grant != 0 {
        super::mem::revoke_claim(ended_grant);
    }
    if let Some(readers) = readers { claim_ended(readers); }
    crate::gpu::window_targets::release_context(tgid);
    drop(gone);
    drop(freed);
    super::scene::changed();
    // TODO(gpu-display): the retired software compositor restored the display here when its
    // owner exited; the GPU compositor's display ownership takes this over.
}

/// Bytes thread group `tgid` may still map under its `RLIMIT_AS`, 0 when it is gone.
fn room_of(tgid: u64) -> u64 {
    // Measured under the group's address space locks, after PROCESS_MANAGER.
    crate::memory::address_space::space_of(tgid).map_or(0, |space| {
        let mapping = space.read();
        let tables = space.tables();
        mapping
            .limits
            .get(crate::process::limits::AS)
            .soft
            .saturating_sub(crate::process::limits::mapped_bytes(&mapping, &tables))
    })
}

/// Destroy the windows of owners with no live thread left (a backstop for the exit hooks).
pub fn sweep_dead_owners() {
    let mut after = None;
    loop {
        let next = REGISTRY.lock().windows.values().map(|w| w.owner)
            .filter(|&owner| after.is_none_or(|last| owner > last)).min();
        let Some(tgid) = next else { break };
        after = Some(tgid);
        let dead = crate::process::with_process_manager(|m| {
            !m.iter_processes().any(|(pid, process)| {
                process.thread_group_id.unwrap_or(pid.as_u64()) == tgid && !process.is_terminated()
            })
        }).unwrap_or(false);
        if dead {
            group_gone(tgid, true);
        }
    }
}
