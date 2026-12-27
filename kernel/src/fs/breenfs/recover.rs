//! Eight-slot recovery and abandoned publication cleanup (design 2.5).
use super::preempt::preemption_point;
use super::{
    recovery_service as service,
    btree::{self, NodeStore},
    commit::{self, DeviceStore, Error},
    format::{
        self, BlockPtr, Key, NodeHeader, Root, Superblock,
        BLOCK_SIZE, NODE_SIZE,
    },
    ordered::OrderedSet,
};
use crate::block::BlockDevice;
use alloc::{boxed::Box, vec::Vec};

/// Small failure receipt, kept out of the on-disk and syscall error formats.
pub(crate) struct Failure {
    pub(crate) error: Error,
    pub(crate) stage: &'static str,
    pub(crate) block: Option<u64>,
    pub(crate) expected: &'static str,
    pub(crate) uuids: Option<([u8; 16], [u8; 16])>,
}

impl Failure {
    pub(crate) fn new(error: Error, stage: &'static str, block: impl Into<Option<u64>>, expected: &'static str) -> Self {
        Self { error, stage, block: block.into(), expected, uuids: None }
    }
}

impl core::fmt::Display for Failure {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(out, "stage={} block={:?}", self.stage, self.block)?;
        if let Some((expected, found)) = self.uuids {
            write!(out, " expected_uuid={:032x} found_uuid={:032x}",
                u128::from_be_bytes(expected), u128::from_be_bytes(found))
        } else {
            write!(out, " expected={} found={:?}", self.expected, self.error)
        }
    }
}

pub fn recover(device: &dyn BlockDevice, writable: bool) -> Result<Superblock, Error> {
    recover_detailed(device, writable, None).map_err(|failure| failure.error)?.into_superblock(writable)
}

/// `recover` with the caller's cap on a below-R0 evaluation (DEV-251(1), DEV-259).
/// The kernel's own mounts use `EVALUATION_CAP_NS` on the monotonic clock.
pub fn recover_within(device: &dyn BlockDevice, writable: bool, expired: &dyn Fn() -> bool)
    -> Result<Superblock, Error> {
    recover_capped(device, writable, None, Some(expired)).map_err(|failure| failure.error)?.into_superblock(writable)
}

/// The chosen cut precedes repair, journal replay and orphan cleanup.
#[derive(Default)]
pub struct Recovery {
    pub selected: u64,
    pub repair: bool,
    /// Files that had no name left, and that a program had open when the file
    /// system was last shut down, were deleted: a clean one can have them.
    pub deleted: bool,
    pub replay: bool,
    pub records: u64,
}

pub struct Recovered {
    pub recovery: Recovery,
    pub(crate) superblock: Superblock,
    pub(crate) journal_rejected: bool,
}

impl Recovered {
    pub(crate) fn into_superblock(self, require_writable: bool) -> Result<Superblock, Error> {
        if require_writable && self.journal_rejected {
            return Err(Error::ReadOnly);
        }
        Ok(self.superblock)
    }
}

/// The cap on a below-R0 schedule evaluation at writable mount (DEV-251(1), DEV-259).
pub const EVALUATION_CAP_NS: u64 = 2_000_000_000;

/// The kernel's cap, measured from this call. A build without the kernel
/// clock (the host tools) has no cap.
fn kernel_cap() -> impl Fn() -> bool {
    #[cfg(any(target_os = "none", target_os = "breenix"))]
    {
        let now = || {
            let (seconds, nanos) = crate::time::get_monotonic_time_ns();
            seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
        };
        let started = now();
        move || now().saturating_sub(started) >= EVALUATION_CAP_NS
    }
    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    {
        || false
    }
}

/// What the selection walk counted in the chosen cut's SPACE tree.
#[derive(Default)]
struct Census {
    roots: usize,
    /// The level of the last ROOT's FS tree, or 0 when it is read-only.
    fs_height: u64,
    free_blocks: u64,
    free_units: u64,
    /// A ROOT or FREE record the counts could not decode.
    unread: bool,
}

