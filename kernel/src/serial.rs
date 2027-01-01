#![cfg(target_arch = "x86_64")]

use core::fmt;
use spin::Mutex;
use uart_16550::SerialPort;

pub use crate::serial_writer::Writer;

use crate::log_ring::LogRing;

pub mod command;
mod rx;
pub use rx::{add_serial_byte, SerialInputStream};
use rx::SERIAL_INPUT_QUEUE;
use crossbeam_queue::ArrayQueue;

const COM1_PORT: u16 = 0x3F8;
const COM2_PORT: u16 = 0x2F8;

// Contract 1.2. A separate FIFO keeps routed serial copies moving past
// stopped tty1 bytes. Only the main queue owns hardware FIFO credit.
const ROUTED_BYTES: usize = 4096;
type Routed = super::serial_tx_queue::TxQueue<ROUTED_BYTES>;

/// COM1 (0x3F8): the console. Its lock covers the port and the output queued
/// for it (`TxQueue`).
pub static SERIAL1: Mutex<Com1> = Mutex::new(Com1 {
    port: unsafe { SerialPort::new(COM1_PORT) },
    queue: TxQueue::new(),
    routed: Routed::new(),
});

pub struct Com1 {
    port: SerialPort,
    queue: TxQueue,
    routed: Routed,
}

/// COM2 (0x2F8): the kernel log's UART under QEMU, where the gates read the
/// log and the user console (COM1) from separate files (`select_log_port`).
pub static SERIAL2: Mutex<SerialPort> = Mutex::new(unsafe { SerialPort::new(COM2_PORT) });

/// The UART the kernel log goes to, chosen once before the first log line is
/// written (`select_log_port`). COM2 until then, as under QEMU.
static LOG_PORT: core::sync::atomic::AtomicU16 = core::sync::atomic::AtomicU16::new(COM2_PORT);

static SERIAL1_FIFO: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static LOG_FIFO: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// COM1 output accepted from its writers and not yet given to the UART, kept
/// under SERIAL1 with the port.
///
/// A writer used to give the UART its own output, a port write a byte and a
/// status read a burst, each a trap to the emulated UART. Under the x86 gate's
/// virtualization one access takes about 75 us, so one 75-byte suite record
/// kept its writer in write(2) for 6 ms and more, with interrupts masked and
/// charged to the writing thread's CPU clock (#1415). Output now goes into this
/// queue under SERIAL1, and the COM1 transmit thread (`com1_transmitter`) gives
/// it to the UART one byte at a time, with interrupts masked for that byte
/// only. When the UART's FIFO is full the thread enables the
/// transmitter-empty interrupt and blocks, and that interrupt wakes it again
/// (`transmitter_interrupt`). A writer with output for an idle thread starts
/// it the same way, with one port write. A writer gives the UART its output
/// itself only when the queue is full, and before the thread exists
/// (`start_transmitter`).
// A complete ring line, its extra CR and a possible leading CR LF must fit.
// Ring bytes already include the backspace/delete wire expansion.
const TX_QUEUE_BYTES: usize = LOG_RING_BYTES + 3;

type TxQueue = super::serial_tx_queue::TxQueue<TX_QUEUE_BYTES>;

/// The COM1 transmit thread sends queued output (`start_transmitter`).
static TX_THREAD: spin::Once<crate::task::kthread::KthreadHandle> = spin::Once::new();

/// Where the transmit thread is. IDLE: blocked with nothing to send, the
/// transmitter-empty interrupt disabled. ARMED: blocked, the interrupt enabled
/// to wake it. RUNNING: woken, sending. Writers move IDLE to ARMED and the
/// interrupt ARMED to RUNNING. Only the thread leaves RUNNING, under SERIAL1.
static TX_STATE: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(TX_IDLE);
const TX_IDLE: u8 = 0;
const TX_ARMED: u8 = 1;
const TX_RUNNING: u8 = 2;
static TX_STOPPED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

const IER_RECEIVED: u8 = 0x01;
const IER_TRANSMITTER_EMPTY: u8 = 0x02;
const LSR_TRANSMITTER_EMPTY: u8 = 0x20;
const LSR_TRANSMITTER_IDLE: u8 = 0x40;

fn com1_burst() -> usize {
    if SERIAL1_FIFO.load(core::sync::atomic::Ordering::Relaxed) { 16 } else { 1 }
}

fn com1_status() -> u8 {
    // SAFETY: COM1's line status register.
    unsafe { x86_64::instructions::port::Port::<u8>::new(COM1_PORT + 5).read() }
}

fn write_com1_data(bytes: &[u8]) {
    let mut data = x86_64::instructions::port::Port::<u8>::new(COM1_PORT);
    crate::panic_serial::write(|| {
        for &byte in bytes {
            // SAFETY: COM1's data port, written with SERIAL1 held.
            unsafe { data.write(byte) };
        }
    });
    crate::serial_counts::CONSOLE.sent(bytes.len());
}

fn write_com1_ier(armed: bool) {
    let ier = IER_RECEIVED | if armed { IER_TRANSMITTER_EMPTY } else { 0 };
    // SAFETY: COM1's interrupt enable register, written with SERIAL1 held or,
    // disarming only, from its interrupt (`transmitter_interrupt`).
    unsafe { x86_64::instructions::port::Port::<u8>::new(COM1_PORT + 1).write(ier) };
}

/// Make room in the UART's FIFO if the status register shows the transmitter
/// empty. Called with SERIAL1 held.
fn refill_room(queue: &mut TxQueue) -> bool {
    if queue.room == 0 && com1_status() & LSR_TRANSMITTER_EMPTY != 0 {
        queue.room = com1_burst();
    }
    queue.room != 0
}

/// Give the UART the next FIFO's worth of `queue`, waiting for room. Called
/// with SERIAL1 held and interrupts masked.
fn write_com1_burst(queue: &mut TxQueue) {
    while !refill_room(queue) {
        core::hint::spin_loop();
    }
    let mut chunk = [0u8; 16];
    let n = queue.pop(&mut chunk[..queue.room]);
    write_com1_data(&chunk[..n]);
    queue.room -= n;
}

enum Sent {
    /// One byte went to the UART.
    Byte,
    /// The queue is empty.
    Empty,
    /// The UART's FIFO is full.
    Full,
}

/// Give the UART the next queued byte if its FIFO has room. Never waits: one
/// data write, and a status read once per FIFO. Called with SERIAL1 held and
/// interrupts masked.
fn send_byte(queue: &mut TxQueue) -> Sent {
    // Leave queued diagnostics for the panic owner's flush_com1. A peer
    // popping them after takeover would lose them at the UART gate.
    if queue.len == 0 || TX_STOPPED.load(core::sync::atomic::Ordering::Acquire)
        || (crate::panic_serial::closed() && !crate::panic_serial::owns())
    {
        return Sent::Empty;
    }
    if !refill_room(queue) {
        return Sent::Full;
    }
    let mut byte = [0u8];
    queue.pop(&mut byte);
    write_com1_data(&byte);
    queue.room -= 1;
    Sent::Byte
}

