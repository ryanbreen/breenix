//! Aarch64 UART ownership (issue 847).
//!
//! Every aarch64 UART writer goes through this module. A record (a line, or a
//! caller-defined unterminated unit such as a TTY character or a breadcrumb)
//! is assembled on the caller's stack, then written to the UART in one piece
//! while this CPU owns the UART (`uart_owner`, which has the ownership rules).
//!
//! Kernel records are synchronous: a kernel record reaches the UART before
//! the call that completes it returns. A record longer than the assembly
//! buffer is written in buffer-sized pieces, each one owned. The one writer
//! that may discard its record is [`try_write`], for breadcrumbs on paths that
//! must not wait. Terminal output is queued for the transmit thread once it
//! runs (`TxRing`), and a kernel record first writes out the terminal output
//! queued before it, so the UART still carries the records in the order they
//! were written.
//!
//! Lines posted on paths that may not log (`log_notice`) are written here from
//! thread context only: by the next logged record a thread writes, and by the idle
//! loop ([`write_notices_from_thread`]). Each is a whole line of its own.
//!
//! Process lifecycle paths (fork, exec, exit) write no record to the UART at
//! the default log level (F4, [`lifecycle_diagnostic`], [`census_due`]).
use crate::serial_writer::Writer;
#[cfg(any(not(test), target_os = "breenix", target_os = "none"))]
#[path = "serial_producer.rs"]
mod producer;
use crate::uart_owner::{self, Kind, Port};
use core::mem::MaybeUninit;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};

/// Assembly buffer size. Records up to this length are written in one owned piece.
const CAPACITY: usize = 1024;

/// The aarch64 UART, as `uart_owner` drives it.
pub(crate) enum Uart {}

/// Proof that this CPU owns the UART. Only `uart_owner` creates one.
pub(crate) type Ownership = uart_owner::Ownership<Uart>;

#[cfg(any(not(test), target_os = "breenix", target_os = "none"))]
static STATE: uart_owner::State = uart_owner::State::new();

#[cfg(any(not(test), target_os = "breenix", target_os = "none"))]
impl Port for Uart {
    type Writer = Writer;

    fn state() -> &'static uart_owner::State {
        &STATE
    }

    /// From MPIDR, so it is valid before per-CPU state exists.
    #[inline(always)]
    fn cpu_tag() -> u32 {
        let mpidr: u64;
        unsafe {
            core::arch::asm!("mrs {}, mpidr_el1", out(reg) mpidr, options(nomem, nostack, preserves_flags));
        }
        // Aff3 goes in the top byte, above Aff2..Aff0.
        (((mpidr >> 8) & 0xFF00_0000) | (mpidr & 0x00FF_FFFF)) as u32 + 1
    }

    #[inline(always)]
    fn counter() -> u64 {
        let ticks: u64;
        unsafe {
            core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) ticks, options(nomem, nostack, preserves_flags));
        }
        ticks
    }

    /// Divides only by a constant: the soft-lockup report reaches this through
    /// `Ownership::acquire`, and dividing by `ns` links a panic into it
    /// whenever this is not inlined (`scripts/check-aarch64-lockup-no-alloc.sh`).
    fn ticks(ns: u64) -> u64 {
        let frequency: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntfrq_el0", out(reg) frequency, options(nomem, nostack, preserves_flags));
        }
        // A zero CNTFRQ (misconfigured firmware) still gets a finite wait.
        frequency.max(1_000_000).saturating_mul(ns) / 1_000_000_000
    }

    /// Masks IRQs and FIQs.
    fn mask_interrupts() -> u64 {
        let daif: u64;
        unsafe {
            core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack, preserves_flags));
            core::arch::asm!("msr daifset, #0x3", options(nomem, nostack, preserves_flags));
        }
        crate::arch_impl::aarch64::irq_mask_account::opened();
        daif
    }

    fn restore_interrupts(daif: u64) {
        crate::arch_impl::aarch64::irq_mask_account::restoring(daif);
        unsafe {
            core::arch::asm!("msr daif, {}", in(reg) daif, options(nomem, nostack, preserves_flags));
        }
    }

    fn ready() -> bool {
        crate::serial_aarch64::hardware_ready()
    }

    fn write(byte: u8, owner: &Ownership) {
        crate::serial_aarch64::hardware_write(byte, owner);
    }

    fn capture(byte: u8) {
        crate::log_buffer::capture_byte(byte);
    }

    fn capture_debug(byte: u8) {
        crate::log_buffer::capture_debug_byte(byte);
    }

    fn lead(writer: Writer, unit: &[u8]) -> &'static [u8] {
        crate::serial_writer::lead(writer, unit)
    }

    fn line_open() -> bool {
        crate::serial_writer::line_open()
    }

    fn wrote(writer: Writer, byte: u8) {
        producer::wrote(writer, byte);
    }

    fn markers() -> &'static [&'static str] {
        crate::STAGE_MARKERS
    }
}

