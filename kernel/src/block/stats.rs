//! The I/O counters `/proc/diskstats` reports for each disk and partition: the
//! 17 fields of the kernel's published "I/O statistics fields" document
//! (Documentation/admin-guide/iostats), which proc(5) names as their source.
//!
//! A request is one call to a disk's `BlockDevice` methods. Breenix has no
//! queue that merges requests and sends no discards, so those fields are 0.
//!
//! Field 4 is the sum over reads of the time each took, which is the integral
//! of the number of reads in progress. Keeping that integral needs no start
//! time for each request, so a write that `start_write` leaves on the device
//! is counted until its `finish_write`.

use crate::sync::SpinLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Read,
    Write,
    Flush,
}

#[derive(Clone, Copy)]
struct Line {
    active: u64,
    completed: u64,
    bytes: u64,
    time_ns: u64,
}

#[derive(Clone, Copy)]
pub struct Counters {
    /// By `Kind`.
    lines: [Line; 3],
    /// When the integrals below and in `lines` were last brought up to date.
    at_ns: u64,
    busy_ns: u64,
    weighted_ns: u64,
}

impl Counters {
    const NEW: Self = Self {
        lines: [Line { active: 0, completed: 0, bytes: 0, time_ns: 0 }; 3],
        at_ns: 0,
        busy_ns: 0,
        weighted_ns: 0,
    };

    fn advance(&mut self, now: u64) {
        let passed = now.saturating_sub(self.at_ns);
        self.at_ns = self.at_ns.max(now);
        let mut active = 0;
        for line in &mut self.lines {
            line.time_ns += passed * line.active;
            active += line.active;
        }
        self.weighted_ns += passed * active;
        if active != 0 {
            self.busy_ns += passed;
        }
    }

    fn begin(&mut self, now: u64, kind: Kind) {
        self.advance(now);
        self.lines[kind as usize].active += 1;
    }

    fn end(&mut self, now: u64, kind: Kind, completed: bool) {
        self.advance(now);
        let line = &mut self.lines[kind as usize];
        line.active = line.active.saturating_sub(1);
        line.completed += u64::from(completed);
    }

    /// Fields 1 to 17 in order. Sectors are 512 bytes whatever the disk's own.
    pub fn fields(&self) -> [u64; 17] {
        const SECTOR: u64 = 512;
        const MS: u64 = 1_000_000;
        let [read, write, flush] = self.lines;
        [
            read.completed, 0, read.bytes / SECTOR, read.time_ns / MS,
            write.completed, 0, write.bytes / SECTOR, write.time_ns / MS,
            read.active + write.active + flush.active, self.busy_ns / MS, self.weighted_ns / MS,
            0, 0, 0, 0,
            flush.completed, flush.time_ns / MS,
        ]
    }
}

/// One disk's or partition's counters, kept from the first time it is found
/// until shutdown. Partitions of a disk are told apart by their first sector.
pub struct Stats {
    owner: spin::Once<(usize, u64)>,
    counters: SpinLock<Counters>,
}

/// More than the disks and partitions of any supported machine. One past the
/// limit has no counters and no `/proc/diskstats` line, rather than zeros.
const LIMIT: usize = 128;
static STATS: [Stats; LIMIT] =
    [const { Stats { owner: spin::Once::new(), counters: SpinLock::new(Counters::NEW) } }; LIMIT];
static REGISTER: SpinLock<()> = SpinLock::new(());

/// The counters of the device whose first sector is `first` of disk `disk`.
pub fn of(disk: usize, first: u64) -> Option<&'static Stats> {
    let _register = REGISTER.lock();
    STATS.iter().find(|stats| *stats.owner.call_once(|| (disk, first)) == (disk, first))
}

impl Stats {
    fn begin(&self, kind: Kind) {
        self.counters.lock().begin(now(), kind);
    }

    fn end(&self, kind: Kind, completed: bool) {
        self.counters.lock().end(now(), kind, completed);
    }

    /// The requests begun so far, whether they completed or are in progress.
    pub fn begun(&self) -> u64 {
        self.counters.lock().lines.iter().map(|line| line.active + line.completed).sum()
    }

    fn transferred(&self, kind: Kind, bytes: usize) {
        self.counters.lock().lines[kind as usize].bytes += bytes as u64;
    }

