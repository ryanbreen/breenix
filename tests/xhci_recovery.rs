//! Execute the driver's EP0 and device-reset orchestration with controlled
//! controller completions and attach outcomes.
extern crate alloc;
#[path = "../kernel/src/drivers/xhci/spec.rs"]
pub mod spec;
#[path = "../kernel/src/drivers/xhci/recovery.rs"]
mod recovery;
#[path = "../kernel/src/drivers/xhci/fault.rs"]
mod fault;
use std::collections::VecDeque;
use recovery::Attach;
use spec::Trb;

struct Controller {
    events: VecDeque<Trb>,
    submissions: usize,
    recovered: usize,
    cancelled: usize,
    retries: usize,
    retried: Vec<u8>,
    waits: Vec<Vec<u64>>,
}
fn event(pointer: u64, code: u8) -> Trb {
    Trb::new(32, pointer, (code as u32) << 24, (1 << 24) | (1 << 16))
}
impl Controller {
    fn new(events: Vec<Trb>) -> Self {
        Self { events: events.into(), submissions: 0, recovered: 0, cancelled: 0, retries: 0, retried: vec![], waits: vec![] }
    }
}
impl recovery::Control for Controller {
    fn slot(&self) -> u8 { 1 }
    fn submit(&mut self) -> Result<Vec<u64>, &'static str> {
        self.submissions += 1;
        let base = self.submissions as u64 * 0x100;
        Ok(vec![base, base + 16, base + 32])
    }
    fn wait(&mut self, pointers: &[u64]) -> Result<Trb, &'static str> {
        self.waits.push(pointers.to_vec());
        // The hardware adapter selects events the same way, preserving other
        // endpoints' input while synchronous EP0 waits run.
        let i = self.events.iter().position(|e| pointers.contains(&(e.parameter & !15)))
            .ok_or("MSI completion timed out")?;
        Ok(self.events.remove(i).unwrap())
    }
    fn recover(&mut self) -> Result<(), &'static str> { self.recovered += 1; Ok(()) }
    fn cancel(&mut self) -> Result<(), &'static str> { self.cancelled += 1; Ok(()) }
    fn retry(&mut self, event: Trb, attempt: u32, after_ns: u64) {
        self.retries += 1;
        self.retried.push(event.code());
        assert_eq!(attempt as usize, self.retries);
        assert_eq!(after_ns, spec::EP0_RETRY_NS);
    }
}
#[test]
fn short_read_retires_status_before_resend_and_preserves_input() {
    let input = Trb::new(32, 0x900, 1 << 24, (1 << 24) | (3 << 16));
    let mut c = Controller::new(vec![input, event(0x110, 13), event(0x120, 1), event(0x220, 1)]);
    assert_eq!(recovery::transfer(&mut c).unwrap().code(), 1);
    assert_eq!((c.submissions, c.recovered, c.retries), (2, 0, 1));
    assert_eq!(c.waits, [vec![0x100, 0x110, 0x120], vec![0x120], vec![0x200, 0x210, 0x220]]);
    assert_eq!(c.events, [input]);
}
#[test]
fn final_short_read_also_retires_status_and_keeps_attempt_limit() {
    let mut c = Controller::new((1..=3).flat_map(|n| [event(n * 0x100 + 16, 13), event(n * 0x100 + 32, 1)]).collect());
    assert_eq!(recovery::transfer(&mut c).unwrap().code(), 13);
    assert_eq!((c.submissions, c.recovered, c.retries), (3, 0, 2));
    assert!(c.events.is_empty());
    assert_eq!(c.waits.last().unwrap(), &[0x320]);
}
#[test]
fn repeated_stall_recovers_even_on_last_attempt() {
    let mut c = Controller::new(vec![event(0x100, 6), event(0x200, 6), event(0x300, 6)]);
    assert_eq!(recovery::transfer(&mut c).unwrap().code(), 6);
    assert_eq!((c.submissions, c.recovered, c.retries), (3, 3, 2));
}
#[test]
fn failed_status_after_short_read_is_recovered_and_sent_again() {
    for code in [3, 4, 6] {
        let mut c = Controller::new(vec![event(0x110, 13), event(0x120, code), event(0x220, 1)]);
        assert_eq!(recovery::transfer(&mut c).unwrap().code(), 1);
        assert_eq!((c.submissions, c.recovered, c.retries), (2, 1, 1));
        assert_eq!(c.retried, [code]);
        assert_eq!(c.waits, [vec![0x100, 0x110, 0x120], vec![0x120], vec![0x200, 0x210, 0x220]]);
    }
}
#[test]
fn failed_status_is_reported_in_place_of_the_short_read() {
    // Persisting to the last attempt: recovered each time, then reported.
    let mut c = Controller::new((1..=3).flat_map(|n| [event(n * 0x100 + 16, 13), event(n * 0x100 + 32, 6)]).collect());
    assert_eq!(recovery::transfer(&mut c).unwrap().code(), 6);
    assert_eq!((c.submissions, c.recovered, c.retries), (3, 3, 2));
    assert_eq!(c.retried, [6, 6]);
    // A completion code that does not halt EP0 is reported at once.
    let mut c = Controller::new(vec![event(0x110, 13), event(0x120, 5)]);
    assert_eq!(recovery::transfer(&mut c).unwrap().code(), 5);
    assert_eq!((c.submissions, c.recovered, c.retries), (1, 0, 0));
}
#[test]
fn mismatched_status_completion_is_an_error() {
    for flags in [(2 << 24) | (1 << 16), (1 << 24) | (3 << 16)] {
        let mut c = Controller::new(vec![event(0x110, 13), Trb::new(32, 0x120, 1 << 24, flags)]);
        assert_eq!(recovery::transfer(&mut c).unwrap_err(), "EP0 transfer identity mismatch");
        assert_eq!(c.submissions, 1);
    }
}
#[test]
fn missing_status_does_not_send_another_setup() {
    let mut c = Controller::new(vec![event(0x110, 13)]);
    assert_eq!(recovery::transfer(&mut c).unwrap_err(), "MSI completion timed out");
    assert_eq!((c.submissions, c.retries, c.cancelled), (1, 0, 1));
}

