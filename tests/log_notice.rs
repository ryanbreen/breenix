//! Static notices own their queued bytes until the drain writes them. The
//! bounded COM1 fallback posts whole lines and reserves slots for stage lines.

#[path = "../kernel/src/log_notice.rs"]
mod log_notice;

use log_notice::Node;
use std::sync::Mutex;

/// The list is global: one test at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn written() -> Vec<String> {
    let mut lines = Vec::new();
    log_notice::take(|line| lines.push(std::str::from_utf8(line).unwrap().to_owned()));
    lines
}

#[test]
fn a_notice_is_written_whole_after_its_source_moves() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    written();
    static NOTICE: Node = Node::new();
    let text = String::from("original line");
    assert!(NOTICE.post_again(&text));
    let mut moved = Box::new(text);
    moved.replace_range(.., "replacement");
    assert!(!NOTICE.post_again(&moved));
    assert_eq!(written(), ["original line\n"]);
    assert!(!log_notice::pending());
}

#[test]
fn a_notice_waits_for_the_drain_after_its_source_is_dropped() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    written();
    static NOTICE: Node = Node::new();
    let text = String::from("queued line");
    assert!(NOTICE.post_again(&text));
    drop(text);
    assert!(log_notice::pending());
    assert_eq!(written(), ["queued line\n"]);
    assert!(!log_notice::pending());
    assert!(NOTICE.post_again("next line"));
    assert_eq!(written(), ["next line\n"]);
}

#[test]
fn a_long_line_is_cut_on_a_character_boundary_and_keeps_its_newline() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    written();
    static NOTICE: Node = Node::new();
    let prefix = "x".repeat(79);
    assert!(NOTICE.post_again(&format!("{prefix}é12345")));
    assert_eq!(written(), [format!("{prefix}\n")]);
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
    log_notice::record_suppressed_kthread_exit();
    assert_eq!(
        written(),
        [
            format!("{line}\n"),
            "[PREEMPT_FAULT reason=kthread_exit_suppressed exits=1]\n".into(),
        ]
    );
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