/// Capture a formatted debug record in the kernel log only, under the same
/// exclusion as UART log capture. The formatter feeds capture directly.
pub fn capture_fmt(args: core::fmt::Arguments) {
    #[cfg(any(target_os = "none", target_os = "breenix"))]
    crate::log_buffer::formatted_record(crate::log_buffer::severity(log::Level::Debug), args, true);
    uart_owner::capture_only::<Uart>(args, kmsg_only(Some(log::Level::Debug)));
}

/// A Debug or Trace record. An unleveled one is not, whatever printk level it
/// takes (DEV-607).
fn debug_record(level: Option<log::Level>) -> bool {
    matches!(level, Some(log::Level::Debug | log::Level::Trace))
}

/// A record at `level` goes to `/proc/kmsg` but not to the kernel log view
/// (`log_buffer`, DEV-587): a debug record, while the kernel log level does not
/// ask for debug records.
fn kmsg_only(level: Option<log::Level>) -> bool {
    debug_record(level) && !debug_records()
}

/// Write one record from `writer` to the UART while owning it, on a fresh
/// line if another writer's line is open. This is the accounting boundary of
/// kernel output (`output_accounting`): the record's bytes count once, toward
/// the current thread when `attributed`, and the lead newline does not count.
fn emit<const TEE: bool, const TERMINAL: bool, const UNATTRIBUTED: bool, const AUDIT: bool>(
    writer: Writer,
    bytes: &[u8],
    level: impl Into<Option<log::Level>>,
    attributed: bool,
) {
    let level = level.into();
    if bytes.is_empty() {
        return;
    }
    // A ticket covers only one record. A panic owns the whole stream,
    // including gaps between records, and cannot queue behind a ticket.
    #[cfg(any(not(test), target_os = "breenix", target_os = "none"))]
    if crate::panic_serial::closed() {
        if crate::panic_serial::owns() {
            crate::serial_aarch64::panic_bytes(bytes);
        }
        return;
    }
    if TERMINAL && writer == Writer::Tty && queue_terminal(bytes) {
        return;
    }
    if writer == Writer::Kernel {
        if UNATTRIBUTED {
            crate::tracing::providers::output::count_unattributed(bytes.len() as u64);
        } else {
            crate::output_accounting::count(bytes.len(), attributed);
        }
    }
    // Terminal output queued before this record goes first, from thread context:
    // raw kernel records (the timer's lockup capture among them) and interrupt
    // handlers skip it, as they skip the notices.
    // Terminal producers also arrive with IRQs masked by line assembly.
    // Keep their fallback behind older queued records under the same UART
    // ownership; raw diagnostic paths still bypass the scheduler and queue.
    let terminal_thread = TERMINAL && crate::per_cpu::is_initialized()
        && !crate::per_cpu::in_irq_context();
    // Raw diagnostics (including the timer's lockup capture) must stay on
    // their fixed-width writer path. Notice draining tees into the log rings
    // and can reach bounds-panic formatting, even though its runtime context
    // check refuses to drain from an IRQ. Keep that call out of raw records'
    // linked call graph; logged records and the idle loop drain the list.
    if TEE {
        write_notices_from_thread();
        #[cfg(any(target_os = "none", target_os = "breenix"))]
        if writer == Writer::Kernel && !AUDIT {
            let priority = level.map(crate::log_buffer::severity).unwrap_or_else(|| crate::log_buffer::printk()[1]);
            crate::log_buffer::kernel_record(priority, bytes, debug_record(level));
        }
    }
    // Ordinary output must not revoke a stalled terminal record: replay would
    // leave its abandoned prefix in the capture. Raw and emergency writers
    // keep bounded takeover, including panic output with IRQs already masked.
    let normal = attributed && (terminal_thread || (TEE && in_thread_context()));
    let mut ownership = if normal { Ownership::acquire_ordered() } else { Ownership::acquire() };
    // Exit lines posted for the kernel log go in ahead of this logged record.
    if TEE {
        capture_exit_lines(&mut ownership);
    }
    if terminal_thread || (TEE && in_thread_context()) {
        write_queued(&mut ownership);
    }
    // A record, raw, emergency and IRQ-masked ones too, follows the census
    // the exits before it asked for.
    write_due_census::<TEE>(&mut ownership);
    let kind = if writer == Writer::Tty { terminal_kind(bytes) } else { Kind::Plain };
    ownership.capture_debug(kmsg_only(level));
    uart_owner::write::<Uart, TEE>(writer, bytes, kind, &mut ownership);
    drop(ownership);
    // The kernel log, as the log rings keep it, also goes to the screen console.
    if TEE && writer == Writer::Kernel && !AUDIT {
        #[cfg(any(target_os = "none", target_os = "breenix"))]
        if level.is_none() {
            crate::console::log_bytes(bytes);
            return;
        }
        crate::console::log_bytes_at(level.unwrap_or(log::Level::Info), bytes);
    }
}

/// Thread context with interrupts enabled: not an interrupt or softirq handler.
fn in_thread_context() -> bool {
    crate::per_cpu::is_initialized() && crate::arch_interrupts_enabled() && !crate::per_cpu::in_irq_context()
}