impl Census {
    /// DEV-251(1), DEV-259(3a): a single-ROOT cut whose FREE stock holds R0,
    /// the cleanup service's floor, mounts writable without evaluating a
    /// schedule. Below R only recovery's first COW edit and the cleanup
    /// service allocate: releases stop at R, and an orphan no release
    /// priced (found at mount, or unlinked while open) is the service's
    /// (#3571 review). The service installs only cuts that hold R0, so a
    /// cut it leaves passes this same test. A count that disagrees
    /// with the superblock leaves the decision to the evaluator, which
    /// refuses it.
    fn holds_service_floor(&self, sb: &Superblock) -> bool {
        if self.unread || self.free_blocks != sb.free_blocks {
            return false;
        }
        super::reserve::single_root_service_floor(self.fs_height, u64::from(sb.space_root.level))
            .is_ok_and(|floor| self.free_blocks >= floor.blocks.max(4) && self.free_units >= floor.units.max(1))
    }
}

/// Count `sb`'s ROOT and FREE records. A missing or invalid journal REF
/// disqualifies the slot; an unreadable count is left to the evaluator.
fn count_census(device: &dyn BlockDevice, sb: &Superblock) -> Result<Option<Census>, Error> {
    let mut counted = Census::default();
    let journal = sb.journal();
    let mut journal_matched = journal.is_none();
    scan_space(&DeviceStore(device), sb, |key, value| {
        if key.item_type == format::ROOT {
            counted.roots += 1;
            match Root::decode(value) {
                Ok(root) if root.flags & 1 == 0 => counted.fs_height = u64::from(root.root.level),
                Ok(_) => counted.fs_height = 0,
                Err(_) => counted.unread = true,
            }
        } else if key.item_type == format::FREE && key.object == super::space::FREE_OBJECT {
            match format::Free::decode(value) {
                Ok(free) => {
                    counted.free_blocks = counted.free_blocks.saturating_add(free.length);
                    counted.free_units = counted.free_units.saturating_add(free.length / 4);
                }
                Err(_) => counted.unread = true,
            }
        } else if journal.is_some_and(|j| key == j.ref_key()) {
            journal_matched = format::JournalFields::matches_ref(value, sb.generation);
        }
        Ok(())
    })?;
    Ok(journal_matched.then_some(counted))
}

fn report_journal_rejection(block: u64, generation: u64, reason: &str) {
    #[cfg(any(target_os = "none", target_os = "breenix"))]
    crate::serial_println!("[breenfs] skipped generation {generation} in slot block {block}: {reason}; read-only recovery");
    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    let _ = (block, generation, reason);
}

/// The device's readers, for a writable recovery that commits while other
/// mounts of the device may be reading (E2 design 7.1, review M4 on #3310).
pub(crate) struct Readers<'a> {
    /// The device's oldest pinned generation, or u64::MAX: the orphan
    /// commits promote PENDING space only up to it, as a mount's do.
    pub(crate) reuse_bound: &'a alloc::sync::Arc<core::sync::atomic::AtomicU64>,
    /// Each orphan commit's superblock, published as the newest before the
    /// next commit opens, so a reader pins a generation no later
    /// preparation has passed.
    pub(crate) published: &'a dyn Fn(&Superblock),
}

pub(crate) fn recover_detailed(
    device: &dyn BlockDevice,
    writable: bool,
    readers: Option<Readers<'_>>,
) -> Result<Recovered, Failure> {
    recover_capped(device, writable, readers, None)
}

