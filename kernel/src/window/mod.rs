//! The window interface, version 2 (`docs/gui/breengel.md` sections 17 to 19).
//!
//! One registry, under one lock, holds every window: its buffer set and their states (free,
//! front, retired), the commit protocol's bases and damage log, the window's geometry, its
//! event ring, the compositor claim and the evidence holders' remnants. Nothing is copied to
//! or from user memory, and nothing waits, while the registry lock is held: pixel copies run
//! outside it on buffers held by a pin, and waits use each window's own wait queues.
//!
//! No path in this module writes to the serial log or any other kernel output (section 17.5).

mod compositor_tree;
mod damage_union;
mod event_admission;
pub mod events;
pub mod mem;
pub mod readers;
pub mod ops;
pub mod policy;
pub mod pipeline;
pub mod pacing;
pub mod present;
pub mod scene;
pub mod status;
pub mod status_pages;

use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use crate::gpu::rows::Rows;

use breengel_abi::errno::{EPERM, ESRCH};
use breengel_abi::{limits, Meta, Rect};

use crate::irq_safe_mutex::IrqSafeMutex;
use crate::task::waitqueue::WaitQueue;

use mem::Mem;
use crate::gpu::window_targets::Target;

/// The process making a call: the thread, its thread group (the owner identity a window
/// records) and its effective uid.
#[derive(Clone, Copy, Debug)]
pub struct Caller {
    pub tid: u64,
    pub tgid: u64,
    pub euid: crate::fs::attrs::Kuid,
    /// CAP_SYS_ADMIN over the first user namespace, whose the screen is.
    pub admin: bool,
}

impl Caller {
    pub fn current() -> Result<Caller, i32> {
        let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
        crate::process::with_process_manager(|manager| {
            manager.find_process_by_thread(tid).map(|(pid, process)| Caller {
                tid,
                tgid: process.thread_group_id.unwrap_or(pid.as_u64()),
                euid: process.cred.euid,
                admin: process.cred.has(crate::process::capability::SYS_ADMIN, crate::process::user_ns::Over::First),
            })
        })
        .flatten()
        .ok_or(ESRCH)
    }

    /// Whether the caller administers the windows of others: CAP_SYS_ADMIN, which
    /// root has until it gives it up.
    pub fn is_root(&self) -> bool {
        self.admin
    }
}

/// Where a buffer is in the commit protocol (section 17.3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufState {
    /// Owned by the client.
    Free,
    /// Committed and immutable: the window's newest pixels.
    Front,
    /// Replaced, but still read by a composite, a capture copy or a replay.
    Retired,
}

/// One buffer of a window's set.
pub struct Buffer {
    /// Never reused; pins name their buffer by it.
    pub uid: u64,
    /// Advances before each writable acquisition, independently of completed GPU generations.
    pub write_incarnation: u64,
    pub draining: bool,
    pub mem: Arc<Target>,
    /// The owner's GPU resource handle.
    pub addr: u64,
    pub state: BufState,
    /// Handed out by ACQUIRE and not committed since.
    pub acquired: bool,
    /// Taken by an ACQUIRE that is still replaying into it: neither free nor committable.
    pub replaying: bool,
    /// A COMMIT of this buffer is between its checks and its publication.
    pub committing: bool,
    /// The commit id whose pixels the buffer holds, 0 for none.
    pub base: u64,
    /// Composites, captures and replays reading the buffer now.
    pub pins: u32,
}

/// A commit's damage, in window coordinates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Damage {
    Rects(Vec<Rect>),
    Full,
}

impl Damage {
    pub fn none() -> Damage {
        Damage::Rects(Vec::new())
    }

    pub fn is_empty(&self) -> bool {
        matches!(self, Damage::Rects(r) if r.iter().all(|r| r.is_empty()))
    }

