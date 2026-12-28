//! TTY Device Driver
//!
//! This module implements the TTY device driver that integrates the line discipline
//! with the rest of the kernel. It provides:
//!
//! - Input character processing from keyboard interrupts
//! - Read operations for userspace processes
//! - Terminal attribute management (termios)
//! - Signal delivery to foreground process groups
//! - Blocked reader management for blocking reads

// Note: Some functions are used for Phase 4+ TTY syscalls and ioctls.
// Functions that are part of the public API but not yet called:
// - get_termios, set_termios: Phase 4 ioctl (tcgetattr, tcsetattr)
// - get_foreground_pgrp: Phase 4 ioctl (TIOCGPGRP)
// - flush_input: Phase 4 ioctl (TCFLSH)
// - has_data: used internally

use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use spin::Mutex;

use super::line_discipline::LineDiscipline;
use super::termios::Termios;
use crate::process::ProcessId;
use crate::task::waitqueue::{PrepareOutcome, WaitQueue};

/// POSIX error codes
/// Used by TtyDevice::read() for the line discipline read path.
/// Currently unused because keyboard input bypasses TTY (uses stdin directly).
/// Will be used when termios ioctls are fully implemented.
#[allow(dead_code)]
const EAGAIN: i32 = 11;

/// Static list of thread IDs blocked waiting for TTY input
static BLOCKED_READERS: Mutex<VecDeque<u64>> = Mutex::new(VecDeque::new());

/// #822. The value published for `TtyDevice::foreground_pgrp` while the field
/// is unset.
///
/// 0 of the 3 production writers can produce this value. `tty/ioctl.rs`'s
/// TIOCSPGRP returns EINVAL for a negative pgrp, so it publishes a value in
/// `[0, i32::MAX]`; `process/creation.rs`'s 2 sites publish a process's pgid. A
/// ratchet leg pins the TIOCSPGRP refusal for that reason.
const FOREGROUND_PGRP_UNSET: u64 = u64::MAX;

/// #822 census: 6 counters, read by the boot-test oracle as deltas across its
/// own injections.
///
/// `TTY_IRQ_FG_LOCK_TOUCHES` counts each of the 5 acquisitions of a console
/// `foreground_pgrp` mutex in this file -- blocking and `try_lock` alike --
/// taken while a TTY interrupt entry's scope is open on this CPU;
/// `TTY_IRQ_FG_BLOCKING_ACQUIRES` counts the blocking subset. Both reading 0 is
/// the property this round establishes: the interrupt side answers
/// foreground-pgrp questions from a snapshot and takes 0 acquisitions.
///
/// `TTY_IRQ_FG_SNAPSHOT_READS` counts the snapshot reads that replaced those
/// acquisitions. The `SIGNAL_` three record the last interrupt-side signal
/// dispatch: how many there have been, the process group it was aimed at, and
/// the signal number. They are 3 separate relaxed cells rather than one transaction, so a
/// reader that samples them while 2 CPUs are dispatching can pair a count with
/// the other CPU's group; the oracle reads them after a single injection with
/// preemption disabled, where that cannot happen.
static TTY_IRQ_FG_LOCK_TOUCHES: AtomicU64 = AtomicU64::new(0);
static TTY_IRQ_FG_BLOCKING_ACQUIRES: AtomicU64 = AtomicU64::new(0);
static TTY_IRQ_FG_SNAPSHOT_READS: AtomicU64 = AtomicU64::new(0);
static TTY_IRQ_FG_SIGNAL_CALLS: AtomicU64 = AtomicU64::new(0);
static TTY_IRQ_FG_SIGNAL_LAST_PGRP: AtomicU64 = AtomicU64::new(0);
static TTY_IRQ_FG_SIGNAL_LAST_SIG: AtomicU64 = AtomicU64::new(0);

/// Acquisitions of a console `foreground_pgrp` mutex taken inside a TTY
/// interrupt entry (#822). A reading of 0 is the property.
pub fn tty_irq_fg_lock_touches() -> u64 {
    TTY_IRQ_FG_LOCK_TOUCHES.load(Ordering::Relaxed)
}

/// The blocking subset of `tty_irq_fg_lock_touches` (#822). A reading above 0
/// is an interrupt entry waiting for a lock a thread can hold unmasked.
pub fn tty_irq_fg_blocking_acquires() -> u64 {
    TTY_IRQ_FG_BLOCKING_ACQUIRES.load(Ordering::Relaxed)
}

/// Times an interrupt-side path answered a foreground-pgrp question from the
/// lock-free snapshot (#822).
pub fn tty_irq_fg_snapshot_reads() -> u64 {
    TTY_IRQ_FG_SNAPSHOT_READS.load(Ordering::Relaxed)
}

/// Interrupt-side signal dispatches, and the process group and signal number
/// of the last one (#822).
pub fn tty_irq_fg_signal_census() -> (u64, u64, u64) {
    (
        TTY_IRQ_FG_SIGNAL_CALLS.load(Ordering::Relaxed),
        TTY_IRQ_FG_SIGNAL_LAST_PGRP.load(Ordering::Relaxed),
        TTY_IRQ_FG_SIGNAL_LAST_SIG.load(Ordering::Relaxed),
    )
}