/// The transmitter drains routed units even while tty1 is stopped.
fn transmit_byte(serial: &mut Com1) -> Sent {
    if serial.routed.len == 0 {
        return send_byte(&mut serial.queue);
    }
    if crate::panic_serial::closed() && !crate::panic_serial::owns() {
        return Sent::Empty;
    }
    if !refill_room(&mut serial.queue) {
        return Sent::Full;
    }
    let mut byte = [0];
    serial.routed.pop(&mut byte);
    write_com1_data(&byte);
    serial.queue.room -= 1;
    Sent::Byte
}

/// Write `queue` out, waiting on the UART between bursts. Called with SERIAL1
/// held and interrupts masked.
fn drain_com1(queue: &mut TxQueue) {
    while queue.len != 0 {
        write_com1_burst(queue);
    }
}

fn wire_bytes(byte: &u8) -> &[u8] {
    match *byte {
        0x08 | 0x7f => &[0x08, b' ', 0x08],
        _ => core::slice::from_ref(byte),
    }
}

/// Queue one byte for COM1, translating backspace and DEL to BS SPACE BS as
/// `uart_16550::SerialPort::send` does. A full queue is written out to make
/// room, waiting on the UART. Called with SERIAL1 held and interrupts masked.
fn queue_byte(queue: &mut TxQueue, byte: u8, writer: Writer) {
    for &transmitted in wire_bytes(&byte) {
        while !queue.push(transmitted, writer == Writer::Kernel) {
            write_com1_burst(queue);
        }
    }
}

/// Hand what was just queued on: to the transmit thread once it exists, with
/// at most one port write, else to the UART now. Called with SERIAL1 held and
/// interrupts masked.
fn start_queued(queue: &mut TxQueue) {
    use core::sync::atomic::Ordering;
    if TX_THREAD.get().is_none() {
        drain_com1(queue);
    } else if queue.len != 0 && TX_STATE.load(Ordering::Acquire) == TX_IDLE {
        TX_STATE.store(TX_ARMED, Ordering::Release);
        write_com1_ier(true);
    }
}

/// COM1's interrupt, transmitter side: wake the transmit thread. One port
/// write, disabling the transmitter-empty interrupt so its request line drops
/// and receive interrupts still arrive, and only when the thread is waiting
/// for that interrupt. Takes no lock: the wake goes into the scheduler's
/// interrupt wake buffer (`wake_thread_any_context`).
pub fn transmitter_interrupt() {
    use core::sync::atomic::Ordering;
    if TX_STATE.load(Ordering::Acquire) != TX_ARMED {
        return;
    }
    write_com1_ier(false);
    if TX_STATE
        .compare_exchange(TX_ARMED, TX_RUNNING, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        if let Some(thread) = TX_THREAD.get() {
            crate::task::scheduler::wake_thread_any_context(thread.tid());
        }
    }
}

/// Block the transmit thread until the transmitter-empty interrupt hands it
/// output (TX_RUNNING). The state is checked under the scheduler lock, which
/// the interrupt wake buffer is drained under, so a wake sent after the check
/// finds the thread blocked.
fn wait_for_output() {
    use core::sync::atomic::Ordering;
    let running = || TX_STATE.load(Ordering::Acquire) == TX_RUNNING;
    while !running() {
        crate::arch_without_interrupts(|| {
            crate::task::scheduler::with_current(|sched| {
                if !running() {
                    sched.block_current();
                }
            });
        });
        crate::task::waitqueue::halt_blocked_current();
    }
}

/// The COM1 transmit thread: give the UART queued output one byte at a time,
/// each with interrupts masked for its one data write, until the queue is
/// empty or the UART's FIFO is full, then block until the transmitter-empty
/// interrupt wakes it.
fn com1_transmitter() {
    use core::sync::atomic::Ordering;
    loop {
        wait_for_output();
        let mut sending = true;
        while sending {
            sending = crate::arch_without_interrupts(|| {
                let mut serial = SERIAL1.lock();
                match transmit_byte(&mut serial) {
                    Sent::Byte => true,
                    Sent::Empty => {
                        TX_STATE.store(TX_IDLE, Ordering::Release);
                        // Resume can race the stopped check in send_byte.
                        // Recheck after publishing IDLE so its wake is not lost.
                        if serial.queue.len != 0 && !TX_STOPPED.load(Ordering::Acquire)
                            && !crate::panic_serial::closed()
                        {
                            TX_STATE.store(TX_RUNNING, Ordering::Release);
                            true
                        } else { false }
                    }
                    Sent::Full => {
                        TX_STATE.store(TX_ARMED, Ordering::Release);
                        write_com1_ier(true);
                        false
                    }
                }
            });
        }
    }
}

/// Start the COM1 transmit thread; from here writers queue their output for
/// it rather than give it to the UART themselves. Called once, when kernel
/// threads can run.
pub fn start_transmitter() {
    TX_THREAD.call_once(|| {
        crate::task::kthread::kthread_run(com1_transmitter, "kcom1tx")
            .expect("could not spawn the COM1 transmit thread")
    });
}

/// Wait until the COM1 output queued so far has left the UART, for a caller
/// that must not return before it has (TCSETSW, TCSETSF). It gives the UART
/// the queue itself, a byte at a time with interrupts masked for each, and
/// waits for room with interrupts as the caller has them.
pub fn drain_output() {
    crate::serial_writer::drain_terminal_all();
    let mut done = false;
    while !done {
        done = crate::arch_without_interrupts(|| {
            let mut serial = SERIAL1.lock();
            match transmit_byte(&mut serial) {
                Sent::Byte | Sent::Full => false,
                Sent::Empty => serial.queue.len == 0 && serial.routed.len == 0,
            }
        });
        if !done {
            core::hint::spin_loop();
        }
    }
    while com1_status() & LSR_TRANSMITTER_IDLE == 0 {
        core::hint::spin_loop();
    }
}

/// Change COM1 flow without taking a lock in the input interrupt path.
pub fn set_output_stopped(stopped: bool) {
    let was_stopped = TX_STOPPED.swap(stopped, core::sync::atomic::Ordering::AcqRel);
    if was_stopped && !stopped {
        TX_STATE.store(TX_RUNNING, core::sync::atomic::Ordering::Release);
        if let Some(thread) = TX_THREAD.get() {
            crate::task::scheduler::wake_thread_any_context(thread.tid());
        }
    }
}

/// Discard terminal output, retaining kernel records in the shared COM1 queue.
pub fn flush_output() {
    crate::serial_writer::discard_terminal();
    crate::arch_without_interrupts(|| {
        let mut serial = SERIAL1.lock();
        if let Some(last) = serial.queue.flush_terminal() {
            // The old tail may have belonged to discarded terminal output.
            crate::serial_writer::wrote(Writer::Kernel, last);
        }
        start_queued(&mut serial.queue);
    });
}

