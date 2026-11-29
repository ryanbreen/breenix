//! Notices (`kernel/src/log_notice.rs`): a posted line survives its owner
//! moving, is written before its owner is freed, carries its own newline, and
//! the bounded COM1 writer's fallback posts a line whole or not at all.

extern crate alloc;

#[path = "../kernel/src/log_notice.rs"]
mod log_notice;

/// What the kernel's writers do with the list: here, collect the lines.
mod serial {
    pub fn write_notices() {
        crate::log_notice::take(|line| crate::WRITTEN.lock().unwrap().push(line.to_vec()));
    }
}

use log_notice::{Node, Notice};
use std::sync::Mutex;

static WRITTEN: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

/// The list is global: one test at a time.
static SERIAL: Mutex<()> = Mutex::new(());

const UDP: &str = "UDP: Delivered packet to socket on port ";

fn written() -> Vec<String> {
    serial::write_notices();
    WRITTEN
        .lock()
        .unwrap()
        .drain(..)
        .map(|line| String::from_utf8(line).unwrap())
        .collect()
}

#[test]
fn a_notice_that_moves_while_posted_is_written_whole() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    written();
    let mut sockets = vec![Notice::new()];
    sockets[0].post(UDP, 54321);
    // Moving the notices (the Vec grows, then a swap) must not move the posted line.
    for _ in 0..64 {
        sockets.push(Notice::new());
    }
    sockets.swap(0, 63);
    sockets[63].post(UDP, 1);
    assert_eq!(written(), vec![format!("{UDP}54321\n")]);
    assert!(!log_notice::pending());
}

#[test]
fn dropping_a_posted_notice_writes_its_line_first() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    written();
    let notice = Notice::new();
    notice.post(UDP, 7);
    let moved = Box::new(notice);
    drop(moved);
    assert!(!log_notice::pending());
    assert_eq!(written(), vec![format!("{UDP}7\n")]);
}

#[test]
fn a_long_line_is_cut_and_keeps_its_newline() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    written();
    let notice = Notice::new();
    let long = "x".repeat(200);
    notice.post(&long, 12345);
    let lines = written();
    assert_eq!(lines.len(), 1);
    let line = &lines[0];
    assert!(line.ends_with("12345\n"), "{line:?}");
    assert_eq!(line.matches('\n').count(), 1);
}

#[test]
fn a_busy_port_posts_lines_whole_and_keeps_room_for_stage_lines() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    written();
    static SPARE: [Node; 4] = [const { Node::new() }; 4];
    let busy = || false;

    // Ordinary lines may take only the first half.
    log_notice::write_or_post(&SPARE, "ordinary 1", false, 3, busy);
    log_notice::write_or_post(&SPARE, "ordinary 2", false, 3, busy);
    log_notice::write_or_post(&SPARE, "ordinary 3", false, 3, busy);
    // Stage lines take what is left.
    log_notice::write_or_post(&SPARE, "RING3_SYSCALL a", true, 3, busy);
    log_notice::write_or_post(&SPARE, "RING3_SYSCALL b", true, 3, busy);

    // Every node is now waiting: a stage line keeps trying the port.
    let mut tries = 0;
    log_notice::write_or_post(&SPARE, "RING3_SYSCALL c", true, 3, || {
        tries += 1;
        tries == 50
    });
    assert_eq!(tries, 50, "the stage line stopped trying the port");

    assert_eq!(
        written(),
        vec![
            "ordinary 1\n",
            "ordinary 2\n",
            "RING3_SYSCALL a\n",
            "RING3_SYSCALL b\n"
        ]
    );

    // Written out, the nodes are free again; a free port takes the line itself.
    log_notice::write_or_post(&SPARE, "ordinary 4", false, 3, busy);
    let mut wrote = false;
    log_notice::write_or_post(&SPARE, "ordinary 5", false, 3, || {
        wrote = true;
        true
    });
    assert!(wrote);
    assert_eq!(written(), vec!["ordinary 4\n"]);
}