/// EP0 of a device that never answers some requests: the endpoint stays at the
/// first TD it has, and the ones queued behind it wait.
struct SilentDevice {
    queued: VecDeque<(u64, bool)>,
    submissions: u64,
    ignored: Vec<u64>,
}
impl recovery::Control for SilentDevice {
    fn slot(&self) -> u8 { 1 }
    fn submit(&mut self) -> Result<Vec<u64>, &'static str> {
        self.submissions += 1;
        self.queued.push_back((self.submissions * 0x100, !self.ignored.contains(&self.submissions)));
        Ok(vec![self.submissions * 0x100])
    }
    fn wait(&mut self, pointers: &[u64]) -> Result<Trb, &'static str> {
        match self.queued.front() {
            Some(&(at, true)) if pointers.contains(&at) => { self.queued.pop_front(); Ok(event(at, 1)) }
            _ => Err("MSI completion timed out"),
        }
    }
    fn recover(&mut self) -> Result<(), &'static str> { panic!("EP0 did not halt") }
    fn cancel(&mut self) -> Result<(), &'static str> { self.queued.clear(); Ok(()) }
    fn retry(&mut self, _: Trb, _: u32, _: u64) { panic!("nothing completed with an error") }
}
#[test]
fn a_request_after_an_unanswered_one_reaches_the_device() {
    let mut device = SilentDevice { queued: VecDeque::new(), submissions: 0, ignored: vec![2] };
    assert_eq!(recovery::transfer(&mut device).unwrap().code(), 1);
    assert_eq!(recovery::transfer(&mut device).unwrap_err(), "MSI completion timed out");
    assert_eq!(recovery::transfer(&mut device).unwrap().code(), 1);
}

