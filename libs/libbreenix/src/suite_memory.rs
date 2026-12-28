//! A suite's memory record (docs/suites/README.md, "Memory record"). A suite booted as
//! PID 1 for a full run prints, after its START and before its first case, and
//! again once its DONE is out and its processes are reaped:
//!
//! ```text
//! SUITE <id> MEMORY before free=<pages> heap_free_kb=<kB> <owner>=<pages> ... receipts=<n> settle_ms=<ms>
//! SUITE <id> MEMORY after free=<pages> heap_free_kb=<kB> <owner>=<pages> ... receipts=<n> settle_ms=<ms>
//! SUITE <id> MEMORY reclaimed=PASS|FAIL free_before=<pages> free_after=<pages> allowance=<pages>
//! ```
//!
//! - `free` is `/proc/meminfo`'s MemFree in 4 KiB pages, `heap_free_kb` its
//!   KernelHeapFree, and the owners `/proc/breenix/frames`' `owner` rows: the
//!   allocated frames held as user stacks, other user pages, page tables, page
//!   cache, kernel stacks, buffers and other.
//! - Boot's own workers are not the suite's: each sample first waits, up to
//!   [`BOOT_SETTLE_MS`], until `/proc/breenix/frames` reports `boot settled=1`
//!   (on bare-metal x86-64, after the boot thread's tail and the tick census).
//! - Reclamation is deferred: an exited process's tables, and the image an exec
//!   replaced, go back through reclaim receipts, and exited threads' stacks from
//!   an idle CPU. So each sample then waits, up to [`SETTLE_MS`], until no receipt is
//!   outstanding (including a receipt owned by the drain) and the free count
//!   has held still for [`SETTLE_STEP_MS`];
//!   `receipts` is what was still queued when it stopped waiting, and `settle_ms`
//!   how long it waited, both waits together. The proc row `reclaim outstanding`
//!   includes receipts not yet published and receipts temporarily removed by a drain.
//! - Live unmap also frees empty page tables. In #2729 the PID-1 runner's malloc
//!   mapped each block; empty tables for visited 2 MiB windows stayed until exit,
//!   retaining 29-35 frames per BreenGL run. The shared unmap path now reclaims
//!   tables no mapping uses on both architectures. `BREENGEL TABLES` at before,
//!   finale, retired and after reports `runner_pte_kb`, `processes`, `all_pte_kb`
//!   and `top_pte` (the largest min(3, processes) pid:name:KiB owners). Failed reads
//!   produce `unavailable`; the GT 710 scorer and ownership-report parser reject
//!   incomplete censuses (G35b). See the memory-record documentation for the format.
//! - Kernel heap blocks above a page live in 2 MiB spans, each mapped whole,
//!   so the free count sees them a span at a time. Each reading's complete
//!   release has each span arena record its slack, mapped span pages less
//!   `ceil(used_bytes / 4096)`, read from `/proc/breenix/kmem`'s
//!   `span_slack_<arena>` rows; the record carries the total as `span_slack`,
//!   and a `SUITE_MEMORY_DETAIL <id> <when> slack arena=...` line per arena
//!   (DEV-144(2)). The same release records MemFree's figure after it
//!   (`span_release ... free_pages=`), and that is the reading's `free`, so
//!   the free count and the arenas' slack describe one state. The before
//!   reading counts each arena at the fewest block bytes among the releases
//!   it held still across, the after reading at its closing release, so a
//!   live allocator's block held at one of the before releases offsets no
//!   leak in its arena.
//! - Kernel heap objects up to a page live in one-page slabs, one size class
//!   each, and the free count sees a slab whole: a page holding one live
//!   object reads as a page, whichever page the magazines handed it out
//!   from. The same release stamps each class's slabs, live objects (handed
//!   out by the slabs and in no magazine) and empty slabs
//!   (`/proc/breenix/kmem`'s `slab_stamp_<size>` rows), and a class's slack
//!   is its slabs less `ceil(live / (4096 / size))` (DEV-158(2)): each live
//!   object takes its share of a slab, the slab's unused tail included. The
//!   record carries the classes' total as `slab_slack`, and a
//!   `SUITE_MEMORY_DETAIL <id> <when> slab class=...` line per class. The
//!   before reading counts each class at the closing release's slabs and the
//!   fewest live objects among the releases it held still across.
//! - The slab credit is one aggregate over the classes (DEV-162(3)(a)): with
//!   S the classes' net change in slabs and L their net change in live
//!   objects as pages, it is `S - max(L, 0)`, at most the classes' bounds
//!   summed ([`SLAB_SLACK_GROWTH_LIMIT_PAGES`] each). L is exact and rounded
//!   against the credit: an object gained takes its share of a slab, its
//!   tail included, and one freed gives back its bytes; only the credit is
//!   rounded, down. So the counted shortfall is at least the pages kept
//!   outside the slab layer plus `max(L, 0)`: a non-slab leak counts in full
//!   whenever the slab layer's net pages do not grow, a live slab leak counts
//!   page for page, and slack past the cap counts as pages.
//! - Kernel VA window tables and the stacks of the two global page-cache
//!   services stay resident for reuse. The same release stamps them with
//!   the free count. Their signed change is the cache residency credit,
//!   with positive credit capped at each frame owner's net growth. Worker
//!   credits are in whole kernel stacks.
//! - The suite's memory is reclaimed when `free_after`, plus the span credit
//!   (the arenas' summed slack growth, at most the span pages each newly
//!   mapped, summed) and
//!   the slab and cache residency credits, is at most
//!   [`MEMORY_RECLAIM_ALLOWANCE_PAGES`] below `free_before`, and no arena's slack grew by more than
//!   [`SPAN_SLACK_GROWTH_LIMIT_PAGES`]. So live span and slab bytes count
//!   page for page, a span or slab taken for a few live bytes does not, a
//!   free inside a span or slab that stays earns no credit, and slack is
//!   bounded per arena and, summed, over the classes. `reclaimed=FAIL`
//!   fails the suite like a failing case (`scripts/suite-verdict.py`), which also
//!   refuses a record whose allowance differs from this constant (G35(3)).
//! - A record that cannot be read is a `SUITE <id> ERROR memory ...` line, and
//!   `reclaimed=FAIL` with 0 for the side that could not be read.