    pub fn try_add(&mut self, other: &Damage) -> Result<(), i32> {
        match (&mut *self, other) {
            (Damage::Full, _) => {}
            (_, Damage::Full) => *self = Damage::Full,
            (Damage::Rects(mine), Damage::Rects(theirs)) => {
                let added = theirs.iter().filter(|r| !r.is_empty());
                mine.try_reserve(added.clone().count()).map_err(|_| breengel_abi::errno::ENOMEM)?;
                mine.extend(added.copied());
                if mine.len() > limits::MAX_DAMAGE {
                    let b = bounds(mine);
                    mine.clear();
                    mine.push(b);
                }
            }
        }
        Ok(())
    }


}

/// The bounding rectangle of `rects` (none empty).
pub fn bounds(rects: &[Rect]) -> Rect {
    let mut it = rects.iter().filter(|r| !r.is_empty());
    let Some(first) = it.next() else {
        return Rect::default();
    };
    let (mut x0, mut y0) = (first.x as i64, first.y as i64);
    let (mut x1, mut y1) = (x0 + first.w as i64, y0 + first.h as i64);
    for r in it {
        x0 = x0.min(r.x as i64);
        y0 = y0.min(r.y as i64);
        x1 = x1.max(r.x as i64 + r.w as i64);
        y1 = y1.max(r.y as i64 + r.h as i64);
    }
    Rect::new(x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32)
}

/// A window's wait queues, shared with the threads waiting on them, so a wait outlives the
/// window's destruction.
pub struct Waits {
    /// ACQUIRE waiting for a free buffer.
    pub acquire: WaitQueue,
    /// READ_EVENTS and the event descriptor waiting for an event.
    pub events: Arc<WaitQueue>,
    /// COMMIT, COMMIT_NO_CHANGE and RESIZE waiting for the window's commit gate.
    pub gate: WaitQueue,
}

pub struct Pending {
    pub uid: u64,
    pub commit_id: u64,
    pub pixel_gen: u64,
    pub damage: Damage,
    pub meta: Meta,
    pub seal: crate::gpu::window_targets::Seal,
}

/// One window.
pub struct Window {
    pub id: u64,
    /// The owner's thread group id: its kernel identity.
    pub owner: u64,
    pub registered: bool,
    pub title: [u8; limits::MAX_TITLE],
    pub title_len: usize,
    pub width: u32,
    pub height: u32,
    pub buffers: Vec<Buffer>,
    /// Captures copying each buffer index's tree page now: a buffer whose tree page is being
    /// copied is not handed out, which would make that page writable, even after a resize
    /// has replaced the buffer the capture pinned.
    pub tree_pins: [u32; limits::MAX_BUFFERS as usize],
    pub tree: Arc<Mem>,
    pub tree_readers: Arc<Mem>,
    pub tree_addr: u64,
    pub tree_kib: u32,
    /// Index into `buffers` of the front, if any commit has been made.
    pub front: Option<usize>,
    /// The newest commit id (COMMIT and COMMIT_NO_CHANGE alike), 0 before the first.
    pub commit_id: u64,
    pub accepted_id: u64,
    pub accepted_pixel_gen: u64,
    pub pending: Option<Pending>,
    pub acquire_error: bool,
    pub failed_publications: u64,
    /// The commit whose pixels the front holds.
    pub front_commit: u64,
    pub pixel_gen: u64,
    /// The damage of the window's last `limits::DAMAGE_LOG` pixel commits, oldest first.
    pub log: VecDeque<(u64, Damage)>,
    /// The newest pixel commit that has left the log, 0 for none.
    pub log_floor: u64,
    pub x: i32,
    pub y: i32,
    pub z: u32,
    /// `breengel_abi::geometry_flags` bits.
    pub geometry: u32,
    pub meta: Meta,
    pub ring: events::Ring,
    pub waits: Arc<Waits>,
    /// The root process holding this window's evidence, if any.
    pub holder: Option<u64>,
    /// A COMMIT, COMMIT_NO_CHANGE or RESIZE is between its checks and its publication. They
    /// take turns, so each knows the commit id and pixel generation it will publish, and
    /// copies them out, before it publishes anything.
    pub gate: bool,
    pub present: present::WindowPresent,
}

impl Window {
    pub fn stride(&self) -> u32 {
        self.width * 4
    }