/// Recovery with an optional caller cap for a below-R evaluation; without
/// one, the kernel's own `EVALUATION_CAP_NS` starts when evaluation does.
fn recover_capped(
    device: &dyn BlockDevice,
    writable: bool,
    readers: Option<Readers<'_>>,
    expired: Option<&dyn Fn() -> bool>,
) -> Result<Recovered, Failure> {
    let total = commit::partition_blocks(device)
        .map_err(|e| Failure::new(e, "geometry", None, "supported-sector-size-and-length"))?;
    let mut slots = Vec::new();
    let mut invalid = Vec::new();
    // Eight superblock slots at most, in room taken before any read.
    slots.try_reserve_exact(8).and_then(|()| invalid.try_reserve_exact(8))
        .map_err(|e| Failure::new(no_memory(e), "superblock-read", None, "readable-slot"))?;
    let mut uuid = None;
    let mut journal_rejected = false;
    for ring in 0..2 {
        // Ring B is at the end of the volume, not of its partition.
        let volume = if ring == 0 { total } else { volume_blocks(device, total, &slots) };
        for slot in 0..4 {
            let block = commit::slot_block(volume, ring, slot);
            let bytes = read_slot(device, block)?;
            let sb = match format::decode_superblock_slot(&bytes, total, ring, slot) {
                Ok(sb) => sb,
                Err(format::SlotError::JournalBounds { generation }) => {
                    journal_rejected = true;
                    report_journal_rejection(block, generation, "invalid journal bounds");
                    continue;
                }
                Err(format::SlotError::Invalid(_)) => {
                    if bytes.iter().any(|&b| b != 0) {
                        invalid.push((block, slot));
                    }
                    continue;
                }
            };
            if let Some(expected) = uuid.filter(|&u| u != sb.fs_uuid) {
                let mut failure = Failure::new(Error::UuidMismatch, "superblock-uuid", block, "matching-uuid");
                failure.uuids = Some((expected, sb.fs_uuid));
                return Err(failure);
            }
            uuid = Some(sb.fs_uuid);
            slots.push((block, sb));
        }
    }
    slots.sort_by(|a, b| b.1.generation.cmp(&a.1.generation));
    let mut chosen: Option<(u64, Superblock)> = None;
    let mut rejected = invalid.first().map(|&(block, _)| block);
    let mut census = Census::default();
    for (block, sb) in &slots {
        if let Some((_, selected)) = &chosen {
            if sb.generation < selected.generation {
                break;
            }
            // A differing journal mirror would be overwritten by repair.
            // Identical journal fields and SPACE pointers share one walk.
            if sb.journal().is_none()
                || (sb.journal() == selected.journal() && sb.space_root == selected.space_root)
            {
                continue;
            }
        }
        match count_census(device, sb) {
            Ok(Some(counted)) if chosen.is_none() => {
                census = counted;
                chosen = Some((*block, sb.clone()));
            }
            Ok(Some(_)) => {}
            Ok(None) => {
                journal_rejected = true;
                rejected = Some(*block);
                report_journal_rejection(*block, sb.generation, "missing or invalid journal REF");
            }
            Err(Error::InvalidGeneration) => rejected = Some(sb.space_root.addr),
            Err(e) => return Err(Failure::new(e, "space-tree", sb.space_root.addr, "readable-roots")),
        }
    }
    let (chosen_block, mut chosen) = chosen.ok_or_else(|| Failure::new(Error::NoGeneration, "generation", rejected, "valid-generation"))?;
    let mut recovery = Recovery { selected: chosen.generation, ..Recovery::default() };
    if writable && !journal_rejected {
        if chosen.ro_compat & !format::RO_COMPAT_KNOWN != 0 {
            return Err(Failure::new(Error::ReadOnly, "writable-features", chosen_block, "writable-features"));
        }
        // D10-1R (DEV-240(2), DEV-251(1), DEV-259(3a)): a cut with one ROOT
        // is writable when its FREE stock holds R0, the floor the cleanup
        // service keeps, with no schedule evaluated; its orphan and TRIM
        // work is the writer's bounded service. Below R0 it is writable only
        // when the bounded service certifies, within the cap, a
        // non-decreasing schedule that restores R0. Decide before any
        // write, including slot repair (DEV-225(4a)).
        let price = |chosen: &Superblock, census: &Census| -> Result<Option<service::Certificate>, Failure> {
            if census.roots != 1 || census.holds_service_floor(chosen) {
                return Ok(None);
            }
            let cap = kernel_cap();
            let certificate = service::evaluate_within(device, chosen, &service::single_root_price,
                expired.unwrap_or(&cap))
                .map_err(|error| service_failure(error, "recovery-evaluate", chosen.space_root.addr))?;
            report_evaluation(chosen, &certificate);
            Ok(Some(certificate))
        };
        let mut single_root = census.roots == 1;
        let mut certificate = price(&chosen, &census)?;
        let certified_from = chosen.generation;
        let mut changed = false;
        let write = |block, bytes: &[u8]| commit::write(device, block, bytes)
            .map_err(|e| Failure::new(e, "superblock-repair", block, "writable-slot"));
        // Torn publication can leave garbage in an otherwise unused slot.
        // Once M is validated, discard these unusable copies too. M's slot
        // is restored directly below, without an intervening erasure.
        for (block, slot) in invalid {
            if slot != chosen.slot {
                write(block, &[0; BLOCK_SIZE])?;
                changed = true;
            }
        }
        for (block, sb) in &slots {
            if sb.generation > chosen.generation {
                write(*block, &[0; BLOCK_SIZE])?;
                changed = true;
            }
        }
        // A crash during publication can leave M in just one ring. Restore its
        // companion before orphan reclaim or the caller can publish a commit.
        let repaired = repair_rings(device, &chosen, &slots)?;
        // The receipts below name M, whose companion this restored, not the
        // M+1 a journal replay commits before they print (DEV-357(3d)).
        #[cfg(any(test, target_os = "none", target_os = "breenix"))]
        let restored = (chosen.slot, chosen.generation);
        changed |= repaired.contains(&true);
        recovery.repair = changed;
        if mark_partition_end(device, total, &chosen)? || changed {
            device.flush().map_err(|_| Failure::new(Error::EIO, "superblock-flush", None, "durable-repair"))?;
        }
        // The journal's entries apply on top of M and are committed as M+1
        // before the cleanup service opens its first transaction.
        let space = chosen.space_root.addr;
        if chosen.incompat & format::INCOMPAT_JOURNAL != 0 {
            let (replayed, done) = super::journal_apply::replay(device, chosen)
                .map_err(|error| Failure::new(error, "journal-replay", space, "replayable-journal"))?;
            recovery.replay = done.entries != 0;
            recovery.records = done.records;
            chosen = replayed;
        }
        // If replay committed M+1, the cleanup service starts from M+1
        // and its certificate is priced there
        // (review Minor 2 on #3594). M's decision above still refused an
        // uncertifiable cut before any write.
        if chosen.generation != certified_from {
            let census = count_census(device, &chosen).and_then(|census| census.ok_or(Error::InvalidGeneration))
                .map_err(|error| Failure::new(error, "space-tree", chosen.space_root.addr, "readable-roots-and-journal-ref"))?;
            single_root = census.roots == 1;
            certificate = price(&chosen, &census)?;
        }
        if let Some(readers) = &readers {
            (readers.published)(&chosen);
        }
        #[cfg(any(test, target_os = "none", target_os = "breenix"))]
        for (ring, repaired) in ['A', 'B'].into_iter().zip(repaired) {
            if repaired {
                report_repair(ring, restored.0, restored.1);
            }
        }
        if let Some(certificate) = certificate {
            let bound = || readers.as_ref().map_or(u64::MAX, |readers| {
                readers.reuse_bound.load(core::sync::atomic::Ordering::Acquire)
            });
            let space = chosen.space_root.addr;
            recovery.deleted = !certificate.receipts().is_empty();
            service::replay(device, &mut chosen, &certificate, bound, &service::single_root_price, |sb, _| {
                if let Some(readers) = &readers {
                    (readers.published)(sb);
                }
            })
            .map_err(|error| service_failure(error, "recovery-commit", space))?;
            return Ok(Recovered { superblock: chosen, journal_rejected, recovery });
        }
        if single_root {
            return Ok(Recovered { superblock: chosen, journal_rejected, recovery });
        }
        let before = chosen.generation;
        chosen = reclaim_orphans(device, chosen, &readers)?;
        recovery.deleted = chosen.generation != before;
    }
    Ok(Recovered { superblock: chosen, journal_rejected, recovery })
}