/// Write out the COM1 output still queued, from a context about to stop the
/// machine (`flush_log`), and wait for the transmitter to empty. Bounded like
/// `flush_log`: a SERIAL1 that stays held is passed over.
fn flush_com1(attempts: u32) {
    for _ in 0..attempts {
        if let Some(mut serial) = SERIAL1.try_lock() {
            drain_com1(&mut serial.queue);
            drop(serial);
            break;
        }
        core::hint::spin_loop();
    }
    for _ in 0..attempts {
        if com1_status() & LSR_TRANSMITTER_IDLE != 0 {
            break;
        }
        core::hint::spin_loop();
    }
}

/// Kernel log bytes not yet written to the log UART (COM2 under QEMU).
///
/// At 115200 baud the UART takes 87 us a byte, so the strand census's
/// 330-byte line keeps COM2 busy for 29 ms, and the x86 gate's emulation
/// stretches that to about 60 ms. Written under SERIAL2 with interrupts
/// masked, that line held its CPU for the whole time: a wake sent there,
/// the thread it had just switched away from, and any CPU logging behind it
/// (some while holding the scheduler or process-manager lock) all waited.
/// Lines are appended here instead, whole and under a lock held only for
/// the copy, and go out in bursts (`write_burst`), written by whichever
/// context finds the UART ready. Only a caller that may wait (`_log_print`)
/// waits for the UART between bursts, and only it writes a FIFO's worth at
/// once: the idle loop and callers that cannot wait write one byte per burst.
const LOG_RING_BYTES: usize = 64 * 1024;

/// Which lines the ring takes and which it drops: `log_ring`. A line a
/// boot-path stage depends on is never dropped.
static LOG_RING: Mutex<LogRing<LOG_RING_BYTES>> = Mutex::new(LogRing::new());

/// Held by the one context taking a burst from the ring and writing it to
/// the log UART, so bursts reach the UART in the order they left the ring. It is held
/// with interrupts masked and not across a UART wait, so its holder cannot
/// be switched out, or have its continuation discarded, while it holds it.
static LOG_PRINTER: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Retained producer bytes, excluding loss reports, written to the log UART (or COM1's queue) so far, counted under `LOG_PRINTER` once the
/// burst is in the UART.
static LOG_SENT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Set once an idle loop drains the log (`drain_log_while`). Until then no
/// context exists to write out what a caller that cannot wait leaves in the
/// ring, so every caller waits on the UART for its own line, as the boot
/// CPU's early, interrupts-masked initialisation does.
static LOG_IDLE_DRAIN: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The console rule (docs/metal/README.md, "The console"), decided before the
/// first log line is written: the firmware's SPCR UART (`spcr`) first;
/// otherwise COM2 under QEMU (`qemu`, fw_cfg present), keeping the gates'
/// split serial files, or COM1 without fw_cfg, the port
/// the firmware and the bootloader already print on. Returns the port and
/// where the choice came from, for the `[console]` line.
pub fn select_log_port(qemu: bool, spcr: Option<u16>) -> (u16, &'static str) {
    let (port, source) = match (qemu, spcr) {
        (_, Some(port)) => (port, "spcr"),
        (true, None) => (COM2_PORT, "fw_cfg"),
        (false, None) => (COM1_PORT, "default"),
    };
    LOG_PORT.store(port, core::sync::atomic::Ordering::Relaxed);
    (port, source)
}

/// The kernel log's UART, as the console rule chose it.
pub fn log_port() -> u16 {
    LOG_PORT.load(core::sync::atomic::Ordering::Relaxed)
}

/// The log shares COM1 with the user console. Its lines then reach the UART
/// through COM1's queue (`queue_log_line`), so the port has one writer.
fn log_on_console() -> bool {
    log_port() == COM1_PORT
}

fn log_burst() -> usize {
    if LOG_FIFO.load(core::sync::atomic::Ordering::Relaxed) { 16 } else { 1 }
}

/// The burst for a context other CPUs may be waiting on: an idle CPU, which
/// placement queues woken threads on, or a caller holding a lock or with
/// interrupts masked. Each port write is a VM exit under virtualization, and
/// on the x86 gate a FIFO's worth kept interrupts masked for 8-75 ms.
const SHORT_BURST: usize = 1;

fn log_uart_status() -> u8 {
    // SAFETY: the log UART's line status register.
    unsafe { x86_64::instructions::port::Port::<u8>::new(log_port() + 5).read() }
}

/// Write `bytes`, at most one FIFO, to the log UART's transmitter, which is
/// empty.
fn write_log_uart(bytes: &[u8]) {
    let mut data = x86_64::instructions::port::Port::<u8>::new(log_port());
    crate::panic_serial::write(|| {
        for &byte in bytes {
            // SAFETY: the selected log UART's data port.
            unsafe { data.write(byte) };
        }
    });
    crate::serial_counts::LOG.sent(bytes.len());
}

enum Burst {
    /// The ring is empty.
    Empty,
    /// One burst went to the UART.
    Wrote,
    /// Another context holds the printer role, or the UART has not taken the
    /// last burst yet.
    Busy,
}

/// Write at most `limit` bytes of the ring, and at most one FIFO's worth, to
/// the log UART if it can take them now, or with the log on the console, one
/// whole line to COM1's queue if it has room (`queue_log_line`, which writes
/// no more than one byte to the port). It does not wait: the printer role is
/// held, with interrupts masked, for one status read, the take from the ring
/// and at most `limit` port writes, or for the move of one line.
fn write_burst(limit: usize) -> Burst {
    use core::sync::atomic::Ordering;
    // The panic owner drains LOG_RING directly in flush_log.
    if crate::panic_serial::closed() {
        return Burst::Empty;
    }
    if log_on_console() {
        return queue_log_line();
    }
    crate::arch_without_interrupts(|| {
        if LOG_PRINTER
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Burst::Busy;
        }
        let burst = if log_uart_status() & 0x20 == 0 {
            if LOG_RING.lock().len() == 0 { Burst::Empty } else { Burst::Busy }
        } else {
            let mut chunk = [0u8; 16];
            let (n, sent) = {
                let mut ring = LOG_RING.lock();
                let before = ring.sent();
                let n = ring.pop(&mut chunk[..log_burst().min(limit)]);
                (n, ring.sent() - before)
            };
            write_log_uart(&chunk[..n]);
            LOG_SENT.fetch_add(sent, Ordering::Release);
            if n == 0 { Burst::Empty } else { Burst::Wrote }
        };
        LOG_PRINTER.store(false, Ordering::Release);
        burst
    })
}