    /// Bytes of one buffer's tree page: buffer `i`'s starts `i * tree_len()` into `tree`.
    pub fn tree_len(&self) -> u64 {
        self.tree_kib as u64 * 1024
    }

    /// The buffer with pin key `uid`.
    pub fn buffer_mut(&mut self, uid: u64) -> Option<&mut Buffer> {
        self.buffers.iter_mut().find(|b| b.uid == uid)
    }

    /// Whether the window must be on screen: registered, visible and not minimized.
    pub fn presentation_required(&self) -> bool {
        use breengel_abi::geometry_flags::{MINIMIZED, VISIBLE};
        self.registered && self.geometry & VISIBLE != 0 && self.geometry & MINIMIZED == 0
    }

    /// The window on screen, `(x, y, w, h)`, when presentation-required.
    pub fn screen_rect(&self) -> Option<Rect> {
        self.presentation_required()
            .then(|| Rect::new(self.x, self.y, self.width as i32, self.height as i32))
    }
}

/// The compositor claim (section 18).
#[derive(Clone, Copy, Debug)]
pub struct Claim {
    pub holder: u64,
    pub epoch: u64,
    pub ack: breengel_abi::CompositorAck,
    pub first_serial: u64,
    pub composites_base: u64,
    /// What the holder maps and opens through this claim depends on (`readers::grant_began`).
    pub grant: u64,
}

/// A dead owner's last front and tree, kept for its evidence holder (section 17.3).
pub struct Remnant {
    pub holder: u64,
    pub width: u32,
    pub height: u32,
    pub commit_id: u64,
    pub pixels: Option<Arc<Target>>,
    pub tree: Arc<Mem>,
    /// Where in `tree` the front buffer's tree page starts, and its length.
    pub tree_offset: u64,
    pub tree_len: u64,
    /// Bytes charged to the holder's `RLIMIT_AS`.
    pub charge: u64,
}

pub struct Registry {
    pub compositor_tree: Option<compositor_tree::ClaimTree<Arc<Mem>>>,
    pub windows: Rows<u64, Window>,
    pub next_window: u64,
    pub next_uid: u64,
    pub claim: Option<Claim>,
    pub epoch: u64,
    pub remnants: Rows<u64, Remnant>,
    pub scene_version: u64,
    pub present: present::State,
    pub snapshot: Option<scene::Reservation>,
    pub cursor: breengel_abi::Cursor,
}

impl Registry {
    const fn new() -> Registry {
        Registry {
            compositor_tree: None,
            windows: Rows::new(),
            next_window: 1,
            next_uid: 1,
            claim: None,
            epoch: 0,
            remnants: Rows::new(),
            scene_version: 1,
            present: present::State::new(),
            snapshot: None,
            cursor: breengel_abi::Cursor { shape: 5, visible: 0, x: 0, y: 0 },
        }
    }

    pub fn geometry_changed(&mut self) {
        self.scene_version = self.scene_version.checked_add(1).expect("window scene version exhausted");
    }

    /// Whether thread group `tgid` has anything here that ends with it: a window, a remnant or
    /// a window it holds as evidence, the compositor claim, or the reserved scene.
    pub fn involves(&self, tgid: u64) -> bool {
        self.windows.values().any(|w| w.owner == tgid || w.holder == Some(tgid))
            || self.remnants.values().any(|r| r.holder == tgid)
            || self.claim.is_some_and(|c| c.holder == tgid)
            || self.snapshot.as_ref().is_some_and(|s| s.owner == tgid)
    }

    pub fn is_compositor(&self, caller: &Caller) -> bool {
        self.claim.is_some_and(|c| c.holder == caller.tgid)
    }

    /// The window `id` and whether `caller` may use it: `allow` is told whether the caller
    /// is the owner and whether it is the compositor. ENOENT for a stale id, EPERM when
    /// `allow` refuses.
    pub fn window(
        &mut self,
        id: u64,
        caller: &Caller,
        allow: impl FnOnce(bool, bool, &Caller) -> bool,
    ) -> Result<&mut Window, i32> {
        let compositor = self.is_compositor(caller);
        let w = self
            .windows
            .get_mut(&id)
            .ok_or(breengel_abi::errno::ENOENT)?;
        if allow(w.owner == caller.tgid, compositor, caller) {
            Ok(w)
        } else {
            Err(EPERM)
        }
    }

