//! The maintenance thread of each port of a network card but the BCM5720's, whose
//! driver has threads of its own (`drivers::bcm5720`). It keeps what the stack knows
//! of the port's link, and runs the port's DHCP client where its address comes from
//! DHCP (`net::uses_dhcp`).
//!
//! The cards tell of a change of their link by an interrupt (`ports::link_changed`),
//! so the thread sleeps until one comes, until the client's next deadline
//! (`dhcp::next_turn`), or until a request or a change of the interface. One port
//! waits for no other: each has its own thread. A VirtIO card on the PCI bus with
//! messages tells this driver only of its frames, so its link is read once a second.
//!
//! ARM64's e1000 is polled: VMware's ARM64 platform has no GICv2m frame, and
//! Breenix drives neither a GICv3 ITS nor legacy INTx routing, so the card there
//! raises no interrupt; AHCI and xHCI poll on VMware for the same reason. Without
//! one, a frame from outside the VM sat in the receive ring until an unrelated NetRx
//! raise (a loopback send, say) drained it, and a DNS reply was read only after the
//! resolver had given up. The thread checks the ring once per timer tick and
//! raises NetRx when a frame is waiting, so delivery takes the softirq path an
//! interrupt-driven NIC takes. A VirtIO card on ARM64's PCI bus that has got no
//! message is polled the same way.

use core::sync::atomic::{AtomicBool, Ordering};

use super::interface::{Link, MAX_PORTS};
use super::ports::{self, Card};
#[cfg(target_arch = "x86_64")]
use crate::drivers::virtio::net_legacy as net_pci;
#[cfg(target_arch = "aarch64")]
use crate::drivers::virtio::net_pci;
use crate::task::kthread;
use crate::task::nudge::{self, Nudge};
#[cfg(target_arch = "aarch64")]
use crate::drivers::e1000;
#[cfg(target_arch = "aarch64")]
use crate::task::deferred_work::{post_deferred, DeferredKind};
#[cfg(target_arch = "aarch64")]
use crate::task::scheduler;

/// The least time between two turns of a port's thread.
const TURN_NS: u64 = 100_000_000;
/// How often a link is read that no interrupt tells of.
const LINK_NS: u64 = 1_000_000_000;

static WORKERS: [Nudge; MAX_PORTS] = [const { Nudge::new() }; MAX_PORTS];
const NAMES: [&str; MAX_PORTS] = ["knet0", "knet1", "knet2", "knet3", "knet4"];

static STARTED: AtomicBool = AtomicBool::new(false);

/// Give the thread of `link` a turn: there is a request for its DHCP client, or its
/// link changed. Interrupt handlers do. The threads that poll their card (ARM64's
/// `polled`, the BCM5720) see it by themselves.
pub(crate) fn wake_dhcp_worker(link: Link) {
    if let Some(worker) = link.port().and_then(|port| WORKERS.get(port)) {
        worker.raise();
    }
}

/// Start the threads.
pub fn init_rx_poll() {
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    for link in ports::links() {
        #[cfg(target_arch = "x86_64")]
        if let Some(Card::Bcm5720(_)) = ports::card(link) {
            continue;
        }
        start_worker(link);
    }
}

/// Start the thread of the port `link`. The bond's stays when the bond goes, and is that
/// of the next one.
pub(super) fn start_worker(link: Link) {
    let Some(name) = link.port().and_then(|port| NAMES.get(port)) else { return };
    if let Err(error) = kthread::kthread_run(move || port_worker(link), name) {
        crate::serial_println!("[net] failed to start {}: {:?}", name, error);
    }
}

/// Whether a frame waits in the card of `link`, if the card has no interrupt to tell
/// of it.
#[cfg(target_arch = "aarch64")]
fn polled(link: Link) -> Option<bool> {
    match ports::card(link)? {
        Card::E1000(unit) => Some(e1000::can_receive(unit.into())),
        Card::VirtioPci(unit) => {
            let unit = usize::from(unit);
            net_pci::get_irq(unit).is_none().then(|| net_pci::rx_used_pending(unit))
        }
        Card::VirtioMmio(_) | Card::Bond => None,
    }
}

fn port_worker(link: Link) {
    let worker = link.port().and_then(|port| WORKERS.get(port));
    let Some(sleeper) = worker.and_then(Nudge::sleeper) else { return };
    loop {
        sleeper.lower();
        let soonest = nudge::now_ns().saturating_add(TURN_NS);
        #[cfg(target_arch = "aarch64")]
        if let Some(waiting) = polled(link) {
            if waiting {
                post_deferred(DeferredKind::NetRx);
            }
            look(link);
            sleep_one_tick();
            continue;
        }
        let next = look(link);
        let next = match ports::card(link) {
            Some(Card::VirtioPci(unit)) if net_pci::link_is_silent(unit.into()) => {
                let look = nudge::now_ns().saturating_add(LINK_NS);
                Some(next.map_or(look, |next| next.min(look)))
            }
            _ => next,
        };
        sleeper.rest(soonest, next);
    }
}

/// Look at the link, at the card's PHY, and at the DHCP client. Returns when one of them
/// next has something to do. The PHY comes first, since the client's turn can last for
/// seconds: who asks for the speed has it as soon as there is a link.
fn look(link: Link) -> Option<u64> {
    let linked = ports::driver_link_up(link);
    ports::set_linked(link, linked);
    let phy = ports::tend(link);
    [phy, take_turn(link, linked)].into_iter().flatten().min()
}

/// Give the DHCP client of a port a turn. Returns when that next has something to do.
fn take_turn(link: Link, linked: bool) -> Option<u64> {
    if ports::is_bonded(link) {
        return None;
    }
    if !super::uses_dhcp(link) {
        if linked {
            super::try_gateway(link);
        }
        return None;
    }
    super::dhcp::maintain(link, ports::mac(link)?, linked);
    super::dhcp::next_turn(link)
}

/// Block on the timer for one tick: the block/yield/halt sequence of
/// `sys_nanosleep` and the dispatch census thread's `sleep_one_interval`.
#[cfg(target_arch = "aarch64")]
pub(super) fn sleep_one_tick() {
    use crate::task::thread::ThreadState;

    let Some(tid) = scheduler::current_thread_id() else {
        crate::arch_halt_with_interrupts();
        return;
    };
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    let wake_at = seconds
        .saturating_mul(1_000_000_000)
        .saturating_add(nanos)
        .saturating_add(crate::time::timer::MS_PER_TICK * 1_000_000);
    scheduler::with_current(|sched| sched.block_current_for_timer(wake_at));
    scheduler::yield_current();

    loop {
        crate::arch_halt_while_blocked();
        if scheduler::thread_state(tid) != Some(ThreadState::BlockedOnTimer) {
            break;
        }
    }
}