use std::string::String;
use std::vec::Vec;

use crate::time;

/// How many pages of free memory a suite may leave behind once its processes are
/// reaped. A leak-free suite leaves the runner's own growth: 5 to 7 pages in a
/// sequence, 38 for the memory suite booted alone, whose runner draws its live
/// panel (the 2026-10-19 measurements in docs/suites/README.md, "Memory record").
/// The PTY hangup and TCP timer workers now start at boot (#2233); the allocation
/// cache is released before sampling, and live unmap reclaims unused tables
/// (#2729). These fixes return owners' pages rather than enlarge this allowance.
/// Only the operator loosens it; host scorers read this definition (G35(3)).
pub const MEMORY_RECLAIM_ALLOWANCE_PAGES: u64 = 48;

/// The most one span arena's slack may grow between a suite's readings: one
/// span's pages (DEV-144(2)). More fails the reading, naming the arena.
/// Host scorers read this definition.
pub const SPAN_SLACK_GROWTH_LIMIT_PAGES: u64 = 512;

/// Each slab size class's share of the slab credit's cap (DEV-158(2)(a),
/// DEV-162(3)(a)): the credit is at most this times the classes' count, and
/// slack past that counts as pages. Slabs are one page in each class, so a
/// slab's size gives no bound per class; slack grows where live objects sit
/// on pages their transient neighbours left, which the magazines hand out
/// in free order, so the bound is the rounds one CPU's loaded and previous
/// magazines hold at the starting magazine size (2 x 15, `ROUNDS[0]` in
/// kernel/src/memory/magazine.rs). Host scorers read this definition.
pub const SLAB_SLACK_GROWTH_LIMIT_PAGES: u64 = 30;

/// Pages per span, and the page size slack is counted in.
const SPAN_PAGES: u64 = 512;
const PAGE_BYTES: u64 = 4096;

/// `kernel_stack::KERNEL_STACK_PAGES` for ARM64 and x86-64 production suite boots.
/// Host scorers read this definition from the suite's retained runner source.
const CACHE_WORKER_STACK_PAGES: u64 = 32;

/// The longest a sample waits for reclamation to finish.
pub const SETTLE_MS: u64 = 5000;
/// How long the free count must hold still, with no receipt outstanding, for a sample.
pub const SETTLE_STEP_MS: u64 = 100;
/// The longest a sample waits first for boot's own work to finish: the kernel's
/// `boot settled=1` row, which on bare-metal x86-64 follows the tick census's
/// per-CPU windows (0.5 s each).
pub const BOOT_SETTLE_MS: u64 = 30_000;

/// Whether `/proc/breenix/frames` says boot's own work is over. A kernel without
/// the row reports no boot work to wait for.
fn boot_settled() -> bool {
    std::fs::read_to_string("/proc/breenix/frames")
        .map_or(true, |text| !text.lines().any(|line| line.trim() == "boot settled=0"))
}

/// One reading of the kernel's memory figures.
#[derive(Clone)]
pub struct Sample {
    pub free: u64,
    heap_free_kb: u64,
    owners: Vec<(String, u64)>,
    receipts: u64,
    reclaim_outstanding: u64,
    settle_ms: u64,
    /// Each span arena's shape at the last complete reading release;
    /// absent when the last release was not complete. When present, `free`
    /// is the free count that release recorded; when absent, `free` is
    /// MemFree as read, and [`settled`] returns no such sample.
    arenas: Option<Vec<ArenaSlack>>,
    /// Each arena's stamp with the fewest block bytes among the releases
    /// the reading held still across, each of which recorded its free count
    /// and spans; set by [`settled`]. The before reading counts these
    /// ([`Sample::counted`]).
    floor: Option<Vec<ArenaSlack>>,
    /// Each slab size class's shape at the same release as `arenas`
    /// (DEV-158(2)(a)); empty from a kernel that stamps no class.
    classes: Vec<ClassSlack>,
    /// Each class at the closing release's slabs and the fewest live
    /// objects among the releases the reading held still across; set by
    /// [`settled`] and counted by the before reading.
    class_floor: Vec<ClassSlack>,
    cache: Option<CacheStamp>,
}

/// Boot-lifetime mapping tables and the two global page-cache worker stacks.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CacheStamp {
    kva_tables: u64,
    pagedaemon: u64,
    readahead: u64,
}

/// One slab size class's slabs, live objects, empty slabs and slack pages
/// (slabs less ceil(live / objects per slab)), as the kernel stamped them
/// at a complete reading release (DEV-158(2)(a)).
#[derive(Clone)]
struct ClassSlack {
    size: u64,
    slabs: u64,
    live: u64,
    empty: u64,
    slack: u64,
}

/// The slack pages of `slabs` one-page slabs of `size`-byte objects holding
/// `live` of them: each object takes `1 / (4096 / size)` of a slab, as the
/// size classes lay a page out (`SlabCache::new` in
/// kernel/src/memory/slab_cache.rs: `4096 / size` objects, 0 reserved), so
/// a slab's unused tail counts with its objects, not as slack. No result
/// when the size is no class's or the objects do not fit the slabs.
fn class_slack(size: u64, slabs: u64, live: u64) -> Option<u64> {
    if size == 0 || size > PAGE_BYTES {
        return None;
    }
    slabs.checked_sub(live.div_ceil(PAGE_BYTES / size))
}