/// A waiting caller retries with interrupts as it found them. When COM1's
/// queue is full it gives the UART at most one ready byte, then releases the
/// port. No logging role or ring lock crosses a UART wait, even before the
/// transmit thread exists.
fn write_burst_waiting() -> Burst {
    let burst = write_burst(log_burst());
    if log_on_console() && matches!(burst, Burst::Busy) {
        crate::arch_without_interrupts(|| {
            if let Some(mut serial) = SERIAL1.try_lock() {
                let _ = send_byte(&mut serial.queue);
            }
        });
    }
    burst
}

/// Move one whole ring line into COM1's queue without waiting on hardware.
/// Ring bytes are already wire-expanded; only LF needs its preceding CR.
/// The queue can hold any complete ring line and its lead, so a full queue
/// is drained between retries rather than under LOG_PRINTER or LOG_RING.
fn queue_log_line() -> Burst {
    use core::sync::atomic::Ordering;
    crate::arch_without_interrupts(|| {
        if LOG_PRINTER
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Burst::Busy;
        }
        let burst = match SERIAL1.try_lock() {
            None => Burst::Busy,
            Some(mut serial) => {
                let queue = &mut serial.queue;
                let Some(mut ring) = LOG_RING.try_lock() else {
                    LOG_PRINTER.store(false, Ordering::Release);
                    return Burst::Busy;
                };
                let line = ring.line_len();
                if line == 0 {
                    drop(ring);
                    if queue.len != 0 {
                        let _ = send_byte(queue);
                        Burst::Busy
                    } else { Burst::Empty }
                } else if TX_QUEUE_BYTES - queue.len < line + 3 {
                    // Poll once, without waiting, so the early boot and idle
                    // drainer also make progress without a transmit thread.
                    drop(ring);
                    let _ = send_byte(queue);
                    Burst::Busy
                } else {
                    let before = ring.sent();
                    let mut chunk = [0u8; 64];
                    let (mut left, mut first, mut last) = (line, true, b'\n');
                    while left != 0 {
                        let take = left.min(chunk.len());
                        let n = ring.pop(&mut chunk[..take]);
                        if first {
                            for &byte in crate::serial_writer::lead(Writer::Kernel, &chunk[..n]) {
                                assert!(queue.push(byte, true));
                            }
                            first = false;
                        }
                        for &byte in &chunk[..n] {
                            if byte == b'\n' {
                                assert!(queue.push(b'\r', true));
                            }
                            assert!(queue.push(byte, true));
                        }
                        last = chunk[n - 1];
                        left -= n;
                    }
                    crate::serial_writer::wrote(Writer::Kernel, last);
                    LOG_SENT.fetch_add(ring.sent() - before, Ordering::Release);
                    drop(ring);
                    // start_queued drains synchronously before TX_THREAD;
                    // arm only once it exists, otherwise send one ready byte.
                    if TX_THREAD.get().is_some() {
                        start_queued(queue);
                    } else {
                        let _ = send_byte(queue);
                    }
                    Burst::Wrote
                }
            }
        };
        LOG_PRINTER.store(false, Ordering::Release);
        burst
    })
}

/// A TTY record (including a suite's final marker) follows the kernel
/// records and loss reports already submitted. Take a finite boundary before
/// waiting, so new producers do not extend this caller's UART wait.
pub(crate) fn sync_log_to_console() {
    if !log_on_console() { return; }
    let target = loop {
        if let Some(target) = crate::arch_without_interrupts(|| {
            let mut ring = LOG_RING.lock();
            ring.sync_target().map(|_| ring.accepted())
        }) {
            break target;
        }
        if let Burst::Busy = write_burst_waiting() {
            wait_for_console_room();
        }
    };
    drain_until(target, wait_for_console_room);
}

/// How long a console writer sleeps while COM1's queue has no room for the
/// next log line: about a dozen bytes at 115200 baud.
const CONSOLE_SYNC_NAP_NS: u64 = 1_000_000;

/// Wait for COM1's queue to take more of the log ahead of a terminal record.
/// The backlog can be the whole ring, 64 KiB or about 5.7 s at 115200 baud,
/// and x86 syscalls run with interrupts masked. Spinning could therefore
/// delay device completions beyond AHCI's 5 s deadlines and cause EIO.
/// This is an inference: the failing capture shows EIO and dropped log
/// records, but no measured stall duration or AHCI timeout dump. The passing
/// boot after this change supports the fix; the causal chain remains unconfirmed.
/// A thread in a syscall sleeps instead, while the transmit thread drains the
/// queue; any other caller spins as before.
fn wait_for_console_room() {
    use crate::task::waitqueue::{PrepareOutcome, WaitQueue};
    static WAITERS: WaitQueue = WaitQueue::new();

    if !console_sync_can_sleep() {
        core::hint::spin_loop();
        return;
    }
    let deadline = crate::signal::monotonic_nanos().saturating_add(CONSOLE_SYNC_NAP_NS);
    match WAITERS.begin_wait_if(
        crate::task::thread::ThreadState::BlockedOnIO,
        Some(deadline),
        || true,
    ) {
        PrepareOutcome::Queued => {
            crate::task::waitqueue::schedule_current_wait();
            WAITERS.leave();
        }
        PrepareOutcome::Mismatch | PrepareOutcome::PublishFailed => {
            WAITERS.leave();
            core::hint::spin_loop();
        }
        PrepareOutcome::OutOfMemory => core::hint::spin_loop(),
    }
}

/// Whether the console writer may sleep: a thread other than idle, in a
/// syscall with only the syscall's own preemption brake held, outside
/// interrupt context, once the transmit thread drains COM1's queue.
fn console_sync_can_sleep() -> bool {
    if TX_THREAD.get().is_none() || !crate::per_cpu::is_initialized() {
        return false;
    }
    // The park contract decides (`task::park`): a non-idle thread outside
    // interrupt context that holds exactly its braked baseline.
    crate::task::park::sleepable_braked()
}

/// Write the ring out until `target` retained producer bytes have gone to the log UART (with
/// the log on the console, into COM1's queue) in total, calling `wait`
/// between bursts while the UART or the queue is busy.
fn drain_until(target: u64, wait: fn()) {
    use core::sync::atomic::Ordering;
    while LOG_SENT.load(Ordering::Acquire) < target {
        match write_burst_waiting() {
            Burst::Empty => break,
            Burst::Wrote => {}
            Burst::Busy => wait(),
        }
    }
    // Before the transmit thread exists, early log lines still reach the
    // wire before returning. The wait owns neither logging lock and masks
    // interrupts for each ready byte only, as drain_output documents.
    if log_on_console() && TX_THREAD.get().is_none() {
        drain_output();
    }
}