    pub fn uid(&mut self) -> u64 {
        let uid = self.next_uid;
        self.next_uid += 1;
        uid
    }

    /// The rows each table keeps room for through op 6's release, when either holds more:
    /// `windows` its rows, since a window's creation reserves its row and inserts it in one
    /// hold; `remnants` its rows and one per live window, the room each window's creation
    /// reserved for the remnant its holder's exit inserts without allocating.
    fn spare_room(&self) -> Option<(usize, usize)> {
        let windows = self.windows.len();
        let remnants = self.remnants.len() + windows;
        (self.windows.capacity() > windows || self.remnants.capacity() > remnants).then_some((windows, remnants))
    }

    /// Move both tables into the rooms `release_spare` made; answers the storage that leaves.
    fn swap_rooms(&mut self, (windows, remnants): (usize, usize), rooms: (Rows<u64, Window>, Rows<u64, Remnant>))
        -> (Rows<u64, Window>, Rows<u64, Remnant>) {
        (self.windows.swap_room(rooms.0, windows), self.remnants.swap_room(rooms.1, remnants))
    }
}

/// Op 6 (RELEASE_CACHES): give back the room a peak of windows left in the registry's tables,
/// so a suite's memory readings count the windows and remnants held, not the most a case
/// held at once. The rooms are allocated before the registry is taken and the old storage
/// is freed after it, as the registry's rule requires. False when an allocation fails or the
/// tables changed in between: the release is incomplete, and op 6 answers EAGAIN.
pub fn release_spare() -> bool {
    let Some(keep) = REGISTRY.lock().spare_room() else { return true };
    let (Ok(windows), Ok(remnants)) = (Rows::with_room(keep.0), Rows::with_room(keep.1)) else { return false };
    let mut reg = REGISTRY.lock();
    if reg.spare_room() != Some(keep) {
        drop(reg);
        return false;
    }
    let left = reg.swap_rooms(keep, (windows, remnants));
    let complete = reg.spare_room().is_none();
    drop(reg);
    drop(left);
    complete
}

/// The registry. Taken for short sections only: no user copy, allocation of frames, wait or
/// process-manager acquisition happens while it is held.
pub static REGISTRY: IrqSafeMutex<Registry> = IrqSafeMutex::new(Registry::new());

/// The most buffer and remnant rows `/proc/breenix/frames` lists; the rest count as omitted.
const CENSUS_BUFFERS: usize = 256;
const CENSUS_REMNANTS: usize = 128;

/// Cold metadata snapshot; copy identities/counts without cloning pixel owners. The rows
/// are copied under the registry into `scratch` and written after it, so the frames
/// report takes no heap block (#3714).
pub(crate) fn write_ownership_census(
    text: &mut dyn core::fmt::Write,
    scratch: &mut crate::fs::procfs::report::Scratch<'_>,
) -> core::fmt::Result {
    let (buffer_capacity, remnant_capacity) = {
        let reg = REGISTRY.lock();
        (reg.windows.values().map(|w| w.buffers.len()).sum::<usize>().min(CENSUS_BUFFERS), reg.remnants.len().min(CENSUS_REMNANTS))
    };
    let mut buffers = scratch.rows(buffer_capacity);
    let mut remnants = scratch.rows(remnant_capacity);
    let counts = {
        let reg = REGISTRY.lock();
        'windows: for (&id, w) in reg.windows.iter() {
            for b in &w.buffers {
                if !buffers.push((id, w.owner, b.uid, b.mem.handle(), Arc::strong_count(&b.mem), b.pins, b.state)) {
                    break 'windows;
                }
            }
        }
        for (&id, r) in reg.remnants.iter() {
            if !remnants.push((id, r.holder, r.pixels.as_ref().map_or(0, |p| p.handle()),
                r.pixels.as_ref().map_or(0, Arc::strong_count))) {
                break;
            }
        }
        (reg.windows.len(), reg.remnants.len(), reg.claim.map(|c| c.holder),
            reg.windows.values().map(|w| w.buffers.len()).sum::<usize>())
    };
    let (buffers, remnants) = (buffers.as_slice(), remnants.as_slice());
    writeln!(text, "window-owners counts={counts:?} omitted_buffers={} omitted_remnants={}",
        counts.3.saturating_sub(buffers.len()), counts.1.saturating_sub(remnants.len()))?;
    for &(id, owner, uid, handle, refs, pins, state) in buffers {
        writeln!(text, "window-buffer window={id} owner={owner} uid={uid} handle={handle} refs={refs} pins={pins} state={state:?}")?;
    }
    for &(id, holder, handle, refs) in remnants {
        writeln!(text, "window-remnant window={id} holder={holder} handle={handle} refs={refs}")?;
    }
    Ok(())
}

