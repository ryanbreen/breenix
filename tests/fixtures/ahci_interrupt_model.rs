// Compiled by ahci_interrupt_test.py with the driver's own `handle_interrupt`
// and the helpers it calls. The model is the HBA's two interrupt tiers (AHCI
// 1.3.1, 10.7) and one device that can act before any register access.
#![allow(dead_code, unexpected_cfgs)]

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

const MAX_PORTS: usize = 3;
const TOKEN: u32 = 41;
const BUSY: u32 = 0xd0;
const IDLE: u32 = 0x50;

#[derive(Clone, Copy, Default)]
struct Port {
    is: u32,
    ie: u32,
    ci: u32,
    tfd: u32,
    serr: u32,
}

/// What a device does to its port's registers, at once.
#[derive(Clone, Copy)]
struct Step {
    /// The register access before which it happens.
    at: usize,
    port: usize,
    set_is: u32,
    set_serr: u32,
    clear_ci: bool,
    tfd: Option<u32>,
}

#[derive(Default)]
struct Hba {
    ports: [Port; MAX_PORTS],
    is: u32,
    /// Messages sent and not yet taken. The interrupt controller merges them.
    messages: usize,
    accesses: usize,
    steps: Vec<Step>,
    completed: Vec<(usize, u32)>,
    /// PxIS bits the port sets again as soon as they are cleared.
    restless: u32,
}

impl Hba {
    /// 10.7.2.1: PxIS and PxIE set a sticky bit in IS, and each change of IS that
    /// does not clear all of it sends a message.
    fn settle(&mut self, before: u32) {
        for (index, port) in self.ports.iter_mut().enumerate() {
            // PCS, UFS, and PRCS show their PxSERR bits (3.3.5).
            for (serr, is) in [(1 << 26, PXIS_PCS), (1 << 25, PXIS_UFS), (1 << 16, PXIS_PRCS)] {
                port.is = if port.serr & serr != 0 { port.is | is } else { port.is & !is };
            }
            if port.is & port.ie != 0 {
                self.is |= 1 << index;
            }
        }
        if self.is != before && self.is != 0 {
            self.messages += 1;
        }
    }

    fn act(&mut self, due: impl Fn(&Step) -> bool) {
        while let Some(index) = self.steps.iter().position(&due) {
            let step = self.steps.remove(index);
            let port = &mut self.ports[step.port];
            port.tfd = step.tfd.unwrap_or(port.tfd);
            if step.clear_ci {
                port.ci = 0;
            }
            port.is |= step.set_is;
            port.serr |= step.set_serr;
            let before = self.is;
            self.settle(before);
        }
    }

    fn access(&mut self) {
        let now = self.accesses;
        self.act(|step| step.at <= now);
        self.accesses += 1;
    }
}

thread_local! {
    static HBA: RefCell<Hba> = RefCell::new(Hba::default());
}

fn hba_read(_: u64, register: usize) -> u32 {
    assert_eq!(register, HBA_IS);
    HBA.with_borrow_mut(|hba| {
        hba.access();
        hba.is
    })
}
fn hba_write(_: u64, register: usize, value: u32) {
    assert_eq!(register, HBA_IS);
    HBA.with_borrow_mut(|hba| {
        hba.access();
        let before = hba.is;
        hba.is &= !value;
        hba.settle(before);
    })
}
fn port_read(_: u64, port: usize, register: usize) -> u32 {
    HBA.with_borrow_mut(|hba| {
        hba.access();
        let port = &hba.ports[port];
        match register {
            PORT_CI => port.ci,
            PORT_IS => port.is,
            PORT_TFD => port.tfd,
            _ => panic!("the handler read port register {register:#x}"),
        }
    })
}
fn port_write(_: u64, port: usize, register: usize, value: u32) {
    HBA.with_borrow_mut(|hba| {
        hba.access();
        let before = hba.is;
        let restless = hba.restless;
        let port = &mut hba.ports[port];
        match register {
            PORT_IS => port.is = port.is & !value | restless,
            PORT_SERR => port.serr &= !value,
            _ => panic!("the handler wrote port register {register:#x}"),
        }
        hba.settle(before);
    })
}