/// Root ports, each empty or with a device that enumerates or does not.
struct Ports {
    devices: Vec<Option<bool>>,
    answers: bool,
    enumerated: Vec<u8>,
}
impl recovery::Ports for Ports {
    fn connected(&mut self, port: u8) -> bool { self.devices[port as usize - 1].is_some() }
    fn attach(&mut self, port: u8) -> bool {
        let usable = self.devices[port as usize - 1] == Some(true);
        if usable { self.enumerated.push(port); }
        usable
    }
    fn answers(&mut self) -> Result<(), &'static str> {
        if self.answers { Ok(()) } else { Err("MSI completion timed out") }
    }
}
#[test]
fn an_unusable_device_costs_only_its_own_port() {
    let devices = vec![None, Some(false), Some(true), None, Some(false), Some(true)];
    let mut ports = Ports { devices: devices.clone(), answers: true, enumerated: vec![] };
    assert_eq!(recovery::census(&mut ports, 6), Ok(4));
    assert_eq!(ports.enumerated, [3, 6]);
    // A controller that stopped answering serves nothing.
    let mut ports = Ports { devices, answers: false, enumerated: vec![] };
    assert_eq!(recovery::census(&mut ports, 6), Err("MSI completion timed out"));
}

/// A worker with a device on port 1 that connects again during each of its
/// attaches, and a keyboard that sends a report in the meantime.
#[derive(Default)]
struct Worker {
    ports: VecDeque<u8>,
    attached: Vec<u8>,
    waiting: usize,
    delivered: usize,
}
impl recovery::Events for Worker {
    fn next_port(&mut self) -> Option<u8> { self.ports.pop_front() }
    fn waiting(&self) -> &VecDeque<u8> { &self.ports }
    fn departed(&self, _: u8) -> bool { false }
    fn detach(&mut self, _: u8) { unreachable!() }
    fn port_changed(&mut self, port: u8) {
        self.attached.push(port);
        assert!(self.attached.len() <= 10, "port changes hold off input for ever");
        if port == 1 {
            for _ in 0..4 { recovery::queue_port(&mut self.ports, 1); }
        }
        self.waiting += 1;
    }
    fn deliver_input(&mut self) { self.delivered += std::mem::take(&mut self.waiting); }
}
#[test]
fn a_port_that_keeps_changing_leaves_input_and_other_ports_their_turn() {
    let mut worker = Worker { ports: [1, 2].into(), ..Default::default() };
    for turn in 1..=10 {
        recovery::dispatch(&mut worker);
        assert_eq!((worker.attached.len(), worker.delivered), (turn, turn));
    }
    assert_eq!(worker.attached[..3], [1, 2, 1]);
    assert_eq!(worker.ports, [1]);
}

/// Port changes come while the controller is served, which has no way to report
/// that memory ran out.
#[test]
fn a_change_of_every_port_takes_no_memory() {
    let mut waiting = recovery::port_queue().unwrap();
    let room = waiting.capacity();
    for port in (0..=u8::MAX).chain(0..=u8::MAX) { recovery::queue_port(&mut waiting, port); }
    assert_eq!((waiting.len(), waiting.capacity()), (256, room));
}