fn read_slot(device: &dyn BlockDevice, block: u64) -> Result<Vec<u8>, Failure> {
    commit::read(device, block, BLOCK_SIZE)
        .map_err(|e| Failure::new(e, "superblock-read", block, "readable-slot"))
}

/// How many blocks the volume has, which can be fewer than its partition's.
/// Its ring A says so (`slots`). Without one, the last valid copy for ring B in
/// the partition does: it is where its own size puts it, or a mark at the
/// partition's end (`mark_partition_end`). Generations do not decide, as an older
/// volume can have left higher ones before this one's ring B.
#[inline(never)]
fn volume_blocks(device: &dyn BlockDevice, partition: u64, slots: &[(u64, Superblock)]) -> u64 {
    if let Some((_, sb)) = slots.iter().max_by_key(|(_, sb)| sb.generation) {
        return sb.total_blocks;
    }
    // Fewer than four spare blocks have no room for a mark, and leave a part of
    // ring B itself among the last four.
    for block in (partition - 7..partition).rev() {
        // A block that cannot be read says nothing. If it is in ring B, the
        // read of that ring reports it.
        let Ok(bytes) = read_slot(device, block) else { continue };
        let slot = bytes[41];
        let Ok(sb) = format::decode_superblock_slot(&bytes, partition, 1, slot) else { continue };
        if [sb.total_blocks, partition].iter().any(|&total| commit::slot_block(total, 1, slot) == block) {
            return sb.total_blocks;
        }
    }
    partition
}