/// Write the log ring out while `go_on` holds, from a CPU's idle loop: what a
/// caller that could not wait on the UART left in the ring goes out here.
/// Each burst is one byte with interrupts masked, so a woken thread queued
/// here waits for at most one port write before `go_on` sees its reschedule,
/// and the idle thread can be switched out between bursts as anywhere else
/// in the loop.
pub fn drain_log_while(go_on: impl Fn() -> bool) {
    LOG_IDLE_DRAIN.store(true, core::sync::atomic::Ordering::Release);
    write_notices();
    while go_on() {
        match write_burst(SHORT_BURST) {
            Burst::Empty => return,
            Burst::Wrote => {}
            Burst::Busy => core::hint::spin_loop(),
        }
    }
}

/// Write out whatever COM1's queue and the kernel log still hold, from a
/// context about to stop the machine: a panic, or a debug-exit write that ends
/// QEMU, after which a line still queued is lost. COM1 goes first
/// (`flush_com1`). For the log it takes the printer role first, so a burst
/// another CPU has taken from the ring reaches the UART before what follows
/// it, and waits for the transmitter to empty before it returns. Bounded: a
/// role or lock that stays held, as one this CPU was stopped holding would, is
/// passed over.
pub fn flush_log() {
    use core::sync::atomic::Ordering;
    const ATTEMPTS: u32 = 1 << 20;
    crate::serial_writer::drain_terminal_emergency();
    crate::arch_without_interrupts(|| {
        flush_com1(ATTEMPTS);
        if log_on_console() {
            // The shared-console path preserves writer leads and CR LF just
            // like normal delivery, then flushes the final queued line.
            for _ in 0..ATTEMPTS {
                match queue_log_line() {
                    Burst::Empty => break,
                    Burst::Wrote => flush_com1(ATTEMPTS),
                    Burst::Busy => core::hint::spin_loop(),
                }
            }
            flush_com1(ATTEMPTS);
            return;
        }
        let mut printer = false;
        for _ in 0..ATTEMPTS {
            if LOG_PRINTER
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                printer = true;
                break;
            }
            core::hint::spin_loop();
        }
        for _ in 0..ATTEMPTS {
            if let Some(mut ring) = LOG_RING.try_lock() {
                let mut chunk = [0u8; 16];
                loop {
                    let before = ring.sent();
                    let n = ring.pop(&mut chunk[..log_burst()]);
                    if n == 0 {
                        break;
                    }
                    while log_uart_status() & 0x20 == 0 {
                        core::hint::spin_loop();
                    }
                    write_log_uart(&chunk[..n]);
                    LOG_SENT.fetch_add(ring.sent() - before, Ordering::Release);
                }
                break;
            }
            core::hint::spin_loop();
        }
        // The transmitter empty bit: the last burst has left the UART.
        for _ in 0..ATTEMPTS {
            if log_uart_status() & 0x40 != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        if printer {
            LOG_PRINTER.store(false, Ordering::Release);
        }
    });
}

/// The PC's serial lines that the kernel uses, for /proc/tty/driver/serial. A line that takes
/// bursts has the 16550A's queues; what answers without them is not known.
pub fn lines(use_them: impl FnOnce(&[crate::serial_counts::Line]) -> core::fmt::Result) -> core::fmt::Result {
    use crate::serial_counts::{Line, Registers, CONSOLE, LOG};
    use core::sync::atomic::Ordering::Relaxed;
    let line = |port: u16, fifo: bool, irq, counts| Line {
        number: match port { 0x2f8 => 1, 0x3e8 => 2, 0x2e8 => 3, _ => 0 },
        chip: if fifo { "16550A" } else { "unknown" },
        registers: Registers::Port(port),
        irq,
        counts,
    };
    let lines = [
        line(COM1_PORT, SERIAL1_FIFO.load(Relaxed), 4, &CONSOLE),
        line(log_port(), LOG_FIFO.load(Relaxed), 0, &LOG),
    ];
    use_them(if log_port() == COM1_PORT { &lines[..1] } else { &lines })
}

pub fn init() {
    // Initialize the serial port for output only (no interrupts yet)
    init_port(&mut SERIAL1.lock().port, COM1_PORT);
    let fifo = unsafe {
        use x86_64::instructions::port::Port;
        Port::<u8>::new(COM1_PORT + 2).read() & 0xc0 == 0xc0
    };
    SERIAL1_FIFO.store(fifo, core::sync::atomic::Ordering::Relaxed);

    // The kernel log's own UART, unless it shares COM1 (`select_log_port`).
    let port = log_port();
    if port != COM1_PORT {
        if port == COM2_PORT {
            init_port(&mut SERIAL2.lock(), COM2_PORT);
        } else {
            // SAFETY: the 16550 the firmware's SPCR names, written only by
            // the log printer once initialised.
            init_port(&mut unsafe { SerialPort::new(port) }, port);
        }
    }
    let fifo = unsafe {
        use x86_64::instructions::port::Port;
        Port::<u8>::new(port + 2).read() & 0xc0 == 0xc0
    };
    LOG_FIFO.store(fifo, core::sync::atomic::Ordering::Relaxed);

    // Don't enable interrupts here - wait until after IDT is set up
}

/// Use the PC console's 115200 baud rather than the library's 38400 default,
/// which takes over 20 ms to send an ordinary 80-byte line.
fn init_port(serial: &mut SerialPort, base: u16) {
    serial.init();
    unsafe {
        use x86_64::instructions::port::Port;
        Port::<u8>::new(base + 3).write(0x80); // DLAB
        Port::<u8>::new(base).write(1);       // 115200 / 1
        Port::<u8>::new(base + 1).write(0);
        Port::<u8>::new(base + 3).write(0x03); // 8N1, DLAB clear
    }
}

/// Enable serial input interrupts - call this after IDT and PIC are initialized
pub fn enable_serial_input() {
    // Initialize the input queue
    SERIAL_INPUT_QUEUE
        .try_init_once(|| ArrayQueue::new(256))
        .expect("boot: serial input queue already initialized");

    // Enable receive interrupts (when data is available).
    crate::arch_without_interrupts(|| {
        let serial = SERIAL1.lock();
        write_com1_ier(false);
        drop(serial);
    });

    log::info!("Serial input interrupts enabled");
}

pub fn write_byte(writer: Writer, byte: u8) {
    write_bytes_atomic(writer, core::slice::from_ref(&byte));
}