impl ClassSlack {
    /// The class with `live` objects in the same slabs.
    fn with_live(&self, live: u64) -> Result<ClassSlack, String> {
        let slack = class_slack(self.size, self.slabs, live)
            .ok_or_else(|| std::format!("slab class {}'s {} live objects do not fit its {} slabs", self.size, live, self.slabs))?;
        Ok(ClassSlack { live, slack, ..self.clone() })
    }

    /// Objects per slab.
    fn per_slab(&self) -> u64 {
        PAGE_BYTES / self.size
    }
}

/// The least common multiple of the classes' objects per slab: a
/// denominator in which each class's share of a slab per object is a whole
/// number.
fn slab_unit(classes: &[ClassSlack]) -> i128 {
    fn gcd(a: i128, b: i128) -> i128 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
    classes.iter().map(|class| class.per_slab() as i128).fold(1, |unit, per| unit / gcd(unit, per) * per)
}

/// One span arena's spans, block bytes and slack pages, as the kernel
/// recorded them at a complete reading release (DEV-144(2)).
#[derive(Clone)]
struct ArenaSlack {
    name: String,
    spans: u64,
    used: u64,
    slack: u64,
}

/// A complete reading release's stamp: its free count, the span arenas
/// and the slab size classes.
type Stamp = (u64, Vec<ArenaSlack>, Vec<ClassSlack>, Option<CacheStamp>);

/// The last complete reading release's stamp in `/proc/breenix/kmem`: the
/// free pages it recorded after it (`span_release ... free_pages=`), the
/// span arenas' slack rows and the slab size classes' stamp rows
/// (`slab_stamp_<size>`, DEV-158(2)(a)). Absent unless the last reading
/// release was complete and each row carries its epoch. A row whose slack
/// is not its spans' pages less its used pages, or its slabs less its live
/// pages, or a release row without its free count, is an error.
fn release_stamp(kmem: &str) -> Result<Option<Stamp>, String> {
    let field = |words: &[&str], key: &str| words.iter()
        .find_map(|word| word.strip_prefix(key)?.strip_prefix('=')?.parse::<u64>().ok());
    let mut release = None;
    let mut arenas = Vec::new();
    let mut classes = Vec::new();
    for line in kmem.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.split_first() {
            Some((&"span_release", rest)) => {
                let free = field(rest, "free_pages").ok_or_else(|| std::format!("the span_release row has no free_pages: {line:?}"))?;
                let keys = ["kva_tables", "pagedaemon", "readahead"];
                let cache = match keys.map(|key| field(rest, key)) {
                    [Some(kva_tables), Some(pagedaemon), Some(readahead)] =>
                        Some(CacheStamp { kva_tables, pagedaemon, readahead }),
                    [None, None, None] if !rest.iter().any(|word|
                        word.split_once('=').is_some_and(|(key, _)| keys.contains(&key))) => None,
                    _ => return Err(std::format!("incomplete cache stamp: {line:?}")),
                };
                release = field(rest, "last").zip(field(rest, "complete")).map(|(last, complete)| (last, complete, free, cache));
            }
            Some((row, rest)) if row.starts_with("span_slack_") => {
                let bad = || std::format!("bad span slack row {line:?}");
                let name = String::from(&row["span_slack_".len()..]);
                let [epoch, spans, used, slack] = ["epoch", "spans", "used_bytes", "slack"].map(|key| field(rest, key));
                let (Some(epoch), Some(spans), Some(used), Some(slack)) = (epoch, spans, used, slack) else { return Err(bad()) };
                if Some(slack) != (spans * SPAN_PAGES).checked_sub(used.div_ceil(PAGE_BYTES)) {
                    return Err(std::format!("span arena {name}'s slack {slack} is not its spans' pages less its used pages: {line:?}"));
                }
                arenas.push((epoch, ArenaSlack { name, spans, used, slack }));
            }
            Some((row, rest)) if row.starts_with("slab_stamp_") => {
                let size = row["slab_stamp_".len()..].parse::<u64>().map_err(|_| std::format!("bad slab stamp row {line:?}"))?;
                let [epoch, slabs, live, empty, slack] = ["epoch", "slabs", "live", "empty", "slack"].map(|key| field(rest, key));
                let (Some(epoch), Some(slabs), Some(live), Some(empty), Some(slack)) = (epoch, slabs, live, empty, slack) else {
                    return Err(std::format!("bad slab stamp row {line:?}"));
                };
                if Some(slack) != class_slack(size, slabs, live) {
                    return Err(std::format!("slab class {size}'s slack {slack} is not its slabs less its live pages: {line:?}"));
                }
                classes.push((epoch, ClassSlack { size, slabs, live, empty, slack }));
            }
            _ => {}
        }
    }
    let (last, complete, free, cache) = release.ok_or("/proc/breenix/kmem has no span_release row")?;
    if last != complete || complete == 0 || arenas.iter().any(|(epoch, _)| *epoch != complete)
        || classes.iter().any(|(epoch, _)| *epoch != complete)
    {
        return Ok(None);
    }
    Ok(Some((
        free,
        arenas.into_iter().map(|(_, arena)| arena).collect(),
        classes.into_iter().map(|(_, class)| class).collect(),
        cache,
    )))
}