/// Clear the superblocks that an older volume left after the end of this one,
/// among the partition's last four blocks, so that `volume_blocks` never takes
/// them for this volume's. If all four are spare, leave a copy of M there, which
/// says the volume's size if ring A is lost. One is enough, as the size stays.
/// Nothing is written if one of them has anything but a superblock, or cannot be
/// read. Whether it wrote.
#[inline(never)]
fn mark_partition_end(device: &dyn BlockDevice, partition: u64, chosen: &Superblock) -> Result<bool, Failure> {
    let room = partition - chosen.total_blocks >= 4;
    let mut marked = false;
    let mut stale = [false; 4];
    for slot in 0..4 {
        let block = commit::slot_block(partition, 1, slot);
        if block < chosen.total_blocks {
            continue;
        }
        let Ok(bytes) = read_slot(device, block) else { return Ok(false) };
        if bytes.iter().all(|&b| b == 0) {
            continue;
        }
        if !bytes.starts_with(b"BREENFSS") {
            return Ok(false);
        }
        let marks = |sb: Superblock| sb.fs_uuid == chosen.fs_uuid && sb.total_blocks == chosen.total_blocks;
        if room && format::decode_superblock_slot(&bytes, partition, 1, slot).is_ok_and(marks) {
            marked = true;
        } else {
            stale[slot as usize] = true;
        }
    }
    let write = |slot, bytes: &[u8]| {
        let block = commit::slot_block(partition, 1, slot);
        commit::write(device, block, bytes)
            .map_err(|e| Failure::new(e, "superblock-repair", block, "writable-slot"))
    };
    for slot in (0..4).filter(|&slot| stale[slot as usize]) {
        write(slot, &[0; BLOCK_SIZE])?;
    }
    if room && !marked {
        let mut copy = chosen.clone();
        copy.ring = 1;
        write(chosen.slot, &copy.encode())?;
    }
    Ok((room && !marked) || stale.contains(&true))
}

/// The receipt of a restored ring copy, which the aimed power cut's recovery
/// check reads (scripts/metal/metal-boot).
#[cfg(any(test, target_os = "none", target_os = "breenix"))]
fn report_repair(ring: char, slot: u8, generation: u64) {
    #[cfg(any(target_os = "none", target_os = "breenix"))]
    crate::serial_println!("\n[breenfs] recovered-superblock ring={} slot={} generation={}", ring, slot, generation);
    #[cfg(test)]
    measurement::REPAIRS.with(|repairs| repairs.borrow_mut().push((ring, slot, generation)));
}