/// The redirected console's serial leg (contract 1.2) is independent of
/// tty1 flow control. Preserve the stopped queue and use the same port
/// exclusion and FIFO accounting as the transmitter.
pub(crate) fn write_redirected(bytes: &[u8]) {
    use core::sync::atomic::Ordering;
    // Process context, after start_transmitter. Reserve a whole serial_units
    // fragment (at most 128 input bytes plus the line prefix) under SERIAL1.
    // On a full software FIFO use the syscall sleep path outside SERIAL1.
    fn enqueue<const N: usize>(
        queue: &mut crate::serial_tx_queue::TxQueue<N>, lead: &[u8], bytes: &[u8],
    ) -> bool {
        let needed = lead.len() + bytes.iter().map(|b| wire_bytes(b).len()).sum::<usize>();
        if N - queue.len < needed { return false; }
        for &byte in lead.iter().chain(bytes).flat_map(wire_bytes) {
            let pushed = queue.push(byte, false);
            debug_assert!(pushed);
        }
        true
    }
    loop {
        let accepted = crate::arch_without_interrupts(|| {
            let mut serial = SERIAL1.lock();
            let lead = crate::serial_writer::lead(Writer::Tty, bytes);
            let accepted = if TX_STOPPED.load(Ordering::Acquire) || serial.routed.len != 0 {
                enqueue(&mut serial.routed, lead, bytes)
            } else {
                enqueue(&mut serial.queue, lead, bytes)
            };
            if !accepted { return false; }
            crate::log_buffer::capture_serial_output(Writer::Tty, lead.iter().chain(bytes));
            if let Some(&last) = bytes.last() { crate::serial_writer::wrote(Writer::Tty, last); }
            if TX_STATE.load(Ordering::Acquire) == TX_IDLE {
                TX_STATE.store(TX_ARMED, Ordering::Release);
                write_com1_ier(true);
            }
            true
        });
        if accepted { return; }
        wait_for_console_room();
    }
}

/// Queue one caller-defined output unit from `writer` for COM1 while holding
/// the serial lock once, starting a fresh line first if another writer's line
/// is open (`serial_writer`).
pub fn write_bytes_atomic(writer: Writer, bytes: &[u8]) {
    // CRITICAL: Check if interrupts are currently enabled
    // We must NOT re-enable interrupts if they were disabled by syscall entry
    let irq_enabled = crate::arch_interrupts_enabled();

    // Disable interrupts while holding the lock
    unsafe {
        crate::arch_disable_interrupts();
    }

    let mut serial = SERIAL1.lock();
    let queue = &mut serial.queue;
    let lead = crate::serial_writer::lead(writer, bytes);
    for &byte in lead.iter().chain(bytes) {
        queue_byte(queue, byte, writer);
    }
    // Terminal text belongs to its reader, not the persistent kernel log.
    if writer == Writer::Kernel {
        crate::output_accounting::count(bytes.len(), true);
        crate::log_buffer::kernel_record(crate::log_buffer::printk()[1], bytes, false);
    }
    crate::log_buffer::capture_serial_output(writer, lead.iter().chain(bytes));
    if let Some(&last) = bytes.last() {
        crate::serial_writer::wrote(writer, last);
    }
    start_queued(queue);
    drop(serial);

    // Only re-enable if they were enabled before
    // This prevents race condition in syscall handler where interrupts must stay disabled
    if irq_enabled {
        unsafe {
            crate::arch_enable_interrupts();
        }
    }
}

/// One unit from `writer` queued for COM1, whose SERIAL1 its caller holds: it
/// starts a fresh line first if another writer's line is open
/// (`serial_writer`). The caller hands the queue on (`start_queued`).
struct Unit<'a> {
    queue: &'a mut TxQueue,
    writer: Writer,
}

impl fmt::Write for Unit<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let Some(&last) = s.as_bytes().last() else {
            return Ok(());
        };
        if self.writer == Writer::Kernel {
            crate::output_accounting::count(s.len(), true);
        }
        for &byte in crate::serial_writer::lead(self.writer, s.as_bytes()).iter().chain(s.as_bytes()) {
            queue_byte(self.queue, byte, self.writer);
        }
        crate::serial_writer::wrote(self.writer, last);
        Ok(())
    }
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments) {
    use core::fmt::Write;

    // CRITICAL FIX: Check if interrupts are currently enabled BEFORE disabling
    // We must NOT re-enable interrupts if they were disabled by syscall entry
    // This fixes the RDI corruption bug where timer interrupts fire during syscalls
    let irq_enabled = crate::arch_interrupts_enabled();

    // Disable interrupts while holding the lock
    unsafe {
        crate::arch_disable_interrupts();
    }

    let mut serial = SERIAL1.lock();
    Unit {
        queue: &mut serial.queue,
        writer: Writer::Kernel,
    }
    .write_fmt(args)
    .expect("Printing to serial failed");
    start_queued(&mut serial.queue);
    drop(serial);

    // Only re-enable if they were enabled before
    // This prevents race condition in syscall handler where interrupts must stay disabled
    if irq_enabled {
        unsafe {
            crate::arch_enable_interrupts();
        }
    }
}

/// Try to print without blocking - returns Err if lock is held
pub fn try_print(args: fmt::Arguments) -> Result<(), ()> {
    use core::fmt::Write;

    // CRITICAL: Check if interrupts are currently enabled
    // We must NOT re-enable interrupts if they were disabled by syscall entry
    let irq_enabled = crate::arch_interrupts_enabled();

    // Disable interrupts while holding the lock
    unsafe {
        crate::arch_disable_interrupts();
    }

    let result = match SERIAL1.try_lock() {
        Some(mut serial) => {
            let written = Unit {
                queue: &mut serial.queue,
                writer: Writer::Kernel,
            }
            .write_fmt(args)
            .map_err(|_| ());
            start_queued(&mut serial.queue);
            drop(serial);
            written
        }
        None => Err(()), // Lock is held
    };

    // Only re-enable if they were enabled before
    // This prevents race condition in syscall handler where interrupts must stay disabled
    if irq_enabled {
        unsafe {
            crate::arch_enable_interrupts();
        }
    }

    result
}

/// Write `s` to COM1 as one unit, from a path that must not wait indefinitely
/// on a lock (an interrupt return, the syscall entry). It spins, with
/// interrupts masked, for up to 2^20 `try_lock` attempts on SERIAL1, so the
/// line is not interleaved byte by byte with another CPU's output.
///
/// If SERIAL1 stays busy, `s` goes to the kernel log instead, whole, as a
/// lock-free notice (`log_notice::write_or_post`) written out from thread
/// context. Written to the port without SERIAL1, its bytes would land inside
/// the holder's unit, which may be a line a boot-path stage depends on. Half
/// the notices are kept for boot-path stage lines (`stage_lines`).
pub fn write_str_bounded(s: &str) {
    write_str_within(s, 1 << 20, true);
}

/// [`write_str_bounded`] for a line composed with run-queue or scheduler
/// locks held: SERIAL1 is tried 2^10 times only, so a holder whose CPU has
/// stopped holds up no other CPU's dispatch behind this one, and the line is
/// queued only when the transmit queue has room for all of it and the
/// transmit thread sends it, so nothing here waits on the UART. Otherwise it
/// goes to the kernel log as a notice.
pub fn write_str_briefly(s: &str) {
    write_str_within(s, 1 << 10, false);
}

