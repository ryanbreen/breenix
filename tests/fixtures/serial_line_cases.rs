use super::*;
use crate::uart_owner::{ATTEMPT, ORDERED, RESUME, SKIP, STALLED, WIRE};
use std::{sync::mpsc, time::Duration};

fn scenario(full: bool) {
    WIRE.lock().unwrap().clear();
    ORDERED.store(0, Ordering::Relaxed);
    let old = [b'a'; 1000];
    let copies = if full { 8 } else { 1 };
    for _ in 0..copies {
        assert!(queue_terminal(&old));
    }
    let new = vec![b'b'; if full { 1000 } else { 2049 }];
    emit::<false, true, false, false>(Writer::Tty, &new, log::Level::Info, true);
    assert_eq!(
        ORDERED.load(Ordering::Relaxed),
        1,
        "normal terminal output can revoke a stalled record"
    );
    let wire = WIRE.lock().unwrap();
    let mut expected = old.repeat(copies);
    expected.extend_from_slice(&new);
    assert_eq!(
        *wire, expected,
        "masked terminal fallback overtook older records"
    );
}
#[test]
fn serial_arm_order() {
    WIRE.lock().unwrap().clear();
    TX_TID.store(1, Ordering::Release);
    scenario(false);
    scenario(true);
    crate::IRQ_ENABLED.store(true, Ordering::Relaxed);
    for attributed in [true, false] {
        ORDERED.store(0, Ordering::Relaxed);
        WIRE.lock().unwrap().clear();
        emit::<true, false, false, false>(Writer::Kernel, b"exit\n", log::Level::Info, attributed);
        assert_eq!(
            ORDERED.load(Ordering::Relaxed),
            usize::from(attributed),
            "normal logs wait; emergency output may take over"
        );
        assert_eq!(*WIRE.lock().unwrap(), b"exit\n");
    }
}

