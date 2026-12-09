//! The serial engine: one host thread runs the foreground's operations and
//! the commit worker's passes, each on its own virtual timeline.
//!
//! Virtual time on a timeline advances by the native time the host spends
//! in filesystem code on that timeline, by the device model's latency for
//! each block call, and by the modeled constants in `costs`. The foreground
//! runs bbench's syscalls; the worker runs `commit_due` passes when the
//! foreground wakes it (the worker signal's epoch moves) or its deadline
//! passes, and the passes a host foreground drives in place of the worker
//! thread (sync, admission) are moved onto the worker's timeline, the
//! foreground waiting for their end plus a wake. Mount-lock contention is
//! modeled from the worker's hold intervals: a foreground attempt inside one
//! waits for its end plus a hand-off. The device is one FIFO server whose
//! busy intervals both timelines share.
use super::costs;
use crate::breenfs::preempt::context::{self, Event};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;

/// The host-native clock: this thread's CPU time, so that time the host
/// spends running other processes (a loaded build host) is not charged to
/// the virtual timelines. Reading it costs about 125 ns on the host
/// (`READ_COST`), which the segment accounting takes back off.
fn cpu_now() -> u64 {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn clock_gettime_nsec_np(clock: u32) -> u64;
        }
        const CLOCK_THREAD_CPUTIME_ID: u32 = 16;
        // SAFETY: a libSystem call with no pointer arguments.
        unsafe { clock_gettime_nsec_np(CLOCK_THREAD_CPUTIME_ID) }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: writes the current thread's CPU time into `ts`.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
        ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
    }
}

/// The measured cost of one `cpu_now` (`install`), the same on both host
/// threads.
static READ_COST: AtomicU64 = AtomicU64::new(0);

fn read_cost() -> u64 {
    READ_COST.load(Ordering::Relaxed)
}