/// MemFree in pages and KernelHeapFree in kB from `/proc/meminfo`, and the owner
/// rows and queued receipts from `/proc/breenix/frames`.
fn read() -> Result<Sample, String> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").map_err(|error| std::format!("reading /proc/meminfo failed: {error}"))?;
    let field = |name: &str| meminfo.lines()
        .find_map(|line| line.strip_prefix(name)?.trim().strip_suffix("kB")?.trim().parse::<u64>().ok())
        .ok_or_else(|| std::format!("/proc/meminfo has no {name} line"));
    let mem_free = field("MemFree:")? / 4;
    let heap_free_kb = field("KernelHeapFree:")?;
    let frames = std::fs::read_to_string("/proc/breenix/frames")
        .map_err(|error| std::format!("reading /proc/breenix/frames failed: {error}"))?;
    let mut owners = Vec::new();
    let mut receipts = None;
    let mut reclaim_outstanding = None;
    for line in frames.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["owner", name, count] => owners.push((String::from(*name), count.parse().map_err(|_| std::format!("bad owner row {line:?}"))?)),
            ["receipts", pending, parked] => {
                let count = |word: &str, key: &str| word.strip_prefix(key).and_then(|n| n.parse::<u64>().ok());
                receipts = count(pending, "pending=").zip(count(parked, "parked=")).map(|(a, b)| a + b);
            }
            ["reclaim", outstanding] => {
                reclaim_outstanding = outstanding.strip_prefix("outstanding=")
                    .and_then(|n| n.parse::<u64>().ok());
            }
            _ => {}
        }
    }
    if owners.is_empty() {
        return Err(String::from("/proc/breenix/frames has no owner rows"));
    }
    let receipts = receipts.ok_or("/proc/breenix/frames has no receipts row")?;
    let reclaim_outstanding = reclaim_outstanding.ok_or("/proc/breenix/frames has no reclaim outstanding row")?;
    let kmem = std::fs::read_to_string("/proc/breenix/kmem")
        .map_err(|error| std::format!("reading /proc/breenix/kmem failed: {error}"))?;
    let (free, arenas, classes, cache) = match release_stamp(&kmem)? {
        Some((free, arenas, classes, cache)) => (free, Some(arenas), classes, cache),
        None => (mem_free, None, Vec::new(), None),
    };
    Ok(Sample {
        free, heap_free_kb, owners, receipts, reclaim_outstanding, settle_ms: 0, arenas, floor: None,
        classes, class_floor: Vec::new(), cache,
    })
}

/// Return unused arena pages before counting the runner's resident memory.
fn release_allocation_cache() {
    #[cfg(target_os = "breenix")]
    {
        extern "C" {
            fn __breenix_malloc_release_cached() -> usize;
        }
        // SAFETY: release works on pages outside the allocator's live slots.
        unsafe { __breenix_malloc_release_cached() };
    }
}

/// Release the runner's allocation cache, then have the kernel give back its
/// block cache's clean, unpinned entries and its slab layer's cached objects,
/// so a reading counts what the suite retained and not the sectors the cache
/// keeps by design within its bound, nor the slab pages their release leaves
/// in magazines (DEV-139).
///
/// The kernel's release is `Err` when it was refused, or incomplete
/// (EAGAIN: it kept an entry in use, in flight or dirty, or met a busy slab
/// lock). What it kept, a later release could give back, and that would
/// offset a leak between the two readings: 20 pages kept at the before
/// reading would let a 49-page leak read 29 short (the review of #3421). So
/// [`settled`] takes a reading only after a complete release.
fn release_caches() -> Result<(), String> {
    release_allocation_cache();
    crate::test_control::release_caches().map(|_| ()).map_err(|error| std::format!("{error}"))
}

/// Why two stamps differ in what the free count sees, if they do: the span
/// arenas and each one's spans. Block bytes inside a mapped span are not
/// compared. They move no frame, and kernel threads that run through a
/// suite (the console's render thread among them) allocate and free inside
/// mapped spans between releases, so a reading that waited for them
/// to hold still did not settle in the console suite (DEV-149(2): 0 of 2).
fn mapping_moved(held: &[ArenaSlack], now: &[ArenaSlack]) -> Option<String> {
    if held.iter().map(|arena| &arena.name).ne(now.iter().map(|arena| &arena.name)) {
        return Some(String::from("the span arenas differ"));
    }
    held.iter().zip(now).find(|(held, now)| held.spans != now.spans)
        .map(|(held, now)| std::format!("span arena {}'s spans moved from {} to {}", now.name, held.spans, now.spans))
}

/// A further complete release after `sample`'s, which must record the same
/// free count and the same spans in each arena; the reading then takes this
/// release's arena stamps. Returns why not otherwise.
///
/// Each complete release records its free count and stamps as one state
/// (`release_kept_spans`). Equal free counts and spans mean no frame moved
/// between the two, so the later stamps describe the reading's free count
/// too, and they include a block allocated from a mapped span's slack after
/// `sample`'s release, which that release's stamps miss (the review of
/// e2542277f: 2 short where the coherent reading is 51).
fn closing_stamp(sample: &Sample) -> Result<(Vec<ArenaSlack>, Vec<ClassSlack>), String> {
    release_caches().map_err(|error| std::format!("the closing release was not complete: {error}"))?;
    let kmem = std::fs::read_to_string("/proc/breenix/kmem")
        .map_err(|error| std::format!("reading /proc/breenix/kmem failed: {error}"))?;
    let (free, arenas, classes, cache) = release_stamp(&kmem)?.ok_or("the closing release's stamp was not from one complete release")?;
    let held = sample.arenas.as_deref().ok_or("the reading's span arenas were not from one complete release")?;
    if free != sample.free {
        return Err(std::format!("the free count moved from {} to {}", sample.free, free));
    }
    if cache != sample.cache {
        return Err(String::from("the boot-lifetime cache infrastructure changed"));
    }
    if sample.classes.iter().map(|class| class.size).ne(classes.iter().map(|class| class.size)) {
        return Err(String::from("the slab classes differ"));
    }
    match mapping_moved(held, &arenas) {
        Some(moved) => Err(moved),
        None => Ok((arenas, classes)),
    }
}