/// A worker with keyboards on ports 2, 3, and 4, each with a key held. Port 1's
/// attach takes longer than the time to the first repeat, and the keyboard on
/// port 2 is pulled out during it. The one on port 4, which has another change
/// waiting, is pulled out while port 2's is torn down.
#[derive(Default)]
struct HeldKeys {
    ports: VecDeque<u8>,
    connected: Vec<u8>,
    keyboards: Vec<u8>,
    attached: Vec<u8>,
}
impl HeldKeys {
    fn pull_out(&mut self, port: u8) {
        self.connected.retain(|&p| p != port);
        recovery::queue_port(&mut self.ports, port);
    }
}
impl recovery::Events for HeldKeys {
    fn next_port(&mut self) -> Option<u8> { self.ports.pop_front() }
    fn waiting(&self) -> &VecDeque<u8> { &self.ports }
    fn departed(&self, port: u8) -> bool { self.keyboards.contains(&port) && !self.connected.contains(&port) }
    fn detach(&mut self, port: u8) {
        self.keyboards.retain(|&p| p != port);
        if port == 2 { self.pull_out(4); }
    }
    fn port_changed(&mut self, port: u8) {
        if self.departed(port) { self.detach(port); }
        if port == 1 {
            self.attached.push(port);
            recovery::queue_port(&mut self.ports, 4);
            self.pull_out(2);
            recovery::queue_port(&mut self.ports, 1);
        }
    }
    fn deliver_input(&mut self) {}
}
#[test]
fn a_keyboard_that_left_during_another_ports_attach_repeats_no_key() {
    let mut worker = HeldKeys { ports: [1].into(), connected: vec![1, 2, 3, 4], keyboards: vec![2, 3, 4], ..Default::default() };
    recovery::dispatch(&mut worker);
    // The worker's next step repeats the held key of each keyboard it has.
    assert_eq!(worker.keyboards, [3]);
    // The attach that waits is still one for each turn.
    assert_eq!((worker.attached.as_slice(), worker.ports), ([1].as_slice(), [4, 2, 1].into()));
}

/// A root port whose attaches end as `outcomes` says, then `Refused`.
struct Port {
    connected: bool,
    outcomes: VecDeque<Attach>,
    resets: Vec<u32>,
}
impl Port {
    fn new(outcomes: Vec<Attach>) -> Self {
        Self { connected: true, outcomes: outcomes.into(), resets: vec![] }
    }
}
impl recovery::Port for Port {
    fn connected(&self) -> bool { self.connected }
    fn reset(&mut self, reset: u32) -> Attach {
        self.resets.push(reset);
        self.outcomes.pop_front().unwrap_or(Attach::Refused)
    }
}
#[test]
fn a_third_device_reset_is_refused() {
    let mut p = Port::new(vec![]);
    assert_eq!(recovery::reset_while_refused(&mut p, Attach::Refused, 0), recovery::DEVICE_RESETS);
    assert_eq!(p.resets, [1, 2]);
}
#[test]
fn resets_stop_once_settled_or_disconnected() {
    let mut p = Port::new(vec![]);
    assert_eq!(recovery::reset_while_refused(&mut p, Attach::Settled, 0), 0);
    let mut p = Port::new(vec![Attach::Settled]);
    assert_eq!(recovery::reset_while_refused(&mut p, Attach::Refused, 0), 1);
    assert_eq!(p.resets, [1]);
    let mut p = Port::new(vec![]);
    p.connected = false;
    assert_eq!(recovery::reset_while_refused(&mut p, Attach::Refused, 0), 0);
    assert!(p.resets.is_empty());
}
/// A device the census reset once has one reset left when its configuration
/// is refused: the census and configuration share one attach's budget.
#[test]
fn census_resets_count_against_the_configuration_budget() {
    let mut p = Port::new(vec![]);
    assert_eq!(recovery::reset_while_refused(&mut p, Attach::Refused, 1), recovery::DEVICE_RESETS);
    assert_eq!(p.resets, [2]);
    let mut p = Port::new(vec![]);
    assert_eq!(recovery::reset_while_refused(&mut p, Attach::Refused, recovery::DEVICE_RESETS), recovery::DEVICE_RESETS);
    assert!(p.resets.is_empty());
}
/// The reset-device exercise's two refusals use the whole budget: the
/// attach on the second reset is the one that configures the keyboard.
struct Exercise {
    fault: fault::Injection,
    resets: Vec<u32>,
}
impl recovery::Port for Exercise {
    fn connected(&self) -> bool { true }
    fn reset(&mut self, reset: u32) -> Attach {
        self.resets.push(reset);
        if self.fault.refuse_configuration(2) { Attach::Refused } else { Attach::Settled }
    }
}
#[test]
fn reset_device_exercise_configures_on_the_last_reset() {
    let mut e = Exercise { fault: fault::Injection::new(), resets: vec![] };
    e.fault.arm(fault::Mode::ResetDevice, 2);
    let first = if e.fault.refuse_configuration(2) { Attach::Refused } else { Attach::Settled };
    assert_eq!(recovery::reset_while_refused(&mut e, first, 0), 2);
    assert_eq!((e.resets.as_slice(), e.fault.refusals), ([1, 2].as_slice(), 2));
}