/// One native segment: its start on the CPU clock and the clock reads made
/// inside it, each of whose cost is taken off the segment.
#[derive(Clone, Copy)]
struct Seg {
    start: u64,
    reads: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Line {
    Fg,
    Wk,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Read,
    Write,
    Flush,
}

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub at_ns: u64,
    pub done_ns: u64,
    pub kind: Kind,
    pub offset: u64,
    pub len: u64,
    pub worker: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Counters {
    pub write_calls: u64,
    pub write_bytes: u64,
    pub write_chains: u64,
    pub checkpoint_data_runs: u64,
    pub read_calls: u64,
    pub read_bytes: u64,
    pub flushes: u64,
    pub fg_lock_attempts: u64,
    pub fg_lock_waits: u64,
    pub fg_lock_wait_ns: u64,
    /// Foreground mount-lock waits longer than `LONG_WAIT_NS`, and their time.
    pub fg_lock_long_waits: u64,
    pub fg_lock_long_wait_ns: u64,
    pub worker_holds: u64,
    pub worker_hold_ns: u64,
    /// Foreground mount-lock holds and their virtual time, device waits
    /// inside them included.
    pub fg_holds: u64,
    pub fg_hold_ns: u64,
    pub worker_passes: u64,
    pub inline_passes: u64,
    pub inline_publications: u64,
    pub publications: u64,
    pub observer_events: u64,
    pub device_wait_fg_ns: u64,
    pub device_wait_wk_ns: u64,
    pub modeled_ns: u64,
    /// Mount-lock holds by the innermost cost phase open on the holding
    /// line when the hold began ("wk:" or "fg:" then op.phase): count, ns.
    pub holds_by_phase: std::collections::BTreeMap<String, (u64, u64)>,
}

struct Inline {
    fg_at: u64,
    published: u64,
    free_before: u64,
    running: bool,
}

pub struct Engine {
    line: Line,
    fg: u64,
    wk: u64,
    wk_free: u64,
    seg: Option<Seg>,
    fg_page_edit: bool,
    last_read: [u64; 2],
    sim_pass: bool,
    inline: Option<Inline>,
    busy: Vec<(u64, u64)>,
    holds: Vec<(u64, u64)>,
    hold_start: Option<u64>,
    fg_hold_start: Option<u64>,
    /// Open cost phases on each line, innermost last, and the label each
    /// line's current hold is attributed to: the first phase begun inside
    /// the hold, else the innermost one open when it began.
    phases: [Vec<(&'static str, &'static str)>; 2],
    hold_label: [Option<(&'static str, &'static str)>; 2],
    hold_relabeled: [bool; 2],
    /// The mounted filesystem's state lock (`measurement::state_lock`). A
    /// worker hold of any other mount lock (the device's publication lock)
    /// neither delays a foreground attempt nor counts as a mount-lock hold.
    pub state_lock: Option<usize>,
    /// The worker's holds of those other locks: lock, start.
    private_holds: Vec<(usize, u64)>,
    since_flush_bytes: u64,
    since_flush_calls: u64,
    debt: f64,
    pub event_cost_ns: f64,
    pub c: Counters,
    pub log: Vec<Request>,
    pub log_on: bool,
    pub device: costs::Device,
    sequential_profile: bool,
    checkpoint_direct: bool,
    pub checkpoint_frames: Option<std::sync::Arc<AtomicU64>>,
    pub pending: Option<u64>,
    pub timer: u64,
    pub epoch: u64,
    /// Reads the mounted filesystem's worker epoch.
    pub epoch_probe: Option<Box<dyn Fn() -> u64>>,
    /// The mounted filesystem's commit signal (the address its
    /// `CommitWait` events carry) and its waiters' epoch.
    pub waiter_probe: Option<(usize, Box<dyn Fn() -> u64>)>,
    /// Overlap mode: the waiters' epoch the parked foreground waits past.
    fg_waiting: Option<u64>,
    /// Overlap mode: the foreground is parked on a contended lock. In the
    /// kernel the holder's release wakes it and it runs from there on its
    /// own CPU, so once the worker holds no lock the foreground takes its
    /// turn at the worker's next event (`waiter_woken`, `observe`), rather
    /// than at the worker's next device call or the end of its pass. The
    /// foreground sets it and the worker reads it, each holding the baton.
    fg_lock_parked: bool,
    /// The worker released its last lock while the foreground was parked
    /// on one.
    lock_released: bool,
}

impl Engine {
    fn new() -> Self {
        let sequential_profile = costs::sequential_profile();
        Self {
            line: Line::Fg,
            fg: 0,
            wk: 0,
            wk_free: 0,
            seg: None,
            fg_page_edit: false,
            last_read: [0; 2],
            sim_pass: false,
            inline: None,
            busy: Vec::new(),
            holds: Vec::new(),
            hold_start: None,
            fg_hold_start: None,
            phases: [Vec::new(), Vec::new()],
            hold_label: [None, None],
            hold_relabeled: [false, false],
            state_lock: None,
            private_holds: Vec::new(),
            since_flush_bytes: 0,
            since_flush_calls: 0,
            debt: 0.0,
            event_cost_ns: 0.0,
            c: Counters::default(),
            log: Vec::new(),
            log_on: true,
            device: if sequential_profile { costs::SEQUENTIAL_DEVICE } else { costs::DEVICE },
            sequential_profile,
            checkpoint_direct: std::env::var_os("BREENFS_SIM_CHECKPOINT_DIRECT")
                .is_some_and(|value| value == "1"),
            checkpoint_frames: None,
            pending: None,
            timer: u64::MAX,
            epoch: 0,
            epoch_probe: None,
            waiter_probe: None,
            fg_waiting: None,
            fg_lock_parked: false,
            lock_released: false,
        }
    }
    /// On the worker thread, holding no lock: whether the parked
    /// foreground's wait has been woken (its signal's epoch moved). A
    /// foreground parked on a lock is woken at the worker's next event
    /// (`lock_released`): a guard's Release is observed before its unlock.
    fn waiter_woken(&mut self) -> bool {
        if self.hold_start.is_some() || !self.private_holds.is_empty() || overlap::this_thread() != Line::Wk {
            return false;
        }
        if self.fg_lock_parked {
            self.lock_released = true;
            return false;
        }
        let moved = match (self.fg_waiting, self.waiter_probe.as_ref()) {
            (Some(epoch), Some((_, probe))) => probe() != epoch,
            _ => false,
        };
        if moved {
            self.fg_waiting = None;
        }
        moved
    }
    fn base(&mut self) -> &mut u64 {
        match self.line {
            Line::Fg => &mut self.fg,
            Line::Wk => &mut self.wk,
        }
    }
    /// Native time in the running segment: CPU time since its start, less
    /// one clock read per read made (the start's own read included).
    fn seg_elapsed(&mut self) -> u64 {
        let Some(seg) = self.seg.as_mut() else { return 0 };
        let now = cpu_now();
        seg.reads += 1;
        let elapsed = (now - seg.start).saturating_sub(seg.reads * read_cost());
        if self.line == Line::Fg && self.fg_page_edit {
            (elapsed as f64 * costs::GUEST_PAGE_EDIT_FACTOR) as u64
        } else {
            elapsed
        }
    }
    fn now(&mut self) -> u64 {
        let elapsed = self.seg_elapsed();
        let base = match self.line {
            Line::Fg => self.fg,
            Line::Wk => self.wk,
        };
        // A later read can net less than an earlier one by a read's jitter;
        // the clock the filesystem reads stays monotonic on each line.
        let line = self.line as usize;
        let at = (base + elapsed).max(self.last_read[line]);
        self.last_read[line] = at;
        at
    }
    fn pause(&mut self) {
        let elapsed = self.seg_elapsed();
        if self.seg.take().is_some() {
            let floor = self.last_read[self.line as usize];
            let base = self.base();
            *base = (*base + elapsed).max(floor);
        }
    }
    fn resume(&mut self) {
        debug_assert!(self.seg.is_none());
        self.seg = Some(Seg { start: cpu_now(), reads: 0 });
    }
    /// Remove the measured cost of one observer dispatch from the running
    /// timeline: it is host bookkeeping the kernel does not execute.
    fn charge_event(&mut self) {
        self.c.observer_events += 1;
        self.debt += self.event_cost_ns;
        if self.debt >= 1.0 {
            let whole = self.debt as u64;
            self.debt -= whole as f64;
            let base = self.base();
            *base = base.saturating_sub(whole);
        }
    }
    /// The earliest start at or after `at` with `cost` free on the device.
    fn book(&mut self, at: u64, cost: u64) -> (u64, u64) {
        let mut start = at;
        let mut index = 0;
        // Intervals are sorted and disjoint.
        while index < self.busy.len() {
            let (a, b) = self.busy[index];
            if b <= start {
                index += 1;
                continue;
            }
            if a >= start + cost {
                break;
            }
            start = b;
            index += 1;
        }
        let end = start + cost;
        let at_index = self.busy.partition_point(|&(a, _)| a < start);
        self.busy.insert(at_index, (start, end));
        // Forget intervals both timelines have passed.
        let floor = self.fg.min(self.wk_free).min(self.wk);
        if self.busy.len() > 64 {
            let keep = self.busy.partition_point(|&(_, b)| b < floor);
            self.busy.drain(..keep);
        }
        (start, end)
    }
}

/// The engine both host threads use. One thread runs simulator code at a
/// time: the overlapped worker (`overlap`) runs only while the foreground
/// waits for the baton, and the other way round, and the RefCell catches a
/// nested borrow.
struct Global(RefCell<Engine>);
// SAFETY: access is serialized by the baton (`Baton::hand`): a thread touches
// the engine only while `Baton::turn` names it, and the handoff goes through
// a Mutex, which orders the two threads' accesses.
unsafe impl Sync for Global {}
// SAFETY: as above; one thread at a time holds the baton that uses the engine.
unsafe impl Send for Global {}
impl Global {
    fn with<R>(&self, f: impl FnOnce(&RefCell<Engine>) -> R) -> R {
        f(&self.0)
    }
}
static ENGINE: LazyLock<Global> = LazyLock::new(|| Global(RefCell::new(Engine::new())));

pub fn with<R>(f: impl FnOnce(&mut Engine) -> R) -> R {
    ENGINE.with(|engine| f(&mut engine.borrow_mut()))
}

/// Overlapped commit worker (design 12 Q9): the worker's passes run on a
/// second host thread, and the two threads take turns. The worker hands the
/// baton to the foreground at each device call it waits for (its timeline
/// stands at the call's completion) and at each contended lock or wait; the
/// foreground hands it back at a syscall boundary, a device call or a
/// contended lock or wait once its timeline has passed the worker's resume
/// time. So a checkpoint's freeze-to-install overlaps the foreground's
/// operations as it does in the kernel, while each native segment is still
/// timed alone. Turns are decided by the two virtual clocks.
pub mod overlap {
    use super::{with, Line};
    use std::sync::{Condvar, Mutex};

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Worker {
        /// No pass: the worker thread waits for a job.
        Idle,
        /// A pass is due to start at this time.
        Scheduled(u64),
        /// Inside a pass, waiting for a device call that completes at this
        /// time, or for a lock or wait the foreground holds.
        Suspended(u64),
    }