static AHCI_IRQ: AtomicU32 = AtomicU32::new(0);
static AHCI_IRQ_EDGE: AtomicBool = AtomicBool::new(true);
static AHCI_ABAR: AtomicU64 = AtomicU64::new(1);
/// Port 2 is not implemented.
static AHCI_PORTS_IMPLEMENTED: AtomicU32 = AtomicU32::new(0b011);
static AHCI_ISR_COUNT: AtomicU32 = AtomicU32::new(0);
static AHCI_ISR_PORT_HIT: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static AHCI_ISR_STALE_ACK: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static AHCI_ISR_COMPLETE_HIT: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static AHCI_LAST_ISR_PORT1_IS: AtomicU32 = AtomicU32::new(0);
static AHCI_LAST_ISR_PORT1_CMD_NUM: AtomicU32 = AtomicU32::new(0);
static AHCI_LAST_ISR_COMPLETE_PORT: AtomicU32 = AtomicU32::new(0);
static AHCI_LAST_ISR_COMPLETE_CMD: AtomicU32 = AtomicU32::new(0);
static AHCI_LAST_ISR_COMPLETE_WAITER: AtomicU64 = AtomicU64::new(0);
static PORT_ACTIVE_MASK: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static PORT_ACTIVE_CMD_NUM: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static PORT_ACKED_ERRORS: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static PORT_ACKED_TFD: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static PORT_LINK_CHANGED: [AtomicBool; MAX_PORTS] = [const { AtomicBool::new(false) }; MAX_PORTS];
static PORT_POLL: [Lock; MAX_PORTS] = [const { Lock(Mutex::new(())) }; MAX_PORTS];
static AHCI_COMPLETIONS: [[Completion; 1]; MAX_PORTS] = [[Completion(0)], [Completion(1)], [Completion(2)]];

struct Lock(Mutex<()>);
impl Lock {
    fn try_lock(&self) -> Option<MutexGuard<'_, ()>> {
        self.0.try_lock().ok()
    }
}

struct Completion(usize);
impl Completion {
    fn waiter_tid(&self) -> u64 {
        26
    }
    /// The woken waiter issues the next command on the slot at once.
    fn complete(&self, token: u32) {
        HBA.with_borrow_mut(|hba| {
            hba.completed.push((self.0, token));
            if token == TOKEN {
                hba.ports[self.0].ci = 1;
                hba.ports[self.0].tfd = BUSY;
            }
        });
        if token == TOKEN {
            PORT_ACTIVE_CMD_NUM[self.0].store(TOKEN + 1, Ordering::Release);
            PORT_ACTIVE_MASK[self.0].store(1, Ordering::Release);
        }
    }
}

enum EventKind { IsrEntry, ReceiptDeferred, ReceiptRecorded }
fn trace_command_event(_: usize, _: u32, _: u8, _: EventKind, _: u32, _: u32, _: u32, _: u32) {}
fn trace_retirement(_: usize, _: u32, _: u8, _: u32, _: u32, _: u32, _: bool) {}

/// Both ports idle and enabled, and the interrupt registered.
fn reset(by_message: bool) {
    for port in 0..MAX_PORTS {
        for word in [&PORT_ACTIVE_MASK[port], &PORT_ACTIVE_CMD_NUM[port], &PORT_ACKED_ERRORS[port],
                     &PORT_ACKED_TFD[port], &AHCI_ISR_STALE_ACK[port]] {
            word.store(0, Ordering::Release);
        }
    }
    PORT_LINK_CHANGED[0].store(false, Ordering::Release);
    AHCI_IRQ.store(34, Ordering::Release);
    AHCI_IRQ_EDGE.store(by_message, Ordering::Release);
    HBA.with_borrow_mut(|hba| {
        *hba = Hba { ports: [Port { ie: PXIE_ENABLED, tfd: IDLE, ..Port::default() }; MAX_PORTS], ..Hba::default() };
    });
}

/// A command running on `port`, as `setup_cmd_slot0` leaves it.
fn issue(port: usize, token: u32) {
    PORT_ACTIVE_CMD_NUM[port].store(token, Ordering::Release);
    PORT_ACTIVE_MASK[port].store(1, Ordering::Release);
    HBA.with_borrow_mut(|hba| {
        hba.ports[port].ci = 1;
        hba.ports[port].tfd = BUSY;
    });
}

/// Deliver interrupts as the controller does until the device has finished and
/// none is left. `spare` runs the handler first, for another device's interrupt
/// or a message whose status is already gone.
fn deliver(by_message: bool, spare: bool) {
    if spare {
        handle_interrupt();
    }
    for _ in 0..20 {
        let pending = HBA.with_borrow_mut(|hba| {
            let pending = if by_message { core::mem::take(&mut hba.messages) != 0 } else { hba.is != 0 };
            if !pending && !hba.steps.is_empty() {
                hba.act(|_| true);
                return true;
            }
            pending
        });
        if !pending {
            return;
        }
        if by_message || HBA.with_borrow(|hba| hba.is != 0) {
            handle_interrupt();
        }
    }
    panic!("the interrupt never settled");
}

fn step(at: usize, port: usize) -> Step {
    Step { at, port, set_is: 0, set_serr: 0, clear_ci: false, tfd: None }
}

