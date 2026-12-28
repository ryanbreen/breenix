"""Run the real unprocessed TTY producer against an interleaved serial sink."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


def function(source, signature):
    start = source.index(signature)
    at = source.index('{', start)
    depth, end = 1, at + 1
    while depth:
        depth += (source[end] == '{') - (source[end] == '}')
        end += 1
    return source[start:end]


class SerialRecords(unittest.TestCase):
    def test_fragmented_records_keep_their_bytes_and_bound_unterminated_output(self):
        tty = (ROOT / 'kernel/src/tty/driver.rs').read_text()
        harness = r'''
#![allow(dead_code)] // Kernel entry points and hardware mocks not called by this scenario.
extern crate alloc;
extern crate self as spin;
pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
    pub fn try_lock(&self) -> Option<std::sync::MutexGuard<'_, T>> { self.0.try_lock().ok() }
}
static IN_IRQ: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CLOCK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
mod time {
    pub fn get_monotonic_time() -> u64 { super::CLOCK.load(std::sync::atomic::Ordering::Relaxed) }
}
mod per_cpu {
    pub fn preemption_hold() {}
    pub fn preemption_release() {}
    pub fn is_initialized() -> bool { true }
    pub fn in_irq_context() -> bool { super::IN_IRQ.load(std::sync::atomic::Ordering::Relaxed) }
    pub fn current_thread_id_lock_free() -> Option<u64> { Some(super::TID.load(std::sync::atomic::Ordering::Relaxed)) }
}
mod task { pub mod scheduler {
    pub fn current_thread_id() -> Option<u64> { Some(crate::TID.load(std::sync::atomic::Ordering::Relaxed)) }
} }
fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R { f() }
#[path = "WRITER"] mod serial_writer;
static TID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static WIRE: Mutex<Vec<u8>> = Mutex::new(Vec::new());
mod serial {
    pub use super::serial_writer::Writer;
    pub fn sync_log_to_console() {}
    pub fn write_terminal_emergency(bytes: &[u8]) { write_bytes_atomic(Writer::Tty, bytes); }
    pub fn write_bytes_atomic(writer: Writer, bytes: &[u8]) {
        assert!(bytes.len() <= 4096, "unbounded UART handoff: {}", bytes.len());
        let mut wire = super::WIRE.lock();
        wire.extend_from_slice(super::serial_writer::lead(writer, bytes));
        wire.extend_from_slice(bytes);
        if let Some(&last) = bytes.last() { super::serial_writer::wrote(writer, last); }
    }
}
/// Bytes another CPU admits to the discipline while this one drains echo.
static ADMITTED_DURING_DRAIN: Mutex<Vec<u8>> = Mutex::new(Vec::new());
mod console {
    pub fn write_tty(bytes: &[u8], mut emit: impl FnMut(&[u8])) {
        emit(bytes);
        let admitted = core::mem::take(&mut *super::ADMITTED_DURING_DRAIN.lock());
        for byte in admitted { super::Tty.to_echo_sinks(&[byte]); }
        let stopped = core::mem::take(&mut *super::STOP_AND_ADMIT_DURING_DRAIN.lock());
        if !stopped.is_empty() {
            super::STOPPED.store(true, std::sync::atomic::Ordering::Release);
            for byte in stopped { super::Tty.echo_char(byte, &super::Termios); }
        }
    }
    pub fn write_vt(_: usize, _: &[u8]) { unreachable!(); }
}
/// Bytes another CPU admits after stopping output (TCOOFF) while this one
/// drains echo.
static STOP_AND_ADMIT_DURING_DRAIN: Mutex<Vec<u8>> = Mutex::new(Vec::new());
static STOPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
struct Termios;
impl Termios {
    fn is_opost(&self) -> bool { true }
    fn is_onlcr(&self) -> bool { true }
}
struct Tty;
impl Tty {
    fn is_console(&self) -> bool { true }
    fn vt(&self) -> usize { 0 }
    fn transmission_stopped(&self) -> bool { STOPPED.load(std::sync::atomic::Ordering::Acquire) }
    COOKED
    ECHO_CHAR
    ECHO
    EMIT_ECHO
    DRAIN_ECHO
}
/// What interrupts and contention leave in the echo ring needs the worker woken.
static WOKEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn wake_terminal_worker() { WOKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
fn woken() -> bool { WOKEN.swap(0, std::sync::atomic::Ordering::Relaxed) != 0 }
#[path = "ECHO_RING_SOURCE"] mod echo_ring;
static PENDING_ECHO: echo_ring::EchoRing = echo_ring::EchoRing::new();
fn drained(ring: &echo_ring::EchoRing) -> Vec<u8> {
    let mut out = Vec::new();
    ring.drain(|| true, |bytes| out.extend_from_slice(bytes));
    out
}
/// The ring keeps order across its wrap, keeps at most its capacity, and a
/// flush discards only what was queued before it.
fn echo_ring_bounds_and_flush() {
    let ring = Box::new(echo_ring::EchoRing::new());
    let size = echo_ring::ECHO_RING_BYTES;
    assert_eq!(ring.push(&vec![b'a'; size - 3]), size - 3);
    assert_eq!(drained(&ring).len(), size - 3);
    let wrapped: Vec<u8> = (0..size + 10).map(|i| (i % 251) as u8).collect();
    assert_eq!(ring.push(&wrapped), size, "a full ring took more than its capacity");
    assert_eq!(drained(&ring), wrapped[..size], "the ring reordered echo across its wrap");
    ring.push(b"flushed");
    ring.discard();
    ring.push(b"kept");
    assert_eq!(drained(&ring), b"kept", "a flush kept old echo or lost new echo");
}
/// One producer and one consumer on separate threads: every byte arrives once,
/// in order, with neither side waiting on the other.
fn echo_ring_across_threads() {
    static RING: echo_ring::EchoRing = echo_ring::EchoRing::new();
    const TOTAL: usize = 1 << 20;
    let producer = std::thread::spawn(|| {
        let mut sent = 0;
        while sent < TOTAL {
            let byte = [(sent % 251) as u8];
            sent += RING.push(&byte);
        }
    });
    let mut seen = 0;
    while seen < TOTAL {
        RING.drain(|| true, |bytes| {
            for &byte in bytes {
                assert_eq!(byte, (seen % 251) as u8, "byte {seen} arrived out of order");
                seen += 1;
            }
        });
    }
    producer.join().unwrap();
    assert!(drained(&RING).is_empty(), "the consumer saw more bytes than were sent");
}
const SERIAL_ATOMIC_OUTPUT_BYTES: usize = 256;
SEGMENTS
PRODUCER
fn diagnostic() { serial::write_bytes_atomic(serial::Writer::Kernel, b"[syscall] exit(0)\n"); }
fn exercise(write_unprocessed: fn(&[u8])) {
    TID.store(1, std::sync::atomic::Ordering::Relaxed);
    // Same fragmentation as #2660: a diagnostic between two write(2)s.
    write_unprocessed(b"SUITE gpu V");
    diagnostic();
    write_unprocessed(b"ALUE performance/coverage-throughput 42\n");
    let wire = WIRE.lock().clone();
    assert!(wire.windows(b"SUITE gpu VALUE performance/coverage-throughput 42\n".len())
        .any(|s| s == b"SUITE gpu VALUE performance/coverage-throughput 42\n"),
        "diagnostic split the userspace record: {:?}", String::from_utf8_lossy(&wire));
    assert!(wire.windows(b"[syscall] exit(0)\n".len()).any(|s| s == b"[syscall] exit(0)\n"));
    WIRE.lock().clear();
    write_unprocessed(b"first writer ");
    TID.store(2, std::sync::atomic::Ordering::Relaxed);
    write_unprocessed(b"second writer\n");
    TID.store(1, std::sync::atomic::Ordering::Relaxed);
    write_unprocessed(b"finished\n");
    let wire = WIRE.lock().clone();
    assert!(wire.windows(b"first writer finished\n".len()).any(|s| s == b"first writer finished\n"),
        "another userspace writer split the line: {:?}", String::from_utf8_lossy(&wire));
    assert!(wire.windows(b"second writer\n".len()).any(|s| s == b"second writer\n"));
    assert_eq!(wire, b"first writer finished\nsecond writer\n", "cross-thread records reordered");
    WIRE.lock().clear();
    write_unprocessed(b"prompt> ");
    CLOCK.fetch_add(1000, std::sync::atomic::Ordering::Relaxed);
    serial_writer::drain_terminal();
    assert!(WIRE.lock().windows(b"prompt> ".len()).any(|s| s == b"prompt> "), "unterminated output never reached the serial port");
    WIRE.lock().clear();
    write_unprocessed(b"discard this fragment");
    serial_writer::discard_terminal();
    serial_writer::drain_terminal_all();
    assert!(WIRE.lock().is_empty(), "flush retained a producer fragment");
    write_unprocessed(b"drain this fragment");
    serial_writer::drain_terminal_all();
    assert!(WIRE.lock().windows(b"drain this fragment".len()).any(|s| s == b"drain this fragment"));
    WIRE.lock().clear();
    let huge = vec![b'z'; 1024 * 1024];
    write_unprocessed(&huge);
    serial_writer::drain_terminal_all();
    assert_eq!(*WIRE.lock(), huge, "large newline-free output lost bytes");
    WIRE.lock().clear();
    write_unprocessed(b"hung case: native draw");
    serial_writer::drain_terminal_emergency();
    assert_eq!(*WIRE.lock(), b"hung case: native draw", "panic lost the case fragment");
    WIRE.lock().clear();
    write_unprocessed(b"prompt> ");
    assert!(serial_writer::terminal_echo(|| serial::write_bytes_atomic(serial::Writer::Tty, b"x")));
    assert_eq!(*WIRE.lock(), b"prompt> x", "echo overtook its prompt");
    serial::write_bytes_atomic(serial::Writer::Tty, b"\n");
    WIRE.lock().clear();
    serial_writer::terminal(b"echo contention\n", |record| {
        serial::write_bytes_atomic(serial::Writer::Tty, record);
        Tty.to_echo_sinks(b"old"); // Producer lock held: echo must defer.
    });
    assert!(woken(), "deferred echo was left with nobody to write it");
    Tty.to_echo_sinks(b"new");
    Tty.drain_echo();
    assert_eq!(*WIRE.lock(), b"echo contention\noldnew", "new echo overtook deferred echo");
    serial::write_bytes_atomic(serial::Writer::Tty, b"\n");
    WIRE.lock().clear();
    write_unprocessed(b"irq prompt> ");
    IN_IRQ.store(true, std::sync::atomic::Ordering::Relaxed);
    Tty.to_echo_sinks(b"a");
    Tty.to_echo_sinks(b"b");
    assert!(WIRE.lock().is_empty(), "IRQ echo drained UART output");
    assert!(woken(), "IRQ echo was left with nobody to write it");
    IN_IRQ.store(false, std::sync::atomic::Ordering::Relaxed);
    Tty.drain_echo();
    assert_eq!(*WIRE.lock(), b"irq prompt> ab", "thread drain lost IRQ echo order");
    serial::write_bytes_atomic(serial::Writer::Tty, b"\n");
    // DEV-381(1): input admitted while another drain is writing echo out must
    // still be echoed, after the echo being written.
    WIRE.lock().clear();
    write_unprocessed(b"read> ");
    ADMITTED_DURING_DRAIN.lock().extend_from_slice(b"exit");
    Tty.to_echo_sinks(b"eee");
    Tty.drain_echo();
    assert_eq!(*WIRE.lock(), b"read> eeeexit", "echo admitted during a drain was lost");
    serial::write_bytes_atomic(serial::Writer::Tty, b"\n");
    // Output stopped during a drain: echo admitted after the stop stays queued
    // until output resumes, even though the drain was already running.
    WIRE.lock().clear();
    write_unprocessed(b"stop> ");
    STOP_AND_ADMIT_DURING_DRAIN.lock().push(b'b');
    Tty.to_echo_sinks(b"a");
    Tty.drain_echo();
    assert_eq!(*WIRE.lock(), b"stop> a", "a running drain wrote echo admitted after output stopped");
    STOPPED.store(false, std::sync::atomic::Ordering::Release);
    Tty.drain_echo();
    assert_eq!(*WIRE.lock(), b"stop> ab", "resume lost echo queued while output was stopped");
    serial::write_bytes_atomic(serial::Writer::Tty, b"\n");
    // Crossing both former chunk boundaries must still be one port handoff.
    WIRE.lock().clear();
    let long = [b'x'; 2048];
    write_unprocessed(&long);
    diagnostic();
    write_unprocessed(b"\n");
    let mut expected = long.to_vec(); expected.push(b'\n');
    assert!(WIRE.lock().windows(expected.len()).any(|s| s == expected), "long record split");
}
fn main() {
    echo_ring_bounds_and_flush();
    echo_ring_across_threads();
    exercise(write_unprocessed);
    exercise(|bytes| Tty.to_sinks(bytes));
}
'''
        harness = (harness.replace('WRITER', str(ROOT / 'kernel/src/serial_writer.rs'))
                   .replace("ECHO_RING_SOURCE", str(ROOT / "kernel/src/tty/echo_ring.rs"))
                   .replace('COOKED', function(tty, 'fn to_sinks('))
                   .replace('ECHO_CHAR', function(tty, 'fn echo_char(').replace('self.pending_echo', 'PENDING_ECHO'))
                   .replace('    ECHO\n', function(tty, 'fn to_echo_sinks(').replace('self.pending_echo', 'PENDING_ECHO') + '\n')
                   .replace('EMIT_ECHO', function(tty, 'fn emit_echo_sinks('))
                   .replace('DRAIN_ECHO', function(tty, 'fn drain_echo(').replace('self.pending_echo', 'PENDING_ECHO'))
                   .replace('SEGMENTS', function(tty, 'fn for_each_line_segment('))
                   .replace('PRODUCER', function(tty, 'pub fn write_unprocessed(')))
        with tempfile.TemporaryDirectory(prefix='serial-records-') as temporary:
            path = Path(temporary)
            (path / 'check.rs').write_text(harness)
            subprocess.run(['rustc', '--edition=2021', '-Dwarnings',
                            str(path / 'check.rs'), '-o', str(path / 'check')], check=True)
            subprocess.run([str(path / 'check')], check=True)


if __name__ == '__main__':
    unittest.main()