    pub enum Job {
        Pass(u64),
        Exit,
    }

    pub struct State {
        pub turn: Line,
        pub job: Option<Job>,
        pub worker: Worker,
        pub active: bool,
        /// Handoffs, for the report.
        pub handoffs: u64,
        /// Where the handing line's clock stood: a blocked receiver resumes
        /// no earlier.
        stood: u64,
        /// Blocked handoffs in a row; both lines blocked on each other is a
        /// simulator deadlock.
        blocked_run: u64,
    }

    pub static STATE: Mutex<State> = Mutex::new(State {
        turn: Line::Fg,
        job: None,
        worker: Worker::Idle,
        active: false,
        handoffs: 0,
        stood: 0,
        blocked_run: 0,
    });
    static CV: Condvar = Condvar::new();

    pub fn active() -> bool {
        STATE.lock().unwrap().active
    }
    pub fn worker() -> Worker {
        STATE.lock().unwrap().worker
    }
    /// Baton handoffs so far, readable without the baton's mutex.
    static HANDOFFS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    pub fn handoffs() -> u64 {
        HANDOFFS.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub fn set_worker(worker: Worker) {
        STATE.lock().unwrap().worker = worker;
    }

    /// Give the baton to the other line and wait for it to come back.
    /// `blocked`: this line waits for the other (a contended lock or wait),
    /// so its clock moves to where the other line stood when it handed back.
    pub fn hand(blocked: bool) {
        hand_from(blocked, None);
    }

    /// `hand`, with the clock a blocked receiver resumes from given: a
    /// device call's issue time rather than its completion.
    pub fn hand_from(blocked: bool, stood: Option<u64>) {
        // The turn is the thread's; the clock is the line in effect, which
        // on the foreground thread is the worker's while it drives a pass
        // in place of the worker (a host-only path).
        let me = this_thread();
        let (line, running, at) = with(|engine| {
            let running = engine.seg.is_some();
            engine.pause();
            let at = match engine.line {
                Line::Fg => engine.fg,
                Line::Wk => engine.wk,
            };
            (engine.line, running, at)
        });
        let other = match me {
            Line::Fg => Line::Wk,
            Line::Wk => Line::Fg,
        };
        let resume_from = {
            let mut state = STATE.lock().unwrap();
            state.turn = other;
            state.handoffs += 1;
            HANDOFFS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            state.stood = stood.unwrap_or(at);
            if blocked {
                state.blocked_run += 1;
                assert!(state.blocked_run < 10_000_000, "simulator deadlock: both lines blocked on each other");
            } else {
                state.blocked_run = 0;
            }
            CV.notify_all();
            while state.turn != me {
                state = CV.wait(state).unwrap();
            }
            state.stood
        };
        with(|engine| {
            engine.line = line;
            if blocked {
                let mine = match line {
                    Line::Fg => &mut engine.fg,
                    Line::Wk => &mut engine.wk,
                };
                *mine = (*mine).max(resume_from);
            }
            if running {
                engine.resume();
            }
        });
    }

    std::thread_local! {
        static WORKER_THREAD: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }

    /// Mark the calling thread as the overlapped worker's.
    pub fn mark_worker_thread() {
        WORKER_THREAD.with(|flag| flag.set(true));
    }

    /// Which turn the calling thread takes.
    pub fn this_thread() -> Line {
        if WORKER_THREAD.with(core::cell::Cell::get) {
            Line::Wk
        } else {
            Line::Fg
        }
    }

    /// Post `job` for the worker thread.
    pub fn post(job: Job) {
        STATE.lock().unwrap().job = Some(job);
    }

    /// The worker thread: wait for the baton, take the job, run it.
    /// Returns when it takes `Exit`.
    pub fn wait_job() -> Job {
        let mut state = STATE.lock().unwrap();
        loop {
            if state.turn == Line::Wk {
                if let Some(job) = state.job.take() {
                    return job;
                }
            }
            state = CV.wait(state).unwrap();
        }
    }

    /// The worker thread finished a job: the baton goes to the foreground
    /// and the worker thread waits for the next job.
    pub fn job_done() {
        let at = with(|engine| {
            engine.pause();
            engine.wk
        });
        let mut state = STATE.lock().unwrap();
        state.turn = Line::Fg;
        state.handoffs += 1;
        HANDOFFS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        state.stood = at;
        state.blocked_run = 0;
        CV.notify_all();
    }
}

/// The clock `monotonic_ns` reads (commit_signal::host_clock).
fn clock() -> u64 {
    ENGINE.with(|engine| engine.borrow_mut().now())
}

/// Install the clock and the observers, and measure one observer dispatch.
/// The per-thread part of `install`, for the overlapped worker's thread:
/// the filesystem's observer is a thread-local.
pub fn install_thread() {
    context::observer(Some(Box::new(observe)));
    context::skip_hot(true);
}

/// A contended spin lock or sleep lock: the other thread's turn when
/// overlapped; otherwise what the host lock does alone.
fn contended_spin() {
    if !contend_lock() {
        core::hint::spin_loop();
    }
}
fn contended_lock_sleep() {
    if !contend_lock() {
        std::thread::yield_now();
    }
}
fn contended_sleep() {
    if !contend() {
        std::thread::yield_now();
    }
}
/// A contended lock: the foreground marks itself parked on it
/// (`Engine::fg_lock_parked`) while the other line has the turn.
fn contend_lock() -> bool {
    let fg = overlap::active() && overlap::this_thread() == Line::Fg;
    if fg {
        with(|engine| engine.fg_lock_parked = true);
    }
    let contended = contend();
    if fg {
        with(|engine| engine.fg_lock_parked = false);
    }
    contended
}

pub fn install() {
    crate::breenfs::commit_signal::host_clock::set(Some(clock));
    install_thread();
    crate::counted_mutex::on_contended(Some(contended_spin));
    crate::sleep_lock::host_park::set(Some(contended_lock_sleep));
    crate::breenfs::commit_signal::host_wait::set(Some(contended_sleep));
    crate::breenfs::vfs::measurement::on_worker_scope(Some(worker_scope));
    // The dispatch the filesystem's own observe() makes: a thread-local
    // take, the call and the put back, with this engine's handler.
    // The clock's own read cost first: the smallest step between back-to-back
    // reads over many tries is one read.
    let mut steps: Vec<u64> = (0..20_000)
        .map(|_| {
            let a = cpu_now();
            cpu_now() - a
        })
        .collect();
    steps.sort_unstable();
    READ_COST.store(steps[steps.len() / 2], Ordering::Relaxed);
    const N: u32 = 200_000;
    let mut best = f64::MAX;
    for _ in 0..5 {
        let start = cpu_now();
        for _ in 0..N {
            context::observe(Event::Touch);
        }
        best = best.min((cpu_now() - start) as f64 / f64::from(N));
    }
    with(|engine| {
        engine.event_cost_ns = best;
        engine.c = Counters::default();
    });
}

/// A foreground mount-lock wait longer than this is counted apart: a wait
/// behind a worker's long hold rather than behind another short one.
const LONG_WAIT_NS: u64 = 100_000;

fn observe(event: Event) {
    let parked = matches!(event, Event::CommitWait { .. });
    let mut wake_fg = false;
    ENGINE.with(|engine| {
        let mut engine = engine.borrow_mut();
        engine.charge_event();
        // The lock the parked foreground waits on is unlocked by now: its
        // turn, unless the worker is taking a lock again.
        if !matches!(event, Event::Acquire(_))
            && overlap::this_thread() == Line::Wk
            && engine.hold_start.is_none()
            && engine.private_holds.is_empty()
            && core::mem::take(&mut engine.lock_released)
            && engine.fg_lock_parked
        {
            wake_fg = true;
        }
        match event {
            Event::CommitWait { signal, epoch } if engine.line == Line::Fg && overlap::this_thread() == Line::Fg => {
                if engine.waiter_probe.as_ref().is_some_and(|&(waited, _)| waited == signal) {
                    engine.fg_waiting = Some(epoch);
                }
            }
            Event::Phase { op: "write", phase: "inode-edit", begin }
                if engine.sequential_profile && engine.line == Line::Fg =>
            {
                let running = engine.seg.is_some();
                engine.pause();
                engine.fg_page_edit = begin;
                if running {
                    engine.resume();
                }
            }
            Event::CheckpointDataCopy(bytes) if engine.line == Line::Wk => {
                if let Some(frames) = &engine.checkpoint_frames {
                    frames.fetch_add(bytes.div_ceil(4096) as u64, Ordering::Release);
                }
                if bytes == 1 << 20 {
                    engine.c.checkpoint_data_runs += 1;
                    if engine.sequential_profile && !engine.checkpoint_direct {
                        *engine.base() += costs::SEQUENTIAL_CHECKPOINT_VA_NS;
                    }
                }
            }
            Event::MountAttempt(_) if engine.line == Line::Fg => {
                engine.c.fg_lock_attempts += 1;
                let at = engine.now();
                if let Some(&(_, end)) = engine.holds.iter().find(|&&(a, b)| a <= at && at < b) {
                    let wait = end - at + costs::LOCK_HANDOFF_NS;
                    engine.fg += wait;
                    engine.c.fg_lock_waits += 1;
                    engine.c.fg_lock_wait_ns += wait;
                    if wait > LONG_WAIT_NS {
                        engine.c.fg_lock_long_waits += 1;
                        engine.c.fg_lock_long_wait_ns += wait;
                    }
                }
            }
            Event::Acquire(_) if engine.line == Line::Fg => {
                if engine.fg_hold_start.is_none() {
                    engine.fg_hold_start = Some(engine.now());
                    engine.hold_label[0] = engine.phases[0].last().copied();
                    engine.hold_relabeled[0] = false;
                }
            }
            Event::Acquire(lock) if engine.line == Line::Wk && engine.state_lock.is_some_and(|state| state != lock) => {
                let at = engine.now();
                engine.private_holds.push((lock, at));
            }
            Event::Release(lock) if engine.line == Line::Wk && engine.state_lock.is_some_and(|state| state != lock) => {
                if let Some(i) = engine.private_holds.iter().rposition(|&(l, _)| l == lock) {
                    let (_, start) = engine.private_holds.remove(i);
                    let end = engine.now();
                    let slot = engine.c.holds_by_phase.entry("wk-private:publication-lock".to_string()).or_default();
                    slot.0 += 1;
                    slot.1 += end - start;
                }
                wake_fg = engine.waiter_woken();
            }
            Event::Acquire(_) if engine.line == Line::Wk => {
                if engine.hold_start.is_none() {
                    engine.hold_start = Some(engine.now());
                    engine.hold_label[1] = engine.phases[1].last().copied();
                    engine.hold_relabeled[1] = false;
                }
            }
            Event::Phase { op, phase, begin } => {
                let line = engine.line as usize;
                if begin {
                    engine.phases[line].push((op, phase));
                    let held = if line == 0 { engine.fg_hold_start.is_some() } else { engine.hold_start.is_some() };
                    if held && !engine.hold_relabeled[line] {
                        engine.hold_label[line] = Some((op, phase));
                        engine.hold_relabeled[line] = true;
                    }
                } else if let Some(at) = engine.phases[line].iter().rposition(|&p| p == (op, phase)) {
                    engine.phases[line].remove(at);
                }
                if op == "commit" && phase == "publication" && !begin {
                    engine.c.publications += 1;
                    if let Some(frames) = &engine.checkpoint_frames {
                        frames.store(0, Ordering::Release);
                    }
                }
            }
            Event::Release(_) if engine.line == Line::Wk => {
                if let Some(start) = engine.hold_start.take() {
                    let end = engine.now();
                    engine.c.worker_holds += 1;
                    engine.c.worker_hold_ns += end - start;
                    let label = engine.hold_label[1].take().map_or("wk:none".to_string(), |(o, p)| format!("wk:{o}.{p}"));
                    let slot = engine.c.holds_by_phase.entry(label).or_default();
                    slot.0 += 1;
                    slot.1 += end - start;
                    if engine.holds.len() > 256 {
                        let floor = engine.fg;
                        engine.holds.retain(|&(_, b)| b > floor);
                    }
                    engine.holds.push((start, end));
                }
                wake_fg = engine.waiter_woken();
            }
            // The foreground's wake of the worker is stamped at the first
            // mount-lock release after it: the worker's pass starts from there.
            Event::Release(_) if engine.line == Line::Fg => {
                if let Some(start) = engine.fg_hold_start.take() {
                    let end = engine.now();
                    engine.c.fg_holds += 1;
                    engine.c.fg_hold_ns += end - start;
                    let label = engine.hold_label[0].take().map_or("fg:none".to_string(), |(o, p)| format!("fg:{o}.{p}"));
                    let slot = engine.c.holds_by_phase.entry(label).or_default();
                    slot.0 += 1;
                    slot.1 += end - start;
                }
                if engine.pending.is_some() {
                    return;
                }
                let moved = engine.epoch_probe.as_ref().is_some_and(|probe| probe() != engine.epoch);
                if moved {
                    engine.pending = Some(engine.now());
                }
            }
            _ => {}
        }
    });
    // A commit wait: crash mode runs the commit worker here (world::on_park).
    if parked {
        super::world::park();
        with(|engine| engine.fg_waiting = None);
    }
    // The worker woke the parked foreground: in the kernel it runs from the
    // wake on its own CPU, so the turn goes to it here rather than at the
    // worker's next device call or the end of its pass.
    if wake_fg {
        let at = with(|engine| engine.now());
        overlap::set_worker(overlap::Worker::Suspended(at));
        overlap::hand(false);
    }
}

/// A worker pass starts or ends on this thread. The engine's own passes
/// already run on the worker's timeline; a pass a foreground caller drives in
/// place of the worker thread moves there for its length.
fn worker_scope(begin: bool) {
    ENGINE.with(|engine| {
        let mut engine = engine.borrow_mut();
        if engine.sim_pass {
            return;
        }
        if begin {
            if engine.inline.is_some() {
                return;
            }
            let running = engine.seg.is_some();
            engine.pause();
            let fg_at = engine.fg;
            let free_before = engine.wk_free;
            engine.wk = (fg_at + costs::WAKE_IPI_NS).max(engine.wk_free);
            engine.line = Line::Wk;
            let published = engine.c.publications;
            engine.inline = Some(Inline { fg_at, published, free_before, running });
            engine.c.inline_passes += 1;
            if running {
                engine.resume();
            }
        } else if let Some(inline) = engine.inline.take() {
            engine.pause();
            engine.line = Line::Fg;
            let end = engine.wk;
            if engine.c.publications > inline.published {
                // The foreground parked for the worker's publication and
                // is woken at its end.
                engine.c.inline_publications += 1;
                engine.wk_free = end;
                engine.fg = end.max(inline.fg_at) + costs::WAKE_RESUME_NS;
                engine.c.modeled_ns += costs::WAKE_IPI_NS + costs::WAKE_RESUME_NS;
            } else {
                // No publication: the foreground's own check, in place.
                let start = (inline.fg_at + costs::WAKE_IPI_NS).max(inline.free_before);
                engine.fg = inline.fg_at + end.saturating_sub(start);
                engine.wk_free = inline.free_before;
            }
            if inline.running {
                engine.resume();
            }
        }
    });
}

/// Block-layer calls: each `(kind, offset, bytes)` in order, then `work`
/// (the host's own copy into or out of the image); the clock does not run for either.
pub fn device_calls<R>(calls: &[(Kind, u64, u64)], work: impl FnOnce() -> R) -> R {
    let (running, issued) = with(|engine| {
        let running = engine.seg.is_some();
        engine.pause();
        (running, engine.now())
    });
    for &(kind, offset, bytes) in calls {
        device_call(kind, offset, bytes);
    }
    let result = work();
    if !calls.is_empty() && overlap::active() {
        after_device_wait(issued);
    }
    if running {
        with(|engine| engine.resume());
    }
    result
}

/// Overlap mode, after a device call: the worker gives the foreground its
/// turn while the call is in flight; the foreground lets a worker whose
/// resume time it has passed run first.
fn after_device_wait(issued: u64) {
    match overlap::this_thread() {
        Line::Wk => {
            let at = with(|engine| engine.wk);
            overlap::set_worker(overlap::Worker::Suspended(at));
            overlap::hand_from(false, Some(issued));
        }
        Line::Fg => catch_up(),
    }
}

/// Overlap mode, on the foreground: give the worker its turns until its next
/// resume time is past the foreground's clock.
pub fn catch_up() {
    loop {
        let now = with(|engine| engine.now());
        match overlap::worker() {
            overlap::Worker::Scheduled(at) | overlap::Worker::Suspended(at) if at <= now => overlap::hand(false),
            _ => return,
        }
    }
}

/// When the worker should next start a pass, seen at `now` on the
/// foreground: a wake the foreground made (the worker signal's epoch moved;
/// the pass starts a wake IPI after the stamped wake), or its deadline.
pub fn worker_due(now: u64) -> Option<u64> {
    with(|engine| {
        let epoch = engine.epoch_probe.as_ref().map_or(engine.epoch, |probe| probe());
        if epoch != engine.epoch {
            Some(engine.pending.unwrap_or(now) + costs::WAKE_IPI_NS)
        } else if engine.timer <= now {
            Some(engine.timer)
        } else {
            None
        }
    })
}

/// Overlap mode: the running line cannot go on (a contended lock, or a wait
/// for the other line's progress). The baton goes to the other line, and
/// this line's clock moves to where the other stood when it hands back.
/// False when neither line can make progress for it (the caller falls back).
pub fn contend() -> bool {
    if !overlap::active() {
        return false;
    }
    match overlap::this_thread() {
        Line::Wk => {
            let at = with(|engine| engine.now());
            overlap::set_worker(overlap::Worker::Suspended(at));
            overlap::hand(true);
            true
        }
        Line::Fg => {
            match overlap::worker() {
                overlap::Worker::Idle => {
                    // A wait with the worker asleep: its wake or deadline.
                    let now = with(|engine| engine.now());
                    let due = worker_due(now).or_else(|| with(|engine| (engine.timer != u64::MAX).then_some(engine.timer)));
                    let Some(start) = due else { return false };
                    overlap::set_worker(overlap::Worker::Scheduled(start));
                    overlap::post(overlap::Job::Pass(start));
                }
                overlap::Worker::Scheduled(_) | overlap::Worker::Suspended(_) => {}
            }
            overlap::hand(true);
            true
        }
    }
}

/// One block-layer call, with the clock paused. `bytes` written or read, or
/// a flush.
fn device_call(kind: Kind, offset: u64, bytes: u64) {
    ENGINE.with(|engine| {
        let mut engine = engine.borrow_mut();
        let at = engine.now();
        let d = engine.device;
        let mib = bytes as f64 / (1u64 << 20) as f64;
        let cost = match kind {
            Kind::Write => {
                engine.c.write_calls += 1;
                engine.c.write_bytes += bytes;
                engine.c.write_chains += bytes.div_ceil(costs::CHAIN_BYTES as u64).max(1);
                engine.since_flush_bytes += bytes;
                engine.since_flush_calls += 1;
                d.write_base_ns + d.write_ns_per_mib * mib
            }
            Kind::Read => {
                engine.c.read_calls += 1;
                engine.c.read_bytes += bytes;
                d.read_base_ns + d.read_ns_per_mib * mib
            }
            Kind::Flush => {
                engine.c.flushes += 1;
                let flushed = engine.since_flush_bytes as f64 / (1u64 << 20) as f64;
                let calls = engine.since_flush_calls as f64;
                engine.since_flush_bytes = 0;
                engine.since_flush_calls = 0;
                d.flush_base_ns + d.flush_ns_per_mib * flushed + d.flush_ns_per_request * calls
            }
        } as u64;
        let (_, end) = engine.book(at, cost);
        let worker = engine.line == Line::Wk;
        if worker {
            engine.c.device_wait_wk_ns += end - at;
        } else {
            engine.c.device_wait_fg_ns += end - at;
        }
        *engine.base() = end;
        if engine.log_on && engine.log.len() < 4_000_000 {
            engine.log.push(Request { at_ns: at, done_ns: end, kind, offset, len: bytes, worker });
        }
    });
}

/// A write started without waiting (`BlockDevice::start_write`, DEV-312(3)),
/// with the clock paused: the caller's line pays the driver's copy into its
/// DMA buffers (`costs::GUEST_MEMCPY_NS_PER_MIB`), and the device books the
/// rest of the write's cost after its earlier work, with the per-call base
/// only when it is idle then (a queued request's latency hides behind the
/// one in service). Returns the write's completion time; `work` runs once
/// (the host's copy into the image).
pub fn device_start(offset: u64, bytes: u64, work: impl FnOnce()) -> u64 {
    let running = with(|engine| {
        let running = engine.seg.is_some();
        engine.pause();
        running
    });
    let done = with(|engine| {
        let at = engine.now();
        let d = engine.device;
        let mib = bytes as f64 / (1u64 << 20) as f64;
        let copy = (costs::GUEST_MEMCPY_NS_PER_MIB as f64 * mib) as u64;
        let submitted = at + copy;
        *engine.base() = submitted;
        let idle = !engine.busy.iter().any(|&(a, b)| a <= submitted && submitted < b);
        let full = d.write_base_ns + d.write_ns_per_mib * mib;
        let cost = (full - copy as f64 - if idle { 0.0 } else { d.write_base_ns }).max(0.0) as u64;
        engine.c.write_calls += 1;
        engine.c.write_bytes += bytes;
        engine.c.write_chains += bytes.div_ceil(costs::CHAIN_BYTES as u64).max(1);
        engine.since_flush_bytes += bytes;
        engine.since_flush_calls += 1;
        let (_, end) = engine.book(submitted, cost);
        let worker = engine.line == Line::Wk;
        if engine.log_on && engine.log.len() < 4_000_000 {
            engine.log.push(Request { at_ns: at, done_ns: end, kind: Kind::Write, offset, len: bytes, worker });
        }
        end
    });
    work();
    if running {
        with(|engine| engine.resume());
    }
    done
}

/// Wait for a write `device_start` started, which completes at `done`.
pub fn device_await(done: u64) {
    let (running, issued, waited) = with(|engine| {
        let running = engine.seg.is_some();
        engine.pause();
        let now = engine.now();
        if done > now {
            if engine.line == Line::Wk {
                engine.c.device_wait_wk_ns += done - now;
            } else {
                engine.c.device_wait_fg_ns += done - now;
            }
            *engine.base() = done;
        }
        (running, now, done > now)
    });
    if waited && overlap::active() {
        after_device_wait(issued);
    }
    if running {
        with(|engine| engine.resume());
    }
}

/// Time `run` as foreground work, natively.
pub fn foreground<R>(run: impl FnOnce() -> R) -> R {
    with(|engine| {
        debug_assert_eq!(engine.line, Line::Fg);
        engine.resume();
    });
    let result = run();
    with(|engine| engine.pause());
    result
}

/// Run `work` without the clock: host work that a modeled constant stands
/// in for.
pub fn untimed<R>(work: impl FnOnce() -> R) -> R {
    device_calls(&[], work)
}

/// Add modeled foreground time.
pub fn charge(ns: u64) {
    with(|engine| {
        engine.fg += ns;
        engine.c.modeled_ns += ns;
    });
}

/// Let the foreground sit idle for `ns` (the rig's gap between samples):
/// the clock moves and no work is charged.
pub fn idle(ns: u64) {
    with(|engine| engine.fg += ns);
}

pub fn fg_now() -> u64 {
    with(|engine| engine.now())
}

/// Run one worker pass that starts at `start` (virtual) on the worker's
/// timeline. Returns the pass's end.
pub fn worker_pass<R>(start: u64, run: impl FnOnce(u64) -> R) -> (R, u64) {
    let begin = with(|engine| {
        let begin = start.max(engine.wk_free);
        engine.wk = begin;
        engine.line = Line::Wk;
        engine.sim_pass = true;
        engine.c.worker_passes += 1;
        engine.resume();
        begin
    });
    let result = run(begin);
    let end = with(|engine| {
        engine.pause();
        engine.line = Line::Fg;
        engine.sim_pass = false;
        engine.wk_free = engine.wk;
        engine.wk
    });
    (result, end)
}

pub fn take_log() -> Vec<Request> {
    with(|engine| core::mem::take(&mut engine.log))
}

/// Start both timelines at `at` with an idle device: a new mount.
pub fn reset_time(at: u64) {
    with(|engine| {
        engine.fg = at;
        engine.wk = at;
        engine.wk_free = at;
        engine.busy.clear();
        engine.holds.clear();
        engine.since_flush_bytes = 0;
        engine.since_flush_calls = 0;
        engine.pending = None;
        engine.timer = u64::MAX;
        engine.last_read = [0; 2];
    });
}