/// Host checks: the ring repairs this thread's recoveries reported.
#[cfg(test)]
pub mod measurement {
    use alloc::vec::Vec;
    std::thread_local! {
        pub(super) static REPAIRS: core::cell::RefCell<Vec<(char, u8, u64)>> =
            const { core::cell::RefCell::new(Vec::new()) };
    }
    /// The (ring, slot, generation) of each repair reported since the last call.
    pub fn take_repairs() -> Vec<(char, u8, u64)> {
        REPAIRS.with(|repairs| core::mem::take(&mut *repairs.borrow_mut()))
    }
}

/// Write M's copy into each ring that lacks it; returns which rings were
/// written. Out of line: the 4 KiB encoding stays off the recovery frame,
/// which is live on the boot stack under journal replay and orphan reclaim.
#[inline(never)]
fn repair_rings(device: &dyn BlockDevice, chosen: &Superblock, slots: &[(u64, Superblock)])
    -> Result<[bool; 2], Failure>
{
    let mut repaired = [false; 2];
    for ring in 0..2 {
        let mut copy = chosen.clone();
        copy.ring = ring;
        if !slots.iter().any(|(_, sb)| *sb == copy) {
            let block = commit::slot_block(chosen.total_blocks, ring, chosen.slot);
            commit::write(device, block, &copy.encode())
                .map_err(|e| Failure::new(e, "superblock-repair", block, "writable-slot"))?;
            repaired[ring as usize] = true;
        }
    }
    Ok(repaired)
}

/// Resume committed orphan work before exposing a writable mount, deleting a
/// ROOT's orphans whole only when that fits; otherwise they stay recorded
/// for the mounted writer, and the mount is exposed (DEV-268(1)). Out of
/// line: the root mount recovers on the boot stack (64 KiB), and this
/// files view and committer must not sit under the recovery service.
#[inline(never)]
fn reclaim_orphans(
    device: &dyn BlockDevice,
    mut chosen: Superblock,
    readers: &Option<Readers<'_>>,
) -> Result<Superblock, Failure> {
    let space = chosen.space_root.addr;
    let items = space_items(&DeviceStore(device), &chosen)
        .map_err(|e| Failure::new(e, "orphan-roots", space, "readable-roots"))?;
    let mut roots = Vec::new();
    roots.try_reserve_exact(items.iter().filter(|(k, _)| k.item_type == format::ROOT).count())
        .map_err(|e| Failure::new(no_memory(e), "orphan-roots", space, "valid-root-item"))?;
    for (k, v) in items.into_iter().filter(|(k, _)| k.item_type == format::ROOT) {
        let root = Root::decode(&v)
            .map_err(|e| Failure::new(e.into(), "orphan-roots", space, "valid-root-item"))?;
        roots.push((k.offset, root));
    }
    for (id, root) in roots {
        if root.flags & 1 != 0 { continue; }
        // Descendants outside the ORPHAN range are verified on demand.
        // Do not turn mount recovery into a whole-filesystem scrub.
        let orphan_failure = |error, stage, expected| Failure::new(error, stage, root.root.addr, expected);
        // A pending trim (TRIM item) is consistent as it stands: reads
        // stop at the recorded size and growth finishes the trim first.
        // The mounted writer's publications continue it, parking a
        // refused batch, so recovery reclaims orphans only (review M6).
        if !btree::range_limit(
            &DeviceStore(device), root.root,
            super::ops::key(super::ops::ORPHAN_OBJECT, format::ORPHAN, 0),
            super::ops::key(super::ops::ORPHAN_OBJECT, format::ORPHAN, u64::MAX),
            1,
        ).map_err(|error| orphan_failure(error.into(), "orphan-scan", "readable-orphan-range"))?.is_empty()
        {
            let (mut files, mut committer) = orphan_view(device, &chosen, id)
                .map_err(|error| orphan_failure(orphan_error(error), "orphan-open", "valid-files-view"))?;
            if let Some(readers) = readers {
                files.set_reuse_bound(readers.reuse_bound.clone());
            }
            // DEV-268(1): a deletion that does not fit is not attempted. The
            // orphans stay recorded and owed, and the mount is exposed.
            let Some(reclaimed) = files
                .fsync_reclaiming(device, &mut committer)
                .map_err(|error| orphan_failure(orphan_error(error), "orphan-commit", "durable-reclaim"))?
            else { continue };
            chosen = reclaimed;
            if let Some(readers) = readers {
                (readers.published)(&chosen);
            }
        }
    }
    Ok(chosen)
}