/// Write out the lines posted on paths that may not log (`log_notice`), oldest
/// first, each a whole line of its own. Output paths call
/// [`write_notices_from_thread`] to drain from thread context.
///
/// The same drain points capture the exit lines posted for the kernel log, and
/// write a due ASID census ahead of a notice, or once it is overdue
/// (`census_overdue`), so neither waits for good on a record that may not come
/// (the idle loop calls this when no other record comes).
pub fn write_notices() {
    let notices = crate::log_notice::pending();
    // A notice is a record, which a due census precedes, so with one the
    // census is looked for again under the UART (`write_due_census`); without
    // one, the census waits for a record a while first (`census_overdue`).
    let census = notices || census_overdue();
    if notices || census || exit_lines_pending() {
        let mut ownership = if in_thread_context() { Ownership::acquire_ordered() } else { Ownership::acquire() };
        capture_exit_lines(&mut ownership);
        if census {
            write_due_census::<true>(&mut ownership);
        }
        if notices {
            crate::log_notice::take(|line| {
                uart_owner::write::<Uart, true>(Writer::Kernel, line, Kind::Line, &mut ownership);
                #[cfg(any(target_os = "none", target_os = "breenix"))]
                crate::log_buffer::kernel_record(crate::log_buffer::severity(log::Level::Warn), line, false);
                crate::console::log_bytes_at(log::Level::Warn, line);
            });
        }
    }
}

/// Posted lines were counted when they were posted: writing them out here is a
/// drain, not counted again.
///
/// [`write_notices`], from thread context only: never from an interrupt or
/// softirq, nor with interrupts masked, so interrupt paths and the timer's
/// lockup report never write the list.
pub fn write_notices_from_thread() {
    if in_thread_context() {
        crate::serial_writer::drain_terminal();
        write_notices();
    }
}

/// Write `bytes` as one record if the UART can be owned without waiting, for
/// breadcrumbs on paths that must not wait on another CPU's output. Returns
/// false, having written nothing, when another CPU owns or is waiting for it.
pub fn try_write(bytes: &[u8]) -> bool {
    match Ownership::try_acquire() {
        Some(mut ownership) => {
            crate::output_accounting::count(bytes.len(), true);
            write_due_census::<false>(&mut ownership);
            uart_owner::write::<Uart, false>(Writer::Kernel, bytes, Kind::Plain, &mut ownership);
            true
        }
        None => false,
    }
}

// =============================================================================
// Terminal output queue
// =============================================================================

/// Terminal output (`Writer::Tty`) accepted from its writers and not yet given
/// to the UART. A writer used to give the UART its own output, two traps to the
/// emulated UART per byte with interrupts masked, so one 70-byte suite record
/// kept its writer in write(2) for about 600 us on ARM64 QEMU, charged to the
/// writing thread's CPU clock, and longer by however long the host held the
/// emulated UART meanwhile (#2083; x86's COM1 queue was added for the same
/// cause, #1415). Once the
/// transmit thread runs, a terminal record that fits goes into this ring and
/// the thread gives it to the UART (`terminal_transmitter`), each record whole
/// under one ownership, as its writer would have written it. A record that
/// does not fit, or is written before the thread runs, first writes out what
/// is queued and then itself, as terminal output was written before.
const TX_BYTES: usize = 8192;
/// Each queued record is stored after its length in these many bytes.
const TX_HEADER: usize = 2;

/// Whole terminal records, each stored as its length (little endian) and its bytes.
struct TxRing {
    bytes: [u8; TX_BYTES],
    head: usize,
    len: usize,
    /// Records popped by transmitters whose UART write has not returned.
    in_flight: usize,
}

impl TxRing {
    const fn new() -> Self {
        Self { bytes: [0; TX_BYTES], head: 0, len: 0, in_flight: 0 }
    }

    fn put(&mut self, byte: u8) {
        if let Some(slot) = self.bytes.get_mut((self.head + self.len) % TX_BYTES) {
            *slot = byte;
        }
        self.len += 1;
    }

    fn take(&mut self) -> u8 {
        let byte = self.bytes.get(self.head).copied().unwrap_or(0);
        self.head = (self.head + 1) % TX_BYTES;
        self.len -= 1;
        byte
    }

    /// Queue record `bytes` whole, or not at all when it does not fit.
    fn push(&mut self, bytes: &[u8]) -> bool {
        if bytes.len() > CAPACITY || TX_BYTES - self.len < TX_HEADER + bytes.len() {
            return false;
        }
        for byte in (bytes.len() as u16).to_le_bytes() {
            self.put(byte);
        }
        for &byte in bytes {
            self.put(byte);
        }
        true
    }

