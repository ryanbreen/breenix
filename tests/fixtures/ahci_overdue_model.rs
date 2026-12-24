// Compiled by ahci_overdue_retirement_test.py with the driver's own
// `retire_overdue_commands` and the helpers it calls (DEV-61(2b)).
#![allow(dead_code)]

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

const MAX_PORTS: usize = 2;
const SECOND: u64 = 1_000_000_000;
const ARMED_AT: u64 = 7 * SECOND;
const TOKEN: u32 = 78701;

struct Device {
    port_is: [u32; MAX_PORTS],
    ci: [u32; MAX_PORTS],
    tfd: [u32; MAX_PORTS],
    ie: [u32; MAX_PORTS],
    hba_is: u32,
    completed: Vec<(usize, u32)>,
    notices: Vec<String>,
    /// The model's notice records still hold lines the drain has not written out.
    records_busy: bool,
}

thread_local! {
    static MODEL: RefCell<Device> = const { RefCell::new(Device {
        port_is: [0; MAX_PORTS], ci: [0; MAX_PORTS], tfd: [0x50; MAX_PORTS], ie: [0; MAX_PORTS],
        hba_is: 0, completed: Vec::new(), notices: Vec::new(), records_busy: false,
    }) };
}

static AHCI_ABAR: AtomicU64 = AtomicU64::new(1);
static AHCI_PORTS_IMPLEMENTED: AtomicU32 = AtomicU32::new(1);
static PORT_ACTIVE_MASK: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static PORT_ACTIVE_CMD_NUM: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static PORT_ACKED_ERRORS: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static PORT_ACKED_TFD: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static PORT_IO_OWNER: [AtomicU64; MAX_PORTS] = [const { AtomicU64::new(0) }; MAX_PORTS];
static PORT_LINK_CHANGED: [AtomicBool; MAX_PORTS] = [const { AtomicBool::new(false) }; MAX_PORTS];
static PORT_POLL: [Lock; MAX_PORTS] = [const { Lock(Mutex::new(())) }; MAX_PORTS];
static LOST_NOTIFICATIONS: [Notice; MAX_PORTS] = [const { Notice }; MAX_PORTS];
static OVERDUE_NOTICES: [Notice; MAX_PORTS] = [const { Notice }; MAX_PORTS];
static STALL_NOTICES: [Notice; MAX_PORTS] = [const { Notice }; MAX_PORTS];
static AHCI_COMPLETIONS: [[Completion; 1]; MAX_PORTS] = [[Completion(0)], [Completion(1)]];

struct Lock(Mutex<()>);
impl Lock {
    fn try_lock(&self) -> Option<MutexGuard<'_, ()>> { self.0.try_lock().ok() }
}

struct Notice;
impl Notice {
    /// As `log_notice::Record::post_again`: a record whose last line is
    /// still waiting refuses the new one.
    fn post_again(&self, args: std::fmt::Arguments<'_>) -> bool {
        MODEL.with_borrow_mut(|device| {
            if device.records_busy {
                return false;
            }
            device.notices.push(args.to_string());
            true
        })
    }
}

struct Completion(usize);
impl Completion {
    fn complete(&self, token: u32) {
        MODEL.with_borrow_mut(|device| device.completed.push((self.0, token)));
    }
}

enum EventKind { Timeout }
fn trace_command_event(_: usize, _: u32, _: u8, _: EventKind, _: u32, _: u32, _: u32, _: u32) {}

fn hba_read(_: u64, register: usize) -> u32 {
    assert_eq!(register, HBA_IS);
    MODEL.with_borrow(|device| device.hba_is)
}
fn hba_write(_: u64, register: usize, value: u32) {
    assert_eq!(register, HBA_IS);
    MODEL.with_borrow_mut(|device| device.hba_is &= !value);
}
fn port_read(_: u64, port: usize, register: usize) -> u32 {
    MODEL.with_borrow(|device| match register {
        PORT_CI => device.ci[port],
        PORT_IS => device.port_is[port],
        PORT_TFD => device.tfd[port],
        PORT_IE => device.ie[port],
        _ => panic!("unmodelled port register {register:#x}"),
    })
}
fn port_write(_: u64, port: usize, register: usize, value: u32) {
    MODEL.with_borrow_mut(|device| match register {
        // AHCI 1.3.1, 3.3.5: PxIS bits are write-one-to-clear.
        PORT_IS => device.port_is[port] &= !value,
        PORT_SERR => {}
        _ => panic!("the overdue scan wrote port register {register:#x}"),
    })
}