/// 5.3.8: the FIS updates PxTFD, then the HBA clears PxCI, then it sets PxIS.
fn completion(at: usize, gap: usize, port: usize, status: u32) -> Vec<Step> {
    vec![
        Step { tfd: Some(IDLE), ..step(at, port) },
        Step { clear_ci: true, ..step(at + gap, port) },
        Step { set_is: status, ..step(at + 2 * gap, port) },
    ]
}

fn assert_quiet(port: usize) {
    HBA.with_borrow(|hba| {
        assert_eq!(hba.is, 0, "a bit is left in IS");
        assert_eq!(hba.ports[port].is, 0, "a bit is left in PxIS");
    });
}

/// Every place a completion can fall among the handler's accesses.
fn sweep(run: impl Fn(bool, bool, usize, usize)) {
    for by_message in [true, false] {
        for spare in [true, false] {
            for gap in 0..4 {
                for at in 0..40 {
                    run(by_message, spare, gap, at);
                }
            }
        }
    }
}

#[test]
fn a_completion_at_any_access_is_delivered_once() {
    for status in [PXIS_DHRS, PXIS_PSS] {
        sweep(|by_message, spare, gap, at| {
            reset(by_message);
            issue(0, TOKEN);
            // An earlier status change brings the handler in while the command runs.
            HBA.with_borrow_mut(|hba| {
                hba.steps = completion(at, gap, 0, status);
                hba.ports[0].is = PXIS_DHRS;
                hba.settle(0);
            });
            deliver(by_message, spare);
            let case = format!("message {by_message}, spare {spare}, gap {gap}, at {at}");
            HBA.with_borrow(|hba| assert_eq!(hba.completed, [(0, TOKEN)], "{case}"));
            // The command issued on the slot meanwhile still runs.
            assert_eq!(PORT_ACTIVE_CMD_NUM[0].load(Ordering::Acquire), TOKEN + 1, "{case}");
            assert_eq!(PORT_ACTIVE_MASK[0].load(Ordering::Acquire), 1, "{case}");
            assert_eq!(PORT_ACKED_ERRORS[0].load(Ordering::Relaxed), 0, "{case}");
            assert_quiet(0);
        });
    }
}

#[test]
fn a_failed_command_ends_once_with_its_error_kept() {
    sweep(|by_message, spare, _, at| {
        reset(by_message);
        issue(0, TOKEN);
        // 6.2.2.1: the HBA stops, and PxCI stays set.
        HBA.with_borrow_mut(|hba| {
            hba.steps = vec![Step { set_is: PXIS_TFES | PXIS_DHRS, tfd: Some(0x51), ..step(at, 0) }];
            hba.ports[0].is = PXIS_DHRS;
            hba.settle(0);
        });
        deliver(by_message, spare);
        HBA.with_borrow(|hba| assert_eq!(hba.completed, [(0, TOKEN)], "at {at}"));
        assert_eq!(PORT_ACKED_ERRORS[0].load(Ordering::Relaxed), PXIS_TFES, "at {at}");
        assert_eq!(PORT_ACKED_TFD[0].load(Ordering::Relaxed), 0x51, "at {at}");
        assert_quiet(0);
    });
}

#[test]
fn a_lost_link_ends_the_command_and_is_cleared_through_its_source() {
    for (serr, status) in [(1 << 16, PXIS_PRCS), (1 << 26, PXIS_PCS)] {
        for by_message in [true, false] {
            reset(by_message);
            issue(0, TOKEN);
            HBA.with_borrow_mut(|hba| hba.steps = vec![Step { set_serr: serr, ..step(0, 0) }]);
            deliver(by_message, false);
            HBA.with_borrow(|hba| assert_eq!(hba.completed, [(0, TOKEN)]));
            assert_eq!(PORT_ACKED_ERRORS[0].load(Ordering::Relaxed), status);
            assert_quiet(0);
        }
    }
}

#[test]
fn a_link_change_on_an_idle_port_holds_back_commands_until_an_identify() {
    for serr in [1 << 16, 1 << 26] {
        for by_message in [true, false] {
            reset(by_message);
            assert_eq!(admit_command(0, false), Ok(()));
            HBA.with_borrow_mut(|hba| hba.steps = vec![Step { set_serr: serr, ..step(0, 0) }]);
            deliver(by_message, false);
            HBA.with_borrow(|hba| assert!(hba.completed.is_empty()));
            assert_quiet(0);
            // The status is gone, but the disk may be another one.
            assert!(admit_command(0, false).is_err());
            assert_eq!(admit_command(0, true), Ok(()));
            assert_eq!(admit_command(0, false), Ok(()));
        }
    }
}

