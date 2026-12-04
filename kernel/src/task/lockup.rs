//! Fixed atomic scheduler evidence for ARM64 BXCAP LOCKUP.

use core::sync::atomic::{AtomicU64, Ordering};

#[path = "cpu_sample.rs"]
mod cpu_sample;
use cpu_sample::Sample;

pub(crate) const CPU_ROWS: usize = 8;
const WAIT_SLOTS: usize = 128;
pub(crate) const WAIT_ROWS: usize = 32;
const WORD_BITS: usize = u64::BITS as usize;
const NAME_WORDS: usize = 3;
pub(crate) const RUN_WINDOW_TICKS: usize = 1000;

static OWNER: Sample<3> = Sample::new();
static CURRENT: [AtomicU64; CPU_ROWS] = [const { AtomicU64::new(0) }; CPU_ROWS];
static RUNNING: [RunningSamples; CPU_ROWS] = [const { RunningSamples::new() }; CPU_ROWS];
static WAITS: [Sample<7>; WAIT_SLOTS] = [const { Sample::new() }; WAIT_SLOTS];
static CLAIMED: [AtomicU64; WAIT_SLOTS / WORD_BITS] =
    [const { AtomicU64::new(0) }; WAIT_SLOTS / WORD_BITS];
static OMITTED: AtomicU64 = AtomicU64::new(0);

pub(crate) enum Owner {
    Free,
    Updating,
    Held { cpu: u64, pc: u64, tick: u64 },
}

pub(crate) fn acquired(cpu: usize, pc: u64, tick: u64) {
    OWNER.store([cpu as u64 + 1, pc, tick]);
}

pub(crate) fn releasing() {
    OWNER.store([0; 3]);
}

pub(crate) fn current(cpu: usize, tid: u64) {
    CURRENT[cpu].store(tid, Ordering::Relaxed);
}

#[derive(Default)]
pub(crate) struct ThreadProgress {
    schedules: AtomicU64,
    waits_without_park: AtomicU64,
}