/// Whether `s`, written by `writer`, fits in what `queue` has free, as
/// `Unit::write_str` queues it: the line break it may lead with, and three
/// bytes for each backspace or DEL (`queue_byte`).
fn unit_fits(queue: &TxQueue, writer: Writer, s: &str) -> bool {
    let lead = crate::serial_writer::lead(writer, s.as_bytes()).len();
    let wire: usize = s.as_bytes().iter().map(|&byte| if byte == 0x08 || byte == 0x7f { 3 } else { 1 }).sum();
    lead + wire <= TX_QUEUE_BYTES - queue.len
}

fn write_str_within(s: &str, attempts: u32, wait_for_uart: bool) {
    use crate::log_notice::Node;
    use core::fmt::Write;
    static FALLBACK: [Node; 4] = [const { Node::new() }; 4];

    let stage = crate::stage_lines::contains(crate::STAGE_MARKERS, s.as_bytes());
    let line = s.strip_suffix('\n').unwrap_or(s);
    let line = line.strip_suffix('\r').unwrap_or(line);
    crate::arch_without_interrupts(|| {
        crate::log_notice::write_or_post(&FALLBACK, line, stage, attempts, || {
            let Some(mut serial) = SERIAL1.try_lock() else {
                return false;
            };
            if !wait_for_uart && (TX_THREAD.get().is_none() || !unit_fits(&serial.queue, Writer::Kernel, s)) {
                return false;
            }
            let _ = Unit {
                queue: &mut serial.queue,
                writer: Writer::Kernel,
            }
            .write_str(s);
            start_queued(&mut serial.queue);
            drop(serial);
            true
        })
    });
}

/// Bytes a [`Line`] assembles before it writes them as one piece.
const LINE_BYTES: usize = 256;

/// A kernel record assembled on the stack and written whole
/// ([`write_str_briefly`]): a newline completes it, and dropping it writes any
/// unterminated remainder. For records composed with run-queue or scheduler
/// locks held and interrupts masked. Written to the port a byte at a time
/// instead, without SERIAL1, a record lands inside whatever unit the transmit
/// thread is sending, a suite record among them. The aarch64 counterpart is
/// `serial_line::Line`.
pub struct Line {
    bytes: [u8; LINE_BYTES],
    len: usize,
}

impl Line {
    pub const fn new() -> Self {
        Self { bytes: [0; LINE_BYTES], len: 0 }
    }

    pub fn char(&mut self, byte: u8) {
        if self.len == LINE_BYTES {
            self.flush();
        }
        self.bytes[self.len] = byte;
        self.len += 1;
        if byte == b'\n' {
            self.flush();
        }
    }

    pub fn text(&mut self, text: &str) {
        for &byte in text.as_bytes() {
            self.char(byte);
        }
    }

    pub fn newline(&mut self) {
        self.text("\r\n");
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
        for &digit in &digits[start..] {
            self.char(digit);
        }
    }

    fn flush(&mut self) {
        let bytes = &self.bytes[..self.len];
        // A piece cut inside a multi-byte character writes its whole ones.
        let text = match core::str::from_utf8(bytes) {
            Ok(text) => text,
            Err(error) => core::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or(""),
        };
        if !text.is_empty() {
            write_str_briefly(text);
        }
        self.len = 0;
    }
}

impl Drop for Line {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Pending terminal fragments on a fatal path: direct, bounded port polling,
/// independent of the COM1 queue and any lock held by the stopped thread.
pub(crate) fn write_terminal_emergency(bytes: &[u8]) {
    use x86_64::instructions::port::Port;
    for &byte in bytes {
        for _ in 0..(1 << 20) {
            if com1_status() & LSR_TRANSMITTER_EMPTY != 0 { break; }
            core::hint::spin_loop();
        }
        crate::panic_serial::write(|| unsafe { Port::<u8>::new(COM1_PORT).write(byte) });
    }
}

/// The panic banner uses the same paced, lock-free port as the capture.
pub fn panic_print(args: fmt::Arguments) {
    struct Banner;
    impl fmt::Write for Banner {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            crate::tracing::output::raw_serial_str(s);
            Ok(())
        }
    }
    let _ = fmt::write(&mut Banner, args);
}

/// Emergency print for panics - uses direct port I/O without locking
/// WARNING: May corrupt output if racing with normal serial output
#[allow(dead_code)]
pub fn emergency_print(args: fmt::Arguments) -> Result<(), ()> {
    use core::fmt::Write;
    crate::serial_writer::drain_terminal_emergency();

    // Use a simple global flag to reduce corruption
    static EMERGENCY_IN_USE: core::sync::atomic::AtomicBool =
        core::sync::atomic::AtomicBool::new(false);

    // Try to claim exclusive emergency access
    if EMERGENCY_IN_USE.swap(true, core::sync::atomic::Ordering::Acquire) {
        return Err(()); // Someone else is using emergency path
    }

    // Write directly to serial port without locking
    // This is unsafe but necessary for panic handling
    struct EmergencySerial;

    impl fmt::Write for EmergencySerial {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            crate::output_accounting::count(s.len(), false);
            for byte in s.bytes() {
                crate::panic_serial::write(|| unsafe {
                    // Direct port I/O to COM1
                    x86_64::instructions::port::Port::<u8>::new(0x3F8).write(byte);
                });
            }
            Ok(())
        }
    }

    crate::arch_without_interrupts(|| {
        let mut emergency = EmergencySerial;
        let result = emergency.write_fmt(args).map_err(|_| ());

        // Release emergency access
        EMERGENCY_IN_USE.store(false, core::sync::atomic::Ordering::Release);

        result
    })
}

/// Flush serial output
#[allow(dead_code)]
pub fn flush_serial() {
    // For UART, there's not much to flush - it's synchronous
    // But we can ensure the transmit holding register is empty
    unsafe {
        use x86_64::instructions::port::Port;
        let mut status_port = Port::<u8>::new(0x3F8 + 5);
        while (status_port.read() & 0x20) == 0 {
            core::hint::spin_loop();
        }
    }
}