/// `sample` once it held still across the releases whose stamps are
/// `held` and `closing`: it carries the closing stamps, and as its floor
/// each arena's stamp with the fewest block bytes among them. [`settled`]
/// passes them here only once [`closing_stamp`] and [`mapping_moved`]
/// found the same free count and spans in each, so each describes that
/// free count, and they differ only in bytes inside mapped spans.
///
/// Each slab class's floor is the closing release's slabs with the fewest
/// live objects among the releases (DEV-158(2)(a)). The closing slabs go
/// with the reading's free count, which each of those releases
/// recorded; fewer live objects in the same slabs is more slack before,
/// so less credit and a larger counted shortfall, not a smaller one.
fn hold(mut sample: Sample, held: &[&[ArenaSlack]], held_classes: &[&[ClassSlack]], closing: (Vec<ArenaSlack>, Vec<ClassSlack>), begun: u64) -> Result<Sample, String> {
    let (closing, closing_classes) = closing;
    let floor = closing.iter().enumerate()
        .map(|(index, last)| held.iter().filter_map(|stamps| stamps.get(index))
            .fold(last, |least, arena| if arena.used < least.used { arena } else { least })
            .clone())
        .collect();
    let class_floor = closing_classes.iter().enumerate()
        .map(|(index, last)| {
            let live = held_classes.iter().filter_map(|stamps| stamps.get(index))
                .filter(|class| class.size == last.size)
                .fold(last.live, |least, class| least.min(class.live));
            last.with_live(live)
        })
        .collect::<Result<Vec<_>, String>>()?;
    sample.arenas = Some(closing);
    sample.floor = Some(floor);
    sample.classes = closing_classes;
    sample.class_floor = class_floor;
    sample.settle_ms = monotonic_ms().saturating_sub(begun);
    Ok(sample)
}

/// Copy `from`'s rows into `rows` in place: a row that both have keeps its
/// heap blocks (`refresh` copies into them), and only a change in the row
/// count allocates or frees.
fn refresh_rows<T: Clone>(rows: &mut Vec<T>, from: &[T], refresh: impl Fn(&mut T, &T)) {
    rows.truncate(from.len());
    let kept = rows.len();
    for (row, from) in rows.iter_mut().zip(from) {
        refresh(row, from);
    }
    rows.extend_from_slice(&from[kept..]);
}

fn refresh_arena(arena: &mut ArenaSlack, from: &ArenaSlack) {
    arena.name.clone_from(&from.name);
    (arena.spans, arena.used, arena.slack) = (from.spans, from.used, from.slack);
}

impl Sample {
    /// Make this sample a copy of `from` in its own heap blocks.
    ///
    /// The free count a reading release records includes the runner's own
    /// resident pages, and the runner's allocator discards the pages around
    /// its live slots at each release (`alloc_cache::drain` in
    /// libs/libbreenix-libc). [`settled`] carries its last samples across each
    /// release; built anew each round, they would sit in other slots at each
    /// release and could keep a different number of pages resident, so the
    /// free count would move with no change in the kernel (38f83bb17: one
    /// page, alternating, in two suites). Refreshed in place, they hold the
    /// same blocks at each release.
    fn refresh(&mut self, from: &Sample) {
        (self.free, self.heap_free_kb, self.receipts) = (from.free, from.heap_free_kb, from.receipts);
        (self.reclaim_outstanding, self.settle_ms) = (from.reclaim_outstanding, from.settle_ms);
        refresh_rows(&mut self.owners, &from.owners, |row, from| {
            row.0.clone_from(&from.0);
            row.1 = from.1;
        });
        for (rows, from) in [(&mut self.arenas, &from.arenas), (&mut self.floor, &from.floor)] {
            match (rows.as_mut(), from) {
                (Some(rows), Some(from)) => refresh_rows(rows, from, refresh_arena),
                (_, from) => *rows = from.clone(),
            }
        }
        self.classes.clone_from(&from.classes);
        self.class_floor.clone_from(&from.class_floor);
        self.cache = from.cache;
    }
}

/// A reading once boot's own work is over (or after [`BOOT_SETTLE_MS`]) and
/// reclamation has settled (or after a further [`SETTLE_MS`] of waiting).
/// `settle_ms` counts both waits. Each reading first releases the runner's
/// allocation cache and the kernel's caches, and takes the free count that
/// release recorded with its span stamps. The reading holds still only when
/// both of its last two releases were complete and recorded the same free
/// count and the same spans in each arena, and a further complete release
/// records them again; the reading takes that release's stamps
/// ([`closing_stamp`]), and as its floor each arena's least block bytes
/// among those releases ([`hold`]). A release still refused or incomplete when the wait
/// ends, or a free count or spans that changed after the reading's
/// release, is an error, so neither side of the verdict is read from it.
pub fn settled() -> Result<Sample, String> {
    let begun = monotonic_ms();
    while !boot_settled() && monotonic_ms().saturating_sub(begun) < BOOT_SETTLE_MS {
        let _ = time::sleep_ms(SETTLE_STEP_MS);
    }
    let start = monotonic_ms();
    let mut released = release_caches();
    let mut last = read()?;
    // `last` and `previous` are the only samples alive at a release, and each
    // round refreshes them in place (`Sample::refresh`); the round's new
    // sample, and the copies `hold` takes, live only between releases.
    let mut previous = last.clone();
    loop {
        let waited = monotonic_ms().saturating_sub(start);
        if waited >= SETTLE_MS {
            released.map_err(|error| std::format!("the kernel's cache release before the reading was not complete after {waited} ms: {error}"))?;
            if last.arenas.is_none() {
                return Err(std::format!("the span arenas' slack was not from one complete release after {waited} ms"));
            }
            let closing = closing_stamp(&last).map_err(|why| std::format!(
                "the free count or the span arenas' spans changed after the reading's release after {waited} ms: {why}"))?;
            let held = last.arenas.clone().unwrap_or_default();
            let held_classes = last.classes.clone();
            return hold(last, &[held.as_slice()], &[held_classes.as_slice()], closing, begun);
        }
        let _ = time::sleep_ms(SETTLE_STEP_MS);
        let now_released = release_caches();
        let now = read()?;
        let still = now_released.is_ok() && released.is_ok()
            && now.receipts == 0 && last.receipts == 0
            && now.reclaim_outstanding == 0 && last.reclaim_outstanding == 0
            && now.free == last.free
            && now.cache == last.cache
            && now.classes.iter().map(|class| class.size).eq(last.classes.iter().map(|class| class.size))
            && match (&now.arenas, &last.arenas) {
                (Some(now), Some(last)) => mapping_moved(last, now).is_none(),
                _ => false,
            };
        previous.refresh(&last);
        last.refresh(&now);
        drop(now);
        released = now_released;
        if still {
            if let Ok(closing) = closing_stamp(&last) {
                if let (Some(previous_arenas), Some(held)) = (&previous.arenas, last.arenas.clone()) {
                    let held_classes = last.classes.clone();
                    return hold(last, &[previous_arenas.as_slice(), held.as_slice()],
                        &[previous.classes.as_slice(), held_classes.as_slice()], closing, begun);
                }
            }
        }
    }
}