/// Each test starts from an idle port: the harness runs them one at a time
/// on one thread, and the driver's state is global.
fn reset() {
    for port in 0..MAX_PORTS {
        for word in [&PORT_ACTIVE_MASK[port], &PORT_ACTIVE_CMD_NUM[port], &PORT_ACKED_ERRORS[port],
                     &PORT_ACKED_TFD[port], &PORT_OVERDUE_REPORTED[port]] {
            word.store(0, Ordering::Release);
        }
        for word in [&PORT_IO_OWNER[port], &PORT_ARMED_AT_NS[port], &PORT_OWNED_SINCE_NS[port],
                     &PORT_STALL_REPORTED[port]] {
            word.store(0, Ordering::Release);
        }
    }
    MODEL.with_borrow_mut(|device| {
        *device = Device {
            port_is: [0; MAX_PORTS], ci: [0; MAX_PORTS], tfd: [0x50; MAX_PORTS], ie: [0; MAX_PORTS],
            hba_is: 0, completed: Vec::new(), notices: Vec::new(), records_busy: false,
        };
    });
}

/// The R240 capture's state: slot 0 finished (CI 0, TFD 0x50) and its D2H
/// FIS latched in PxIS, but PxIE 0, so the HBA sent no message.
fn arm_lost_completion() {
    reset();
    PORT_ACTIVE_MASK[0].store(1, Ordering::Release);
    PORT_ACTIVE_CMD_NUM[0].store(TOKEN, Ordering::Release);
    PORT_ARMED_AT_NS[0].store(ARMED_AT, Ordering::Release);
    MODEL.with_borrow_mut(|device| {
        device.port_is[0] = PXIS_DHRS;
        device.ci[0] = 0;
        device.tfd[0] = 0x50;
        device.hba_is = 1;
    });
}

fn due() -> u64 {
    ARMED_AT + AHCI_TIMEOUT_SECS * SECOND + OVERDUE_GRACE_NS
}

fn notices() -> Vec<String> {
    MODEL.with_borrow(|device| device.notices.clone())
}

#[test]
fn a_lost_completion_is_retired_once_its_deadline_passes() {
    arm_lost_completion();
    // Still inside the waiter's own deadline and the grace: the waiter's
    // timeout is the first to act.
    assert_eq!(retire_overdue_commands(due() - 1), 0);
    assert_eq!(PORT_ACTIVE_CMD_NUM[0].load(Ordering::Acquire), TOKEN);
    assert!(MODEL.with_borrow(|device| device.completed.is_empty()));

    assert_eq!(retire_overdue_commands(due()), 1);
    MODEL.with_borrow(|device| {
        assert_eq!(device.completed, vec![(0, TOKEN)]);
        assert_eq!(device.port_is[0], 0, "the latched status is acknowledged");
        assert_eq!(device.hba_is, 0, "the port's global status bit is acknowledged");
    });
    assert_eq!(PORT_ACTIVE_CMD_NUM[0].load(Ordering::Acquire), 0);
    assert_eq!(PORT_ACTIVE_MASK[0].load(Ordering::Acquire) & 1, 0);
    let lost = notices();
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert!(lost[0].starts_with("AHCI_LOST_NOTIFICATION port=0 token=78701 "), "{lost:?}");

    // Retired once: a later pass finds no armed command.
    assert_eq!(retire_overdue_commands(due() + 10 * SECOND), 0);
    assert_eq!(notices().len(), 1);
}