/// A device's attach, as `Controller::enumerate` and `Fresh` do it, with memory that is refused.
struct Fresh<'a> {
    memory: &'a Memory,
    /// The pages that the controller has been told of.
    pages: Vec<Page<'a>>,
    /// Who knows of the device.
    inventory: bool,
    programs: bool,
}
#[derive(Default)]
struct Memory {
    taken: std::cell::Cell<usize>,
    /// How many are still granted.
    left: std::cell::Cell<usize>,
}
struct Page<'a>(&'a Memory, usize);
impl Memory {
    fn take(&self, bytes: usize) -> Result<Page<'_>, &'static str> {
        self.left.set(self.left.get().checked_sub(1).ok_or("no room")?);
        let pages = bytes.div_ceil(4096);
        self.taken.set(self.taken.get() + pages);
        Ok(Page(self, pages))
    }
}
impl recovery::Pages for Page<'_> {
    fn give_back(self) {
        self.0.taken.set(self.0.taken.get() - self.1);
    }
}
impl recovery::Setup for Fresh<'_> {
    fn keyboard(&mut self) -> Result<(), Attach> { Ok(()) }
    fn others(&mut self) -> Result<(), &'static str> {
        self.pages.push(self.memory.take(4096)?);
        self.pages.push(self.memory.take(32768)?);
        Ok(())
    }
    fn publish(&mut self) -> Result<(), &'static str> {
        self.pages.push(self.memory.take(1)?);
        self.pages.push(self.memory.take(1)?);
        (self.inventory, self.programs) = (true, true);
        Ok(())
    }
    fn give_back(&mut self, _why: &'static str) -> Attach {
        assert!(!self.inventory && !self.programs, "nobody was told");
        self.pages.drain(..).for_each(recovery::Pages::give_back);
        Attach::Refused
    }
}

#[test]
fn a_device_that_is_refused_memory_leaves_nothing_behind() {
    const EACH: usize = 8;
    let memory = Memory::default();
    for round in 0..200 {
        let granted = round % (EACH + 1);
        memory.left.set(granted);
        let made = recovery::Untold::all([1024, 1056, 4096, 65536], |bytes| memory.take(bytes));
        assert_eq!(made.is_ok(), granted >= 4);
        let Ok(made) = made else {
            assert_eq!(memory.taken.get(), 0, "refused after {granted}");
            continue;
        };
        let pages = made.map(recovery::Untold::told).into();
        let mut device = Fresh { memory: &memory, pages, inventory: false, programs: false };
        let outcome = recovery::set_up(&mut device);
        assert_eq!((device.inventory, device.programs), (granted == EACH, granted == EACH));
        assert_eq!(outcome, if granted == EACH { Attach::Settled } else { Attach::Refused });
        // One that works has its pages until it is pulled out.
        assert_eq!(memory.taken.get(), if granted == EACH { 1 + 1 + 1 + 16 + 1 + 8 + 1 + 1 } else { 0 });
        device.pages.drain(..).for_each(recovery::Pages::give_back);
    }
    assert_eq!(memory.taken.get(), 0);
}

#[test]
fn an_unreclaimed_enumeration_stops_resets() {
    use recovery::EnumerationError::{Retry, Unreclaimed};
    let fatal = Unreclaimed("Disable Slot failed");
    assert_eq!(fatal.reason(), "Disable Slot failed");
    let mut p = Port::new(vec![]);
    assert_eq!(recovery::reset_while_refused(&mut p, fatal.outcome(), 0), 0);
    assert!(p.resets.is_empty());
    let mut p = Port::new(vec![fatal.outcome()]);
    assert_eq!(recovery::reset_while_refused(&mut p, Retry("Address Device failed").outcome(), 0), 1);
    assert_eq!(p.resets, [1]);
}
