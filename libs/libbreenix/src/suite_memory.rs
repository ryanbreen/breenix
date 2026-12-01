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
//! - The suite's memory is reclaimed when `free_after`, plus the span credit
//!   (each arena's slack growth, at most the span pages it newly mapped), is
//!   at most [`MEMORY_RECLAIM_ALLOWANCE_PAGES`] below `free_before`, and no
//!   arena's slack grew by more than [`SPAN_SLACK_GROWTH_LIMIT_PAGES`]. So
//!   live span bytes count page for page, a span mapped for a few live bytes
//!   does not, a free inside a span that stays mapped earns no credit, and
//!   slack spread over spans is bounded per arena. `reclaimed=FAIL`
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

/// Pages per span, and the page size slack is counted in.
const SPAN_PAGES: u64 = 512;
const PAGE_BYTES: u64 = 4096;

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

/// The last complete reading release's stamp in `/proc/breenix/kmem`: the
/// free pages it recorded after it (`span_release ... free_pages=`) and the
/// span arenas' slack rows. Absent unless the last reading release was
/// complete and each row carries its epoch. A row whose slack is not its
/// spans' pages less its used pages, or a release row without its free
/// count, is an error.
fn release_stamp(kmem: &str) -> Result<Option<(u64, Vec<ArenaSlack>)>, String> {
    let field = |words: &[&str], key: &str| words.iter()
        .find_map(|word| word.strip_prefix(key)?.strip_prefix('=')?.parse::<u64>().ok());
    let mut release = None;
    let mut arenas = Vec::new();
    for line in kmem.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.split_first() {
            Some((&"span_release", rest)) => {
                let free = field(rest, "free_pages").ok_or_else(|| std::format!("the span_release row has no free_pages: {line:?}"))?;
                release = field(rest, "last").zip(field(rest, "complete")).map(|(last, complete)| (last, complete, free));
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
            _ => {}
        }
    }
    let (last, complete, free) = release.ok_or("/proc/breenix/kmem has no span_release row")?;
    if last != complete || complete == 0 || arenas.iter().any(|(epoch, _)| *epoch != complete) {
        return Ok(None);
    }
    Ok(Some((free, arenas.into_iter().map(|(_, arena)| arena).collect())))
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
    let (free, arenas) = match release_stamp(&kmem)? {
        Some((free, arenas)) => (free, Some(arenas)),
        None => (mem_free, None),
    };
    Ok(Sample { free, heap_free_kb, owners, receipts, reclaim_outstanding, settle_ms: 0, arenas, floor: None })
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
fn closing_stamp(sample: &Sample) -> Result<Vec<ArenaSlack>, String> {
    release_caches().map_err(|error| std::format!("the closing release was not complete: {error}"))?;
    let kmem = std::fs::read_to_string("/proc/breenix/kmem")
        .map_err(|error| std::format!("reading /proc/breenix/kmem failed: {error}"))?;
    let (free, arenas) = release_stamp(&kmem)?.ok_or("the closing release's stamp was not from one complete release")?;
    let held = sample.arenas.as_deref().ok_or("the reading's span arenas were not from one complete release")?;
    if free != sample.free {
        return Err(std::format!("the free count moved from {} to {}", sample.free, free));
    }
    match mapping_moved(held, &arenas) {
        Some(moved) => Err(moved),
        None => Ok(arenas),
    }
}

/// `sample` once it held still across the releases whose stamps are
/// `held` and `closing`: it carries the closing stamps, and as its floor
/// each arena's stamp with the fewest block bytes among them. [`settled`]
/// passes them here only once [`closing_stamp`] and [`mapping_moved`]
/// found the same free count and spans in each, so each describes that
/// free count, and they differ only in bytes inside mapped spans.
fn hold(mut sample: Sample, held: &[&[ArenaSlack]], closing: Vec<ArenaSlack>, begun: u64) -> Sample {
    let floor = closing.iter().enumerate()
        .map(|(index, last)| held.iter().filter_map(|stamps| stamps.get(index))
            .fold(last, |least, arena| if arena.used < least.used { arena } else { least })
            .clone())
        .collect();
    sample.arenas = Some(closing);
    sample.floor = Some(floor);
    sample.settle_ms = monotonic_ms().saturating_sub(begun);
    sample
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
    loop {
        let waited = monotonic_ms().saturating_sub(start);
        if waited >= SETTLE_MS {
            released.map_err(|error| std::format!("the kernel's cache release before the reading was not complete after {waited} ms: {error}"))?;
            let Some(held) = last.arenas.clone() else {
                return Err(std::format!("the span arenas' slack was not from one complete release after {waited} ms"));
            };
            let closing = closing_stamp(&last).map_err(|why| std::format!(
                "the free count or the span arenas' spans changed after the reading's release after {waited} ms: {why}"))?;
            return Ok(hold(last, &[held.as_slice()], closing, begun));
        }
        let _ = time::sleep_ms(SETTLE_STEP_MS);
        let now_released = release_caches();
        let now = read()?;
        let still = now_released.is_ok() && released.is_ok()
            && now.receipts == 0 && last.receipts == 0
            && now.reclaim_outstanding == 0 && last.reclaim_outstanding == 0
            && now.free == last.free
            && match (&now.arenas, &last.arenas) {
                (Some(now), Some(last)) => mapping_moved(last, now).is_none(),
                _ => false,
            };
        let previous = std::mem::replace(&mut last, now).arenas;
        released = now_released;
        if still {
            if let (Ok(closing), Some(previous), Some(held)) = (closing_stamp(&last), &previous, last.arenas.clone()) {
                return Ok(hold(last, &[previous.as_slice(), held.as_slice()], closing, begun));
            }
        }
    }
}

impl Sample {
    /// `SUITE <id> MEMORY <when> ...`.
    pub fn record(&self, id: &str, when: &str) -> String {
        let mut line = std::format!("SUITE {id} MEMORY {when} free={} heap_free_kb={}", self.free, self.heap_free_kb);
        for (owner, count) in &self.owners {
            line.push_str(&std::format!(" {owner}={count}"));
        }
        line.push_str(&std::format!(" span_slack={} receipts={} settle_ms={}", self.span_slack(when), self.receipts, self.settle_ms));
        line
    }

    /// `SUITE_MEMORY_DETAIL <id> <when> slack arena=<name> spans=<n>
    /// used_bytes=<bytes> slack=<pages>`, one per span arena, the stamps
    /// this reading counts on its side of the verdict (DEV-144(2)).
    pub fn slack_records(&self, id: &str, when: &str) -> Vec<String> {
        self.counted(when).into_iter().flatten().map(|arena| std::format!(
            "SUITE_MEMORY_DETAIL {id} {when} slack arena={} spans={} used_bytes={} slack={}",
            arena.name, arena.spans, arena.used, arena.slack,
        )).collect()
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

/// The pages the span arenas' slack takes off the free count's shortfall:
/// per arena, its slack growth, but no more than the span pages it newly
/// mapped. A fresh span's unused pages are what the free count lost to
/// mapping it whole, so they come off; blocks freed inside a span that
/// stays mapped give back no frame, so they earn no credit against a leak
/// the free count saw (the review of e2542277f). A fall in slack, live
/// bytes filling mapped spans, is credited in full, so it adds. 0 when the
/// arenas differ between the readings, which fails the verdict anyway.
fn span_credit(before: &Sample, after: &Sample) -> i64 {
    let (Some(old), Some(new)) = (before.counted("before"), after.counted("after")) else { return 0 };
    if old.iter().map(|arena| &arena.name).ne(new.iter().map(|arena| &arena.name)) {
        return 0;
    }
    old.iter().zip(new).map(|(old, new)| {
        let grown = new.slack as i64 - old.slack as i64;
        let mapped = (new.spans as i64 - old.spans as i64) * SPAN_PAGES as i64;
        grown.min(mapped.max(0))
    }).sum()
}

/// The pages a suite left behind as the verdict counts them: the fall in
/// free pages less the span credit ([`span_credit`]), so span blocks count
/// by their bytes (DEV-144(2)). Negative when the suite gave memory back.
pub fn counted_shortfall(before: &Sample, after: &Sample) -> i64 {
    (before.free as i64 - after.free as i64) - span_credit(before, after)
}

/// `SUITE_MEMORY_DETAIL <id> verdict ...`: the verdict's figures, and the
/// span slack problem if there is one.
pub fn verdict_detail(id: &str, before: &Sample, after: &Sample) -> String {
    let mut line = std::format!(
        "SUITE_MEMORY_DETAIL {id} verdict free_short={} span_slack_before={} span_slack_after={} counted_short={}",
        before.free as i64 - after.free as i64, before.span_slack("before"), after.span_slack("after"), counted_shortfall(before, after),
    );
    if let Some(problem) = span_slack_problem(before, after) {
        line.push_str(" problem: ");
        line.push_str(&problem);
    }
    line
}

/// The verdict line, and whether the memory was reclaimed. A side that could not
/// be read counts as 0 free pages and the verdict is FAIL.
pub fn verdict(id: &str, before: Option<&Sample>, after: Option<&Sample>) -> (String, bool) {
    let reclaimed = match (before, after) {
        (Some(before), Some(after)) => span_slack_problem(before, after).is_none()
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