#[test]
fn a_command_still_running_is_reported_once_and_left_armed() {
    arm_lost_completion();
    MODEL.with_borrow_mut(|device| {
        device.ci[0] = 1;
        device.port_is[0] = 0;
        device.tfd[0] = 0xd0;
    });
    assert_eq!(retire_overdue_commands(due()), 0);
    assert_eq!(retire_overdue_commands(due() + 3 * SECOND), 0);
    // The command may still DMA: only its owner stops and resets the port.
    assert_eq!(PORT_ACTIVE_CMD_NUM[0].load(Ordering::Acquire), TOKEN);
    assert_eq!(PORT_ACTIVE_MASK[0].load(Ordering::Acquire) & 1, 1);
    assert!(MODEL.with_borrow(|device| device.completed.is_empty()));
    let overdue = notices();
    assert_eq!(overdue.len(), 1, "{overdue:?}");
    assert!(overdue[0].starts_with("AHCI_COMMAND_OVERDUE port=0 token=78701 age_ms=6000 "), "{overdue:?}");
}

#[test]
fn an_error_is_retired_with_its_status_kept_for_the_receipt() {
    arm_lost_completion();
    MODEL.with_borrow_mut(|device| {
        device.ci[0] = 1;
        device.port_is[0] = PXIS_TFES | PXIS_DHRS;
        device.tfd[0] = 0x51;
    });
    assert_eq!(retire_overdue_commands(due()), 1);
    // The waiter's CommandReceipt reads these, so the error is not lost
    // with the acknowledged PxIS.
    assert_ne!(PORT_ACKED_ERRORS[0].load(Ordering::Relaxed) & PXIS_TFES, 0);
    assert_eq!(PORT_ACKED_TFD[0].load(Ordering::Relaxed), 0x51);
}

#[test]
fn an_owner_holding_the_port_too_long_is_reported_once() {
    reset();
    PORT_IO_OWNER[0].store(26, Ordering::Release);
    PORT_OWNED_SINCE_NS[0].store(ARMED_AT, Ordering::Release);
    assert_eq!(retire_overdue_commands(ARMED_AT + OWNER_STALL_NS - 1), 0);
    assert!(notices().is_empty());
    assert_eq!(retire_overdue_commands(ARMED_AT + OWNER_STALL_NS), 0);
    assert_eq!(retire_overdue_commands(ARMED_AT + OWNER_STALL_NS + 5 * SECOND), 0);
    let stalled = notices();
    assert_eq!(stalled.len(), 1, "{stalled:?}");
    assert!(stalled[0].starts_with("AHCI_PORT_OWNER_STALLED port=0 owner=26 age_ms=15000"), "{stalled:?}");
}

#[test]
fn a_newer_command_is_not_taken_for_the_overdue_one() {
    arm_lost_completion();
    // The owner retired TOKEN and issued its successor just now.
    PORT_ACTIVE_CMD_NUM[0].store(TOKEN + 1, Ordering::Release);
    PORT_ARMED_AT_NS[0].store(due(), Ordering::Release);
    assert_eq!(retire_overdue_commands(due()), 0);
    assert_eq!(PORT_ACTIVE_CMD_NUM[0].load(Ordering::Acquire), TOKEN + 1);
    assert!(MODEL.with_borrow(|device| device.completed.is_empty()));
}

#[test]
fn a_report_its_busy_record_refuses_is_posted_on_a_later_pass() {
    arm_lost_completion();
    MODEL.with_borrow_mut(|device| {
        device.ci[0] = 1;
        device.port_is[0] = 0;
        device.tfd[0] = 0xd0;
    });
    PORT_IO_OWNER[0].store(26, Ordering::Release);
    PORT_OWNED_SINCE_NS[0].store(ARMED_AT, Ordering::Release);
    let stalled_at = ARMED_AT + OWNER_STALL_NS;
    // The drain has not yet written out the records' last lines.
    MODEL.with_borrow_mut(|device| device.records_busy = true);
    assert_eq!(retire_overdue_commands(stalled_at), 0);
    assert!(notices().is_empty());
    MODEL.with_borrow_mut(|device| device.records_busy = false);
    assert_eq!(retire_overdue_commands(stalled_at + SECOND), 0);
    assert_eq!(retire_overdue_commands(stalled_at + 2 * SECOND), 0);
    let reports = notices();
    assert_eq!(reports.len(), 2, "{reports:?}");
    assert!(reports[0].starts_with("AHCI_PORT_OWNER_STALLED port=0 owner=26 age_ms=16000"), "{reports:?}");
    assert!(reports[1].starts_with("AHCI_COMMAND_OVERDUE port=0 token=78701 age_ms=16000 "), "{reports:?}");
}