    pub fn fields(&self) -> [u64; 17] {
        let mut counters = self.counters.lock();
        counters.advance(now());
        counters.fields()
    }
}

/// One request in progress. It counts as completed only through `completed`:
/// dropping it ends a request that failed.
pub struct Request {
    stats: Option<&'static Stats>,
    kind: Kind,
}

impl Request {
    pub fn begin(stats: Option<&'static Stats>, kind: Kind) -> Self {
        if let Some(stats) = stats {
            stats.begin(kind);
        }
        Self { stats, kind }
    }

    /// The whole request of `bytes` bytes succeeded.
    pub fn completed(mut self, bytes: usize) {
        if let Some(stats) = self.stats.take() {
            stats.transferred(self.kind, bytes);
            stats.end(self.kind, true);
        }
    }

    /// `start_write` left the write on the device: it stays in progress until
    /// `finish_started`.
    pub fn started(mut self) {
        self.stats = None;
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        if let Some(stats) = self.stats {
            stats.end(self.kind, false);
        }
    }
}

/// The request of `bytes` bytes that `started` left in progress, to end as any
/// other does.
pub fn finish_started(stats: Option<&'static Stats>, bytes: usize, completed: bool) {
    let request = Request { stats, kind: Kind::Write };
    if completed {
        request.completed(bytes);
    }
}

#[cfg(any(target_os = "none", target_os = "breenix"))]
fn now() -> u64 {
    let (seconds, nanoseconds) = crate::time::get_monotonic_time_ns();
    seconds * 1_000_000_000 + nanoseconds
}

#[cfg(not(any(target_os = "none", target_os = "breenix")))]
fn now() -> u64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn times_are_the_integrals_the_iostats_fields_define() {
        let mut counters = Counters::NEW;
        counters.begin(10 * MS, Kind::Read);
        counters.begin(12 * MS, Kind::Write);
        counters.lines[Kind::Read as usize].bytes += 8192;
        counters.end(15 * MS, Kind::Read, true);
        assert_eq!(counters.fields()[8], 1, "field 9 is the requests in progress");
        counters.lines[Kind::Write as usize].bytes += 512;
        counters.end(22 * MS, Kind::Write, true);
        // Idle from 22 to 100 ms, then a 4 ms flush, then a failed read.
        counters.begin(100 * MS, Kind::Flush);
        counters.end(104 * MS, Kind::Flush, true);
        counters.begin(104 * MS, Kind::Read);
        counters.end(105 * MS, Kind::Read, false);
        assert_eq!(
            counters.fields(),
            [1, 0, 16, 6, 1, 0, 1, 10, 0, 17, 20, 0, 0, 0, 0, 1, 4],
        );
    }

    #[test]
    fn a_started_write_is_in_progress_until_it_is_finished() {
        let stats = of(0x57a7_0001, 0);
        let counts = || {
            let fields = stats.unwrap().fields();
            (fields[4], fields[6], fields[8])
        };
        // Field 7 counts the sectors written, so a failed write leaves it as it was.
        Request::begin(stats, Kind::Write).started();
        assert_eq!(counts(), (0, 0, 1));
        finish_started(stats, 4096, false);
        assert_eq!(counts(), (0, 0, 0));
        Request::begin(stats, Kind::Write).started();
        assert_eq!(stats.unwrap().begun(), 1);
        finish_started(stats, 4096, true);
        assert_eq!(stats.unwrap().begun(), 1);
        assert_eq!(counts(), (1, 8, 0));
        Request::begin(stats, Kind::Write).completed(512);
        assert_eq!(counts(), (2, 9, 0));
        // A failed one is neither completed nor left in progress.
        drop(Request::begin(stats, Kind::Write));
        assert_eq!(counts(), (2, 9, 0));
    }

    #[test]
    fn a_disk_and_its_partitions_have_counters_of_their_own() {
        let (disk, part) = (of(0x57a7_0002, 0).unwrap(), of(0x57a7_0002, 2048).unwrap());
        Request::begin(Some(part), Kind::Read).completed(512);
        assert_eq!((disk.fields()[0], part.fields()[0]), (0, 1));
        assert!(core::ptr::eq(part, of(0x57a7_0002, 2048).unwrap()));
    }
}
