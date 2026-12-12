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
/// Records per chunk of registry storage. A live record keeps its chunk; op 6 frees the rest.
const CHUNK: usize = 64;

/// One chunk's records, allocated when a record first lands in it. `live` counts its records.
struct Chunk {
    records: Vec<Option<Record>>,
    live: usize,
}

struct Registry {
    chunks: Vec<Chunk>,
    /// No chunk below this one has a free slot.
    open: usize,
}
static LIVE: crate::irq_safe_mutex::IrqSafeMutex<Registry> = crate::irq_safe_mutex::IrqSafeMutex::new(Registry { chunks: Vec::new(), open: 0 });

/// A live record's place: `chunk * CHUNK + slot`. The handle keeps it, so a record stays in its slot.
pub struct Allocation(usize);
impl Allocation {
    // Metadata grows with real allocations, rather than adding a DMA quota.
    #[track_caller]
    pub fn new(pages: usize, owner: &'static str) -> Option<Self> {
        let mut live = LIVE.lock();
        let live = &mut *live;
        let mut chunk = live.open;
        while chunk < live.chunks.len() && live.chunks[chunk].live == CHUNK {
            chunk += 1;
        }
        if chunk == live.chunks.len() {
            live.chunks.try_reserve(1).ok()?;
            live.chunks.push(Chunk { records: Vec::new(), live: 0 });
        }
        let room = &mut live.chunks[chunk];
        if room.records.is_empty() {
            room.records.try_reserve_exact(CHUNK).ok()?;
            room.records.resize(CHUNK, None);
        }
        let slot = room.records.iter().position(Option::is_none)?;
        room.records[slot] = Some(Record { site: Location::caller(), owner, resource: 0, context: 0, pages });
        room.live += 1;
        live.open = chunk;
        Some(Self(chunk * CHUNK + slot))
    }

    pub fn identify(&self, owner: &'static str, resource: u32, context: u32) {
        if let Some(r) = LIVE.lock().chunks[self.0 / CHUNK].records[self.0 % CHUNK].as_mut() {
            r.owner = owner;
            if resource != 0 { r.resource = resource; }
            if context != 0 { r.context = context; }
        }
    }
}
impl Drop for Allocation {
    // A drop only clears its record: it takes and frees no heap block.
    fn drop(&mut self) {
        let mut live = LIVE.lock();
        let chunk = self.0 / CHUNK;
        let room = &mut live.chunks[chunk];
        room.records[self.0 % CHUNK] = None;
        room.live -= 1;
        live.open = live.open.min(chunk);
    }
}

/// Op 6 (RELEASE_CACHES): keep the registry's room for its live records and no more. Each
/// chunk with no live record is freed, and the chunk list ends at the last live one. A live
/// record keeps only its own chunk, wherever it sits: records never move, and a record taken
/// after a burst can land in a chunk the burst used. Without this the room stayed at the
/// most records ever live: the R240 gpu suite's coverage-spans-corpus case took more than
/// 16,384 (1,310,720 bytes of 40-byte slots, a return list beside them), and every reading
/// after it counted them (boot 20261211T223450Z-metal: 438 pages short). Keeping the room up
/// to the last live record still left 304 pages short in boot 20261212T010129Z-metal. False
/// when the shorter chunk list cannot be allocated; the empty chunks are still freed.
/// claim-lint:ok: tools/gpu-host-tests/tests/dma_owner.rs and dma_owner_lasting.rs.
pub fn release_spare() -> bool {
    let mut live = LIVE.lock();
    let live = &mut *live;
    for room in live.chunks.iter_mut().filter(|room| room.live == 0) {
        room.records = Vec::new();
    }
    let keep = live.chunks.iter().rposition(|room| room.live != 0).map_or(0, |last| last + 1);
    live.chunks.truncate(keep);
    live.open = live.open.min(keep);
    if live.chunks.capacity() == keep {
        return true;
    }
    let mut chunks = Vec::new();
    if chunks.try_reserve_exact(keep).is_err() {
        return false;
    }
    chunks.extend(live.chunks.drain(..));
    live.chunks = chunks;
    true
}

/// `/proc/breenix/frames`' `gpu-dma` rows: the live allocations grouped by site, owner,
/// resource and context. The first `CENSUS_RECORDS` records are copied under the
/// registry into `scratch` and grouped after it, so the frames report takes no heap block
/// (#3714); the pages of the records past them count as `omitted_pages`.
pub fn write_census(text: &mut dyn Write, scratch: &mut crate::fs::procfs::report::Scratch<'_>) -> core::fmt::Result {
    let capacity = LIVE.lock().chunks.iter().map(|room| room.live).sum::<usize>().min(CENSUS_RECORDS);
    let mut snapshot = scratch.rows(capacity);
    let (mut pages, mut count, mut omitted_pages) = (0, 0, 0);
    {
        let live = LIVE.lock();
        for r in live.chunks.iter().flat_map(|room| room.records.iter().flatten()) {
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