    /// Take the oldest record into `out`; 0 when empty or a sender is in flight.
    /// UART tickets can be skipped while their sender is stalled, so UART
    /// ownership alone cannot keep the next queued record behind that sender.
    fn pop(&mut self, out: &mut [u8; CAPACITY]) -> usize {
        if self.in_flight != 0 || self.len < TX_HEADER {
            return 0;
        }
        let n = u16::from_le_bytes([self.take(), self.take()]) as usize;
        for index in 0..n {
            let byte = self.take();
            if let Some(slot) = out.get_mut(index) {
                *slot = byte;
            }
        }
        self.in_flight += 1;
        n.min(CAPACITY)
    }
}

/// Held only around copies, with interrupts masked; the UART is written after
/// it is released, and it is the innermost lock its holders take.
static TX: spin::Mutex<TxRing> = spin::Mutex::new(TxRing::new());
/// The transmit thread, once it runs; 0 before.
static TX_TID: AtomicU64 = AtomicU64::new(0);
/// The transmit thread is blocked with the ring empty (IDLE) or has been woken
/// to send (RUNNING). Writers move IDLE to RUNNING and wake it; only the thread
/// moves RUNNING to IDLE.
static TX_STATE: AtomicU8 = AtomicU8::new(TX_IDLE);
const TX_IDLE: u8 = 0;
const TX_RUNNING: u8 = 1;
/// Terminal output is stopped (IXON): queued output waits.
static TX_STOPPED: AtomicBool = AtomicBool::new(false);

fn with_ring<R>(f: impl FnOnce(&mut TxRing) -> R) -> R {
    let saved = Uart::mask_interrupts();
    let r = f(&mut TX.lock());
    Uart::restore_interrupts(saved);
    r
}

/// Queue terminal record `bytes` for the transmit thread, which holds it while
/// the terminal's output is stopped. False, leaving the ring unchanged, before
/// the thread runs or when the record does not fit: the caller writes it itself.
fn queue_terminal(bytes: &[u8]) -> bool {
    let tid = TX_TID.load(Ordering::Acquire);
    if tid == 0 || !with_ring(|ring| ring.push(bytes)) {
        return false;
    }
    if TX_STATE.swap(TX_RUNNING, Ordering::AcqRel) == TX_IDLE {
        crate::task::scheduler::wake_thread_any_context(tid);
    }
    true
}

/// A completed terminal line must survive a vCPU owner stall as a whole
/// record. Unterminated prompts retain ordinary fragment behavior.
fn terminal_kind(bytes: &[u8]) -> Kind {
    if bytes.ends_with(b"\n") { Kind::Record } else { Kind::Plain }
}

/// Give the UART the oldest queued terminal record, popped and written under
/// one ownership, so records keep their order and each goes out whole. Returns
/// the ring bytes it took, or 0 when the ring was empty.
fn send_queued() -> usize {
    send_queued_owned(&mut Ownership::acquire_ordered())
}

fn send_queued_owned(ownership: &mut Ownership) -> usize {
    let mut record = [0u8; CAPACITY];
    let n = with_ring(|ring| ring.pop(&mut record));
    if n == 0 {
        return 0;
    }
    write_due_census::<true>(ownership);
    if let Some(sent) = record.get(..n) {
        uart_owner::write::<Uart, false>(Writer::Tty, sent, terminal_kind(sent), ownership);
    }
    with_ring(|ring| ring.in_flight -= 1);
    TX_HEADER + n
}

/// Write out the terminal records queued so far, one at a time, unless the
/// terminal's output is stopped. Records queued meanwhile are the transmit
/// thread's.
fn write_queued(ownership: &mut Ownership) {
    if TX_STOPPED.load(Ordering::Acquire) {
        return;
    }
    let mut left = with_ring(|ring| ring.len);
    while left != 0 {
        let n = send_queued_owned(ownership);
        if n == 0 {
            break;
        }
        left = left.saturating_sub(n);
    }
}

/// Block the transmit thread until a writer hands it output (RUNNING). It
/// blocks for I/O, the one blocked state a wake from interrupt context (a
/// terminal echo) applies to. The state is checked after the block is
/// published, so a wake sent before it unblocks the thread at once.
fn wait_for_output(tid: u64) {
    while TX_STATE.load(Ordering::Acquire) != TX_RUNNING {
        crate::task::scheduler::with_scheduler(|sched| {
            sched.block_current_for_io_with_timeout(None);
            if TX_STATE.load(Ordering::Acquire) == TX_RUNNING {
                sched.unblock(tid);
            }
        });
        crate::task::scheduler::yield_current();
        crate::arch_halt_while_blocked();
    }
}

/// The terminal transmit thread: give the UART queued terminal records one at a
/// time, then block until a writer queues more.
fn terminal_transmitter() {
    let Some(tid) = crate::task::scheduler::current_thread_id() else { return };
    TX_TID.store(tid, Ordering::Release);
    loop {
        wait_for_output(tid);
        while !TX_STOPPED.load(Ordering::Acquire) && send_queued() != 0 {}
        TX_STATE.store(TX_IDLE, Ordering::Release);
        // A writer that queued after the last pop saw RUNNING and did not wake us.
        if !TX_STOPPED.load(Ordering::Acquire) && with_ring(|ring| ring.len) != 0 {
            TX_STATE.store(TX_RUNNING, Ordering::Release);
        }
    }
}