#[test]
fn posted_output_is_counted_at_the_producer_once_including_its_newline() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTED: AtomicUsize = AtomicUsize::new(0);
    static PRODUCER: Node = Node::new();
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    written();
    log_notice::set_on_post(|bytes| {
        COUNTED.fetch_add(bytes, Ordering::Relaxed);
    });
    let before = COUNTED.load(Ordering::Relaxed);
    assert!(PRODUCER.post_again("producer 42"));
    assert!(!PRODUCER.post_again("busy"));
    assert_eq!(COUNTED.load(Ordering::Relaxed) - before, "producer 42\n".len());
    assert_eq!(written(), vec!["producer 42\n"]);
    assert_eq!(COUNTED.load(Ordering::Relaxed) - before, "producer 42\n".len());
}

#[test]
fn diagnostic_record_defers_a_complete_long_line_and_refuses_busy_or_oversized() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    written();
    static RECORD: log_notice::Record = log_notice::Record::new();
    let line = "x".repeat(400);
    assert!(RECORD.post_again(format_args!("{line}")));
    assert!(!RECORD.post_again(format_args!("must not replace pending evidence")));
    assert_eq!(written(), vec![format!("{line}\n")]);
    assert!(!RECORD.post_again(format_args!("{}", "x".repeat(512))));
    assert!(written().is_empty(), "oversized evidence must not be truncated");
    assert!(RECORD.post_again(format_args!("reused {}", 42)));
    assert_eq!(written(), vec!["reused 42\n"]);
}

#[path = "../kernel/src/drivers/ahci/timeout_msi/receipt.rs"]
mod ahci_msi_receipt;

#[test]
fn ahci_msi_timeout_reports_destination_state_in_one_line() {
    use ahci_msi_receipt::{Receipt, SampleSource, Snapshot};

    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    written();
    static RECORD: log_notice::Record = log_notice::Record::new();
    let mut receipt = Receipt {
        port: 31,
        token: u32::MAX,
        vector: 0x52,
        destination: u32::MAX - 1,
        entries: u32::MAX,
        hba_is: u32::MAX,
        port_is: u32::MAX,
        sample: Some((SampleSource::Remote, Snapshot {
            rip: 0xffff_ffff_8020_3456,
            interrupts_enabled: false,
            cr8: 0xf,
            ppr: 0xf0,
            tid: u64::MAX,
            preempt_count: u32::MAX,
            isr: [1, 0, 0, 1 << 63],
            irr: [0, 1 << 18, 0xab, 0],
        })),
    };
    assert!(RECORD.post_again(format_args!("{receipt}")));
    assert_eq!(written(), [concat!(
        "AHCI_MSI_TIMEOUT port=31 token=4294967295 vector=0x52 destination=4294967294 ",
        "entries=4294967295 IRR=1 ISR=0 HBA_IS=0xffffffff IS=0xffffffff ",
        "sample=remote-nmi RIP=0xffffffff80203456 IF=0 CR8=0xf PPR=0xf0 ",
        "TID=18446744073709551615 preempt_count=0xffffffff ",
        "ISR256=0x8000000000000000000000000000000000000000000000000000000000000001 ",
        "IRR256=0x000000000000000000000000000000ab00000000000400000000000000000000\n",
    )]);

    let (_, mut snapshot) = receipt.sample.unwrap();
    snapshot.interrupts_enabled = true;
    snapshot.irr[1] = 0;
    snapshot.isr[1] = 1 << 18;
    receipt.sample = Some((SampleSource::Local, snapshot));
    let line = receipt.to_string();
    assert!(line.contains("IRR=0 ISR=1"));
    assert!(line.contains("sample=local-nmi RIP=0xffffffff80203456 IF=1"));

    receipt.sample = None;
    assert!(RECORD.post_again(format_args!("{receipt}")));
    assert_eq!(written(), [concat!(
        "AHCI_MSI_TIMEOUT port=31 token=4294967295 vector=0x52 destination=4294967294 ",
        "entries=4294967295 IRR=unavailable ISR=unavailable HBA_IS=0xffffffff IS=0xffffffff ",
        "sample=unavailable\n",
    )]);
}