/// The files view and committer one ROOT's orphan deletion runs with, on
/// the heap. Out of line: built in place, they would stay in
/// `reclaim_orphans`' frame on the boot stack while the commit runs below.
#[inline(never)]
#[allow(clippy::type_complexity)]
fn orphan_view<'d>(device: &'d dyn BlockDevice, chosen: &Superblock, id: u64)
    -> Result<(Box<super::ops::Files<'d, DeviceStore<'d>>>, Box<commit::Committer>), super::ops::Error>
{
    let files = super::ops::Files::new(DeviceStore(device), chosen, id, true)?;
    let files = Box::try_new(files).map_err(|_| super::ops::Error::ENOMEM)?;
    let committer = Box::try_new(commit::Committer::new(chosen.clone())).map_err(|_| super::ops::Error::ENOMEM)?;
    Ok((files, committer))
}

/// The evaluation's work and in-kernel heap high-water mark on the serial
/// console (DEV-250(4)). Out of line, off the boot stack's recovery frame.
#[inline(never)]
fn report_evaluation(chosen: &Superblock, certificate: &service::Certificate) {
    #[cfg(any(target_os = "none", target_os = "breenix"))]
    {
        let work = certificate.work();
        crate::serial_println!(
            "\n[breenfs] recovery-evaluation generation={} receipts={} heap_peak_bytes={} meter_peak_bytes={}",
            chosen.generation, certificate.receipts().len(), work.heap_peak_bytes, work.peak_bytes);
    }
    #[cfg(not(any(target_os = "none", target_os = "breenix")))]
    let _ = (chosen, certificate);
}

/// Distinguish a space refusal from a failed scan or replay.
fn service_failure(error: service::Error, stage: &'static str, block: u64) -> Failure {
    let (error, stage, expected) = match error {
        service::Error::RecoverySpace => (Error::EIO, "recovery-space", "certified-cleanup"),
        service::Error::Deadline => (Error::EIO, "recovery-space", "certified-within-cap"),
        service::Error::Memory => (no_memory(()), stage, "certified-cleanup"),
        service::Error::Tree(error) => (tree_error(error), stage, "readable-cleanup"),
        service::Error::Commit(error) => (error, stage, "durable-cleanup"),
        service::Error::Pinned(_) | service::Error::Stale | service::Error::Invalid | service::Error::Limit => (Error::EIO, stage, "certified-cleanup"),
    };
    Failure::new(error, stage, block, expected)
}

fn orphan_error(error: super::ops::Error) -> Error {
    match error {
        super::ops::Error::Metadata(failure) => Error::NodeRead(failure),
        // A refused copy is not corruption (E1-15 review M5).
        super::ops::Error::ENOMEM => no_memory(()),
        _ => Error::EIO,
    }
}