/// Start the terminal transmit thread; once it runs, terminal output is queued
/// for it rather than written by its writers. Called once, when kernel threads
/// can run.
pub fn start_transmitter() {
    if let Err(error) = crate::task::kthread::kthread_run(terminal_transmitter, "ktty_tx") {
        crate::serial_println!("[serial] no terminal transmit thread: {:?}", error);
    }
}

/// Wait until the terminal output queued so far has gone to the UART (TCSETSW,
/// TCSETSF): the caller writes it out itself.
pub fn drain_output() {
    loop {
        // Take ownership even with an empty ring: a transmitter may have
        // popped its last record but not yet written it to the UART.
        let mut ownership = Ownership::acquire_ordered();
        if with_ring(|ring| ring.len == 0 && ring.in_flight == 0) {
            return;
        }
        if !TX_STOPPED.load(Ordering::Acquire) {
            send_queued_owned(&mut ownership);
        }
        drop(ownership);
        // In particular, let the input path resume IXON-stopped output.
        crate::task::scheduler::yield_current();
    }
}

/// Discard queued terminal output (TCFLSH, TCSETSF).
pub fn flush_output() {
    with_ring(|ring| {
        ring.head = 0;
        ring.len = 0;
    });
}

/// Stop or resume terminal output (IXON). Resuming wakes the transmit thread.
pub fn set_output_stopped(stopped: bool) {
    if TX_STOPPED.swap(stopped, Ordering::AcqRel) && !stopped {
        let tid = TX_TID.load(Ordering::Acquire);
        if tid != 0 && TX_STATE.swap(TX_RUNNING, Ordering::AcqRel) == TX_IDLE {
            crate::task::scheduler::wake_thread_any_context(tid);
        }
    }
}

// =============================================================================
// Process lifecycle records (F4)
// =============================================================================
//
// fork, exec and exit write no record to the UART at the default log level. A
// lifecycle record written synchronously held its process on the UART, a
// trapped register access per byte under a hypervisor (about 1.1 ms of each
// child's 1.6 ms in the ARM64 QEMU fork-exec row, plan M4), and 115200-baud
// byte times on hardware. What tests and gates read is kept: the exit line in
// the kernel log, which `suite_console` reads from /proc/kmsg, and the ASID
// census on serial, which the strict and production-profile gates read.
//
// Both are debug records (DEV-587): at the default level they reach
// /proc/kmsg and not the log a person reads, the dmesg(1) records (K6) and
// `/proc/kmsg-sequence`, which blogd keeps for the desktop's log viewer.

/// The kernel log level asks for debug records (`log::set_max_level`).
pub fn debug_records() -> bool {
    log::max_level() >= log::LevelFilter::Debug
}

/// A one-character breadcrumb (fork's phases), written to serial only when
/// the log level asks for debug records, and then only if the UART is free:
/// a breadcrumb does not wait for another CPU's record ([`try_write`]).
pub fn breadcrumb(marker: u8) {
    if debug_records() {
        try_write(&[marker]);
    }
}

/// A lifecycle diagnostic line (the `[syscall] exit` trace): into the kernel
/// log, and to serial as well only when the log level asks for debug records.
///
/// At the default level the line is posted to a fixed slot ([`EXIT_SLOTS`])
/// and captured into the kernel log at once if the UART is free, or else by
/// the next drain: the next logged record, the idle loop, or a `/proc/kmsg`
/// read ([`capture_pending_exit_lines`]). So the exit neither writes a UART
/// byte nor waits for another CPU's ownership. Only an exit that finds 32 of 32
/// slots taken waits, as any kernel log record does, and captures the 33 lines.
/// A line the capture rings still refuse then goes to serial, as before F4,
/// rather than being dropped.
pub fn lifecycle_diagnostic(args: core::fmt::Arguments) {
    if debug_records() {
        use core::fmt::Write;
        let _ = TeeLine::with_level(log::Level::Debug).write_fmt(args);
        return;
    }
    if post_exit_line(args) {
        if let Some(mut ownership) = Ownership::try_acquire() {
            capture_exit_lines(&mut ownership);
        }
        return;
    }
    let mut ownership = if in_thread_context() { Ownership::acquire_ordered() } else { Ownership::acquire() };
    capture_exit_lines(&mut ownership);
    let posted = post_exit_line(args);
    if posted {
        capture_exit_lines(&mut ownership);
    }
    drop(ownership);
    if !posted {
        use core::fmt::Write;
        let _ = TeeLine::with_level(log::Level::Debug).write_fmt(args);
    }
}

/// Capture the exit lines still waiting for the kernel log. A `/proc/kmsg`
/// reader calls this before it reads, so a waited-for child's line is there.
/// Thread context.
pub fn capture_pending_exit_lines() {
    if exit_lines_pending() {
        capture_exit_lines(&mut Ownership::acquire_ordered());
    }
}

