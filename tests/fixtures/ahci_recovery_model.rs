// Compiled by ahci_recovery_test.py with the driver's own recovery and stop
// functions. The model is one port of the HBA (AHCI 1.3.1, 3.3) and its disk.
#![allow(dead_code, unexpected_cfgs)]

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard};

const MAX_PORTS: usize = 1;
/// PxSERR.DIAG.N and DIAG.X, the sources of PxIS.PRCS and PCS (3.3.5). The model has
/// its own, so that a wrong bit in the driver shows.
const SERR_N: u32 = 1 << 16;
const SERR_X: u32 = 1 << 26;

#[derive(Default)]
struct Hba {
    is: u32,
    ie: u32,
    cmd: u32,
    serr: u32,
    sctl: u32,
    /// The disk on the port, and the one the driver identified.
    disk: u32,
    identified: u32,
    resets: usize,
    /// PxCMD bits that stay set whatever the driver clears.
    stuck: u32,
    /// The link changes as the driver clears ST.
    change_at_stop: bool,
    /// This disk replaces the one on the port right after the driver reads PxIS.
    next_disk: Option<u32>,
    now: u64,
}

impl Hba {
    fn port_is(&self) -> u32 {
        let from = |source, status| if self.serr & source != 0 { status } else { 0 };
        self.is | from(SERR_N, PXIS_PRCS) | from(SERR_X, PXIS_PCS)
    }
    /// CR follows ST, and FR follows FRE (3.3.7).
    fn command(&self) -> u32 {
        let from = |enable, running| if self.cmd & enable != 0 { running } else { 0 };
        self.cmd | from(PORT_CMD_ST, PORT_CMD_CR) | from(PORT_CMD_FRE, PORT_CMD_FR) | self.stuck
    }
}

thread_local! {
    static HBA: RefCell<Hba> = RefCell::new(Hba::default());
}

fn hba_write(_: u64, register: usize, _: u32) {
    assert_eq!(register, HBA_IS);
}
fn port_read(_: u64, _: usize, register: usize) -> u32 {
    HBA.with_borrow_mut(|hba| match register {
        PORT_IS => {
            let status = hba.port_is();
            if let Some(disk) = hba.next_disk.take() {
                hba.disk = disk;
                hba.serr |= SERR_N | SERR_X;
            }
            status
        }
        PORT_CMD => hba.command(),
        PORT_TFD => 0x50,
        PORT_SSTS => SSTS_DET_PRESENT,
        PORT_SCTL => hba.sctl,
        PORT_SERR => hba.serr,
        PORT_SACT | PORT_CI => 0,
        _ => panic!("the driver read port register {register:#x}"),
    })
}
fn port_write(_: u64, _: usize, register: usize, value: u32) {
    HBA.with_borrow_mut(|hba| match register {
        PORT_IS => hba.is &= !value,
        PORT_IE => hba.ie = value,
        PORT_CMD => {
            if value & PORT_CMD_ST != 0 {
                assert_eq!(hba.command() & PORT_CMD_CR, 0, "ST set while the engine runs (10.3.1)");
            }
            if value & PORT_CMD_FRE == 0 {
                assert_eq!(hba.command() & PORT_CMD_CR, 0, "FRE cleared while the engine runs (10.3.2)");
            }
            if hba.change_at_stop && value & PORT_CMD_ST == 0 {
                hba.change_at_stop = false;
                hba.serr |= SERR_N;
            }
            hba.cmd = value & (PORT_CMD_ST | PORT_CMD_FRE);
        }
        PORT_SERR => hba.serr &= !value,
        PORT_SCTL => {
            // A COMRESET brings the link up again, which PxSERR records (10.4.2).
            if value & SCTL_DET_MASK == SCTL_DET_COMRESET {
                hba.resets += 1;
                hba.serr |= SERR_N | SERR_X;
            }
            hba.sctl = value;
        }
        _ => panic!("the driver wrote port register {register:#x}"),
    })
}
fn read_cntpct() -> u64 {
    HBA.with_borrow_mut(|hba| {
        hba.now += 1;
        hba.now
    })
}
/// Coarse, so that a wait of seconds takes a few thousand looks.
fn read_cntpct_and_freq() -> (u64, u64) {
    (read_cntpct(), 1000)
}

static PORT_POLL: [Lock; MAX_PORTS] = [const { Lock(Mutex::new(())) }; MAX_PORTS];
static PORT_LINK_CHANGED: [AtomicBool; MAX_PORTS] = [const { AtomicBool::new(false) }; MAX_PORTS];
static PORT_RECOVERY: [AtomicU8; MAX_PORTS] = [const { AtomicU8::new(PORT_READY) }; MAX_PORTS];
static PORT_ACTIVE_MASK: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];
static PORT_ACTIVE_CMD_NUM: [AtomicU32; MAX_PORTS] = [const { AtomicU32::new(0) }; MAX_PORTS];

struct Lock(Mutex<()>);
impl Lock {
    fn lock(&self) -> MutexGuard<'_, ()> {
        self.0.try_lock().expect("the port's status lock is taken twice")
    }
}