impl ThreadProgress {
    pub(crate) fn record_schedule_entry(&self) {
        self.schedules.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_wait_return(&self, parked: bool) {
        if !parked {
            self.waits_without_park.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn counts(&self) -> [u64; 2] {
        [
            self.schedules.load(Ordering::Relaxed),
            self.waits_without_park.load(Ordering::Relaxed),
        ]
    }
}

#[repr(align(64))]
struct RunningSamples {
    latest: Sample<9>,
    // Only this CPU's timer uses its history. Other CPUs read latest once.
    history: [[AtomicU64; 3]; RUN_WINDOW_TICKS],
}

impl RunningSamples {
    const fn new() -> Self {
        Self {
            latest: Sample::new(),
            history: [const { [const { AtomicU64::new(0) }; 3] }; RUN_WINDOW_TICKS],
        }
    }
}

#[inline]
pub(crate) fn record_running_tick(
    cpu: usize,
    tick: u64,
    elr: u64,
    lr: u64,
    tid: u64,
    [schedules, unparked]: [u64; 2],
) {
    let Some(samples) = RUNNING.get(cpu) else { return };
    let previous = &samples.history[(tick % RUN_WINDOW_TICKS as u64) as usize];
    // The active timer IRQ prevents another tick on this CPU until we return.
    // This slot last held the sample from exactly RUN_WINDOW_TICKS ticks ago.
    let old_tid = previous[0].load(Ordering::Relaxed);
    let old_schedules = previous[1].load(Ordering::Relaxed);
    let old_unparked = previous[2].load(Ordering::Relaxed);
    previous[0].store(tid, Ordering::Relaxed);
    previous[1].store(schedules, Ordering::Relaxed);
    previous[2].store(unparked, Ordering::Relaxed);
    samples.latest.store([
        tick,
        elr,
        lr,
        tid,
        schedules,
        unparked,
        u64::from(tick > RUN_WINDOW_TICKS as u64 && tid != 0 && old_tid == tid),
        schedules.wrapping_sub(old_schedules),
        unparked.wrapping_sub(old_unparked),
    ]);
}

pub(crate) enum Running {
    Unsampled,
    Updating,
    Sample {
        tick: u64,
        elr: u64,
        lr: u64,
        tid: u64,
        schedules: u64,
        unparked: u64,
        delta: Option<[u64; 2]>,
    },
}

impl RunningSamples {
    fn sample(&self) -> Running {
        match self.latest.load() {
            Some([0, ..]) => Running::Unsampled,
            Some([tick, elr, lr, tid, schedules, unparked, valid, schedule_delta, wait_delta]) => Running::Sample {
                tick,
                elr,
                lr,
                tid,
                schedules,
                unparked,
                delta: (valid != 0).then_some([schedule_delta, wait_delta]),
            },
            None => Running::Updating,
        }
    }
}

/// Use a local instruction address so inlining places the PC at the caller's
/// acquisition or wait publication. Reading LR in Rust would report a
/// compiler-dependent return address after the last function call.
#[inline(always)]
pub(crate) fn site_pc() -> u64 {
    let pc: u64;
    unsafe {
        core::arch::asm!("adr {pc}, 2f", "2:", pc = out(reg) pc, options(nomem, nostack, preserves_flags));
    }
    pc
}

pub(crate) fn name_words(name: &str) -> [u64; NAME_WORDS] {
    let mut bytes = [0; NAME_WORDS * 8];
    let mut len = name.len().min(bytes.len());
    while !name.is_char_boundary(len) {
        len -= 1;
    }
    bytes[..len].copy_from_slice(&name.as_bytes()[..len]);
    core::array::from_fn(|i| u64::from_ne_bytes(bytes[i * 8..][..8].try_into().unwrap()))
}

/// The process table publishes the command name into its thread's signal
/// mirror. The wait producer copies it while it owns the thread.
pub(crate) struct CommandName(Sample<NAME_WORDS>);

impl Default for CommandName {
    fn default() -> Self {
        Self(Sample::new())
    }
}

impl CommandName {
    pub(crate) fn publish(&self, name: &str) {
        self.0.store(name_words(name));
    }

    pub(crate) fn words(&self) -> [u64; NAME_WORDS] {
        self.0.load().unwrap_or_default()
    }
}

/// Each blocked thread owns one atomic slot until it wakes or is destroyed.
/// The slot lives in static storage so a capture cannot race a thread free.
#[derive(Default)]
pub(crate) struct WaitSite {
    slot: Option<usize>,
}

impl WaitSite {
    pub(crate) fn publish(
        &mut self,
        tid: u64,
        pid: u64,
        pc: u64,
        queue: u64,
        name: [u64; NAME_WORDS],
    ) {
        let index = *self.slot.get_or_insert_with(|| {
            // The scheduler mutex serializes claims. A concurrent drop only
            // releases bits, and the release of a bit follows clearing its row.
            for (word_index, claimed) in CLAIMED.iter().enumerate() {
                let bit = (!claimed.load(Ordering::Acquire)).trailing_zeros() as usize;
                if bit < WORD_BITS {
                    claimed.fetch_or(1 << bit, Ordering::Relaxed);
                    return word_index * WORD_BITS + bit;
                }
            }
            OMITTED.fetch_add(1, Ordering::Relaxed);
            WAIT_SLOTS
        });
        if let Some(slot) = WAITS.get(index) {
            slot.store([tid, pid, pc, queue, name[0], name[1], name[2]]);
        }
    }

    pub(crate) fn set_pc(&self, pc: u64) {
        if let Some(slot) = self.slot.and_then(|index| WAITS.get(index)) {
            // This thread owns the slot and the scheduler serializes its writes.
            let mut words = slot
                .words
                .each_ref()
                .map(|word| word.load(Ordering::Relaxed));
            words[2] = pc;
            slot.store(words);
        }
    }

    pub(crate) fn clear(&mut self) {
        if let Some(index) = self.slot.take() {
            if let Some(slot) = WAITS.get(index) {
                slot.store([0; 7]);
                CLAIMED[index / WORD_BITS]
                    .fetch_and(!(1 << (index % WORD_BITS)), Ordering::Release);
            } else {
                OMITTED.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

impl Drop for WaitSite {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct BlockedWait {
    pub tid: u64,
    pub pid: u64,
    pub site: u64,
    pub queue: u64,
    name: [u8; NAME_WORDS * 8],
}

impl BlockedWait {
    pub(crate) fn name(&self) -> &[u8] {
        let len = self
            .name
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(self.name.len());
        self.name.get(..len).unwrap_or_default()
    }
}

pub(crate) struct Snapshot {
    pub owner: Owner,
    pub current: [u64; CPU_ROWS],
    pub running: [Running; CPU_ROWS],
    pub count: usize,
    pub omitted: u64,
    pub updating: u64,
}

pub(crate) fn snapshot(waits: &mut [BlockedWait; WAIT_ROWS]) -> Snapshot {
    let owner = match OWNER.load() {
        Some([0, _, _]) => Owner::Free,
        Some([cpu, pc, tick]) => Owner::Held {
            cpu: cpu - 1,
            pc,
            tick,
        },
        None => Owner::Updating,
    };
    let current = CURRENT.each_ref().map(|tid| tid.load(Ordering::Relaxed));
    let running = RUNNING.each_ref().map(RunningSamples::sample);
    let mut count = 0;
    let mut omitted = OMITTED.load(Ordering::Relaxed);
    let mut updating = 0;
    for slot in &WAITS {
        match slot.load() {
            Some([0, ..]) => {}
            Some([tid, pid, site, queue, a, b, c]) => {
                if let Some(wait) = waits.get_mut(count) {
                    *wait = BlockedWait {
                        tid,
                        pid,
                        site,
                        queue,
                        name: [0; NAME_WORDS * 8],
                    };
                    for (bytes, word) in wait.name.chunks_exact_mut(8).zip([a, b, c]) {
                        bytes.copy_from_slice(&word.to_ne_bytes());
                    }
                    count += 1;
                } else {
                    omitted += 1;
                }
            }
            None => updating += 1,
        }
    }
    Snapshot {
        owner,
        current,
        running,
        count,
        omitted,
        updating,
    }
}

/// Text return addresses one wait row's stack scan keeps (`render_waits`).
#[cfg(feature = "profile")]
const SCAN_RETURNS: usize = 24;
/// Bytes of a parked thread's kernel stack the scan reads above its saved SP.
#[cfg(feature = "profile")]
const SCAN_BYTES: u64 = 64 * 1024;

/// The profiling kernel's wait census (`/proc/breenix/waits`): the
/// published wait rows (up to `WAIT_ROWS`, the rest counted as omitted),
/// and for each thread not running its state and the
/// kernel-text words found on its kernel stack above the saved SP, deepest
/// first. A word in text is a return-address candidate; the deepest ones
/// are the live frames, later ones can be stale. Diagnostic kernel only.
#[cfg(feature = "profile")]
pub(crate) fn render_waits() -> Result<alloc::string::String, core::fmt::Error> {
    use alloc::string::String;
    use core::fmt::Write;
    extern "C" {
        static __kernel_text_start: u8;
        static __kernel_text_end: u8;
    }
    let text = (
        core::ptr::addr_of!(__kernel_text_start) as u64,
        core::ptr::addr_of!(__kernel_text_end) as u64,
    );
    let mut waits = [BlockedWait::default(); WAIT_ROWS];
    let sample = snapshot(&mut waits);
    let mut out = String::new();
    writeln!(
        out,
        "waits rows={} omitted={} updating={} text={:#x}-{:#x} current={:?}",
        sample.count, sample.omitted, sample.updating, text.0, text.1, sample.current
    )?;
    for wait in waits.iter().take(sample.count) {
        let mut returns = [0u64; SCAN_RETURNS];
        let found = super::scheduler::with_thread_mut(wait.tid, |thread| {
            let state = thread.state;
            if state == super::thread::ThreadState::Running {
                return (state, 0, 0, 0);
            }
            let sp = thread.context.sp;
            let Some(top) = thread.kernel_stack_top.map(|top| top.as_u64()) else {
                return (state, sp, 0, 0);
            };
            let end = top.min(sp.saturating_add(SCAN_BYTES));
            let mut count = 0;
            let mut addr = (sp + 7) & !7;
            while addr + 8 <= end && count < SCAN_RETURNS {
                // In the parked thread's own stack between its saved SP and top.
                let word = unsafe { core::ptr::read_volatile(addr as *const u64) };
                if word >= text.0 && word < text.1 && word & 3 == 0 {
                    returns[count] = word;
                    count += 1;
                }
                addr += 8;
            }
            (state, sp, top, count)
        });
        let name = core::str::from_utf8(wait.name()).unwrap_or("?");
        write!(
            out,
            "wait tid={} pid={} site={:#x} queue={:#x} proc={}",
            wait.tid, wait.pid, wait.site, wait.queue, name
        )?;
        match found {
            Some((state, sp, top, count)) => {
                write!(out, " state={:?} sp={:#x} top={:#x} returns=", state, sp, top)?;
                for (i, word) in returns.iter().take(count).enumerate() {
                    write!(out, "{}{:#x}", if i == 0 { "" } else { "," }, word)?;
                }
                writeln!(out)?;
            }
            None => writeln!(out, " state=gone")?,
        }
    }
    Ok(out)
}