/// Exit lines that can wait for the kernel log at once.
const EXIT_SLOTS: usize = 32;
/// The longest exit line: `[syscall] exit(-2147483648) pid=` and a 20-digit
/// pid, ` name=` and a 64-byte `LogName`, and the newline (123 bytes).
const EXIT_LINE: usize = 128;

const SLOT_FREE: u8 = 0;
const SLOT_COMPOSING: u8 = 1;
const SLOT_POSTED: u8 = 2;
const SLOT_CAPTURING: u8 = 3;

/// One exit line waiting for the kernel log.
struct ExitSlot {
    state: AtomicU8,
    /// Post order, so the kernel log keeps the order the exits posted in.
    order: AtomicU64,
    len: AtomicUsize,
    line: UnsafeCell<[u8; EXIT_LINE]>,
}

// SAFETY: `line` is written only by the poster that moved `state` from FREE to
// COMPOSING, before the Release store of POSTED, and read only by the drain
// that moved it from POSTED to CAPTURING after an Acquire; that drain returns
// it to FREE or POSTED with a Release.
unsafe impl Sync for ExitSlot {}

impl ExitSlot {
    const fn new() -> Self {
        Self {
            state: AtomicU8::new(SLOT_FREE),
            order: AtomicU64::new(0),
            len: AtomicUsize::new(0),
            line: UnsafeCell::new([0; EXIT_LINE]),
        }
    }
}

static EXIT_LINES: [ExitSlot; EXIT_SLOTS] = [const { ExitSlot::new() }; EXIT_SLOTS];
/// The next post's order.
static EXIT_ORDER: AtomicU64 = AtomicU64::new(0);
/// Slots posted or being posted and not yet captured.
static EXIT_WAITING: AtomicUsize = AtomicUsize::new(0);

fn exit_lines_pending() -> bool {
    EXIT_WAITING.load(Ordering::Acquire) != 0
}

/// Whether `write_notices` has a record to write, or a census that will be due.
#[cfg(target_arch = "aarch64")]
pub(crate) fn records_waiting() -> bool {
    exit_lines_pending() || census_pending()
}

/// Compose `args` into a free slot and post it; false when 32 of 32 slots are taken.
/// A line longer than a slot keeps its first bytes and its newline.
fn post_exit_line(args: core::fmt::Arguments) -> bool {
    struct Fill<'a> {
        bytes: &'a mut [u8; EXIT_LINE],
        len: usize,
    }
    impl core::fmt::Write for Fill<'_> {
        fn write_str(&mut self, text: &str) -> core::fmt::Result {
            for &byte in text.as_bytes() {
                if let Some(slot) = self.bytes.get_mut(self.len) {
                    *slot = byte;
                    self.len += 1;
                }
            }
            Ok(())
        }
    }
    let Some(slot) = EXIT_LINES.iter().find(|slot| {
        slot.state
            .compare_exchange(SLOT_FREE, SLOT_COMPOSING, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }) else {
        return false;
    };
    EXIT_WAITING.fetch_add(1, Ordering::AcqRel);
    // SAFETY: COMPOSING gives this caller the line alone (see `Sync`).
    let mut fill = Fill { bytes: unsafe { &mut *slot.line.get() }, len: 0 };
    let _ = core::fmt::Write::write_fmt(&mut fill, args);
    if fill.len == EXIT_LINE {
        if let Some(last) = fill.bytes.last_mut() {
            *last = b'\n';
        }
    }
    slot.len.store(fill.len, Ordering::Relaxed);
    slot.order.store(EXIT_ORDER.fetch_add(1, Ordering::Relaxed), Ordering::Relaxed);
    slot.state.store(SLOT_POSTED, Ordering::Release);
    true
}