#[test]
fn serial_tx_drain_skipped_sender() {
    WIRE.lock().unwrap().clear();
    SKIP.store(true, Ordering::Relaxed);
    assert!(TX.lock().push(b"\r\n"));
    assert!(TX.lock().push(b"SUITE breengel VALUE cache-eviction 1\r\n"));
    let (stalled_tx, stalled_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    *STALLED.lock().unwrap() = Some(stalled_tx);
    *RESUME.lock().unwrap() = Some(resume_rx);
    let first = std::thread::spawn(send_queued);
    stalled_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let queued = TX.lock().len;
    // Kernel logging drains the ring after skipping the stalled UART owner.
    let second = std::thread::spawn(send_queued).join().unwrap();
    assert_eq!(second, 0, "second sender overtook the in-flight CR-LF");
    assert_eq!(
        TX.lock().len,
        queued,
        "second sender consumed the next record"
    );
    WIRE.lock()
        .unwrap()
        .extend_from_slice(b"[syscall] exit\r\n");
    resume_tx.send(()).unwrap();
    assert_eq!(first.join().unwrap(), TX_HEADER + 2);
    assert_eq!(TX.lock().in_flight, 0);
    assert!(send_queued() > 0);
    assert_eq!(
        &*WIRE.lock().unwrap(),
        b"\r[syscall] exit\r\n\nSUITE breengel VALUE cache-eviction 1\r\n"
    );
    assert_eq!(send_queued(), 0);
    SKIP.store(false, Ordering::Relaxed);
}

#[test]
fn serial_tx_drain_inflight_or_stopped() {
    WIRE.lock().unwrap().clear();
    // The transmitter popped the last record and still owns the UART.
    assert!(TX.lock().push(b"in flight"));
    let mut owner = Ownership::acquire_ordered();
    let mut record = [0; CAPACITY];
    let n = TX.lock().pop(&mut record);
    let (attempt_tx, attempt_rx) = mpsc::channel();
    *ATTEMPT.lock().unwrap() = Some(attempt_tx);
    let (done_tx, done_rx) = mpsc::channel();
    let drain = std::thread::spawn(move || {
        drain_output();
        done_tx.send(()).unwrap();
    });
    attempt_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("drain must acquire ownership even when the ring is empty");
    assert!(
        done_rx.try_recv().is_err(),
        "drain returned with a record in flight"
    );
    uart_owner::write::<Uart, false>(Writer::Tty, &record[..n], Kind::Plain, &mut owner);
    TX.lock().in_flight -= 1;
    drop(owner);
    done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    drain.join().unwrap();
    assert_eq!(&*WIRE.lock().unwrap(), b"in flight");

    assert!(TX.lock().push(b" recovered"));
    let n = TX.lock().pop(&mut record);
    let (attempt_tx, attempt_rx) = mpsc::channel();
    *ATTEMPT.lock().unwrap() = Some(attempt_tx);
    let (done_tx, done_rx) = mpsc::channel();
    let drain = std::thread::spawn(move || {
        drain_output();
        done_tx.send(()).unwrap();
    });
    attempt_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let mut owner = Ownership::acquire_ordered();
    assert!(
        done_rx.try_recv().is_err(),
        "ownership recovery is not transmission completion"
    );
    uart_owner::write::<Uart, false>(Writer::Tty, &record[..n], Kind::Plain, &mut owner);
    TX.lock().in_flight -= 1;
    drop(owner);
    done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    drain.join().unwrap();

    // Stopped output stays queued; drain waits until input resumes it.
    assert!(TX.lock().push(b" stopped"));
    TX_STOPPED.store(true, Ordering::Release);
    let (attempt_tx, attempt_rx) = mpsc::channel();
    *ATTEMPT.lock().unwrap() = Some(attempt_tx);
    let (done_tx, done_rx) = mpsc::channel();
    let drain = std::thread::spawn(move || {
        drain_output();
        done_tx.send(()).unwrap();
    });
    attempt_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("stopped drain must wait");
    // Synchronize with a completed stopped pass through ownership.
    let owner = Ownership::acquire_ordered();
    assert!(
        done_rx.try_recv().is_err(),
        "drain returned while output was stopped"
    );
    assert!(TX.lock().len != 0);
    TX_STOPPED.store(false, Ordering::Release);
    drop(owner);
    done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    drain.join().unwrap();
    assert_eq!(&*WIRE.lock().unwrap(), b"in flight recovered stopped");
}


// F4: process lifecycle records (`breadcrumb`, `lifecycle_diagnostic`, `census_due`).

use crate::uart_owner::{BLOCKED, CAPTURED, CAPTURE_BUSY, CENSUS_STALL, UART_HELD, VIEW};

/// Start a case with the UART free, the census written and the exit lines
/// captured: an ordinary record writes out what an earlier case left.
fn lifecycle_reset(level: crate::LevelFilter) {
    UART_HELD.store(false, Ordering::Relaxed);
    CAPTURE_BUSY.store(false, Ordering::Relaxed);
    SKIP.store(false, Ordering::Relaxed);
    crate::MAX_LEVEL.store(crate::LevelFilter::Info as usize, Ordering::Relaxed);
    crate::IRQ_ENABLED.store(true, Ordering::Relaxed);
    TX_TID.store(1, Ordering::Release);
    emit::<true, false, false, false>(Writer::Kernel, b"reset\n", log::Level::Info, true);
    WIRE.lock().unwrap().clear();
    CAPTURED.lock().unwrap().clear();
    VIEW.lock().unwrap().clear();
    BLOCKED.store(0, Ordering::Relaxed);
    crate::MAX_LEVEL.store(level as usize, Ordering::Relaxed);
}

fn wire() -> String {
    String::from_utf8(WIRE.lock().unwrap().clone()).unwrap()
}

fn captured() -> String {
    CAPTURED.lock().unwrap().clone()
}

fn census(tagged: u64) -> String {
    format!("[TTBR0_ASID_CENSUS:untagged=0:tagged={tagged}:kernel=0:cleared=0]\n")
}

fn exit_line(pid: u64) {
    lifecycle_diagnostic(format_args!("[syscall] exit({}) pid={} name={}\n", 0, pid, "/bin/true"));
}

fn exit_text(pid: u64) -> String {
    format!("[syscall] exit(0) pid={pid} name=/bin/true\n")
}

#[test]
fn serial_lifecycle_records_write_no_uart_byte() {
    lifecycle_reset(crate::LevelFilter::Info);
    breadcrumb(b'F');
    exit_line(7);
    census_due();
    assert_eq!(wire(), "", "a lifecycle record waited on the UART");
    assert_eq!(captured(), exit_text(7), "the exit line left the kernel log");
}

#[test]
fn serial_lifecycle_census_precedes_the_next_record() {
    lifecycle_reset(crate::LevelFilter::Info);
    let tagged = &crate::arch_impl::aarch64::ttbr0::TAGGED;
    tagged.store(1, Ordering::Relaxed);
    census_due();
    tagged.store(5, Ordering::Relaxed);
    census_due();
    assert_eq!(wire(), "");

    // Two exits, one line, sampled when written.
    emit::<true, false, false, false>(Writer::Kernel, b"next\n", log::Level::Info, true);
    assert_eq!(wire(), census(5) + "next\n");
    emit::<true, false, false, false>(Writer::Kernel, b"again\n", log::Level::Info, true);
    assert_eq!(wire(), census(5) + "next\nagain\n", "a census written twice for one mark");

    // Ahead of queued terminal output, as the transmit thread writes it.
    WIRE.lock().unwrap().clear();
    tagged.store(6, Ordering::Relaxed);
    census_due();
    assert!(TX.lock().push(b"SUITE x PASS\n"));
    send_queued();
    assert_eq!(wire(), census(6) + "SUITE x PASS\n");
}

/// Each of these four writers, reaching the UART after an exit, puts a census at least
/// as recent as that exit ahead of its record: raw records (breadcrumbs, the
/// lockup report), emergency output, a record logged with interrupts masked,
/// and a breadcrumb that does not wait.
#[test]
fn serial_lifecycle_census_precedes_every_writer() {
    lifecycle_reset(crate::LevelFilter::Info);
    let tagged = &crate::arch_impl::aarch64::ttbr0::TAGGED;
    tagged.store(7, Ordering::Relaxed);
    census_due();
    Line::new().text("raw\n");
    tagged.store(8, Ordering::Relaxed);
    census_due();
    TeeLine::unattributed().text("panic\n");
    tagged.store(9, Ordering::Relaxed);
    census_due();
    crate::IRQ_ENABLED.store(false, Ordering::Relaxed);
    TeeLine::with_level(log::Level::Info).text("masked\n");
    crate::IRQ_ENABLED.store(true, Ordering::Relaxed);
    tagged.store(10, Ordering::Relaxed);
    census_due();
    assert!(try_write(b"crumb\n"));
    assert_eq!(
        wire(),
        census(7) + "raw\n" + &census(8) + "panic\n" + &census(9) + "masked\n" + &census(10) + "crumb\n",
        "a record reached the UART ahead of the census its exit asked for"
    );
}

/// The idle loop writes a due census: the last exit before a gate's cutoff
/// may be followed by no record at all. It waits `CENSUS_IDLE_WAIT_TICKS`
/// from the oldest unanswered ask first, so a burst of exits shares one line
/// rather than putting one on the UART per exit (DEV-328(3): on ARM64 QEMU an
/// idle CPU wrote about 77 bytes with interrupts masked after each fork-exec
/// child's exit, and a wake posted to it waited for its next timer interrupt).
#[test]
fn serial_lifecycle_idle_loop_writes_a_due_census() {
    use crate::time::TICKS;
    lifecycle_reset(crate::LevelFilter::Info);
    let tagged = &crate::arch_impl::aarch64::ttbr0::TAGGED;
    tagged.store(11, Ordering::Relaxed);
    let asked_at = TICKS.load(Ordering::Relaxed);
    census_due();
    write_notices_from_thread();
    assert_eq!(wire(), "", "the idle loop wrote the census at once, one line per exit");
    // A later ask in the burst does not put the line off.
    TICKS.store(asked_at + CENSUS_IDLE_WAIT_TICKS - 1, Ordering::Relaxed);
    tagged.store(12, Ordering::Relaxed);
    census_due();
    write_notices_from_thread();
    assert_eq!(wire(), "", "the idle loop wrote the census before its wait");
    TICKS.store(asked_at + CENSUS_IDLE_WAIT_TICKS, Ordering::Relaxed);
    write_notices_from_thread();
    assert_eq!(wire(), census(12), "a due census waited for a record that may never come");
    write_notices_from_thread();
    assert_eq!(wire(), census(12), "one census written twice for one burst");
    // A record still writes a due census ahead of itself without waiting.
    tagged.store(13, Ordering::Relaxed);
    census_due();
    emit::<true, false, false, false>(Writer::Kernel, b"next\n", log::Level::Info, true);
    assert_eq!(wire(), census(12) + &census(13) + "next\n");
}

/// An owner stalls before its census reaches the wire, and a waiter skips it
/// (after 100 ms on the hardware) to write its own record: the census still
/// comes first.
#[test]
fn serial_lifecycle_census_survives_an_owner_takeover() {
    lifecycle_reset(crate::LevelFilter::Info);
    crate::arch_impl::aarch64::ttbr0::TAGGED.store(12, Ordering::Relaxed);
    census_due();
    let (stalled_tx, stalled_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    *CENSUS_STALL.lock().unwrap() = Some((stalled_tx, resume_rx));
    let first = std::thread::spawn(|| {
        emit::<true, false, false, false>(Writer::Kernel, b"first\n", log::Level::Info, true);
    });
    stalled_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    SKIP.store(true, Ordering::Relaxed);
    emit::<true, false, false, false>(Writer::Kernel, b"second\n", log::Level::Info, true);
    resume_tx.send(()).unwrap();
    first.join().unwrap();
    SKIP.store(false, Ordering::Relaxed);
    let wire = wire();
    assert!(
        wire.starts_with(&census(12)),
        "a record overtook the census of the exit before it: {wire:?}"
    );
    assert!(wire.ends_with("first\n"), "{wire:?}");
}

/// A capture refused while another CPU is inside the capture rings keeps the
/// exit line: a later drain (here the idle loop's) puts it in the kernel log.
#[test]
fn serial_lifecycle_exit_line_survives_a_busy_capture() {
    lifecycle_reset(crate::LevelFilter::Info);
    CAPTURE_BUSY.store(true, Ordering::Relaxed);
    exit_line(13);
    CAPTURE_BUSY.store(false, Ordering::Relaxed);
    write_notices_from_thread();
    assert_eq!(captured(), exit_text(13), "the only copy of an exit line was dropped");
    assert_eq!(wire(), "");
}

/// An exit does not wait for another CPU's UART ownership; its line reaches
/// the kernel log with the next record.
#[test]
fn serial_lifecycle_exit_waits_on_no_uart_owner() {
    lifecycle_reset(crate::LevelFilter::Info);
    UART_HELD.store(true, Ordering::Relaxed);
    exit_line(14);
    assert_eq!(BLOCKED.load(Ordering::Relaxed), 0, "an exit waited for another CPU's UART ownership");
    UART_HELD.store(false, Ordering::Relaxed);
    emit::<true, false, false, false>(Writer::Kernel, b"next\n", log::Level::Info, true);
    assert_eq!(captured(), exit_text(14));
    assert_eq!(wire(), "next\n");
}

/// While another CPU owns the UART, exit lines wait in fixed slots (32). Only
/// the 33rd exit, which finds 32 of 32 slots taken, waits for ownership, and it captures
/// 33 of 33 lines, oldest first.
#[test]
fn serial_lifecycle_full_exit_queue_waits_once() {
    lifecycle_reset(crate::LevelFilter::Info);
    UART_HELD.store(true, Ordering::Relaxed);
    for pid in 100..133 {
        exit_line(pid);
    }
    assert_eq!(
        BLOCKED.load(Ordering::Relaxed),
        1,
        "only the exit that finds every slot taken may wait for the UART"
    );
    UART_HELD.store(false, Ordering::Relaxed);
    let expected: String = (100..133).map(exit_text).collect();
    assert_eq!(captured(), expected, "an exit line was lost or reordered");
    assert_eq!(wire(), "");
}

/// DEV-587: the exit lines, the census and the other debug records stay out of
/// the kernel log view (blogd's /var/log/kernel.log, the desktop's log viewer)
/// at the default level, while `/proc/kmsg` keeps the exit lines, in order, and
/// serial keeps the census; at the debug level the view has them as well.
#[test]
fn serial_lifecycle_debug_records_stay_out_of_the_log_view() {
    lifecycle_reset(crate::LevelFilter::Info);
    let tagged = &crate::arch_impl::aarch64::ttbr0::TAGGED;
    tagged.store(21, Ordering::Relaxed);
    exit_line(21);
    exit_line(22);
    census_due();
    emit::<true, false, false, false>(Writer::Kernel, b"[ INFO] info\n", log::Level::Info, true);
    TeeLine::with_level(log::Level::Debug).text("[spawn] path='/bin/ls'\n");
    capture_fmt(format_args!("[cpu-ticks] uptime_ms=1\n"));
    TeeLine::with_level(log::Level::Warn).text("[ WARN] warn\n");
    assert_eq!(VIEW.lock().unwrap().clone(), "[ INFO] info\n[ WARN] warn\n", "a debug record reached the log view");
    assert_eq!(
        captured(),
        exit_text(21) + &exit_text(22) + "[cpu-ticks] uptime_ms=1\n",
        "an exit line left /proc/kmsg or moved"
    );
    assert_eq!(
        wire(),
        census(21) + "[ INFO] info\n[spawn] path='/bin/ls'\n[ WARN] warn\n",
        "serial lost the census the gates read"
    );

    lifecycle_reset(crate::LevelFilter::Debug);
    exit_line(23);
    census_due();
    emit::<true, false, false, false>(Writer::Kernel, b"next\n", log::Level::Info, true);
    capture_fmt(format_args!("[cpu-ticks] uptime_ms=2\n"));
    assert_eq!(
        VIEW.lock().unwrap().clone(),
        exit_text(23) + &census(21) + "next\n[cpu-ticks] uptime_ms=2\n",
        "the debug level left a debug record out of the log view"
    );
    lifecycle_reset(crate::LevelFilter::Info);
}

#[test]
fn serial_lifecycle_debug_level_restores_serial_copies() {
    lifecycle_reset(crate::LevelFilter::Debug);
    breadcrumb(b'F');
    exit_line(7);
    assert_eq!(wire(), "F".to_string() + &exit_text(7));
    lifecycle_reset(crate::LevelFilter::Info);
}

/// A debug breadcrumb does not wait for another CPU's UART ownership: it is
/// written only if the UART is free (`try_write`).
#[test]
fn serial_lifecycle_debug_breadcrumb_waits_on_no_owner() {
    lifecycle_reset(crate::LevelFilter::Debug);
    UART_HELD.store(true, Ordering::Relaxed);
    breadcrumb(b'6');
    assert_eq!(BLOCKED.load(Ordering::Relaxed), 0, "a breadcrumb waited for another CPU's UART ownership");
    UART_HELD.store(false, Ordering::Relaxed);
    breadcrumb(b'7');
    assert_eq!(wire(), "7");
    lifecycle_reset(crate::LevelFilter::Info);
}