#[test]
fn a_status_change_leaves_a_running_command_alone() {
    for by_message in [true, false] {
        reset(by_message);
        issue(0, TOKEN);
        // The last command's error can still show in PxTFD while the device is busy.
        HBA.with_borrow_mut(|hba| {
            hba.steps = vec![Step { set_is: PXIS_DHRS, tfd: Some(BUSY | 1), ..step(0, 0) }]
        });
        deliver(by_message, false);
        HBA.with_borrow(|hba| assert!(hba.completed.is_empty()));
        assert_eq!(PORT_ACTIVE_CMD_NUM[0].load(Ordering::Acquire), TOKEN);
        assert_eq!(PORT_ACKED_TFD[0].load(Ordering::Relaxed), 0);
        assert_quiet(0);
    }
}

#[test]
fn a_command_early_boot_polls_is_ended_without_a_wake() {
    for by_message in [true, false] {
        reset(by_message);
        issue(0, 0);
        HBA.with_borrow_mut(|hba| {
            hba.steps = vec![Step { set_is: PXIS_TFES, tfd: Some(0x51), ..step(0, 0) }]
        });
        deliver(by_message, false);
        HBA.with_borrow(|hba| assert!(hba.completed.is_empty()));
        // The poller looks for the cleared bit, and its receipt for the error.
        assert_eq!(PORT_ACTIVE_MASK[0].load(Ordering::Acquire), 0);
        assert_eq!(PORT_ACKED_ERRORS[0].load(Ordering::Relaxed), PXIS_TFES);
    }
}

#[test]
fn one_interrupt_serves_both_ports() {
    for by_message in [true, false] {
        reset(by_message);
        issue(0, TOKEN);
        issue(1, TOKEN + 100);
        HBA.with_borrow_mut(|hba| {
            hba.steps = completion(0, 0, 0, PXIS_DHRS);
            hba.steps.extend(completion(0, 0, 1, PXIS_DHRS));
            hba.act(|_| true);
        });
        handle_interrupt();
        HBA.with_borrow(|hba| assert_eq!(hba.completed, [(0, TOKEN), (1, TOKEN + 100)]));
        assert_quiet(1);
    }
}

#[test]
fn a_port_in_use_is_left_to_its_holder() {
    for by_message in [true, false] {
        reset(by_message);
        issue(0, TOKEN);
        HBA.with_borrow_mut(|hba| {
            hba.steps = completion(0, 0, 0, PXIS_DHRS);
            hba.act(|_| true);
        });
        let holder = PORT_POLL[0].try_lock().unwrap();
        handle_interrupt();
        drop(holder);
        HBA.with_borrow(|hba| {
            assert!(hba.completed.is_empty());
            assert_eq!(hba.ports[0].is, PXIS_DHRS);
            assert_eq!(hba.is, 1);
        });
        assert_eq!(PORT_ACTIVE_CMD_NUM[0].load(Ordering::Acquire), TOKEN);
    }
}

#[test]
fn a_global_bit_with_nothing_behind_it_is_acknowledged() {
    for by_message in [true, false] {
        reset(by_message);
        HBA.with_borrow_mut(|hba| hba.is = 1);
        handle_interrupt();
        assert_quiet(0);
        assert_eq!(AHCI_ISR_STALE_ACK[0].load(Ordering::Relaxed), 1);
    }
}

#[test]
fn a_wired_line_checks_status_the_global_register_does_not_show() {
    reset(false);
    issue(0, TOKEN);
    HBA.with_borrow_mut(|hba| {
        hba.ports[0].is = PXIS_DHRS;
        hba.ports[0].ci = 0;
        hba.ports[0].tfd = IDLE;
    });
    handle_interrupt();
    HBA.with_borrow(|hba| assert_eq!(hba.completed, [(0, TOKEN)]));
}

#[test]
fn a_port_that_never_settles_does_not_hold_the_processor() {
    reset(false);
    HBA.with_borrow_mut(|hba| {
        hba.restless = PXIS_DHRS;
        hba.ports[0].is = PXIS_DHRS;
        hba.settle(0);
    });
    handle_interrupt();
    HBA.with_borrow(|hba| assert!(hba.accesses < 100, "{} accesses", hba.accesses));
}

#[test]
fn nothing_is_touched_before_the_interrupt_is_registered() {
    for (irq, abar) in [(0, 1), (34, 0)] {
        reset(true);
        AHCI_IRQ.store(irq, Ordering::Release);
        AHCI_ABAR.store(abar, Ordering::Release);
        HBA.with_borrow_mut(|hba| hba.is = 1);
        handle_interrupt();
        AHCI_ABAR.store(1, Ordering::Release);
        HBA.with_borrow(|hba| assert_eq!(hba.accesses, 0));
    }
}