#[macro_export]
macro_rules! serial_print {
    ($($arg:tt)*) => ($crate::serial::_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! serial_println {
    () => ($crate::serial_print!("\n"));
    ($($arg:tt)*) => ($crate::serial_print!("{}\n", format_args!($($arg)*)));
}

/// Print a kernel diagnostic line (a census or trace written for gates and debugging) to
/// serial and the kernel log (`/proc/kmsg`), not to a screen console. On x86-64 serial
/// records do not reach the screen console (only `log` records do).
#[macro_export]
macro_rules! diag_println {
    ($($arg:tt)*) => ($crate::serial::_diag_print(format_args!("{}\n", format_args!($($arg)*))));
}

/// `diag_println!`: the line on serial, and in the kernel log as ARM64 keeps it, which
/// `serial_println!` lines are not on x86-64.
///
/// The capture masks interrupts: a syscall reaches this with them enabled,
/// and an interrupt that logs on this CPU while it holds the capture lock
/// would spin on it forever.
#[doc(hidden)]
pub fn _diag_print(args: fmt::Arguments) {
    _print(args);
    crate::log_buffer::formatted_record(crate::log_buffer::severity(log::Level::Debug), args, true);
    // A debug record: `/proc/kmsg` alone keeps it unless the kernel log level
    // asks for debug records, as on ARM64 (DEV-587).
    if log::max_level() >= log::LevelFilter::Debug {
        crate::arch_without_interrupts(|| crate::log_buffer::capture_fmt(args));
    } else {
        crate::arch_without_interrupts(|| crate::log_buffer::capture_debug_fmt(args));
    }
}

/// Print to the kernel log: COM2 under QEMU, separate from user I/O on COM1;
/// on other firmware the console rule's UART (`select_log_port`).
///
/// The line goes into the log ring whole. A caller that may wait on the UART,
/// one that can be preempted, then writes the ring out up to the end of its
/// own line. A caller that cannot, holding a lock or with interrupts masked,
/// writes at most one byte and leaves the rest to the next caller that may
/// wait or to an idle CPU
/// (`drain_log_while`). Until an idle loop drains the log every caller waits.
#[doc(hidden)]
pub fn _log_print(args: fmt::Arguments) {
    SerialLogger::_log_print(crate::log_buffer::printk()[1], false, args);
}

impl SerialLogger {
    /// `debug_record` marks a Debug or Trace record (`log_buffer::kernel_record`).
    pub(crate) fn _log_print(level: impl Into<Option<u8>>, debug_record: bool, args: fmt::Arguments) {
        use core::sync::atomic::Ordering;

        if crate::panic_serial::closed() {
            return;
        }
        write_notices_from_thread();

        let may_wait = !LOG_IDLE_DRAIN.load(Ordering::Acquire)
            || (crate::per_cpu::is_initialized()
                && crate::arch_interrupts_enabled()
                && crate::per_cpu::context_count() == 0);
        if may_wait {
            // Make room first, so a backlog does not drop this line.
            let backlog = crate::arch_without_interrupts(|| {
                let ring = LOG_RING.lock();
                (ring.len() > LOG_RING_BYTES / 2).then_some(ring.accepted())
            });
            if let Some(target) = backlog {
                drain_until(target, core::hint::spin_loop);
            }
        }
        let end = match level.into() {
            Some(level) => enqueue_at(level, debug_record, args),
            // /dev/kmsg already published and accounted for this record.
            None => enqueue_log_unaccounted(args),
        };
        if may_wait {
            drain_until(end, core::hint::spin_loop);
        } else {
            let _ = write_burst(SHORT_BURST);
        }
    }
}

/// Append a log line without waiting for the UART: an ordinary line that
/// does not fit is dropped whole, and the caller arranges delivery via the
/// drainers. Interrupts are masked while formatting into the fixed ring.
///
/// A line a boot-path stage depends on is never dropped (`log_ring`): when
/// even the ring's reserve cannot take it, this writes the ring out until it
/// can, waiting on the UART with interrupts as the caller has them. The
/// reserve makes that a last resort.
pub(crate) fn enqueue_log(args: fmt::Arguments) -> u64 {
    enqueue_at(crate::log_buffer::printk()[1], false, args)
}

fn enqueue_at(level: u8, debug_record: bool, args: fmt::Arguments) -> u64 {
    let count = crate::log_buffer::formatted_record(level, args, debug_record);
    crate::output_accounting::count(count, true);
    enqueue_log_unaccounted(args)
}

// Posted notices were counted at their producer, not at the drain.
fn enqueue_log_unaccounted(args: fmt::Arguments) -> u64 {
    loop {
        let appended = crate::arch_without_interrupts(|| {
            let mut ring = LOG_RING.lock();
            let appended = ring.append(args, crate::STAGE_MARKERS);
            // A record the ring has no room to send to the UART still goes
            // into `/proc/kmsg`.
            if appended.is_ok() {
                crate::log_buffer::capture_fmt(args);
            }
            appended.map(|_| ring.accepted())
        });
        match appended {
            Ok(end) => return end,
            Err(needed) => make_room(needed),
        }
    }
}

/// Append the lines posted on paths that may not log (`log_notice`) to the
/// kernel log, oldest first, with interrupts masked until every one taken is in.
pub fn write_notices() {
    crate::serial_writer::drain_terminal();
    if !crate::log_notice::pending() {
        return;
    }
    crate::arch_without_interrupts(|| {
        crate::log_notice::take(|line| {
            let text = core::str::from_utf8(line).unwrap_or("[log: notice is not UTF-8]\n");
            crate::log_buffer::kernel_record(crate::log_buffer::severity(log::Level::Warn), line, false);
            enqueue_log_unaccounted(format_args!("{}", text));
        })
    });
}

/// [`write_notices`], from thread context only: never from an interrupt or
/// softirq, nor with interrupts masked.
fn write_notices_from_thread() {
    if crate::log_notice::pending()
        && crate::per_cpu::is_initialized()
        && crate::arch_interrupts_enabled()
        && !crate::per_cpu::in_irq_context()
    {
        write_notices();
    }
}

/// Write the ring out until it has `needed` free bytes.
fn make_room(needed: usize) {
    while crate::arch_without_interrupts(|| LOG_RING.lock().available() < needed) {
        match write_burst_waiting() {
            Burst::Empty | Burst::Wrote => {}
            Burst::Busy => core::hint::spin_loop(),
        }
    }
}

/// Try one FIFO burst without polling UART readiness, then report whether
/// bytes remain. Thread-context housekeeping sleeps between calls.
pub(crate) fn drain_log_once() -> bool {
    let _ = write_burst(log_burst());
    crate::arch_without_interrupts(|| LOG_RING.lock().len() != 0)
}

/// Macros for writing to the kernel log (`_log_print`).
/// Use these for kernel debug/info output that should not appear on user console.
#[macro_export]
macro_rules! log_serial_print {
    ($($arg:tt)*) => ($crate::serial::_log_print(format_args!($($arg)*)));
}

#[macro_export]
macro_rules! log_serial_println {
    () => ($crate::log_serial_print!("\n"));
    ($($arg:tt)*) => ($crate::log_serial_print!("{}\n", format_args!($($arg)*)));
}

#[allow(dead_code)]
pub struct SerialLogger;

impl SerialLogger {
    #[allow(dead_code)]
    pub const fn new() -> Self {
        SerialLogger
    }
}

impl Default for SerialLogger {
    fn default() -> Self {
        Self::new()
    }
}

impl log::Log for SerialLogger {
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        if self.enabled(record.metadata()) {
            // The kernel log, apart from user I/O under QEMU (`select_log_port`).
            log_serial_println!(
                "[{}] {}: {}",
                record.level(),
                record.target(),
                record.args()
            );
        }
    }

    fn flush(&self) {}
}