/// Capture the posted exit lines into the kernel log, oldest first, under the
/// ownership of the record being written. One the capture rings refuse stays
/// posted for the next drain, and so do those after it.
fn capture_exit_lines(ownership: &mut Ownership) {
    while exit_lines_pending() {
        let oldest = EXIT_LINES
            .iter()
            .filter(|slot| slot.state.load(Ordering::Acquire) == SLOT_POSTED)
            .min_by_key(|slot| slot.order.load(Ordering::Relaxed));
        let Some(slot) = oldest else { return };
        if slot
            .state
            .compare_exchange(SLOT_POSTED, SLOT_CAPTURING, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            continue;
        }
        // SAFETY: CAPTURING gives this drain the line alone (see `Sync`).
        let line = unsafe { &*slot.line.get() };
        ownership.capture_debug(kmsg_only(Some(log::Level::Debug)));
        let captured = line
            .get(..slot.len.load(Ordering::Relaxed))
            .is_some_and(|record| uart_owner::capture_owned(record, ownership));
        ownership.capture_debug(false);
        if !captured {
            slot.state.store(SLOT_POSTED, Ordering::Release);
            return;
        }
        #[cfg(any(target_os = "none", target_os = "breenix"))]
        if let Some(record) = line.get(..slot.len.load(Ordering::Relaxed)) {
            crate::log_buffer::kernel_record(crate::log_buffer::severity(log::Level::Debug), record, true);
        }
        slot.state.store(SLOT_FREE, Ordering::Release);
        EXIT_WAITING.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Exits that asked for an ASID census, and how many of those asks a census
/// on the wire already answers. A census is due while they differ.
static CENSUS_ASKED: AtomicU64 = AtomicU64::new(0);
static CENSUS_WRITTEN: AtomicU64 = AtomicU64::new(0);
/// The tick (`time::get_ticks`) of the ask that made a census due that was
/// not due before it.
static CENSUS_DUE_SINCE: AtomicU64 = AtomicU64::new(0);

/// How long a due census waits for a record before the idle loop writes it
/// (20 ms at ARM64's 1 ms tick). The UART is emulated: on ARM64 QEMU each byte
/// traps to the host, and the line's 77 bytes held an idle CPU with interrupts
/// masked for up to 2 ms. Written after each exit, it did that once per
/// fork-exec child, and a thread queued on that CPU meanwhile, its SGI elided
/// because the CPU's idle loop was awake, waited for the CPU's next timer
/// interrupt (DEV-328(3)). Exits within the wait share one line.
const CENSUS_IDLE_WAIT_TICKS: u64 = 20;

/// Ask for the ASID census (`ttbr0::asid_census_due`). The line is written,
/// with the counters' values at that time, ahead of the next record any writer
/// puts on the UART (a logged, raw, emergency or terminal record, or a
/// breadcrumb), and by the idle loop if no record comes within
/// `CENSUS_IDLE_WAIT_TICKS` of the ask that made it due. Asks made before it is
/// written share one line. So a record on the wire after an exit follows a
/// census at least as recent as that exit, and the exit itself does not write it.
pub fn census_due() {
    let asked = CENSUS_ASKED.fetch_add(1, Ordering::AcqRel);
    if asked <= CENSUS_WRITTEN.load(Ordering::Acquire) {
        CENSUS_DUE_SINCE.store(crate::time::get_ticks(), Ordering::Release);
    }
}

fn census_pending() -> bool {
    CENSUS_WRITTEN.load(Ordering::Acquire) < CENSUS_ASKED.load(Ordering::Acquire)
}

/// A due census that has waited `CENSUS_IDLE_WAIT_TICKS` for a record.
fn census_overdue() -> bool {
    census_pending()
        && crate::time::get_ticks().wrapping_sub(CENSUS_DUE_SINCE.load(Ordering::Acquire))
            >= CENSUS_IDLE_WAIT_TICKS
}

/// Longest census line: its text and four 20-digit counters.
const CENSUS_BYTES: usize = 160;

/// Write the census if one is due, under the ownership of the record about to
/// be written. Any context: the composer does not format or allocate.
/// The asks are marked answered only once the census is on the wire, so a
/// writer that skips an owner stalled before its census writes one itself.
fn write_due_census<const TEE: bool>(ownership: &mut Ownership) {
    let asked = CENSUS_ASKED.load(Ordering::Acquire);
    if CENSUS_WRITTEN.load(Ordering::Acquire) >= asked {
        return;
    }
    let mut line = [0u8; CENSUS_BYTES];
    let n = crate::arch_impl::aarch64::ttbr0::compose_asid_census(&mut line);
    if let Some(record) = line.get(..n) {
        // Written on behalf of the exits that asked, not the current thread.
        crate::tracing::providers::output::count_unattributed(record.len() as u64);
        // A debug record, as the census `emit_asid_census` writes is (DEV-587).
        #[cfg(any(target_os = "none", target_os = "breenix"))]
        if TEE {
            crate::log_buffer::kernel_record(crate::log_buffer::severity(log::Level::Debug), record, true);
        }
        ownership.capture_debug(kmsg_only(Some(log::Level::Debug)));
        uart_owner::write::<Uart, TEE>(Writer::Kernel, record, Kind::Line, ownership);
        ownership.capture_debug(false);
    }
    CENSUS_WRITTEN.fetch_max(asked, Ordering::AcqRel);
    // An ask made while this line was written found a census due already
    // and left `CENSUS_DUE_SINCE` at the older ask's tick: its wait starts now.
    if CENSUS_ASKED.load(Ordering::Acquire) > asked {
        CENSUS_DUE_SINCE.store(crate::time::get_ticks(), Ordering::Release);
    }
}


/// A record assembled on the stack. A newline completes the record and writes
/// it; dropping the buffer writes any unterminated remainder.
/// Raw records do not drain deferred log notices.
pub type Line = Buffer<false>;
/// Failure records that go straight to the unattributed counter instead of
/// consulting the interrupted thread or opening an accounting mask scope.
pub(crate) type UnattributedLine = Buffer<false, false, true>;
/// A [`Line`] whose bytes also go to the kernel log capture rings, draining
/// deferred notices first when written from thread context.
pub type TeeLine = Buffer<true>;

/// Tee the legacy audit line to UART and the byte log as one unit. The
/// device owns structured publication and console severity filtering.
#[cfg(any(target_os = "none", target_os = "breenix"))]
pub(crate) fn audit(line: &str) {
    const PREFIX: &[u8] = b"[ INFO] audit: ";
    let mut bytes = [0; PREFIX.len() + crate::log_buffer::MAX_USER_WRITE + 1];
    let end = PREFIX.len() + line.len();
    bytes[..PREFIX.len()].copy_from_slice(PREFIX);
    bytes[PREFIX.len()..end].copy_from_slice(line.as_bytes());
    bytes[end] = b'\n';
    emit::<true, false, false, true>(Writer::Kernel, &bytes[..=end], None, true);
}

/// Write a caller-defined record, with the terminal queue available only to
/// this entry point. Raw diagnostic buffers cannot link the scheduler wake.
pub fn write_bytes(writer: Writer, bytes: &[u8]) {
    if writer == Writer::Tty {
        emit::<false, true, false, false>(writer, bytes, None, true);
    } else {
        Line::for_writer(writer).bytes(bytes);
    }
}

pub struct Buffer<const TEE: bool, const TERMINAL: bool = false, const UNATTRIBUTED: bool = false> {
    bytes: [MaybeUninit<u8>; CAPACITY],
    len: usize,
    writer: Writer,
    level: Option<log::Level>,
    /// Whether the bytes count toward the current thread (`output_accounting`).
    attributed: bool,
}

impl<const TEE: bool, const TERMINAL: bool, const UNATTRIBUTED: bool>
    Buffer<TEE, TERMINAL, UNATTRIBUTED>
{
    /// A record of kernel output.
    pub const fn new() -> Self {
        Self::for_writer(Writer::Kernel)
    }

    pub const fn for_writer(writer: Writer) -> Self {
        Self {
            bytes: [MaybeUninit::uninit(); CAPACITY],
            len: 0,
            writer,
            level: None,
            attributed: true,
        }
    }

    /// A record of kernel output that names no thread (`emergency_print`): its bytes
    /// count as unattributed.
    pub const fn unattributed() -> Self {
        Self {
            bytes: [MaybeUninit::uninit(); CAPACITY],
            len: 0,
            writer: Writer::Kernel,
            level: None,
            attributed: false,
        }
    }

    /// Carry a structured kernel record's severity through UART chunking.
    pub fn with_level(level: log::Level) -> Self {
        let mut line = Self::new();
        line.level = Some(level);
        line
    }

    pub fn char(&mut self, byte: u8) {
        if self.len >= CAPACITY {
            self.flush();
        }
        // `get_mut` rather than indexing: the timer-interrupt lockup report
        // assembles records here and must not reach a panic path.
        if let Some(slot) = self.bytes.get_mut(self.len) {
            slot.write(byte);
            self.len += 1;
        }
        if byte == b'\n' {
            self.flush();
        }
    }

    pub fn bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.char(byte);
        }
    }

    pub fn text(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }

    pub fn newline(&mut self) {
        self.bytes(b"\r\n");
    }

    pub fn dec(&mut self, mut value: u64) {
        let mut digits = [0; 20];
        let mut start = digits.len();
        loop {
            start -= 1;
            digits[start] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        self.bytes(&digits[start..]);
    }

    pub fn hex(&mut self, value: u64) {
        self.text("0x");
        let mut started = false;
        for shift in (0..16).rev() {
            let digit = ((value >> (shift * 4)) & 15) as usize;
            if digit != 0 || started || shift == 0 {
                self.char(b"0123456789abcdef"[digit]);
                started = true;
            }
        }
    }

    pub fn hex32(&mut self, value: u32) {
        self.text("0x");
        for shift in (0..8).rev() {
            self.char(b"0123456789abcdef"[((value >> (shift * 4)) & 15) as usize]);
        }
    }

    pub fn hex16(&mut self, value: u16) {
        self.text("0x");
        for shift in (0..4).rev() {
            self.char(b"0123456789abcdef"[((value >> (shift * 4)) & 15) as usize]);
        }
    }

    fn flush(&mut self) {
        // `char` initializes every byte below `len`.
        let record =
            unsafe { core::slice::from_raw_parts(self.bytes.as_ptr().cast::<u8>(), self.len) };
        emit::<TEE, TERMINAL, UNATTRIBUTED, false>(self.writer, record, self.level, self.attributed);
        self.len = 0;
    }
}

impl<const TEE: bool, const TERMINAL: bool, const UNATTRIBUTED: bool> core::fmt::Write
    for Buffer<TEE, TERMINAL, UNATTRIBUTED>
{
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.text(s);
        Ok(())
    }
}

impl<const TEE: bool, const TERMINAL: bool, const UNATTRIBUTED: bool> Drop
    for Buffer<TEE, TERMINAL, UNATTRIBUTED>
{
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(all(test, not(any(target_os = "breenix", target_os = "none"))))]
#[path = "../../tests/fixtures/serial_line_cases.rs"]
mod host_cases;
