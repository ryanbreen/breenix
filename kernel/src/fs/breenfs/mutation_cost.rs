//! E24 coordinator 531(w): fixed, mount-wide mutation observations.
//! Collection updates atomic counters and monotonic timestamps.
//! Times include preemption and device waits; nested publication spans are
//! inclusive, so phase totals must not be added as if they were CPU time.
//! E24 coordinator 583(x10): max_ns is the mount-lifetime maximum completed
//! span, including time descheduled with exclusion held; it is not a case delta.
use core::fmt::{self, Write};
use core::sync::atomic::{fence, AtomicU64, Ordering};
use crate::block::{BlockDevice, BlockError};
#[cfg(not(test))]
use crate::block::HardwareDisk;

#[derive(Clone, Copy)]
pub(super) enum Op {
    Create,
    Link,
    Unlink,
    Rmdir,
    Rename,
    Setattr,
    Write,
    Resize,
    Writeback,
    Fsync,
    Commit,
    Xattr,
    Foreground,
}
#[derive(Clone, Copy)]
pub(super) enum Phase {
    Operation,
    Reservation,
    Edit,
    Publication,
    Wait,
    PrepareFiles,
    NextFilesView,
    WriteCached,
    DeviceFlush,
    MountExclusion,
    RetainOpen,
    ApplyTouches,
    DrainDirty,
    PrepareReap,
    Cleanup,
    Completion,
    MountExcluded,
    #[cfg(any(test, feature = "profile"))]
    ForegroundLockWait,
    #[cfg(any(test, feature = "profile"))]
    ForegroundMaterialize,
    // Write-path stages (BreenFS v2 design 7.2): entry checks before
    // admission, admission (mount lock, replay share, split mark), page
    // preparation, the inode edit, the copy into the cache and the
    // attribute snapshot.
    #[cfg(any(test, feature = "profile"))]
    WriteEntry,
    #[cfg(any(test, feature = "profile"))]
    WriteAdmit,
    #[cfg(any(test, feature = "profile"))]
    WritePages,
    #[cfg(any(test, feature = "profile"))]
    WriteInode,
    #[cfg(any(test, feature = "profile"))]
    WriteCopy,
    #[cfg(any(test, feature = "profile"))]
    WriteAttrs,
    // Front-end create and unlink pieces (BreenFS v2 design 7): the checks
    // up to the grant, the open-entry room, the overlay and journal update,
    // the new file's node and open entry, the edit's signal, and the
    // node, open-set and path-cache work after the namespace change.
    #[cfg(any(test, feature = "profile"))]
    FrontCheck,
    #[cfg(any(test, feature = "profile"))]
    FrontRoom,
    #[cfg(any(test, feature = "profile"))]
    FrontNamespace,
    #[cfg(any(test, feature = "profile"))]
    FrontNode,
    #[cfg(any(test, feature = "profile"))]
    FrontSignal,
    #[cfg(any(test, feature = "profile"))]
    FrontFinish,
}
/// The waits inside `Wait`, by what they wait for: a full front-end list's
/// freeze, space (a refusal while a generation is pending, or reservation
/// pressure's publication), a busy release view, and the dirty limit's
/// throttle. Their slots and the freeze reasons are statics, not fields of
/// `Costs`: a mount builds `Costs` in `mount_recovered`'s frame on the
/// ARM64 boot stack, and 2.7 KB more there hung the profile kernel's root
/// mount (rig check 6). With more than one mount they sum over mounts, so
/// only profile kernels have them: host tests and the simulator run many
/// mounts in one process, and a mount's report must not change under it.
#[cfg(feature = "profile")]
#[derive(Clone, Copy)]
pub(super) enum WaitSite {
    FrontFull,
    Space,
    ReleaseBusy,
    Dirty,
}
#[cfg(feature = "profile")]
const WAIT_SITES: &[&str] = &["wait-front-full", "wait-space", "wait-release-busy", "wait-dirty"];
#[cfg(feature = "profile")]
static SITE_SLOTS: [Slot; OPS.len() * WAIT_SITES.len()] = [const { Slot::new() }; OPS.len() * WAIT_SITES.len()];
#[cfg(feature = "profile")]
static FREEZES: Freezes = Freezes::new();
#[cfg(feature = "profile")]
pub(super) fn wait_site(op: Op, site: WaitSite) -> Span<'static> {
    let slot = &SITE_SLOTS[op as usize * WAIT_SITES.len() + site as usize];
    let start = now();
    slot.last_start_ns.fetch_max(start, Ordering::Relaxed);
    slot.started.fetch_add(1, Ordering::Release);
    Span { slot, start, #[cfg(test)] names: (OPS[op as usize], WAIT_SITES[site as usize]) }
}
#[cfg(feature = "profile")]
pub(super) fn freeze(freeze: Freeze) {
    FREEZES.record(freeze);
}
const OPS: &[&str] = &[
    "create",
    "link",
    "unlink",
    "rmdir",
    "rename",
    "setattr",
    "write",
    "resize",
    "writeback",
    "fsync",
    "commit",
    "xattr",
    "foreground",
];
const PHASES: &[&str] = &[
    "operation",
    "reservation",
    "inode-edit",
    "publication",
    "wait",
    "prepare-files",
    "next-files-view",
    "write-cached",
    "device-flush",
    "mount-exclusion",
    "retain-open",
    "apply-touches",
    "drain-dirty",
    "prepare-reap",
    "cleanup",
    "completion",
    "mount-excluded",
    #[cfg(any(test, feature = "profile"))]
    "foreground-lock-wait",
    #[cfg(any(test, feature = "profile"))]
    "foreground-materialize",
    #[cfg(any(test, feature = "profile"))]
    "write-entry",
    #[cfg(any(test, feature = "profile"))]
    "write-admit",
    #[cfg(any(test, feature = "profile"))]
    "write-pages",
    #[cfg(any(test, feature = "profile"))]
    "write-inode",
    #[cfg(any(test, feature = "profile"))]
    "write-copy",
    #[cfg(any(test, feature = "profile"))]
    "write-attrs",
    #[cfg(any(test, feature = "profile"))]
    "front-check",
    #[cfg(any(test, feature = "profile"))]
    "front-room",
    #[cfg(any(test, feature = "profile"))]
    "front-namespace",
    #[cfg(any(test, feature = "profile"))]
    "front-node",
    #[cfg(any(test, feature = "profile"))]
    "front-signal",
    #[cfg(any(test, feature = "profile"))]
    "front-finish",
];
/// Why each checkpoint froze (profile kernels): each
/// condition true at the freeze is counted, so one freeze can count under
/// several; with the changes the freeze moved off the front-end list and the
/// dirty bytes it took.
#[cfg(feature = "profile")]
pub(super) struct Freezes {
    counts: [AtomicU64; FREEZE_FIELDS.len()],
    last_ns: AtomicU64,
}
#[cfg(feature = "profile")]
const FREEZE_FIELDS: &[&str] = &[
    "n", "deadline", "background", "requested", "front_request", "grants_due", "reservation_pressure",
    "pressure", "orphans", "moved", "dirty_bytes",
];
#[cfg(feature = "profile")]
pub(super) struct Freeze {
    pub deadline: bool,
    pub background: bool,
    pub requested: bool,
    pub front_request: bool,
    pub grants_due: bool,
    pub reservation_pressure: bool,
    pub pressure: bool,
    pub orphans: bool,
    pub moved: u64,
    pub dirty_bytes: u64,
}
#[cfg(feature = "profile")]
impl Freezes {
    const fn new() -> Self {
        Self { counts: [const { AtomicU64::new(0) }; FREEZE_FIELDS.len()], last_ns: AtomicU64::new(0) }
    }
    pub fn record(&self, freeze: Freeze) {
        let values = [
            1, u64::from(freeze.deadline), u64::from(freeze.background), u64::from(freeze.requested),
            u64::from(freeze.front_request), u64::from(freeze.grants_due), u64::from(freeze.reservation_pressure),
            u64::from(freeze.pressure), u64::from(freeze.orphans), freeze.moved, freeze.dirty_bytes,
        ];
        for (count, value) in self.counts.iter().zip(values) {
            count.fetch_add(value, Ordering::Relaxed);
        }
        self.last_ns.store(now(), Ordering::Relaxed);
    }
    fn report(&self, mount: usize, root: u64, text: &mut impl Write) -> fmt::Result {
        write!(text, "freezes mount={mount} root={root}")?;
        for (name, count) in FREEZE_FIELDS.iter().zip(&self.counts) {
            write!(text, " {name}={}", count.load(Ordering::Relaxed))?;
        }
        writeln!(text, " last_ns={}", self.last_ns.load(Ordering::Relaxed))
    }
}
struct Slot {
    started: AtomicU64,
    completed: AtomicU64,
    total_ns: AtomicU64,
    max_ns: AtomicU64,
    last_start_ns: AtomicU64,
    last_end_ns: AtomicU64,
}
impl Slot {
    const fn new() -> Self {
        Self {
            started: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            total_ns: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
            last_start_ns: AtomicU64::new(0),
            last_end_ns: AtomicU64::new(0),
        }
    }
}
/// One refused reservation (E24 coordinator 621(y2)). Grants N are those
/// admission charges beyond the open generation's own, so they include a
/// frozen generation's grants until its install retires them.
pub(super) struct Refusal {
    pub generation: u64,
    /// Upper bound on the publications this refusal can wait for, or
    /// `generation` when there is no release to wait for.
    pub release_generation: u64,
    pub free: u64,
    pub reserve: u64,
    /// PENDING blocks and the oldest released_generation, from the installed view.
    pub pending: Option<(u64, u64)>,
    pub grants_next: u64,
    /// Charged grants beyond the open generation and the denied request.
    /// An estimate error has no ledger decision.
    pub accounting: Option<(u64, u64)>,
}
/// Receipts per installed generation, and the ring's size.
const REFUSALS_PER_PUBLICATION: u64 = 8;
const REFUSAL_RING: usize = 32;
const REFUSAL_FIELDS: usize = 10;
const UNREADABLE: u64 = u64::MAX;
struct RefusalSlot {
    // 0 while empty or being written; otherwise the receipt's sequence.
    seq: AtomicU64,
    fields: [AtomicU64; REFUSAL_FIELDS],
}
/// Written only by a holder of the mount's mutation lock; read without it.
struct Refusals {
    window: AtomicU64,
    in_window: AtomicU64,
    recorded: AtomicU64,
    slots: [RefusalSlot; REFUSAL_RING],
}
impl Refusals {
    const fn new() -> Self {
        Self {
            window: AtomicU64::new(0),
            in_window: AtomicU64::new(0),
            recorded: AtomicU64::new(0),
            slots: [const { RefusalSlot { seq: AtomicU64::new(0), fields: [const { AtomicU64::new(0) }; REFUSAL_FIELDS] } }; REFUSAL_RING],
        }
    }
}
pub(super) struct Costs {
    slots: [Slot; OPS.len() * PHASES.len()],
    refusals: Refusals,
    write_bytes: AtomicU64,
    flushes: AtomicU64,
}
impl Costs {
    pub fn new() -> Self {
        Self {
            slots: [const { Slot::new() }; OPS.len() * PHASES.len()],
            refusals: Refusals::new(),
            write_bytes: AtomicU64::new(0),
            flushes: AtomicU64::new(0),
        }
    }
    pub fn record_write(&self, bytes: usize) {
        self.write_bytes.fetch_add(bytes as u64, Ordering::Relaxed);
    }
    pub fn write_bytes(&self) -> u64 {
        self.write_bytes.load(Ordering::Relaxed)
    }
    /// The device flushes that checkpoints made. The journal counts its own.
    pub fn flushes(&self) -> u64 {
        self.flushes.load(Ordering::Relaxed)
    }
    /// Whether a refusal under installed `generation` gets a receipt: the
    /// first REFUSALS_PER_PUBLICATION per generation. Mount lock held.
    pub fn refusal_wanted(&self, generation: u64) -> bool {
        let refusals = &self.refusals;
        if refusals.window.load(Ordering::Relaxed) != generation {
            refusals.window.store(generation, Ordering::Relaxed);
            refusals.in_window.store(0, Ordering::Relaxed);
        }
        let taken = refusals.in_window.load(Ordering::Relaxed);
        if taken >= REFUSALS_PER_PUBLICATION {
            return false;
        }
        refusals.in_window.store(taken + 1, Ordering::Relaxed);
        true
    }
    /// Record a receipt that refusal_wanted admitted. Mount lock held.
    pub fn refusal(&self, op: Op, refusal: &Refusal) {
        let refusals = &self.refusals;
        let seq = refusals.recorded.load(Ordering::Relaxed) + 1;
        let slot = &refusals.slots[(seq as usize - 1) % REFUSAL_RING];
        let (pending, oldest) = refusal.pending.unwrap_or((UNREADABLE, UNREADABLE));
        let (grants_n, request) = refusal.accounting.unwrap_or((0, 0));
        let values = [op as u64, refusal.generation, refusal.release_generation, refusal.free,
            refusal.reserve, pending, oldest, grants_n, refusal.grants_next, request];
        // Seqlock: a reader that sees the same nonzero seq before and after
        // its loads has read one receipt whole.
        slot.seq.store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        for (field, value) in slot.fields.iter().zip(values) {
            field.store(value, Ordering::Relaxed);
        }
        slot.seq.store(seq, Ordering::Release);
        refusals.recorded.store(seq, Ordering::Relaxed);
    }
    fn report_refusals(&self, mount: usize, root: u64, text: &mut impl Write) -> fmt::Result {
        let mut kept = [(0u64, [0u64; REFUSAL_FIELDS]); REFUSAL_RING];
        let mut count = 0;
        for slot in &self.refusals.slots {
            let seq = slot.seq.load(Ordering::Acquire);
            if seq == 0 {
                continue;
            }
            let values = core::array::from_fn(|i| slot.fields[i].load(Ordering::Relaxed));
            fence(Ordering::Acquire);
            if slot.seq.load(Ordering::Relaxed) == seq {
                kept[count] = (seq, values);
                count += 1;
            }
        }
        let kept = &mut kept[..count];
        kept.sort_unstable_by_key(|(seq, _)| *seq);
        for (seq, v) in kept.iter() {
            write!(text, "admission_refusal mount={mount} root={root} seq={seq} op={} generation={} release_generation={} free={} reserve={} pending={} pending_oldest={}",
                OPS.get(v[0] as usize).copied().unwrap_or("unknown"), v[1], v[2], v[3], v[4],
                NumberOr(v[5]), NumberOr(v[6]))?;
            // A zero-block request cannot be denied by the ledger.
            if v[9] != 0 {
                writeln!(text, " grants_n={} grants_next={} request={}", v[7], v[8], v[9])?;
            } else {
                writeln!(text, " grants_n=unavailable grants_next={} request=unavailable reason=estimate", v[8])?;
            }
        }
        Ok(())
    }
    pub fn span(&self, op: Op, phase: Phase) -> Span<'_> {
        let slot = &self.slots[op as usize * PHASES.len() + phase as usize];
        let start = now();
        slot.last_start_ns.fetch_max(start, Ordering::Relaxed);
        slot.started.fetch_add(1, Ordering::Release);
        #[cfg(test)]
        super::super::preempt::context::observe(super::super::preempt::context::Event::Phase {
            op: OPS[op as usize], phase: PHASES[phase as usize], begin: true,
        });
        Span { slot, start, #[cfg(test)] names: (OPS[op as usize], PHASES[phase as usize]) }
    }
    pub fn device<'a>(&'a self, device: &'a dyn BlockDevice) -> PublicationDevice<'a> {
        PublicationDevice { device, costs: self }
    }
    /// Read-only transport through the existing filesystem state report.
    /// Concurrent slots are sampled independently; no mutation lock is taken.
    pub fn report(&self, mount: usize, root: u64, text: &mut impl Write) -> fmt::Result {
        for (i, slot) in self.slots.iter().enumerate() {
            report_slot(slot, mount, root, OPS[i / PHASES.len()], PHASES[i % PHASES.len()], text)?;
        }
        #[cfg(feature = "profile")]
        {
            for (i, slot) in SITE_SLOTS.iter().enumerate() {
                report_slot(slot, mount, root, OPS[i / WAIT_SITES.len()], WAIT_SITES[i % WAIT_SITES.len()], text)?;
            }
            FREEZES.report(mount, root, text)?;
        }
        self.report_refusals(mount, root, text)
    }
}
fn report_slot(slot: &Slot, mount: usize, root: u64, op: &str, phase: &str, text: &mut impl Write) -> fmt::Result {
    let completed = slot.completed.load(Ordering::Acquire);
    let started = slot.started.load(Ordering::Acquire);
    if started == 0 {
        return Ok(());
    }
    writeln!(text, "mutation_cost mount={mount} root={root} op={op} phase={phase} started={started} completed={completed} total_ns={} last_start_ns={} last_end_ns={} max_ns={}",
        slot.total_ns.load(Ordering::Relaxed), slot.last_start_ns.load(Ordering::Relaxed),
        slot.last_end_ns.load(Ordering::Relaxed), slot.max_ns.load(Ordering::Relaxed))
}
/// A receipt field that prints `unreadable` for a failed PENDING read.
struct NumberOr(u64);
impl fmt::Display for NumberOr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0 == UNREADABLE { f.write_str("unreadable") } else { write!(f, "{}", self.0) }
    }
}
/// Publication-local view: retain backend identity and native batch calls.
/// Only the synchronous device flush call is timed, after cache admission.
pub(super) struct PublicationDevice<'a> {
    device: &'a dyn BlockDevice,
    costs: &'a Costs,
}
impl BlockDevice for PublicationDevice<'_> {
    #[cfg(not(test))]
    fn is_read_only(&self) -> bool { self.device.is_read_only() }
    #[cfg(not(test))]
    fn hardware_disk(&self) -> Option<HardwareDisk> { self.device.hardware_disk() }
    fn stacked(&self) -> bool { self.device.stacked() }
    fn identity(&self) -> usize { self.device.identity() }
    fn block_size(&self) -> usize { self.device.block_size() }
    fn max_single_write_bytes(&self) -> usize { self.device.max_single_write_bytes() }
    fn max_write_window_bytes(&self) -> usize { self.device.max_write_window_bytes() }
    fn num_blocks(&self) -> u64 { self.device.num_blocks() }
    fn read_block(&self, block: u64, out: &mut [u8]) -> Result<(), BlockError> {
        self.device.read_block(block, out)
    }
    fn read_blocks(&self, block: u64, count: usize, out: &mut [u8]) -> Result<(), BlockError> {
        self.device.read_blocks(block, count, out)
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        self.device.write_block(block, bytes)
    }
    fn write_blocks(&self, block: u64, count: usize, bytes: &[u8]) -> Result<(), BlockError> {
        self.device.write_blocks(block, count, bytes)
    }
    fn start_write(&self, block: u64, bytes: &[u8]) -> Result<Option<crate::block::WriteTicket>, BlockError> {
        self.device.start_write(block, bytes)
    }
    fn finish_write(&self, ticket: crate::block::WriteTicket) -> Result<(), BlockError> {
        self.device.finish_write(ticket)
    }
    fn max_started_write_bytes(&self) -> usize { self.device.max_started_write_bytes() }
    fn flush(&self) -> Result<(), BlockError> {
        let _flush = self.costs.span(Op::Commit, Phase::DeviceFlush);
        self.device.flush()?;
        self.costs.flushes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}
pub(super) struct Span<'a> {
    slot: &'a Slot,
    start: u64,
    #[cfg(test)]
    names: (&'static str, &'static str),
}
impl Drop for Span<'_> {
    fn drop(&mut self) {
        #[cfg(test)]
        super::super::preempt::context::observe(super::super::preempt::context::Event::Phase {
            op: self.names.0, phase: self.names.1, begin: false,
        });
        let end = now();
        self.slot
            .total_ns
            .fetch_add(end.saturating_sub(self.start), Ordering::Relaxed);
        self.slot.max_ns.fetch_max(end.saturating_sub(self.start), Ordering::Relaxed);
        self.slot.last_end_ns.fetch_max(end, Ordering::Relaxed);
        self.slot.completed.fetch_add(1, Ordering::Release);
    }
}
pub(super) fn now() -> u64 {
    #[cfg(test)]
    {
        // Host tests leave the kernel clock unset. The simulator installs
        // virtual time, which must include a parked writer's modeled wait.
        let now = super::monotonic_ns();
        if now != 0 {
            return now;
        }
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64 + 1
    }
    #[cfg(not(test))]
    super::monotonic_ns()
}