/// The reading after a suite whose first was `before`. When it is short of more
/// than the allowance, `more_to_come` may wait for memory that is on its way back
/// and says whether there was any: then the memory is read again. A reading that
/// could not be taken is the suite's failure, and no second one replaces it.
pub fn settled_after(before: Option<&Sample>, more_to_come: impl FnOnce() -> bool) -> Result<Sample, String> {
    let reading = settled()?;
    let short = before.is_some_and(|before| reading_problem(before, &reading).is_none()
        && counted_shortfall(before, &reading) > MEMORY_RECLAIM_ALLOWANCE_PAGES as i64);
    if short && more_to_come() {
        drop(reading);
        return settled();
    }
    Ok(reading)
}

impl Sample {
    /// `SUITE <id> MEMORY <when> ...`.
    pub fn record(&self, id: &str, when: &str) -> String {
        let mut line = std::format!("SUITE {id} MEMORY {when} free={} heap_free_kb={}", self.free, self.heap_free_kb);
        for (owner, count) in &self.owners {
            line.push_str(&std::format!(" {owner}={count}"));
        }
        line.push_str(&std::format!(" span_slack={}", self.span_slack(when)));
        if !self.classes.is_empty() {
            line.push_str(&std::format!(" slab_slack={}", self.slab_slack(when)));
        }
        line.push_str(&std::format!(" receipts={} settle_ms={}", self.receipts, self.settle_ms));
        line
    }

    /// `SUITE_MEMORY_DETAIL <id> <when> slack arena=<name> spans=<n>
    /// used_bytes=<bytes> slack=<pages>`, one per span arena, the stamps
    /// this reading counts on its side of the verdict (DEV-144(2)); then
    /// `SUITE_MEMORY_DETAIL <id> <when> slab class=<size> slabs=<n>
    /// live=<objects> empty=<n> slack=<pages>`, one per slab size class
    /// (DEV-158(2)(b)).
    pub fn slack_records(&self, id: &str, when: &str) -> Vec<String> {
        let arenas = self.counted(when).into_iter().flatten().map(|arena| std::format!(
            "SUITE_MEMORY_DETAIL {id} {when} slack arena={} spans={} used_bytes={} slack={}",
            arena.name, arena.spans, arena.used, arena.slack,
        ));
        let classes = self.counted_classes(when).iter().map(|class| std::format!(
            "SUITE_MEMORY_DETAIL {id} {when} slab class={} slabs={} live={} empty={} slack={}",
            class.size, class.slabs, class.live, class.empty, class.slack,
        ));
        let cache = self.cache.map(|cache| std::format!(
            "SUITE_MEMORY_DETAIL {id} {when} cache kva_tables={} pagedaemon={} readahead={}",
            cache.kva_tables, cache.pagedaemon, cache.readahead,
        ));
        arenas.chain(classes).chain(cache).collect()
    }

    /// The slab classes' total slack in pages, as `when`'s side counts it.
    fn slab_slack(&self, when: &str) -> u64 {
        self.counted_classes(when).iter().map(|class| class.slack).sum()
    }

    /// The slab class stamps the verdict counts for this reading as its
    /// `when` side: the before reading its floor ([`hold`]), the after
    /// reading its closing stamps, as [`Sample::counted`] for the arenas.
    fn counted_classes(&self, when: &str) -> &[ClassSlack] {
        if when == "before" { &self.class_floor } else { &self.classes }
    }

    /// The span arenas' total slack in pages, as `when`'s side counts it.
    fn span_slack(&self, when: &str) -> u64 {
        self.counted(when).into_iter().flatten().map(|arena| arena.slack).sum()
    }

    /// The arena stamps the verdict counts for this reading as its `when`
    /// side. The before reading counts its floor ([`hold`]): a block a live
    /// allocator held at its closing release but not at another of its
    /// releases is not the suite's to keep, and counted there it offset a
    /// leak in the same arena (the review of dbb163603: 49 pages counted
    /// 46). The after reading counts its closing stamps, which include a
    /// block allocated after its own release (the review of e2542277f).
    /// The floor only lowers the before side's bytes, so it can add to the
    /// counted shortfall and cannot take from it (`span_credit`: a smaller before slack is a larger growth).
    fn counted(&self, when: &str) -> Option<&Vec<ArenaSlack>> {
        if when == "before" { self.floor.as_ref() } else { self.arenas.as_ref() }
    }
}

/// Why the span arenas' slack fails a reading pair, naming each arena whose
/// slack grew by more than [`SPAN_SLACK_GROWTH_LIMIT_PAGES`], if any.
pub fn span_slack_problem(before: &Sample, after: &Sample) -> Option<String> {
    let (Some(old), Some(new)) = (before.counted("before"), after.counted("after")) else {
        return Some(String::from("a reading has no span arena slack from a complete release"));
    };
    if old.iter().map(|arena| &arena.name).ne(new.iter().map(|arena| &arena.name)) {
        return Some(String::from("the span arenas differ between the readings"));
    }
    let grown: Vec<String> = old.iter().zip(new)
        .filter(|(old, new)| new.slack > old.slack + SPAN_SLACK_GROWTH_LIMIT_PAGES)
        .map(|(old, new)| std::format!("span arena {} slack grew {} pages ({} to {}), more than one span ({})",
            new.name, new.slack - old.slack, old.slack, new.slack, SPAN_SLACK_GROWTH_LIMIT_PAGES))
        .collect();
    (!grown.is_empty()).then(|| grown.join("; "))
}