/// Count an acquisition of a console `foreground_pgrp` mutex against an open
/// TTY interrupt entry (#822).
///
/// Called immediately BEFORE each acquisition, so a call that waits on a lock
/// its own CPU already owns is counted rather than lost -- the reading #821's
/// detector takes for the same reason.
#[inline(always)]
fn note_foreground_pgrp_acquisition(blocking: bool) {
    if crate::process::in_no_blocking_process_manager_scope() {
        TTY_IRQ_FG_LOCK_TOUCHES.fetch_add(1, Ordering::Relaxed);
        if blocking {
            TTY_IRQ_FG_BLOCKING_ACQUIRES.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Whether foreground group `pgrp` is live (S25): an unreaped process
/// (zombies count, as in POSIX) has it as its pgid, or is the process whose
/// PID it is. A reaped row awaiting retirement (a tombstone) is no process. A
/// dead group is no foreground at all; creation replaces it.
pub(crate) fn foreground_pgrp_is_live(
    manager: &crate::process::manager::ProcessManager,
    pgrp: u64,
) -> bool {
    manager.iter_processes().any(|(pid, row)| {
        !row.is_tombstone() && (row.pgid.as_u64() == pgrp || pid.as_u64() == pgrp)
    })
}

/// Foreground-group signals the interrupt side has generated and the
/// foreground signal thread has not yet sent. Each slot holds one group and
/// signal, packed as `pgrp << 8 | sig`, or 0 when free. A pair already queued
/// is not queued twice: the second keystroke's signal is the same pending
/// signal, as a standard signal generated twice before delivery is.
const FG_SIGNAL_SLOTS: usize = 16;
static FG_SIGNAL_QUEUE: [AtomicU64; FG_SIGNAL_SLOTS] =
    [const { AtomicU64::new(0) }; FG_SIGNAL_SLOTS];

/// Signals the interrupt side could not queue: 16 distinct groups and
/// signals already waiting for the foreground signal thread. A reading above
/// 0 is a terminal signal that was not sent.
static FG_SIGNAL_OVERFLOWS: AtomicU64 = AtomicU64::new(0);

/// Starts the foreground signal worker exactly once.
static FG_SIGNAL_THREAD: spin::Once<()> = spin::Once::new();

/// What interrupts leave for the terminal worker (`foreground_signal_thread`)
/// wakes it: a signal queued for a group, console echo, and serial input.
static TERMINAL_WORKER: WaitQueue = WaitQueue::new();
static TERMINAL_WORK: AtomicBool = AtomicBool::new(false);

/// How soon the worker looks again at input or echo that a lock held
/// elsewhere kept from it; nothing wakes it when that lock is released.
const TERMINAL_WORK_RETRY_NS: u64 = 10_000_000;

/// Wake the terminal worker, once there is something for it to find. Takes no
/// lock and waits for none: called from the input interrupts.
pub(crate) fn wake_terminal_worker() {
    TERMINAL_WORK.store(true, Ordering::SeqCst);
    TERMINAL_WORKER.try_notify_from_irq(1);
}

/// Drain passes the foreground signal worker has begun, and its thread ID
/// (0 until it runs), so a signal that was not sent can be placed: the worker
/// began no pass, or it began passes and the signal was not in the queue.
static FG_SIGNAL_PASSES: AtomicU64 = AtomicU64::new(0);
static FG_SIGNAL_TID: AtomicU64 = AtomicU64::new(0);

/// Terminal signals the interrupt side could not queue for sending.
pub fn foreground_signal_overflows() -> u64 {
    FG_SIGNAL_OVERFLOWS.load(Ordering::Relaxed)
}

/// The foreground signal worker's progress: its thread ID (0 before it
/// runs), the drain passes it has begun, and the signals queued for it now.
#[cfg(feature = "boot_tests")]
pub(crate) fn foreground_signal_progress() -> (u64, u64, usize) {
    let queued = FG_SIGNAL_QUEUE
        .iter()
        .filter(|slot| slot.load(Ordering::Acquire) != 0)
        .count();
    (
        FG_SIGNAL_TID.load(Ordering::Acquire),
        FG_SIGNAL_PASSES.load(Ordering::Acquire),
        queued,
    )
}

/// Key bytes queued for terminal `number` (1 to 6) and not yet admitted to
/// its line discipline. No count is returned while the queue is busy.
#[cfg(feature = "boot_tests")]
pub(crate) fn pending_key_count(number: usize) -> Option<usize> {
    let keys = PENDING_KEYS.get(number.checked_sub(1)?)?;
    crate::arch_without_interrupts(|| keys.try_lock().map(|keys| keys.len()))
}

/// Queue `sig` for the members of `pgrp` and wake the worker, which sends it.
/// Lock-free: called from the input interrupt.
fn queue_foreground_signal_nonblock(pgrp: u64, sig: u32) {
    let entry = (pgrp << 8) | u64::from(sig);
    let queued = pgrp >> 56 == 0
        && sig != 0
        && sig < 256
        && (FG_SIGNAL_QUEUE.iter().any(|slot| slot.load(Ordering::Acquire) == entry)
            || FG_SIGNAL_QUEUE.iter().any(|slot| {
                slot.compare_exchange(0, entry, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            }));
    if !queued {
        FG_SIGNAL_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    wake_terminal_worker();
}

/// Send each queued foreground-group signal, in thread context, where the
/// process table can be waited for, and admit the serial input and write the
/// console echo that interrupts left. Sleeps until woken: an interrupt leaves
/// its work first and then raises `TERMINAL_WORK`, which this lowers before it
/// looks and checks under the queue's lock before it sleeps.
fn foreground_signal_thread() {
    use crate::task::{scheduler, thread::ThreadState};

    let tid = scheduler::current_thread_id().expect("foreground signal worker identity");
    FG_SIGNAL_TID.store(tid, Ordering::Release);
    TERMINAL_WORKER.try_reserve_waiters(1);
    loop {
        TERMINAL_WORK.store(false, Ordering::SeqCst);
        FG_SIGNAL_PASSES.fetch_add(1, Ordering::AcqRel);
        // UART admission must survive absent displays and blocked GPU presents.
        // This task runs independently of the renderer, including in desktop mode.
        #[cfg(target_arch = "aarch64")]
        crate::ipc::stdin::drain_serial_input();
        #[cfg(target_arch = "aarch64")]
        let mut left = crate::ipc::stdin::serial_input_waiting();
        #[cfg(not(target_arch = "aarch64"))]
        let mut left = false;
        if let Some(tty) = console() { left |= !tty.drain_echo(); }
        for slot in &FG_SIGNAL_QUEUE {
            let entry = slot.swap(0, Ordering::AcqRel);
            if entry != 0 {
                TtyDevice::send_signal_to_group(ProcessId::new(entry >> 8), (entry & 0xff) as u32);
            }
        }
        let retry_at = left.then(|| {
            let (seconds, nanos) = crate::time::get_monotonic_time_ns();
            seconds.saturating_mul(1_000_000_000).saturating_add(nanos).saturating_add(TERMINAL_WORK_RETRY_NS)
        });
        // This thread's own failed look also raised the flag, and is not a
        // reason to look again at once.
        let outcome = TERMINAL_WORKER.begin_wait_if(ThreadState::BlockedOnIO, retry_at, || {
            left || !TERMINAL_WORK.load(Ordering::SeqCst)
        });
        // Halt only while still blocked, rereading the state with interrupts
        // masked: a halt begun after the wake (its IPI already taken, or this
        // thread switched out before the halt and dispatched again once woken)
        // would last until this CPU's next interrupt, and on a CPU taking no
        // timer ticks only an IPI ends it.
        match outcome {
            PrepareOutcome::Queued => {
                while scheduler::thread_state(tid) == Some(ThreadState::BlockedOnIO) {
                    crate::arch_halt_while_blocked();
                }
                TERMINAL_WORKER.leave();
            }
            PrepareOutcome::Mismatch => {}
            PrepareOutcome::OutOfMemory | PrepareOutcome::PublishFailed => scheduler::yield_current(),
        }
    }
}

/// Start the foreground signal thread. Called once during boot, once kernel
/// threads can be created and before a terminal can generate a signal from
/// user input.
pub fn start_foreground_signal_thread() {
    FG_SIGNAL_THREAD.call_once(|| {
        crate::task::kthread::kthread_run(foreground_signal_thread, "kttysig")
            .expect("could not spawn the foreground signal thread");
    });
}

/// Stack buffer for ONLCR expansion; serial assembles these fragments into lines.
const SERIAL_ATOMIC_OUTPUT_BYTES: usize = 256;

fn expand_line(line: &[u8], do_onlcr: bool, mut emit: impl FnMut(&[u8])) {
    let mut expanded = [0u8; SERIAL_ATOMIC_OUTPUT_BYTES];
    let mut expanded_len = 0usize;

    for &c in line {
        let output_len = if do_onlcr && c == b'\n' { 2 } else { 1 };
        if expanded_len + output_len > expanded.len() {
            emit(&expanded[..expanded_len]);
            expanded_len = 0;
        }
        if output_len == 2 {
            expanded[expanded_len] = b'\r';
            expanded_len += 1;
        }
        expanded[expanded_len] = c;
        expanded_len += 1;
    }

    if expanded_len != 0 {
        emit(&expanded[..expanded_len]);
    }
}

fn for_each_line_segment(buf: &[u8], mut visit: impl FnMut(&[u8])) {
    for segment in buf.split_inclusive(|byte| *byte == b'\n') {
        visit(segment);
    }
}

// =============================================================================
// Test-only Signal Tracking
//
// When running tests, we track signal delivery attempts so tests can verify
// the signal flow without requiring full kernel process management.
// =============================================================================

#[cfg(test)]
mod signal_tracking {
    use alloc::collections::VecDeque;
    use spin::Mutex;

    /// Record of a signal delivery attempt
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct SignalRecord {
        pub pid: u64,
        pub signal: u32,
    }

    /// Global list of signal delivery attempts for testing
    pub static SIGNAL_RECORDS: Mutex<VecDeque<SignalRecord>> = Mutex::new(VecDeque::new());

    /// Record a signal delivery attempt
    pub fn record_signal(pid: u64, signal: u32) {
        let mut records = SIGNAL_RECORDS.lock();
        records.push_back(SignalRecord { pid, signal });
    }

    /// Get all recorded signals and clear the list
    pub fn take_signals() -> VecDeque<SignalRecord> {
        let mut records = SIGNAL_RECORDS.lock();
        core::mem::take(&mut *records)
    }

    /// Clear all recorded signals
    pub fn clear_signals() {
        let mut records = SIGNAL_RECORDS.lock();
        records.clear();
    }
}

/// TTY device structure
///
/// Each TtyDevice is one virtual terminal: TTY 0 is tty1, the console, with
/// serial and the screen as its sinks and serial and the keyboard as its
/// sources; TTY 1 to 5 are tty2 to tty6, with the screen and the keyboard only
/// (`docs/console/contract.md` section 1.2). It contains a line discipline for
/// input processing, its own input queue, and tracks the foreground process
/// group for signal delivery.
pub struct TtyDevice {
    /// TTY number: the virtual terminal's number less one (0 for the console)
    pub num: u32,

    /// Line discipline for input processing
    pub(crate) ldisc: Mutex<LineDiscipline>,
    input_sources: super::input_source::InputSources,

    /// Foreground process group ID
    /// Signals (SIGINT, SIGQUIT, SIGTSTP) are sent to this group
    foreground_pgrp: Mutex<Option<u64>>,

    /// Session leader process ID (for future use)
    /// The session leader is the process that opened the controlling terminal
    session: Mutex<Option<ProcessId>>,

    // Interruptible flow-control wait for a routed screen (contract 1.2).
    pub(super) screen_writers: crate::task::waitqueue::WaitQueue,
    output_stopped: AtomicBool,
    input_flow_stopped: AtomicBool,
    pending_echo: super::echo_ring::EchoRing,

    /// #822: `foreground_pgrp`'s value, published for interrupt-context
    /// readers, so that the 2 of them take 0 acquisitions of that mutex.
    ///
    /// # Ordering
    ///
    /// Both writes of the field go through `store_foreground_pgrp`, which
    /// holds the mutex across the field write and this store, and writes the
    /// field first. Writers are therefore serialised by the mutex, so this
    /// cell's value sequence is the field's own value sequence, lagging it by
    /// at most the remainder of one critical section and not leading it. An
    /// interrupt reader loads it `Acquire` and gets a value the field held at
    /// some instant -- during a `tcsetpgrp` window, the outgoing one. The
    /// `try_lock` this replaced gave a busy lock no value at all, and dropped
    /// the signal it was resolving.
    foreground_pgrp_snapshot: AtomicU64,
}

impl TtyDevice {
    /// Create a new TTY device
    ///
    /// # Arguments
    /// * `num` - TTY device number (0 for console)
    #[cfg(test)]
    pub fn new(num: u32) -> Self {
        Self::try_new(num).unwrap()
    }

    fn try_new(num: u32) -> Result<Self, i32> {
        let mut ldisc = LineDiscipline::try_new()?;
        // The screen and the keyboard are UTF-8.
        ldisc.termios_mut().c_iflag |= super::termios::IUTF8;
        Ok(Self {
            num,
            ldisc: Mutex::new(ldisc),
            input_sources: super::input_source::InputSources::new(),
            foreground_pgrp: Mutex::new(None),
            session: Mutex::new(None),
            screen_writers: crate::task::waitqueue::WaitQueue::new(),
            output_stopped: AtomicBool::new(false),
            input_flow_stopped: AtomicBool::new(false),
            pending_echo: super::echo_ring::EchoRing::new(),
            foreground_pgrp_snapshot: AtomicU64::new(FOREGROUND_PGRP_UNSET),
        })
    }

    /// The virtual terminal this device is (1-based).
    pub fn vt(&self) -> usize {
        self.num as usize + 1
    }

    /// Whether this device is the console, which has serial as well as the screen.
    fn is_console(&self) -> bool {
        self.num == 0
    }

    /// Move what the line discipline released to this terminal's readers (no echo: the
    /// discipline already echoed it). What their queue cannot take now, while its lock is
    /// busy or it is full, stays in the discipline; `drain_keyboard_input` retries it.
    /// The console's drawing thread, which calls that, is asked to. Returns whether anything moved.
    fn transfer_input(&self, ldisc: &mut super::line_discipline::LineDiscipline) -> bool {
        if !ldisc.has_data() {
            return false;
        }
        let moved = crate::ipc::stdin::admit(self.num as usize, ldisc) == Some(true);
        // The other terminals' readers take their input from the discipline itself.
        if self.is_console() && ldisc.has_data() {
            crate::console::nudge();
        }
        moved
    }

    /// Retry `transfer_input` for input a busy or full queue left in the discipline.
    fn retry_input_transfer(&self) {
        if !self.is_console() { return; }
        let Some(mut ldisc) = self.ldisc.try_lock() else { return crate::console::nudge() };
        if self.transfer_input(&mut ldisc) {
            drop(ldisc);
            Self::wake_blocked_readers_nonblock();
        }
    }

    /// Bytes waiting for this terminal's readers.
    pub fn input_available(&self) -> usize {
        match crate::ipc::stdin::vt_input(self.num as usize) {
            Some(_) => self.ldisc.lock().bytes_available(),
            None => crate::ipc::stdin::available(),
        }
    }

    /// Whether this terminal's readers have input waiting.
    pub fn input_ready(&self) -> bool {
        match crate::ipc::stdin::vt_input(self.num as usize) {
            Some(_) => self.ldisc.lock().has_data(),
            None => crate::ipc::stdin::has_data(),
        }
    }

    fn input_flow(&self, stopped: bool) {
        let was_stopped = self.input_flow_stopped.swap(stopped, Ordering::AcqRel);
        if was_stopped && !stopped {
            self.wake_writers();
            // The echo held back meanwhile.
            if self.is_console() { wake_terminal_worker(); }
        }
        self.publish_serial_flow();
    }

    /// Publish this terminal's transmit flow state to serial (the console only).
    fn publish_serial_flow(&self) {
        if self.is_console() {
            crate::serial::set_output_stopped(self.transmission_stopped());
        }
    }

    /// Process an input character from the keyboard
    ///
    /// This is the main entry point for keyboard input. The character is processed
    /// by the line discipline, which may:
    /// - Add it to the input buffer
    /// - Generate a signal (Ctrl+C, etc.)
    /// - Echo it back to the terminal
    ///
    /// This method acquires locks and should not be called from interrupt context
    /// without care. For interrupt context, use `input_char_from_nonblock`.
    pub fn input_char_from(&self, c: u8, source: super::InputSource) {
        crate::random::add_event(crate::random::Event::TtyInput, u64::from(c));
        if self.num == 0 {
            super::input_clock::record_input();
        }
        // The serial executor is a preemptible kernel thread. A syscall on
        // the same CPU takes ldisc with preemption disabled, so this holder
        // must not be switched out beneath it. IRQ input already uses a
        // nonblocking entry; keep this thread-context admission bounded too.
        let (signal, moved) = crate::arch_without_interrupts(|| {
            let mut ldisc = self.ldisc.lock();
            self.input_sources.record(source);
            let attrs = *ldisc.termios();
            let signal = ldisc.input_char(c, &mut |echo_c| {
                self.echo_char(echo_c, &attrs);
            });
            self.input_flow(ldisc.flow_stopped());
            (signal, self.transfer_input(&mut ldisc))
        });

        // Neither signal delivery nor reader wakeup may retain ldisc.
        if let Some(sig) = signal {
            self.send_signal_to_foreground(sig);
        }
        if moved {
            Self::wake_blocked_readers();
        }
    }

    /// Process an input character in a non-blocking manner
    ///
    /// This version uses try_lock and is safe for interrupt context.
    /// Returns true if the character was processed, false if the lock was busy.
    ///
    /// Used by keyboard interrupt handler when TTY is routed from interrupt context.
    ///
    /// # #821
    ///
    /// This body takes NO blocking `PROCESS_MANAGER` acquisition. It used to
    /// call `crate::process::current_pid()` here, which blocks in `manager()`,
    /// while a thread-context holder of the same lock can be running with
    /// interrupts live. Input never chooses a foreground process group: the
    /// controlling terminal's session does (`ctty`, TIOCSPGRP). The scope below
    /// makes a reintroduction fail loudly rather than silently.
    pub fn input_char_nonblock(&self, c: u8) -> bool {
        if self.num == 0 {
            super::input_clock::record_input();
        }
        let _no_blocking_pm = crate::process::NoBlockingProcessManagerScope::enter();

        self.input_char_source_nonblock(c, super::InputSource::Other)
    }

    /// Source-aware entry used by the USB worker. Keep its IRQ-safe naming so
    /// the same reachable-call census covers it as the untagged entry.
    pub fn input_char_from_nonblock(&self, c: u8, source: super::InputSource) -> bool {
        if self.num == 0 {
            super::input_clock::record_input();
        }
        let _no_blocking_pm = crate::process::NoBlockingProcessManagerScope::enter();
        self.input_char_source_nonblock(c, source)
    }

    fn input_char_source_nonblock(&self, c: u8, source: super::InputSource) -> bool {
        crate::random::add_event(crate::random::Event::TtyInput, u64::from(c));
        let mut ldisc = match self.ldisc.try_lock() {
            Some(guard) => guard,
            None => return false,
        };

        // termios(3): discard overflow in the discipline. Stalling the
        // pending queue here also strands signal and editing keys behind it.
        self.input_sources.record(source);

        // Process the character through line discipline (echo, signals, line editing)
        let attrs = *ldisc.termios();
        let signal = ldisc.input_char(c, &mut |echo_c| {
            self.echo_char(echo_c, &attrs);
        });
        self.input_flow(ldisc.flow_stopped());

        // Transfer data from line discipline to stdin buffer when available
        // This bridges the TTY layer (which handles line editing, echo, signals)
        // with the stdin buffer (which userspace reads via read() syscall)
        let has_data = self.transfer_input(&mut ldisc);
        drop(ldisc);
        self.drain_echo();

        // Send signal if generated (non-blocking)
        if let Some(sig) = signal {
            self.send_signal_to_foreground_nonblock(sig);
        }

        // Wake blocked readers if data available
        if has_data {
            Self::wake_blocked_readers_nonblock();
        }

        true
    }

    /// Read data from the TTY
    ///
    /// This reads data that has been processed by the line discipline.
    /// In canonical mode, this returns complete lines.
    /// In raw mode, this returns individual characters.
    ///
    /// Currently unused because keyboard input bypasses TTY (uses stdin directly).
    /// Will be used when termios ioctls are fully implemented and shell uses TTY raw mode.
    ///
    /// # Arguments
    /// * `buf` - Buffer to read data into
    ///
    /// # Returns
    /// * `Ok(n)` - Number of bytes read (0 indicates EOF in canonical mode)
    /// * `Err(EAGAIN)` - No data available (for non-blocking reads)
    #[allow(dead_code)]
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, i32> {
        let mut ldisc = self.ldisc.lock();

        // Check if data is available
        if !ldisc.has_data() {
            return Err(EAGAIN);
        }

        // Read from the line discipline
        match ldisc.read(buf) {
            Ok(n) => Ok(n),
            Err(super::line_discipline::EOF_MARKER) => Ok(0), // EOF returns 0 bytes
            Err(e) => Err(e),
        }
    }

    /// Check if there is data available to read
    ///
    /// Used by poll/select syscalls to check for readable data.
    #[allow(dead_code)]
    pub fn has_data(&self) -> bool {
        self.ldisc.lock().has_data()
    }

    /// Get the current termios settings
    ///
    /// Used by tcgetattr ioctl (Phase 4).
    #[allow(dead_code)]
    pub fn get_termios(&self) -> Termios {
        *self.ldisc.lock().termios()
    }

    /// Set the termios settings
    ///
    /// Used by tcsetattr ioctl (Phase 4).
    #[allow(dead_code)]
    pub fn set_termios(&self, termios: &Termios) {
        let mut d = self.ldisc.lock();
        d.set_termios(*termios);
        self.input_flow(d.flow_stopped());
        if self.is_console() { self.transfer_input(&mut d); }
        drop(d);
        match crate::ipc::stdin::vt_input(self.num as usize) {
            Some(input) => input.readers.notify_all(),
            None => crate::ipc::stdin::INPUT_READERS.notify_all(),
        }
    }

    /// Set the foreground process group
    ///
    /// The foreground process group receives signals generated by the TTY
    /// (e.g., SIGINT from Ctrl+C).
    pub fn set_foreground_pgrp(&self, pgrp: u64) {
        self.store_foreground_pgrp(Some(pgrp), None);
    }

    /// Creation fills a missing or dead foreground group without stealing a
    /// live job (S21, S25). Keep the process table stable through the check
    /// and publication; the foreground mutex also serializes this with
    /// tcsetpgrp.
    pub fn initialize_foreground_pgrp(&self, pid: ProcessId) {
        let manager = crate::process::manager();
        if let Some(ref manager) = *manager {
            if let Some(process) = manager.get_process(pid) {
                self.store_foreground_pgrp(Some(process.pgid.as_u64()), Some(manager));
            }
        }
    }

    /// Write `foreground_pgrp` and publish its snapshot, both under the mutex
    /// and in that order (#822).
    ///
    /// This is the sole writer of the field. Keeping the publication inside
    /// the critical section is what makes the snapshot's value sequence the
    /// field's own: 2 threads writing concurrently serialise here, so they
    /// cannot publish out of the order in which they wrote.
    fn store_foreground_pgrp(
        &self,
        pgrp: Option<u64>,
        creating: Option<&crate::process::manager::ProcessManager>,
    ) {
        note_foreground_pgrp_acquisition(true);
        let mut guard = self.foreground_pgrp.lock();
        if creating.is_some_and(|manager| {
            guard.is_some_and(|existing| foreground_pgrp_is_live(manager, existing))
        }) {
            return;
        }
        *guard = pgrp;
        self.foreground_pgrp_snapshot
            .store(pgrp.unwrap_or(FOREGROUND_PGRP_UNSET), Ordering::Release);
        drop(guard);
    }

    /// The foreground process group as last published, read without touching
    /// the mutex (#822).
    ///
    /// This is what interrupt-context paths use. See the field's own comment
    /// for the ordering it gives them.
    fn foreground_pgrp_snapshot(&self) -> Option<u64> {
        TTY_IRQ_FG_SNAPSHOT_READS.fetch_add(1, Ordering::Relaxed);
        match self.foreground_pgrp_snapshot.load(Ordering::Acquire) {
            FOREGROUND_PGRP_UNSET => None,
            pgrp => Some(pgrp),
        }
    }

    /// Get the foreground process group
    ///
    /// Used by TIOCGPGRP ioctl (Phase 4).
    #[allow(dead_code)]
    pub fn get_foreground_pgrp(&self) -> Option<u64> {
        note_foreground_pgrp_acquisition(true);
        *self.foreground_pgrp.lock()
    }

    /// Clear the foreground process group.
    ///
    /// Boot-test only: the #821 oracle needs the console in the state the
    /// defect is reachable from (no foreground pgrp), and restores what it
    /// found afterwards.
    #[cfg(any(feature = "boot_tests", feature = "btrt"))]
    pub fn set_foreground_pgrp_raw_for_test(&self, pgrp: Option<u64>) {
        self.store_foreground_pgrp(pgrp, None);
    }

    /// The published snapshot, read raw (#822 oracle).
    ///
    /// Boot-test only, and deliberately not counted in
    /// `TTY_IRQ_FG_SNAPSHOT_READS`: the oracle uses this to compare the
    /// snapshot against the field, not to exercise the interrupt path.
    #[cfg(any(feature = "boot_tests", feature = "btrt"))]
    pub fn foreground_pgrp_snapshot_for_test(&self) -> Option<u64> {
        match self.foreground_pgrp_snapshot.load(Ordering::Acquire) {
            FOREGROUND_PGRP_UNSET => None,
            pgrp => Some(pgrp),
        }
    }

    /// Whether `foreground_pgrp` is held right now (#822 oracle).
    ///
    /// Boot-test only. This is the oracle's independent reading that the lock
    /// really was owned at the instant of its injection, the way #821's
    /// `pm_busy_probe` reads PROCESS_MANAGER.
    #[cfg(any(feature = "boot_tests", feature = "btrt"))]
    pub fn foreground_pgrp_busy_for_test(&self) -> bool {
        note_foreground_pgrp_acquisition(false);
        self.foreground_pgrp.try_lock().is_none()
    }

    /// Hold `foreground_pgrp` across `hold`, the way `tcsetpgrp` holds it: in
    /// thread context, with interrupts unmasked (#822 oracle).
    ///
    /// Boot-test only. The mutex is a plain spin lock with no mask operation
    /// of its own, so a thread-context holder is unmasked by construction --
    /// which is the exposed shape the IRQ-context lock census names for this
    /// lock, and the one the oracle drives an input byte against.
    #[cfg(any(feature = "boot_tests", feature = "btrt"))]
    pub fn hold_foreground_pgrp_for_test(&self, hold: &mut dyn FnMut()) {
        note_foreground_pgrp_acquisition(true);
        let guard = self.foreground_pgrp.lock();
        hold();
        drop(guard);
    }

    /// Bytes the line discipline is holding in its canonical edit buffer.
    ///
    /// Boot-test only: the #821 oracle's reading that an injected byte reached
    /// the line discipline. `bytes_available()` cannot say so in canonical
    /// mode, where a line is not readable until its newline arrives.
    #[cfg(any(feature = "boot_tests", feature = "btrt"))]
    pub fn input_line_pending(&self) -> usize {
        self.ldisc.lock().pending_line_bytes()
    }

    /// Set the session leader
    pub fn set_session(&self, session: Option<ProcessId>) {
        let mut owner = self.session.lock();
        *owner = session;
        crate::console::terminal_session(self.vt(),
            session.is_some_and(|sid| sid.as_u64() != crate::process::RESERVED_INIT_PID));
    }

    /// Detach the console foreground group while keeping its IRQ snapshot current.
    pub fn clear_foreground_pgrp(&self) -> Option<ProcessId> {
        note_foreground_pgrp_acquisition(true);
        let mut guard = self.foreground_pgrp.lock();
        let old = guard.take().map(ProcessId::new);
        self.foreground_pgrp_snapshot.store(FOREGROUND_PGRP_UNSET, Ordering::Release);
        old
    }

    /// Get the session leader
    pub fn get_session(&self) -> Option<ProcessId> {
        *self.session.lock()
    }

    /// Flush the input queues
    ///
    /// Used by TCFLSH ioctl (Phase 4).
    #[allow(dead_code)]
    pub fn flush_input(&self) {
        let mut d = self.ldisc.lock();
        d.flush_input();
        if self.is_console() { crate::ipc::stdin::flush_input(); }
    }

    /// The console target has started: from now on the first USB keyboard byte
    /// is reported, so a key pressed before it cannot be reported first.
    pub fn arm_first_usb(&self) {
        if self.num == 0 {
            self.input_sources.arm_first_usb();
        }
    }

    /// Thread-context reporting; the IRQ input path only updates source bits.
    pub fn report_first_usb(&self) {
        if self.num == 0 && self.input_sources.take_first_usb() {
            crate::serial_println!("\n[console] first input byte input=keyboard");
        }
    }

    pub fn input_proof(&self, action: u64) -> Result<i32, i32> {
        if action > 2 { return Err(22); }
        // tty2 to tty6 take keyboard input only: they keep no source window,
        // so getty and login on them get success with no report.
        if self.num != 0 { return Ok(0); }
        let mut ldisc = self.ldisc.lock();
        let (event, keyboard) = if action == 0 {
            ldisc.flush_input();
            crate::ipc::stdin::flush_input();
            ("session ended", self.input_sources.begin())
        } else {
            (if action == 1 { "login refused" } else { "login accepted" },
             Some(self.input_sources.authenticate(action == 2)))
        };
        drop(ldisc);
        self.report_first_usb();
        if let Some(keyboard) = keyboard {
            crate::serial_println!("\n[console] {} input={}", event, if keyboard { "keyboard" } else { "other" });
        }
        Ok(0)
    }

    pub(super) fn transmission_stopped(&self) -> bool {
        self.output_stopped.load(Ordering::Acquire)
            || self.input_flow_stopped.load(Ordering::Acquire)
    }

    pub fn set_output_stopped(&self, stopped: bool) {
        self.output_stopped.store(stopped, Ordering::Release);
        self.publish_serial_flow();
        if !stopped {
            self.wake_writers();
            self.drain_echo();
        }
    }

    /// Wake the writes that wait for the output, and who polls for it: a wait for writing
    /// is on the queue of the terminal's input too (`ipc::poll::device_wakes`).
    fn wake_writers(&self) {
        self.screen_writers.notify_all_deferred();
        crate::ipc::stdin::input_queue(self.vt()).notify_all_deferred();
    }

    /// The session on this terminal has ended. The next one's output is not stopped, and
    /// it does not get to see the echo that the stop held back. Wakes the writers. For a
    /// caller that may hold the process manager.
    pub(crate) fn end_output(&self) {
        if self.transmission_stopped() { self.pending_echo.discard(); }
        self.output_stopped.store(false, Ordering::Release);
        self.publish_serial_flow();
        self.wake_writers();
    }

    /// TCXONC's STOP and START characters go to the far end of the line:
    /// serial, which only the console has.
    pub fn output_flow_character(&self, stop: bool) {
        let attrs = self.get_termios();
        let c = attrs.c_cc[if stop { super::termios::VSTOP } else { super::termios::VSTART }];
        if c != 0 && self.is_console() { crate::serial::write_byte(crate::serial::Writer::Tty, c); }
    }

    pub fn flush_output(&self) {
        self.pending_echo.discard();
        if self.is_console() {
            crate::serial::flush_output();
        }
    }

    /// Echo has fixed storage and never allocates in interrupt context.
    /// On overflow, excess echo is discarded, as a bounded tty echo buffer must.
    fn echo_char(&self, c: u8, attrs: &Termios) {
        let crlf = [b'\r', c];
        let unit = if c == b'\n' && attrs.is_opost() && attrs.is_onlcr() {
            &crlf[..]
        } else { &crlf[1..] };
        if self.transmission_stopped() {
            self.pending_echo.push(unit);
            return;
        }
        self.to_echo_sinks(unit);
    }

    /// Output to this terminal's sinks: its screen grid and, for the console,
    /// serial, which carries what the console's grid forwards to it.
    fn to_sinks(&self, unit: &[u8]) {
        if self.is_console() {
            crate::console::write_tty(unit, |bytes| crate::serial_writer::terminal(bytes, |line| crate::serial::write_bytes_atomic(crate::serial::Writer::Tty, line)));
        } else {
            crate::console::write_vt(self.vt(), unit);
        }
    }

    // Queue before draining so new echo stays behind deferred echo. A drain
    // already writing echo out does not refuse it: that drain writes it too.
    fn to_echo_sinks(&self, unit: &[u8]) {
        self.pending_echo.push(unit);
        self.drain_echo();
    }

    fn emit_echo_sinks(&self, unit: &[u8]) {
        if self.is_console() {
            crate::console::write_tty(unit, |bytes| crate::serial::write_bytes_atomic(crate::serial::Writer::Tty, bytes));
        } else {
            crate::console::write_vt(self.vt(), unit);
        }
    }

    /// Write out the queued echo. False when the terminal worker, woken here,
    /// has to: in an interrupt, or while another thread assembles a line. Echo
    /// that stopped output holds back waits for the resume.
    fn drain_echo(&self) -> bool {
        // IRQ input only enqueues console echo. The terminal worker handles
        // serial backpressure and older fragments from thread context.
        if self.is_console() && crate::per_cpu::in_irq_context() {
            wake_terminal_worker();
            return false;
        }
        if self.transmission_stopped() { return true; }
        let drain = || self.pending_echo.drain(|| !self.transmission_stopped(), |bytes| self.emit_echo_sinks(bytes));
        // Acquire assembly before consuming echo, so contention retains its
        // original FIFO position in the fixed pending ring.
        if self.is_console() {
            let drained = crate::serial_writer::terminal_echo(drain);
            if !drained { wake_terminal_worker(); }
            drained
        } else {
            drain();
            true
        }
    }

    /// Write a character to the terminal output: to serial, and to the screen
    /// console's grid, which its render thread draws.
    #[allow(dead_code)] // Used by input_char (conditionally compiled)
    pub fn output_char(&self, c: u8) {
        // Handle NL -> CR-NL translation if ONLCR is set
        let termios = self.ldisc.lock().termios().clone();
        let crlf = [b'\r', c];
        let unit = if termios.is_opost() && termios.is_onlcr() && c == b'\n' {
            &crlf[..]
        } else {
            &crlf[1..]
        };
        self.to_echo_sinks(unit);
    }

    /// Wait while TCXONC or IXON stops the output: for a write on a description `opened`
    /// then. The caller holds no lock. A signal ends the wait, and so does vhangup.
    pub(crate) fn wait_for_output(&self, nonblocking: bool, opened: u64) -> Result<(), i32> {
        use crate::syscall::errno::{EAGAIN, EIO};
        let revoked = || super::revoke::vt_revoked_since(self.vt(), opened);
        while self.transmission_stopped() {
            if revoked() { return Err(EIO); }
            if nonblocking { return Err(EAGAIN); }
            let outcome = self.screen_writers.begin_wait_if(
                crate::task::thread::ThreadState::BlockedOnIO, None,
                || self.transmission_stopped() && !revoked(),
            );
            crate::syscall::blocking_io::wait_prepared(&self.screen_writers, outcome)?;
        }
        if revoked() { Err(EIO) } else { Ok(()) }
    }

    /// write(2) on a description `opened` then (`write_bytes`).
    pub(crate) fn write_opened(&self, bytes: &[u8], nonblocking: bool, opened: u64) -> Result<usize, i32> {
        self.write_bytes(bytes, false, nonblocking, opened)
    }

    /// The same for output that TIOCCONS sends here. D5 sends serial first, so this
    /// goes to the screen alone.
    pub(super) fn write_redirected(&self, bytes: &[u8], nonblocking: bool, opened: u64) -> Result<usize, i32> {
        self.write_bytes(bytes, true, nonblocking, opened)
    }

    /// Write a buffer of bytes to the terminal output, for write(2) on a description
    /// `opened` then, and return how many went out. With `screen_only`, serial does not
    /// get them.
    ///
    /// While the output is stopped, the write waits (`wait_for_output`). It holds
    /// `serial_writer::exclusive` only while it writes: other terminals, and the kernel
    /// console, go on during the wait. A signal or `nonblocking` ends the write there,
    /// with the count of the bytes before it, or with the error if there are none. EIO
    /// once the terminal is revoked, also after a stop in the middle: what is left is not
    /// for the next session.
    ///
    /// This is the optimized path for bulk output: between two waits it takes the
    /// termios settings once. The screen console's grid gets the same bytes; its render
    /// thread draws them.
    fn write_bytes(&self, buf: &[u8], screen_only: bool, nonblocking: bool, opened: u64) -> Result<usize, i32> {
        let mut done = 0;
        while done < buf.len() {
            match self.wait_for_output(nonblocking, opened) {
                Err(error) if done == 0 || error == crate::syscall::errno::EIO => return Err(error),
                Err(_) => break,
                Ok(()) => {}
            }
            // Thread-side output orders suite records after older log evidence.
            // IRQ echo uses to_echo_sinks directly and does not wait on the log ring.
            #[cfg(target_arch = "x86_64")]
            if self.is_console() && !screen_only { crate::serial::sync_log_to_console(); }
            self.drain_echo();
            let termios = *self.ldisc.lock().termios();
            let do_onlcr = termios.is_opost() && termios.is_onlcr();
            let mut sent = 0;
            let mut goes_on = true;
            // Expand ONLCR in bounded stack chunks. The serial sink assembles the
            // chunks (and later write(2)s) into a line before taking UART ownership.
            // Screen output remains immediate. The write holds exclusive so the kernel
            // console's prompt and echo stay out of its screen chunks, but for a stop.
            crate::serial_writer::exclusive(|| {
                for_each_line_segment(&buf[done..], |line| {
                    expand_line(line, do_onlcr, |unit| {
                        // A revocation resumes the output, so it is looked for second.
                        goes_on = goes_on && !self.transmission_stopped()
                            && !super::revoke::vt_revoked_since(self.vt(), opened);
                        if !goes_on { return; }
                        if screen_only {
                            crate::console::write_vt(self.vt(), unit);
                        } else {
                            self.to_sinks(unit);
                        }
                        // ONLCR's CR is not one of the caller's bytes.
                        sent += unit.len() - usize::from(do_onlcr && unit.ends_with(b"\n"));
                    });
                });
            });
            // What went out moves the cursor's column.
            self.ldisc.lock().wrote(&buf[done..done + sent]);
            done += sent;
            // A report the output asked for is input now, behind the keys
            // already typed, not at the render thread's next pass.
            crate::console::deliver_queued_replies();
        }
        Ok(done)
    }

    /// Write a character to the terminal output (non-blocking)
    ///
    /// This version avoids blocking and is safe for interrupt context.
    /// Used by input_char_nonblock for echo in interrupt context.
    ///
    /// # Lock ordering
    ///
    /// On ARM64, this writes through `serial_line` UART ownership. An owner
    /// holds it only while writing bytes, never while waiting on a lock, so
    /// this cannot deadlock against SCHEDULER or the line discipline. Owners
    /// are served in order, so the echo waits at most for the records other
    /// CPUs had already queued, each of which waits at most 10 ms per byte
    /// for the UART.
    ///
    /// On x86_64, `write_bytes_atomic()` disables interrupts and acquires the
    /// lock, which is safe because x86_64 uses separate COM1/COM2 ports.
    pub fn output_char_nonblock(&self, c: u8) {
        // Try to get termios settings without blocking
        let do_crlf = if let Some(ldisc) = self.ldisc.try_lock() {
            let termios = ldisc.termios().clone();
            drop(ldisc);
            termios.is_opost() && termios.is_onlcr() && c == b'\n'
        } else {
            false
        };

        // The character and its CR-LF translation go out as one unit -- under
        // UART ownership on ARM64, locked on x86_64
        let crlf = [b'\r', c];
        let unit = if do_crlf { &crlf[..] } else { &crlf[1..] };
        // The console's grid takes writes from interrupt context.
        self.to_echo_sinks(unit);
    }

    /// Send a signal to the foreground process group
    ///
    /// This is called when the line discipline generates a signal
    /// (e.g., SIGINT from Ctrl+C).
    #[allow(dead_code)] // Used by input_char (conditionally compiled) and tests
    pub fn send_signal_to_foreground(&self, sig: u32) {
        note_foreground_pgrp_acquisition(true);
        let pgrp = match crate::arch_without_interrupts(|| *self.foreground_pgrp.lock()) {
            Some(pgrp) => pgrp,
            None => {
                log::debug!("TTY{}: Signal {} but no foreground pgrp", self.num, sig);
                return;
            }
        };

        log::debug!(
            "TTY{}: Sending signal {} to foreground pgrp {}",
            self.num,
            sig,
            pgrp
        );

        // To the group's members, as kill(-pgrp) sends it, and not to a
        // process whose PID merely equals the group number (S25).
        Self::send_signal_to_group(ProcessId::new(pgrp), sig);
    }

    /// Send a signal to the foreground process group (non-blocking)
    ///
    /// Used by input_char_nonblock in interrupt context.
    ///
    /// # Lock ordering
    ///
    /// This runs from IRQ context so must NOT use serial_println! (acquires
    /// SERIAL1).
    ///
    /// # #822
    ///
    /// The foreground pgrp comes from the lock-free snapshot, so this takes 0
    /// acquisitions of a lock a thread can hold with interrupts unmasked. What
    /// stood here was a `try_lock` whose degrade arm RETURNED: a Ctrl+C that
    /// arrived while `tcsetpgrp` held the mutex was dropped, and the drop was
    /// reported through `serial_println!` on x86 -- itself a lock, taken from
    /// interrupt context. Both are gone: a snapshot load has an answer for
    /// each of the 2 field states, so there is no arm to degrade into and no
    /// diagnostic to print.
    ///
    /// # S25
    ///
    /// The signal goes to the group's members, and not to a process
    /// whose PID merely equals the group number. Finding the members needs the
    /// process table, which an interrupt cannot wait for, so the group and
    /// signal are queued for the foreground signal thread, which sends them
    /// with `kill(-pgrp)`'s group walk in thread context. The walk this
    /// replaced ran here under `try_manager` and ended at the first busy
    /// acquisition, leaving the rest of the group unsignalled.
    #[allow(dead_code)]
    fn send_signal_to_foreground_nonblock(&self, sig: u32) {
        let Some(pgrp) = self.foreground_pgrp_snapshot() else {
            // No diagnostic for "no pgrp set" -- this is a normal condition
            // during early boot before any shell sets its foreground pgrp.
            return;
        };
        // #822 census, recorded at the dispatch. See the statics' own comment
        // for what a concurrent dispatch on another CPU can do to the triple.
        TTY_IRQ_FG_SIGNAL_LAST_PGRP.store(pgrp, Ordering::Relaxed);
        TTY_IRQ_FG_SIGNAL_LAST_SIG.store(u64::from(sig), Ordering::Relaxed);
        TTY_IRQ_FG_SIGNAL_CALLS.fetch_add(1, Ordering::Relaxed);

        queue_foreground_signal_nonblock(pgrp, sig);
    }

    /// Send a signal from the terminal to the members of process group `pgrp`:
    /// no permission check, SI_KERNEL, and a stop signal discarded for an
    /// orphaned group, as kill() takes it.
    #[allow(dead_code)] // Used by send_signal_to_foreground (conditionally compiled) and tests
    fn send_signal_to_group(pgrp: ProcessId, sig: u32) {
        // In test mode, record the signal delivery attempt
        #[cfg(test)]
        {
            signal_tracking::record_signal(pgrp.as_u64(), sig);
        }

        #[cfg(not(test))]
        crate::syscall::signal::signal_pgrp_from_kernel(pgrp, sig);
    }

    /// Register a thread as blocked waiting for TTY input
    ///
    /// The thread will be woken when input becomes available.
    ///
    /// Currently unused because keyboard input bypasses TTY (uses stdin directly).
    /// Will be used when termios ioctls are fully implemented.
    #[allow(dead_code)]
    pub fn register_blocked_reader(thread_id: u64) -> Result<(), i32> {
        let mut readers = BLOCKED_READERS.lock();
        if !readers.contains(&thread_id) {
            readers.try_reserve(1).map_err(|_| 12)?;
            readers.push_back(thread_id);
        }
        Ok(())
    }

    /// Unregister a thread from blocked readers
    ///
    /// Called when a thread successfully reads data or encounters an error,
    /// after having previously registered as a blocked reader.
    ///
    /// Currently unused because keyboard input bypasses TTY (uses stdin directly).
    /// Will be used when termios ioctls are fully implemented.
    #[allow(dead_code)]
    pub fn unregister_blocked_reader(thread_id: u64) {
        let mut readers = BLOCKED_READERS.lock();
        readers.retain(|&id| id != thread_id);
    }

    /// Wake all blocked readers
    ///
    /// This is called when new input is available.
    #[allow(dead_code)] // Used by input_char (conditionally compiled)
    fn wake_blocked_readers() {
        let mut readers = BLOCKED_READERS.lock();
        while let Some(thread_id) = readers.pop_front() {
            // Wake the thread using the scheduler
            crate::task::scheduler::unblock_thread(thread_id);
        }
    }

    /// Wake all blocked readers (non-blocking)
    ///
    /// Used by input_char_nonblock in interrupt context.
    #[allow(dead_code)]
    fn wake_blocked_readers_nonblock() {
        if let Some(mut readers) = BLOCKED_READERS.try_lock() {
            let thread_ids = core::mem::take(&mut *readers);
            drop(readers);

            if thread_ids.is_empty() {
                return;
            }

            for thread_id in thread_ids {
                // Wake without blocking - the with_scheduler closure runs synchronously
                crate::task::scheduler::unblock_thread(thread_id);
            }

            // Trigger reschedule so the woken thread runs soon
            crate::task::scheduler::set_resched_wanted();
        }
    }
}

/// Global console TTY device
static CONSOLE_TTY: Mutex<Option<Arc<TtyDevice>>> = Mutex::new(None);

/// tty2 to tty6 (TTY 1 to 5), made with the console.
static OTHER_VTS: spin::Once<[Arc<TtyDevice>; 5]> = spin::Once::new();

// Only handles exist at boot. Holders mask interrupts (contract 1.1).
static SPARES: Mutex<[Option<Arc<TtyDevice>>; 2]> = Mutex::new([None, None]);

/// Called with the process manager held, before publishing the descriptor.
pub(crate) fn open_vt(number: usize) -> Result<(), i32> {
    use crate::console::{grid::Grid, vt};
    if number <= vt::LOGIN_COUNT || self::vt(number).is_some() { return Ok(()); }
    let (cols, rows) = vt::size(1);
    if cols == 0 || rows == 0 { return Err(crate::syscall::errno::ENXIO); }
    let tty = Arc::try_new(TtyDevice::try_new(number as u32 - 1)?).map_err(|_| crate::syscall::errno::ENOMEM)?;
    let grid = Grid::allocated(cols, rows)?;
    crate::arch_without_interrupts(|| SPARES.lock()[number - vt::LOGIN_COUNT - 1] = Some(tty));
    if let Err(e) = vt::install(number, grid) {
        remove_spare(number);
        return Err(e);
    }
    Ok(())
}

pub(crate) fn remove_spare(number: usize) {
    let old = crate::arch_without_interrupts(|| {
        *PENDING_KEYS[number - 1].lock() = super::keyboard_input::PendingInput::new();
        SPARES.lock()[number - crate::console::vt::LOGIN_COUNT - 1].take()
    });
    drop(old);
}

/// Get a reference to the console TTY device
///
/// Returns None if the TTY subsystem has not been initialized.
pub fn console() -> Option<Arc<TtyDevice>> {
    // Both syscalls and preemptible kernel workers look this up. A worker
    // must release the lookup lock before a syscall can run on its CPU.
    crate::arch_without_interrupts(|| CONSOLE_TTY.lock().clone())
}

/// Virtual terminal `number` (1-based): tty1 is the console.
pub fn vt(number: usize) -> Option<Arc<TtyDevice>> {
    match number {
        1 => console(),
        2..=6 => OTHER_VTS.get().map(|vts| Arc::clone(&vts[number - 2])),
        7..=8 => crate::arch_without_interrupts(|| SPARES.lock()[number - 7].clone()),
        _ => None,
    }
}

/// A terminal-input reply (a DSR answer) for virtual terminal `number`: it
/// joins the terminal's keyboard queue behind the keys already there and goes
/// through its line discipline as they do, so in canonical mode it is part of
/// the line being typed. Returns false if the TTY lookup is unavailable or
/// bounded keyboard-queue admission fails; delivery retries after yielding.
/// Until admission succeeds, keyboard input may enter the queue first.
pub fn push_reply(number: usize, byte: u8) -> bool {
    // Delivery holds REPLY_DELIVERY with interrupts masked. A console lookup
    // holder may have been preempted while holding CONSOLE_TTY, so retain the
    // reply in the delivery queue rather
    // than waiting for that holder with interrupts disabled.
    let tty = if number == 1 {
        CONSOLE_TTY.try_lock().and_then(|guard| guard.clone())
    } else {
        vt(number)
    };
    let Some(tty) = tty else {
        return false;
    };
    crate::arch_without_interrupts(|| {
        for _ in 0..KEY_QUEUE_SPINS {
            if let Some(mut keys) = PENDING_KEYS[number - 1].try_lock() {
                let accepted = keys.push(byte, super::InputSource::Other);
                admit_keys(&mut keys, &tty);
                return accepted;
            }
            core::hint::spin_loop();
        }
        false
    })
}

/// Push a character to the console TTY, through its line discipline.
#[allow(dead_code)] // Used by the TTY tests (conditionally compiled)
pub fn push_char(c: u8) {
    push_char_from(c, super::InputSource::Other);
}

pub fn push_char_from(c: u8, source: super::InputSource) {
    if let Some(tty) = console() {
        tty.input_char_from(c, source);
    }
}

/// Write output through TTY processing
///
/// This is the POSIX-correct way to write to stdout/stderr.
/// The TTY layer handles output processing (OPOST, ONLCR, etc.).
///
/// `nonblocking` and `opened` are the description's, for a write while the
/// output is stopped (`TtyDevice::write_bytes`). Returns the number of bytes
/// written.
pub fn write_output(buf: &[u8], nonblocking: bool, opened: u64) -> Result<usize, i32> {
    if let Some(tty) = console() {
        tty.write_opened(buf, nonblocking, opened)
    } else {
        // Fallback: write directly to serial if TTY not initialized
        write_unprocessed(buf);
        Ok(buf.len())
    }
}

/// Write `buf` to the console serial port as it is, without output
/// processing. Assemble fragments by thread, then hand each line to serial
/// under one port exclusion, including its newline.
pub fn write_unprocessed(buf: &[u8]) {
    #[cfg(target_arch = "x86_64")]
    crate::serial::sync_log_to_console();
    crate::serial_writer::terminal(buf, |record| {
        for_each_line_segment(record, |line| {
            crate::serial::write_bytes_atomic(crate::serial::Writer::Tty, line);
        });
    });
}

/// Push a keyboard character to the foreground virtual terminal (non-blocking)
///
/// This version is safe for interrupt context.
/// Returns true if the character was processed, false otherwise.
///
/// Used by the console's key consumer (`console::keys`) and the ARM64 USB HID
/// driver, in interrupt context or a driver thread. Serial input reaches the
/// console alone (`push_char`, and the ARM64 UART's input ring). A key returns
/// the foreground terminal's view to the live screen.
#[allow(dead_code)]
pub fn push_char_nonblock(c: u8) -> bool {
    push_char_nonblock_from(c, super::InputSource::Other)
}

pub fn push_char_nonblock_from(c: u8, source: super::InputSource) -> bool {
    // A key press while the boot splash is up ends it and is not delivered.
    if crate::console::splash::key() {
        return true;
    }
    let foreground = crate::console::vt::foreground();
    crate::console::vt::input_returns_view(foreground);
    // Admit to the destination's queue before looking up its TTY. In particular,
    // contention on CONSOLE_TTY must not discard a USB key or retarget it after a switch.
    crate::arch_without_interrupts(|| {
        for _ in 0..KEY_QUEUE_SPINS {
            if let Some(mut keys) = PENDING_KEYS[foreground - 1].try_lock() {
                let accepted = keys.push(c, source);
                let tty = if foreground == 1 {
                    CONSOLE_TTY.try_lock().and_then(|guard| guard.clone())
                } else if foreground > crate::console::vt::LOGIN_COUNT {
                    // One attempt. The deferred drain keeps the original destination.
                    SPARES.try_lock().and_then(|slots| slots[foreground - crate::console::vt::LOGIN_COUNT - 1].clone())
                } else {
                    vt(foreground)
                };
                if let Some(tty) = tty {
                    admit_keys(&mut keys, &tty);
                } else {
                    crate::console::nudge();
                }
                return accepted;
            }
            core::hint::spin_loop();
        }
        false
    })
}

/// Give `tty` the keys queued for it. The console's drawing thread tries again
/// with what a busy line discipline did not take (`drain_keyboard_input`).
fn admit_keys(keys: &mut super::keyboard_input::PendingInput, tty: &TtyDevice) {
    keys.drain(|byte, source| tty.admit_key(byte, source));
    if keys.len() != 0 {
        crate::console::nudge();
    }
}

/// Attempts at a terminal's keyboard queue before a key byte is dropped. Its
/// holders mask interrupts for a few bytes' processing; this is far longer.
const KEY_QUEUE_SPINS: usize = 100_000;

// These queues exist independently of the TTY lookup lock and retain their destination.
static PENDING_KEYS: [Mutex<super::keyboard_input::PendingInput>; crate::console::vt::VT_COUNT] =
    [const { Mutex::new(super::keyboard_input::PendingInput::new()) }; crate::console::vt::VT_COUNT];

impl TtyDevice {
    fn admit_key(&self, byte: u8, source: super::InputSource) -> bool {
        match source {
            super::InputSource::Other => self.input_char_nonblock(byte),
            _ => self.input_char_from_nonblock(byte, source),
        }
    }
}

/// Retry deferred keyboard bytes, and input a busy or full reader queue left in a
/// line discipline, without holding the console grid lock, on each terminal,
/// including terminals left by a switch.
pub fn drain_keyboard_input() {
    for number in 1..=crate::console::vt::VT_COUNT {
        if let Some(tty) = vt(number) {
            crate::arch_without_interrupts(|| {
                match PENDING_KEYS[number - 1].try_lock() {
                    Some(mut keys) => admit_keys(&mut keys, &tty),
                    None => crate::console::nudge(),
                }
                tty.retry_input_transfer();
            });
        }
    }
}

/// Initialize the console TTY device
pub fn init_console() -> Result<(), i32> {
    use crate::syscall::errno::ENOMEM;
    let tty = Arc::try_new(TtyDevice::try_new(0)?).map_err(|_| ENOMEM)?;
    let mut others = [const { None }; 5];
    for (index, slot) in others.iter_mut().enumerate() {
        *slot = Some(Arc::try_new(TtyDevice::try_new(index as u32 + 1)?).map_err(|_| ENOMEM)?);
    }
    tty.set_session(Some(ProcessId::new(crate::process::RESERVED_INIT_PID)));
    OTHER_VTS.call_once(|| others.map(Option::unwrap));
    *CONSOLE_TTY.lock() = Some(tty);
    log::info!("Console TTY initialized, with tty2 to tty6");
    Ok(())
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal::constants::{SIGINT, SIGQUIT, SIGTSTP};

    // =========================================================================
    // TtyDevice Construction Tests
    // =========================================================================

    #[test]
    fn test_tty_device_construction() {
        let tty = TtyDevice::new(0);
        assert_eq!(tty.num, 0);

        let tty5 = TtyDevice::new(5);
        assert_eq!(tty5.num, 5);
    }

    #[test]
    fn test_tty_device_initial_state() {
        let tty = TtyDevice::new(0);

        // No foreground pgrp initially
        assert_eq!(tty.get_foreground_pgrp(), None);

        // No session initially
        assert_eq!(tty.get_session(), None);

        // No data available initially
        assert!(!tty.has_data());
    }

    // =========================================================================
    // Foreground Process Group Tests
    // =========================================================================

    #[test]
    fn test_set_and_get_foreground_pgrp() {
        let tty = TtyDevice::new(0);

        // Initially no pgrp
        assert_eq!(tty.get_foreground_pgrp(), None);

        // Set pgrp
        tty.set_foreground_pgrp(1234);
        assert_eq!(tty.get_foreground_pgrp(), Some(1234));

        // Can change pgrp
        tty.set_foreground_pgrp(5678);
        assert_eq!(tty.get_foreground_pgrp(), Some(5678));
    }

    #[test]
    fn test_foreground_pgrp_zero_is_valid() {
        let tty = TtyDevice::new(0);

        // Process group 0 is a valid (special) value in POSIX
        tty.set_foreground_pgrp(0);
        assert_eq!(tty.get_foreground_pgrp(), Some(0));
    }

    // =========================================================================
    // Session Management Tests
    // =========================================================================

    #[test]
    fn test_set_and_get_session() {
        let tty = TtyDevice::new(0);

        // Initially no session
        assert_eq!(tty.get_session(), None);

        // Set session
        let pid = ProcessId::new(42);
        tty.set_session(Some(pid));
        assert_eq!(tty.get_session(), Some(ProcessId::new(42)));

        // Can change session
        let new_pid = ProcessId::new(99);
        tty.set_session(Some(new_pid));
        assert_eq!(tty.get_session(), Some(ProcessId::new(99)));
    }

    // =========================================================================
    // Termios Management Tests
    // =========================================================================

    #[test]
    fn test_get_termios_returns_default() {
        let tty = TtyDevice::new(0);
        let termios = tty.get_termios();

        // Should be in canonical mode by default
        assert!(termios.is_canonical());
        assert!(termios.is_echo());
    }

    #[test]
    fn test_set_termios() {
        let tty = TtyDevice::new(0);

        // Get and modify termios
        let mut termios = tty.get_termios();
        termios.set_raw();

        // Set modified termios
        tty.set_termios(&termios);

        // Verify it was set
        let updated = tty.get_termios();
        assert!(!updated.is_canonical());
    }

    // =========================================================================
    // Input Buffer Management Tests
    // =========================================================================

    #[test]
    fn test_flush_input_clears_buffer() {
        let tty = TtyDevice::new(0);

        // The ldisc starts empty, so flush should succeed
        tty.flush_input();

        // Still no data
        assert!(!tty.has_data());
    }

    #[test]
    fn test_read_returns_eagain_when_no_data() {
        let tty = TtyDevice::new(0);

        let mut buf = [0u8; 32];
        let result = tty.read(&mut buf);

        assert_eq!(result, Err(EAGAIN));
    }

    // =========================================================================
    // Blocked Reader Registration Tests
    // =========================================================================

    #[test]
    fn test_register_blocked_reader() {
        // Clear any existing blocked readers first
        {
            let mut readers = BLOCKED_READERS.lock();
            readers.clear();
        }

        // Register a reader
        TtyDevice::register_blocked_reader(100).unwrap();

        // Verify it's in the list
        {
            let readers = BLOCKED_READERS.lock();
            assert!(readers.contains(&100));
        }

        // Clean up
        {
            let mut readers = BLOCKED_READERS.lock();
            readers.clear();
        }
    }

    #[test]
    fn test_register_blocked_reader_deduplication() {
        // Clear any existing blocked readers
        {
            let mut readers = BLOCKED_READERS.lock();
            readers.clear();
        }

        // Register same reader multiple times
        TtyDevice::register_blocked_reader(200).unwrap();
        TtyDevice::register_blocked_reader(200).unwrap();
        TtyDevice::register_blocked_reader(200).unwrap();

        // Should only appear once
        {
            let readers = BLOCKED_READERS.lock();
            let count = readers.iter().filter(|&&id| id == 200).count();
            assert_eq!(count, 1);
        }

        // Clean up
        {
            let mut readers = BLOCKED_READERS.lock();
            readers.clear();
        }
    }

    #[test]
    fn test_register_multiple_blocked_readers() {
        // Clear any existing blocked readers
        {
            let mut readers = BLOCKED_READERS.lock();
            readers.clear();
        }

        // Register multiple readers
        TtyDevice::register_blocked_reader(301).unwrap();
        TtyDevice::register_blocked_reader(302).unwrap();
        TtyDevice::register_blocked_reader(303).unwrap();

        // All should be in the list
        {
            let readers = BLOCKED_READERS.lock();
            assert!(readers.contains(&301));
            assert!(readers.contains(&302));
            assert!(readers.contains(&303));
            assert_eq!(readers.len(), 3);
        }

        // Clean up
        {
            let mut readers = BLOCKED_READERS.lock();
            readers.clear();
        }
    }

    // =========================================================================
    // Signal Delivery Flow Tests
    //
    // These tests verify the signal delivery *flow* using the test-mode
    // signal tracking mechanism. They check that:
    // 1. When Ctrl+C is input, a signal delivery is attempted
    // 2. The signal delivery respects the foreground pgrp setting
    // 3. Signal delivery is skipped when no foreground pgrp is set
    // 4. The correct signal is sent to the correct process
    // =========================================================================

    #[test]
    fn test_signal_not_delivered_without_foreground_pgrp() {
        // Clear any previous signal records
        signal_tracking::clear_signals();

        let tty = TtyDevice::new(0);

        // Don't set foreground pgrp
        assert_eq!(tty.get_foreground_pgrp(), None);

        // Try to send signals - should not result in any signal records
        tty.send_signal_to_foreground(SIGINT);
        tty.send_signal_to_foreground(SIGQUIT);
        tty.send_signal_to_foreground(SIGTSTP);

        // No signals should have been recorded (no foreground pgrp)
        let signals = signal_tracking::take_signals();
        assert!(
            signals.is_empty(),
            "Expected no signals when no foreground pgrp set, got {:?}",
            signals
        );
    }

    #[test]
    fn test_signal_delivery_with_foreground_pgrp() {
        // Clear any previous signal records
        signal_tracking::clear_signals();

        let tty = TtyDevice::new(0);

        // Set a foreground pgrp
        tty.set_foreground_pgrp(1000);
        assert_eq!(tty.get_foreground_pgrp(), Some(1000));

        // Send SIGINT to foreground
        tty.send_signal_to_foreground(SIGINT);

        // Check that the signal was recorded
        let signals = signal_tracking::take_signals();
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].pid, 1000);
        assert_eq!(signals[0].signal, SIGINT);
    }

    #[test]
    fn test_sigquit_delivery() {
        signal_tracking::clear_signals();

        let tty = TtyDevice::new(0);
        tty.set_foreground_pgrp(2000);

        tty.send_signal_to_foreground(SIGQUIT);

        let signals = signal_tracking::take_signals();
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].pid, 2000);
        assert_eq!(signals[0].signal, SIGQUIT);
    }

    #[test]
    fn test_sigtstp_delivery() {
        signal_tracking::clear_signals();

        let tty = TtyDevice::new(0);
        tty.set_foreground_pgrp(3000);

        tty.send_signal_to_foreground(SIGTSTP);

        let signals = signal_tracking::take_signals();
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].pid, 3000);
        assert_eq!(signals[0].signal, SIGTSTP);
    }

    #[test]
    fn test_multiple_signals_to_same_pgrp() {
        signal_tracking::clear_signals();

        let tty = TtyDevice::new(0);
        tty.set_foreground_pgrp(4000);

        // Send multiple signals
        tty.send_signal_to_foreground(SIGINT);
        tty.send_signal_to_foreground(SIGQUIT);
        tty.send_signal_to_foreground(SIGTSTP);

        let signals = signal_tracking::take_signals();
        assert_eq!(signals.len(), 3);

        // All signals should be to the same process
        assert!(signals.iter().all(|s| s.pid == 4000));

        // Signals should be in order: SIGINT, SIGQUIT, SIGTSTP
        assert_eq!(signals[0].signal, SIGINT);
        assert_eq!(signals[1].signal, SIGQUIT);
        assert_eq!(signals[2].signal, SIGTSTP);
    }

    #[test]
    fn test_changing_foreground_pgrp_affects_signal_delivery() {
        signal_tracking::clear_signals();

        let tty = TtyDevice::new(0);

        // Set first pgrp and send signal
        tty.set_foreground_pgrp(5000);
        tty.send_signal_to_foreground(SIGINT);

        // Change pgrp and send another signal
        tty.set_foreground_pgrp(6000);
        tty.send_signal_to_foreground(SIGINT);

        let signals = signal_tracking::take_signals();
        assert_eq!(signals.len(), 2);

        // First signal should be to pid 5000
        assert_eq!(signals[0].pid, 5000);

        // Second signal should be to pid 6000
        assert_eq!(signals[1].pid, 6000);
    }

    // =========================================================================
    // Integration Tests: LineDiscipline Signal Generation -> Driver Delivery
    //
    // These tests verify that when the line discipline generates a signal,
    // the driver's input_char method correctly routes it to signal delivery.
    // =========================================================================

    #[test]
    fn test_line_discipline_signal_generation() {
        // Create a line discipline and verify signal generation
        let mut ldisc = LineDiscipline::new();

        // Ctrl+C should generate SIGINT
        let signal = ldisc.input_char(0x03, &mut |_| {});
        assert_eq!(signal, Some(SIGINT));

        // Ctrl+\ should generate SIGQUIT
        let signal = ldisc.input_char(0x1C, &mut |_| {});
        assert_eq!(signal, Some(SIGQUIT));

        // Ctrl+Z should generate SIGTSTP
        let signal = ldisc.input_char(0x1A, &mut |_| {});
        assert_eq!(signal, Some(SIGTSTP));
    }

    #[test]
    fn test_signal_constants_match_posix() {
        // POSIX signal numbers
        assert_eq!(SIGINT, 2);
        assert_eq!(SIGQUIT, 3);
        assert_eq!(SIGTSTP, 20);
    }

    #[test]
    fn test_direct_send_signal_to_group() {
        signal_tracking::clear_signals();

        // Call send_signal_to_group directly
        let pid = ProcessId::new(7777);
        TtyDevice::send_signal_to_group(pid, SIGINT);

        let signals = signal_tracking::take_signals();
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].pid, 7777);
        assert_eq!(signals[0].signal, SIGINT);
    }

    #[test]
    fn test_send_signal_with_zero_pid() {
        signal_tracking::clear_signals();

        let tty = TtyDevice::new(0);
        tty.set_foreground_pgrp(0); // Special "all processes in session" in POSIX

        tty.send_signal_to_foreground(SIGINT);

        let signals = signal_tracking::take_signals();
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].pid, 0);
    }

    #[test]
    fn test_signal_record_equality() {
        let r1 = signal_tracking::SignalRecord {
            pid: 100,
            signal: SIGINT,
        };
        let r2 = signal_tracking::SignalRecord {
            pid: 100,
            signal: SIGINT,
        };
        let r3 = signal_tracking::SignalRecord {
            pid: 100,
            signal: SIGQUIT,
        };

        assert_eq!(r1, r2);
        assert_ne!(r1, r3);
    }

    // =========================================================================
    // EAGAIN Error Code Tests
    // =========================================================================

    #[test]
    fn test_eagain_constant() {
        // POSIX defines EAGAIN as 11
        assert_eq!(EAGAIN, 11);
    }

    // =========================================================================
    // Console TTY Global State Tests
    //
    // Note: These tests interact with global state and should be run carefully.
    // In a real test harness, we'd isolate these or use test fixtures.
    // =========================================================================

    #[test]
    fn test_console_before_init_returns_none() {
        // Save current state
        let saved = CONSOLE_TTY.lock().take();

        // console() should return None when not initialized
        assert!(console().is_none());

        // Restore state
        *CONSOLE_TTY.lock() = saved;
    }

    #[test]
    fn test_console_after_init() {
        // Save current state
        let saved = CONSOLE_TTY.lock().take();

        // Initialize
        let tty = Arc::new(TtyDevice::new(0));
        *CONSOLE_TTY.lock() = Some(tty);

        // console() should return Some
        assert!(console().is_some());
        assert_eq!(console().unwrap().num, 0);

        // Restore state
        *CONSOLE_TTY.lock() = saved;
    }

    #[test]
    fn test_push_char_without_console() {
        // Save current state
        let saved = CONSOLE_TTY.lock().take();

        // push_char should not panic when console is not initialized
        push_char(b'a');
        push_char(b'\n');

        // Restore state
        *CONSOLE_TTY.lock() = saved;
    }

    // =========================================================================
    // Thread Safety Tests
    //
    // These tests verify that concurrent access to TTY state is safe.
    // =========================================================================

    #[test]
    fn test_foreground_pgrp_lock_safety() {
        let tty = Arc::new(TtyDevice::new(0));

        // Rapid get/set operations should not deadlock
        for i in 0..100 {
            tty.set_foreground_pgrp(i);
            let _ = tty.get_foreground_pgrp();
        }
    }

    #[test]
    fn test_termios_lock_safety() {
        let tty = Arc::new(TtyDevice::new(0));

        // Rapid get/set operations should not deadlock
        for _ in 0..100 {
            let termios = tty.get_termios();
            tty.set_termios(&termios);
        }
    }

    // =========================================================================
    // ProcessId Type Tests
    // =========================================================================

    #[test]
    fn test_process_id_construction() {
        let pid = ProcessId::new(42);
        assert_eq!(pid.as_u64(), 42);

        let pid_zero = ProcessId::new(0);
        assert_eq!(pid_zero.as_u64(), 0);
    }

    // =========================================================================
    // Edge Case Tests
    // =========================================================================

    #[test]
    fn test_large_pgrp_value() {
        let tty = TtyDevice::new(0);
        let large_pgrp = u64::MAX;

        tty.set_foreground_pgrp(large_pgrp);
        assert_eq!(tty.get_foreground_pgrp(), Some(large_pgrp));
    }

    #[test]
    fn test_large_tty_number() {
        let tty = TtyDevice::new(u32::MAX);
        assert_eq!(tty.num, u32::MAX);
    }

    #[test]
    fn test_many_blocked_readers() {
        // Clear any existing blocked readers
        {
            let mut readers = BLOCKED_READERS.lock();
            readers.clear();
        }

        // Register many readers
        for i in 1000..1100 {
            TtyDevice::register_blocked_reader(i).unwrap();
        }

        // All should be present
        {
            let readers = BLOCKED_READERS.lock();
            assert_eq!(readers.len(), 100);
        }

        // Clean up
        {
            let mut readers = BLOCKED_READERS.lock();
            readers.clear();
        }
    }
}