fn node<S: NodeStore>(
    store: &S,
    sb: &Superblock,
    ptr: BlockPtr,
    tree: u8,
    limit: u64,
) -> Result<(NodeHeader, Vec<u8>), Error> {
    if ptr.level >= 8
        || ptr.generation == 0
        || ptr.generation > limit
        || ptr.addr < 20
        || ptr
            .addr
            .checked_add(4)
            .is_none_or(|n| n > sb.total_blocks - 4)
    {
        return Err(Error::InvalidGeneration);
    }
    let bytes = store.get(ptr.addr).map_err(tree_error)?;
    if bytes.len() != NODE_SIZE {
        return Err(Error::InvalidGeneration);
    }
    let h = NodeHeader::decode(&bytes).map_err(|_| Error::InvalidGeneration)?;
    if (h.addr, h.generation, h.level, h.tree, h.fs_uuid)
        != (ptr.addr, ptr.generation, ptr.level, tree, sb.fs_uuid)
        || ptr.csum != u32::from_le_bytes(bytes[8..12].try_into().unwrap())
    {
        return Err(Error::InvalidGeneration);
    }
    let width = if h.level == 0 { 21 } else { 37 };
    if 48 + usize::from(h.nitems) * width > NODE_SIZE
        || (h.level > 0 && (h.nitems == 0 || h.nitems > 441))
    {
        return Err(Error::InvalidGeneration);
    }
    Ok((h, bytes))
}
/// Walk SPACE to find ROOT pointers. This is mount recovery, not a full scrub:
/// ROOT tree root blocks are checked here; FS descendants are checked on read.
pub(crate) fn space_items<S: NodeStore>(
    store: &S,
    sb: &Superblock,
) -> Result<Vec<(Key, Vec<u8>)>, Error> {
    let mut out = Vec::new();
    scan_space(store, sb, |key, value| {
        out.try_reserve(1).map_err(no_memory)?;
        out.push((key, format::copied(value).map_err(Error::from)?));
        Ok(())
    })?;
    Ok(out)
}

/// Verify the SPACE topology and decode each leaf once. Bounds follow the
/// descent, as in point lookup, and the checked ROOT pointers retain their
/// independent FS identity and generation checks.
fn scan_space<S: NodeStore>(
    store: &S,
    sb: &Superblock,
    mut visit: impl FnMut(Key, &[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    let mut todo = Vec::new();
    todo.try_reserve(1).map_err(no_memory)?;
    todo.push((sb.space_root, sb.generation, None, None));
    // A fallible set: a refusal here is OutOfMemory, not a kernel abort.
    let mut seen = OrderedSet::new();
    while let Some((ptr, limit, lower, upper)) = todo.pop() {
        preemption_point();
        if !seen.try_insert(ptr.addr).map_err(no_memory)? {
            return Err(Error::InvalidGeneration);
        }
        let (header, bytes) = node(store, sb, ptr, 2, limit)?;
        let decoded = btree::decode_verified_node::<false>(&bytes, ptr).map_err(tree_error)?;
        btree::check_bounds(&decoded, lower.is_none(), lower, upper).map_err(tree_error)?;
        todo.try_reserve(decoded.children.len()).map_err(no_memory)?;
        for (i, entry) in decoded.children.iter().enumerate() {
            todo.push((
                BlockPtr {
                    addr: entry.child_addr,
                    generation: entry.child_generation,
                    csum: entry.child_csum,
                    level: header.level - 1,
                },
                header.generation,
                Some(entry.key),
                decoded.children.get(i + 1).map(|next| next.key).or(upper),
            ));
        }
        for (key, value) in &decoded.items {
            preemption_point();
            if key.item_type == format::ROOT {
                let root = Root::decode(value).map_err(|error| match error {
                    format::Error::NoMemory => Error::from(error),
                    _ => Error::InvalidGeneration,
                })?;
                node(store, sb, root.root, 1, sb.generation)?;
            }
            visit(*key, value)?;
        }
    }
    Ok(())
}

/// The heap refused memory recovery needs, before its next write (E1-15).
fn no_memory<T>(_: T) -> Error {
    Error::BlockRead(crate::block::BlockError::OutOfMemory)
}

fn tree_error(error: btree::Error) -> Error {
    match error {
        btree::Error::Read(failure) if failure.cause != btree::ReadCause::Verification => Error::NodeRead(failure),
        btree::Error::Store => Error::EIO,
        _ => Error::InvalidGeneration,
    }
}