/// The pages the span arenas' slack takes off the free count's shortfall,
/// one aggregate credit as the slab classes' is ([`slab_credit`]): the
/// arenas' summed slack growth, but no more than the span pages they newly
/// mapped, summed. A fresh span's unused pages are what the free count lost
/// to mapping it whole, so they come off; blocks freed inside a span that
/// stays mapped give back no frame, so they earn no credit against a leak
/// the free count saw (the review of e2542277f). A fall in slack, live
/// bytes filling mapped spans, is credited in full, so it adds. Summed, a
/// block a suite frees in one arena and allocates in another's mapped slack
/// counts no page: per arena, the second arena's fall counted page for page
/// while the first's growth earned 0 pages (R240 boot
/// 20261211T225032Z-metal: signals 123 and time 141 pages counted, with 40
/// more and 32 fewer pages free).
///
/// The credit is the net span pages mapped less the live pages counted.
/// An arena's live change is its span pages mapped less its slack growth,
/// slack being the spans' pages less the used pages. Live growth counts page
/// for page. A free inside a span that stays mapped offsets only live growth
/// in the spans (a block moved between arenas), not a frame kept outside
/// them. A free whose span is given back counts, down to that span's pages:
/// its frames came back (R240 boot 20261213T002557Z-metal, d1: a
/// 2,095,416-byte block left arena 3 and its span went back). So the count
/// is at least the pages kept outside the spans less the live pages of the
/// spans given back, and a span one arena gives back funds no slack credit
/// in another (the review of a3160cb0c: summing each arena's newly mapped
/// pages, 100 frames kept outside the spans counted -12). 0 when the arenas
/// differ between the readings, which fails the verdict anyway.
fn span_credit(before: &Sample, after: &Sample) -> i64 {
    let (Some(old), Some(new)) = (before.counted("before"), after.counted("after")) else { return 0 };
    if old.iter().map(|arena| &arena.name).ne(new.iter().map(|arena| &arena.name)) {
        return 0;
    }
    let (mut mapped, mut grown, mut returned) = (0, 0, 0);
    for (old, new) in old.iter().zip(new) {
        let spans = (new.spans as i64 - old.spans as i64) * SPAN_PAGES as i64;
        let live = spans - (new.slack as i64 - old.slack as i64);
        let back = if spans < 0 { live.min(0).max(spans) } else { 0 };
        mapped += spans;
        grown += live - back;
        returned += back;
    }
    mapped - grown.max(0) - returned
}

/// Why the slab classes fail a reading pair: two readings with different
/// class sets, or one with classes and one without. No class's slack fails
/// a reading on its own; slack past the credit's cap counts as pages
/// ([`slab_credit`], DEV-162(3)(a)).
pub fn slab_slack_problem(before: &Sample, after: &Sample) -> Option<String> {
    let (old, new) = (before.counted_classes("before"), after.counted_classes("after"));
    old.iter().map(|class| class.size).ne(new.iter().map(|class| class.size))
        .then(|| String::from("the slab classes differ between the readings"))
}

/// The slab classes' aggregate change between a reading pair, in a unit
/// that makes each part a whole number (DEV-162(3)(a)): `slabs` is S, the
/// net change in slabs, and `live` is L, the net change in live objects as
/// pages, each times `unit`; `cap` is the credit's cap in pages. L is
/// rounded against the credit: an object gained takes `1 / (4096 / size)`
/// of a slab, the slab's tail included, and one freed gives back
/// `size / 4096` of a page, its bytes. `slab_net` gives no value when the
/// classes differ between the readings, which fails the verdict anyway.
struct SlabNet {
    unit: i128,
    slabs: i128,
    live: i128,
    cap: i128,
}

fn slab_net(before: &Sample, after: &Sample) -> Option<SlabNet> {
    let (old, new) = (before.counted_classes("before"), after.counted_classes("after"));
    if old.iter().map(|class| class.size).ne(new.iter().map(|class| class.size)) {
        return None;
    }
    // A multiple of each class's objects per slab and of the page size.
    let unit = slab_unit(old) * PAGE_BYTES as i128;
    let (mut slabs, mut live) = (0, 0);
    for (old, new) in old.iter().zip(new) {
        slabs += (new.slabs as i128 - old.slabs as i128) * unit;
        let gained = new.live as i128 - old.live as i128;
        live += if gained > 0 {
            gained * (unit / old.per_slab() as i128)
        } else {
            gained * old.size as i128 * (unit / PAGE_BYTES as i128)
        };
    }
    let cap = old.len() as i128 * SLAB_SLACK_GROWTH_LIMIT_PAGES as i128;
    Some(SlabNet { unit, slabs, live, cap })
}

/// The pages the slab classes take off the free count's shortfall, one
/// aggregate credit (DEV-162(3)(a), the round 2 review of #3443): S less
/// L's growth, `S - max(L, 0)`, at most the classes' bounds summed, rounded
/// down. A slab page holding a live object reads as a whole page in the
/// free count, whichever page the magazines handed the object out from; the
/// slabs the classes took beyond their live growth come off. So:
/// - a live slab leak counts page for page: the credit is at most S less it,
///   and below 0, live objects filling slabs already held, it adds;
/// - a non-slab leak counts in full whenever the slab layer's net pages do
///   not grow: S at or below 0 is a credit at or below 0, so a slab given
///   back offsets no frame kept elsewhere, and no class's fragment can
///   offset a slab another class gave back (Major 3);
/// - objects freed inside slabs that stay give back no frame, so they earn
///   no credit: a fall in L is not credited;
/// - slack past the cap counts as pages, and fails no reading on its own
///   (Major 2: a leak-free redistribution past one class's bound).
///
/// The fall in free pages is S plus the pages kept outside the slab layer,
/// and the credit is at most `S - max(L, 0)`, so the count is at
/// least the pages kept outside the slab layer plus `max(L, 0)`. 0 when
/// the classes differ between the readings, which fails the verdict anyway.
fn slab_credit(before: &Sample, after: &Sample) -> i64 {
    let Some(net) = slab_net(before, after) else { return 0 };
    (net.slabs - net.live.max(0)).min(net.cap * net.unit).div_euclid(net.unit) as i64
}