macro_rules! serial_println {
    ($($argument:tt)*) => { let _ = format!($($argument)*); };
}
pub(crate) use serial_println;

fn arch_interrupts_enabled() -> bool {
    true
}
fn defer_port_recovery(_: u64, _: usize, _: u8) {
    panic!("a caller that may wait gave its recovery away")
}
/// The driver issues an IDENTIFY, and compares the disk that answers.
fn revalidate_after_reset(_: u64, port: usize) -> Result<(), &'static str> {
    admit_command(port, true)?;
    HBA.with_borrow(|hba| if hba.disk == hba.identified { Ok(()) } else { Err("another disk") })
}

struct Port {
    abar_virt: u64,
}

/// A port with an identified disk and no command.
fn idle_port() {
    PORT_RECOVERY[0].store(PORT_READY, Ordering::Release);
    PORT_LINK_CHANGED[0].store(false, Ordering::Release);
    HBA.set(Hba { cmd: PORT_CMD_ST | PORT_CMD_FRE, ie: PXIE_ENABLED, disk: 1, identified: 1, ..Hba::default() });
}

/// The disk goes, and `disk` comes. The interrupt handler acknowledges both changes.
fn replace_disk(disk: u32) {
    HBA.with_borrow_mut(|hba| {
        hba.disk = disk;
        hba.serr |= SERR_N | SERR_X;
    });
    ack_port_interrupt(1, 0, port_read(1, 0, PORT_IS));
    assert_eq!(port_read(1, 0, PORT_IS), 0);
}

#[test]
fn another_disk_on_an_idle_port_gets_no_command() {
    idle_port();
    assert_eq!(admit_command(0, false), Ok(()));
    replace_disk(2);
    assert!(admit_command(0, false).is_err());
    assert!(ensure_port_ready(1, 0).is_err());
    assert_eq!(PORT_RECOVERY[0].load(Ordering::Acquire), PORT_OFFLINE);
    assert!(ensure_port_ready(1, 0).is_err(), "the port stays offline");
    HBA.with_borrow(|hba| assert_eq!((hba.resets, hba.cmd & PORT_CMD_ST, hba.ie), (1, 0, 0)));
}

#[test]
fn the_same_disk_is_used_again_once_it_has_answered() {
    idle_port();
    replace_disk(1);
    assert_eq!(ensure_port_ready(1, 0), Ok(()));
    assert_eq!(PORT_RECOVERY[0].load(Ordering::Acquire), PORT_READY);
    assert_eq!(admit_command(0, false), Ok(()));
    HBA.with_borrow(|hba| {
        assert_eq!((hba.resets, hba.ie), (1, PXIE_ENABLED));
        assert_ne!(hba.cmd & PORT_CMD_ST, 0);
    });
    assert_eq!(ensure_port_ready(1, 0), Ok(()));
    HBA.with_borrow(|hba| assert_eq!(hba.resets, 1, "one change is settled once"));
}

#[test]
fn a_link_change_during_a_recovery_without_a_reset_is_not_lost() {
    for disk in [1, 2] {
        idle_port();
        HBA.with_borrow_mut(|hba| {
            hba.change_at_stop = true;
            hba.disk = disk;
        });
        // A command failed with the link up, which needs no reset.
        recover_failed_command(1, 0, false);
        assert_eq!(PORT_RECOVERY[0].load(Ordering::Acquire), PORT_RESET_REQUIRED);
        assert_eq!(ensure_port_ready(1, 0).is_ok(), disk == 1);
        HBA.with_borrow(|hba| assert_eq!(hba.resets, 1));
    }
}

#[test]
fn a_disk_replaced_as_the_status_is_cleared_is_noticed() {
    for disk in [1, 2] {
        idle_port();
        HBA.with_borrow_mut(|hba| hba.next_disk = Some(disk));
        recover_failed_command(1, 0, false);
        assert!(admit_command(0, false).is_err());
        assert_eq!(PORT_RECOVERY[0].load(Ordering::Acquire), PORT_RESET_REQUIRED);
        assert_eq!(ensure_port_ready(1, 0).is_ok(), disk == 1);
        HBA.with_borrow(|hba| assert_eq!(hba.resets, 1));
    }
}

#[test]
fn a_failed_command_with_a_steady_link_needs_no_reset() {
    idle_port();
    recover_failed_command(1, 0, false);
    assert_eq!(ensure_port_ready(1, 0), Ok(()));
    HBA.with_borrow(|hba| assert_eq!(hba.resets, 0));
}

#[test]
fn a_port_reports_an_engine_that_does_not_stop() {
    for (stuck, stopped) in [(0, true), (PORT_CMD_CR, false), (PORT_CMD_FR, false)] {
        idle_port();
        HBA.with_borrow_mut(|hba| hba.stuck = stuck);
        assert_eq!(Port { abar_virt: 1 }.stop_cmd(0).is_ok(), stopped, "stuck {stuck:#x}");
        // Reception goes on for a command engine that still runs.
        HBA.with_borrow(|hba| assert_eq!(hba.cmd & PORT_CMD_FRE != 0, stuck == PORT_CMD_CR));
    }
}
