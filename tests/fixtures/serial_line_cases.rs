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
    emit::<false, true, false>(Writer::Tty, &new, log::Level::Info, true);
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
        emit::<true, false, false>(Writer::Kernel, b"exit\n", log::Level::Info, attributed);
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

fn lifecycle_reset(level: crate::LevelFilter) {
    WIRE.lock().unwrap().clear();
    crate::uart_owner::CAPTURED.lock().unwrap().clear();
    crate::MAX_LEVEL.store(level as usize, Ordering::Relaxed);
    crate::IRQ_ENABLED.store(true, Ordering::Relaxed);
    CENSUS_DUE.store(false, Ordering::Relaxed);
    TX_TID.store(1, Ordering::Release);
}

fn wire() -> String {
    String::from_utf8(WIRE.lock().unwrap().clone()).unwrap()
}

fn census(tagged: u64) -> String {
    format!("[TTBR0_ASID_CENSUS:untagged=0:tagged={tagged}:kernel=0:cleared=0]\n")
}

#[test]
fn serial_lifecycle_records_write_no_uart_byte() {
    lifecycle_reset(crate::LevelFilter::Info);
    breadcrumb(b'F');
    lifecycle_diagnostic(format_args!("[syscall] exit({}) pid={} name={}\n", 0, 7, "/bin/true"));
    census_due();
    assert_eq!(wire(), "", "a lifecycle record waited on the UART");
    assert_eq!(
        *crate::uart_owner::CAPTURED.lock().unwrap(),
        "[syscall] exit(0) pid=7 name=/bin/true\n",
        "the exit line left the kernel log"
    );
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
    emit::<true, false, false>(Writer::Kernel, b"next\n", log::Level::Info, true);
    assert_eq!(wire(), census(5) + "next\n");
    emit::<true, false, false>(Writer::Kernel, b"again\n", log::Level::Info, true);
    assert_eq!(wire(), census(5) + "next\nagain\n", "a census written twice for one mark");

    // Ahead of queued terminal output, as the transmit thread writes it.
    WIRE.lock().unwrap().clear();
    tagged.store(6, Ordering::Relaxed);
    census_due();
    assert!(TX.lock().push(b"SUITE x PASS\n"));
    send_queued();
    assert_eq!(wire(), census(6) + "SUITE x PASS\n");

    // Raw records (breadcrumbs, lockup reports) and emergency output leave it due.
    WIRE.lock().unwrap().clear();
    census_due();
    Line::new().text("raw\n");
    TeeLine::unattributed().text("panic\n");
    assert_eq!(wire(), "raw\npanic\n");
    emit::<true, false, false>(Writer::Kernel, b"log\n", log::Level::Info, true);
    assert_eq!(wire(), "raw\npanic\n".to_string() + &census(6) + "log\n");
}

#[test]
fn serial_lifecycle_debug_level_restores_serial_copies() {
    lifecycle_reset(crate::LevelFilter::Debug);
    breadcrumb(b'F');
    lifecycle_diagnostic(format_args!("[syscall] exit({}) pid={} name={}\n", 0, 7, "/bin/true"));
    assert_eq!(wire(), "F[syscall] exit(0) pid=7 name=/bin/true\n");
    lifecycle_reset(crate::LevelFilter::Info);
}