/// The fall in free pages less the span, slab and cache residency credits.
/// Span blocks count by their bytes (DEV-144(2)) and slab objects by theirs
/// (DEV-158(2)). Negative when the suite gave memory back.
pub fn counted_shortfall(before: &Sample, after: &Sample) -> i64 {
    (before.free as i64 - after.free as i64) - span_credit(before, after) - slab_credit(before, after)
        - cache_credit(before, after).unwrap_or(0)
}

fn cache_credit(before: &Sample, after: &Sample) -> Result<i64, String> {
    let (old, new) = match (before.cache, after.cache) {
        (None, None) => return Ok(0),
        (Some(old), Some(new)) => (old, new),
        _ => return Err(String::from("cache residency requires both reading stamps")),
    };
    let owners = |side, sample: &Sample, stamp: CacheStamp| {
        for (worker, pages) in [("pagedaemon", stamp.pagedaemon), ("readahead", stamp.readahead)] {
            if pages != 0 && pages != CACHE_WORKER_STACK_PAGES {
                return Err(std::format!(
                    "{side} {worker} must be zero or one kernel stack ({CACHE_WORKER_STACK_PAGES} pages)"
                ));
            }
        }
        let owner = |name, stamped| {
            let mut values = sample.owners.iter().filter_map(|(key, pages)| (key == name).then_some(*pages));
            match (values.next(), values.next()) {
                (Some(pages), None) if stamped <= pages => Ok(pages),
                _ => Err(std::format!("{side} cache residency exceeds {name} ownership")),
            }
        };
        Ok((owner("page_tables", stamp.kva_tables)?,
            owner("kernel_stacks", stamp.pagedaemon + stamp.readahead)?))
    };
    let (old_tables, old_stacks) = owners("before", before, old)?;
    let (new_tables, new_stacks) = owners("after", after, new)?;
    let table_cap = new_tables.saturating_sub(old_tables);
    let stack_growth = new_stacks.saturating_sub(old_stacks);
    let stack_cap = stack_growth - stack_growth % CACHE_WORKER_STACK_PAGES;
    let tables = new.kva_tables as i64 - old.kva_tables as i64;
    let stacks = (new.pagedaemon + new.readahead) as i64 - (old.pagedaemon + old.readahead) as i64;
    Ok(tables.min(table_cap as i64) + stacks.min(stack_cap as i64))
}

/// Why the reading pair fails apart from its count.
fn reading_problem(before: &Sample, after: &Sample) -> Option<String> {
    let problems: Vec<String> = [
        span_slack_problem(before, after), slab_slack_problem(before, after), cache_credit(before, after).err(),
    ].into_iter().flatten().collect();
    (!problems.is_empty()).then(|| problems.join("; "))
}

/// `SUITE_MEMORY_DETAIL <id> verdict ...`: the verdict's figures, and the
/// reading problems if there are any.
pub fn verdict_detail(id: &str, before: &Sample, after: &Sample) -> String {
    // S, L and the cap in pages, L to two places (DEV-162(3)(a)).
    let (slabs_net, live_net, cap) = slab_net(before, after).map_or((0, 0, 0), |net| {
        (net.slabs / net.unit, net.live * 100 / net.unit, net.cap)
    });
    let mut line = std::format!(
        "SUITE_MEMORY_DETAIL {id} verdict free_short={} span_slack_before={} span_slack_after={} \
         slab_slack_before={} slab_slack_after={} slab_pages_net={slabs_net} slab_live_pages_net={}{}.{:02} \
         slab_credit_cap={cap} slab_credit={} cache_credit={} counted_short={}",
        before.free as i64 - after.free as i64, before.span_slack("before"), after.span_slack("after"),
        before.slab_slack("before"), after.slab_slack("after"),
        if live_net < 0 { "-" } else { "" }, live_net.abs() / 100, live_net.abs() % 100,
        slab_credit(before, after), cache_credit(before, after).unwrap_or(0), counted_shortfall(before, after),
    );
    if let Some(problem) = reading_problem(before, after) {
        line.push_str(" problem: ");
        line.push_str(&problem);
    }
    line
}

/// The verdict line, and whether the memory was reclaimed. A side that could not
/// be read counts as 0 free pages and the verdict is FAIL.
pub fn verdict(id: &str, before: Option<&Sample>, after: Option<&Sample>) -> (String, bool) {
    let reclaimed = match (before, after) {
        (Some(before), Some(after)) => reading_problem(before, after).is_none()
            && counted_shortfall(before, after) <= MEMORY_RECLAIM_ALLOWANCE_PAGES as i64,
        _ => false,
    };
    let line = std::format!(
        "SUITE {id} MEMORY reclaimed={} free_before={} free_after={} allowance={}",
        if reclaimed { "PASS" } else { "FAIL" },
        before.map_or(0, |sample| sample.free),
        after.map_or(0, |sample| sample.free),
        MEMORY_RECLAIM_ALLOWANCE_PAGES,
    );
    (line, reclaimed)
}

fn monotonic_ms() -> u64 {
    time::now_monotonic().map_or(0, |ts| (ts.as_nanos() / 1_000_000) as u64)
}