/// The authority rules of section 17.4, as `allow` arguments of `Registry::window`.
pub mod who {
    use super::Caller;

    pub fn owner(owner: bool, _: bool, _: &Caller) -> bool {
        owner
    }
    pub fn compositor(_: bool, compositor: bool, _: &Caller) -> bool {
        compositor
    }
    pub fn owner_compositor_or_root(owner: bool, compositor: bool, caller: &Caller) -> bool {
        owner || compositor || caller.is_root()
    }
}

/// A thread is leaving: when it is the last running thread of its group, the group's windows
/// are destroyed (kept as remnants for their evidence holders), its compositor claim ends,
/// and the remnants it holds are freed. Called at the top of both exit paths, before the row
/// becomes a zombie its parent can reap, with no lock held.
pub fn thread_exit(thread_id: u64) {
    let Some((tgid, last)) = crate::process::with_process_manager(|manager| {
        let (pid, process) = manager.find_process_by_thread(thread_id)?;
        let tgid = process.thread_group_id.unwrap_or(pid.as_u64());
        let others_running = manager.thread_group_peer_ids(pid).any(|peer| {
            manager.get_process(peer).is_some_and(|row| {
                !row.is_terminated() && !row.exit_started && row.group_end_status.is_none()
            })
        });
        Some((tgid, !others_running))
    })
    .flatten() else {
        return;
    };
    if last {
        ops::group_gone(tgid, true);
    }
}

/// The row `pid` is exiting by a kill or fault (`process::exit_process_and_retire`).
pub fn row_exit(pid: crate::process::ProcessId) {
    let Some((tgid, last)) = crate::process::with_process_manager(|manager| {
        let process = manager.get_process(pid)?;
        let tgid = process.thread_group_id.unwrap_or(pid.as_u64());
        let others_running = manager.thread_group_peer_ids(pid).any(|peer| {
            manager.get_process(peer).is_some_and(|row| {
                !row.is_terminated() && !row.exit_started && row.group_end_status.is_none()
            })
        });
        Some((tgid, !others_running))
    })
    .flatten() else {
        return;
    };
    if last {
        ops::group_gone(tgid, true);
    }
}

/// The calling thread's group has replaced its program image: its windows are destroyed.
/// Its address space is new, so nothing is unmapped.
pub fn exec_done_current() {
    if let Ok(caller) = Caller::current() {
        ops::group_gone(caller.tgid, false);
    }
}

/// Registry charges beyond the caller's mapped tree pages: tree mapping holes and remnants.
/// GPU target backing is reserved by the GPU core. PROCESS_MANAGER held.
pub fn charged_bytes(tgid: u64, vmas: &crate::memory::vma_index::VmaIndex) -> u64 {
    let reg = REGISTRY.lock();
    let remnants: u64 = reg.remnants.values().filter(|r| r.holder == tgid).map(|r| r.charge).sum();
    let unmapped: u64 = reg
        .windows
        .values()
        .filter(|w| w.owner == tgid)
        // Reader-status storage is kernel bookkeeping. An owner-requested
        // read-only projection counts through its VMA, not as guest tree backing.
        .map(|w| mem::unmapped_len(&w.tree, w.tree_addr, vmas))
        .sum();
    remnants + unmapped
}
