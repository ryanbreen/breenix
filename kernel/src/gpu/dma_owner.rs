// Live native DMA ownership. Metadata holds no reference to the allocation.
use alloc::vec::Vec;
use core::fmt::Write;
use core::panic::Location;

#[derive(Clone, Copy)]
struct Record {
    site: &'static Location<'static>,
    owner: &'static str,
    resource: u32,
    context: u32,
    pages: usize,
}

/// The most records `write_census` copies out of the registry.
const CENSUS_RECORDS: usize = 256;
struct Registry {
    slots: Vec<Option<Record>>,
    free: Vec<usize>,
}
static LIVE: crate::irq_safe_mutex::IrqSafeMutex<Registry> = crate::irq_safe_mutex::IrqSafeMutex::new(Registry { slots: Vec::new(), free: Vec::new() });

pub struct Allocation(usize);
impl Allocation {
    // Metadata grows with real allocations, rather than adding a DMA quota.
    #[track_caller]
    pub fn new(pages: usize, owner: &'static str) -> Option<Self> {
        let mut live = LIVE.lock();
        let slot = if let Some(slot) = live.free.pop() { slot } else {
            live.slots.try_reserve(1).ok()?;
            // Reserve a return slot now: Drop must not allocate metadata.
            let spare = live.slots.len() + 1 - live.free.len();
            live.free.try_reserve(spare).ok()?;
            let slot = live.slots.len();
            live.slots.push(None);
            slot
        };
        live.slots[slot] = Some(Record { site: Location::caller(), owner, resource: 0, context: 0, pages });
        Some(Self(slot))
    }

    pub fn identify(&self, owner: &'static str, resource: u32, context: u32) {
        if let Some(r) = LIVE.lock().slots[self.0].as_mut() {
            r.owner = owner;
            if resource != 0 { r.resource = resource; }
            if context != 0 { r.context = context; }
        }
    }
}
impl Drop for Allocation {
    fn drop(&mut self) {
        let mut live = LIVE.lock();
        live.slots[self.0] = None;
        live.free.push(self.0);
    }
}

/// Op 6 (RELEASE_CACHES): keep the registry's room for its live records and no more. The
/// slots past the last live record go, and the return list keeps the slots below it, so a
/// drop still pushes without allocating. Without it the room stayed at the most records
/// ever live: the R240 gpu suite's coverage-spans-corpus case took the slots past 16,384
/// (1,310,720 bytes at 40 bytes each, its return list beside them), and every reading after
/// it counted them (boot 20261211T223450Z-metal: 438 pages short). False when the smaller
/// allocation fails; the registry then keeps its storage.
/// claim-lint:ok: tools/gpu-host-tests/tests/dma_owner.rs op_6_gives_back_the_registry_room_past_its_live_records.
pub fn release_spare() -> bool {
    let mut live = LIVE.lock();
    let keep = live.slots.iter().rposition(Option::is_some).map_or(0, |last| last + 1);
    if live.slots.capacity() == keep && live.free.capacity() == keep {
        return true;
    }
    let (mut slots, mut free) = (Vec::new(), Vec::new());
    if slots.try_reserve_exact(keep).is_err() || free.try_reserve_exact(keep).is_err() {
        return false;
    }
    slots.extend_from_slice(&live.slots[..keep]);
    free.extend(live.free.iter().copied().filter(|&slot| slot < keep));
    let old = (core::mem::replace(&mut live.slots, slots), core::mem::replace(&mut live.free, free));
    drop(live);
    drop(old);
    true
}

/// `/proc/breenix/frames`' `gpu-dma` rows: the live allocations grouped by site, owner,
/// resource and context. The first `CENSUS_RECORDS` records are copied under the
/// registry into `scratch` and grouped after it, so the frames report takes no heap block
/// (#3714); the pages of the records past them count as `omitted_pages`.
pub fn write_census(text: &mut dyn Write, scratch: &mut crate::fs::procfs::report::Scratch<'_>) -> core::fmt::Result {
    let capacity = LIVE.lock().slots.len().min(CENSUS_RECORDS);
    let mut snapshot = scratch.rows(capacity);
    let (mut pages, mut count, mut omitted_pages) = (0, 0, 0);
    {
        let live = LIVE.lock();
        for r in live.slots.iter().flatten() {
            pages += r.pages;
            count += 1;
            if !snapshot.push(*r) {
                omitted_pages += r.pages;
            }
        }
    }
    let key = |r: &Record| (r.site.file(), r.site.line(), r.site.column(), r.owner, r.resource, r.context);
    let snapshot = snapshot.as_mut_slice();
    snapshot.sort_unstable_by_key(key);
    writeln!(text, "gpu-dma pages={pages} allocations={count} omitted_pages={omitted_pages}")?;
    let mut rest = &snapshot[..];
    while let Some(first) = rest.first() {
        let same = rest.iter().take_while(|r| key(r) == key(first)).count();
        let group_pages: usize = rest[..same].iter().map(|r| r.pages).sum();
        let file = first.site.file().strip_prefix("kernel/src/").unwrap_or(first.site.file());
        writeln!(text, "gpu-dma owner={} resource={} context={} pages={} site={}:{}",
            first.owner, first.resource, first.context, group_pages, file, first.site.line())?;
        rest = &rest[same..];
    }
    Ok(())
}
