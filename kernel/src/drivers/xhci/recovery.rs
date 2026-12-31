//! EP0 and device-reset orchestration, xHCI 1.2 4.6.8, 4.10.1.1 and
//! 4.10.2.1; USB 2.0 9.2.6. The hardware adapters and host tests execute
//! these same sequences.
use super::spec::{self, Trb};
use alloc::{collections::VecDeque, vec::Vec};

/// Device resets one attach may use when configuration is still refused
/// after EP0 recovery (4.10.2.1.2).
pub(super) const DEVICE_RESETS: u32 = 2;

pub(super) trait Control {
    fn slot(&self) -> u8;
    fn submit(&mut self) -> Result<Vec<u64>, &'static str>;
    fn wait(&mut self, pointers: &[u64]) -> Result<Trb, &'static str>;
    fn recover(&mut self) -> Result<(), &'static str>;
    /// Take an unanswered request back from EP0, which is still at its TDs.
    fn cancel(&mut self) -> Result<(), &'static str>;
    fn retry(&mut self, event: Trb, attempt: u32, after_ns: u64);
}

fn identity(event: Trb, slot: u8) -> Result<(), &'static str> {
    if event.kind() != 32 || event.slot() != slot || (event.control >> 16) & 31 != 1 {
        return Err("EP0 transfer identity mismatch");
    }
    Ok(())
}

/// The completion of one of `pointers`. EP0 works on a request until the device
/// answers it or fails it (USB 2.0 8.4.5 has it answer NAK for as long as it
/// likes), and what is queued behind waits, so a request whose time is up is
/// taken back.
fn answer(control: &mut impl Control, pointers: &[u64]) -> Result<Trb, &'static str> {
    control.wait(pointers).map_err(|error| match control.cancel() {
        Ok(()) => error,
        Err(reason) => reason,
    })
}

pub(super) fn transfer(control: &mut impl Control) -> Result<Trb, &'static str> {
    for attempt in 1..=spec::EP0_ATTEMPTS {
        let pointers = control.submit()?;
        let mut event = answer(control, &pointers)?;
        identity(event, control.slot())?;
        if event.code() == 13 {
            // A short Data TD does not halt EP0; the xHC goes on to the Status
            // TD (4.10.1.1). Retire Status even on the final attempt before
            // returning or reusing the ring. A failed Status is this attempt's
            // outcome: recovered and sent again like any other completion
            // (4.10.2.1), and the one reported when no attempt is left.
            let status = *pointers.last().ok_or("EP0 transfer has no Status TD")?;
            if event.parameter & !15 != status {
                let done = answer(control, &[status])?;
                identity(done, control.slot())?;
                if done.code() != 1 {
                    event = done;
                }
            }
        }
        let after_ns = match spec::ep0_next(event.code(), attempt) {
            spec::Ep0Next::Done | spec::Ep0Next::Fail => return Ok(event),
            spec::Ep0Next::RecoverAndFail => {
                control.recover()?;
                return Ok(event);
            }
            spec::Ep0Next::Retry { after_ns } => {
                control.recover()?;
                after_ns
            }
            spec::Ep0Next::Resend { after_ns } => after_ns,
        };
        control.retry(event, attempt, after_ns);
    }
    Err("EP0 attempt limit exceeded")
}

/// How one enumerate-and-configure attempt on a port ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Attach {
    /// Configured, not a boot keyboard, or not resettable (its slot stayed
    /// with the controller).
    Settled,
    /// Enumeration or configuration failed and the slot was given back.
    Refused,
}

/// Enumeration may retry only after its slot is known to be returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EnumerationError {
    Retry(&'static str),
    Unreclaimed(&'static str),
}
impl EnumerationError {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Retry(reason) | Self::Unreclaimed(reason) => reason,
        }
    }
    pub(super) fn outcome(self) -> Attach {
        match self {
            Self::Retry(_) => Attach::Refused,
            Self::Unreclaimed(_) => Attach::Settled,
        }
    }
}

/// Memory that a controller can be told of.
pub(super) trait Pages {
    fn give_back(self);
}

/// The owner of pages that the controller was not told of. They go back with it, on every way
/// out, unless `told` takes them: from then on the controller's slot has them, and they go back
/// after the slot does.
pub(super) struct Untold<P: Pages>(Option<P>);

impl<P: Pages> Untold<P> {
    /// One for each of `sizes`, or none.
    pub(super) fn all<const N: usize, E>(
        sizes: [usize; N], mut make: impl FnMut(usize) -> Result<P, E>,
    ) -> Result<[Self; N], E> {
        let mut made = [const { Self(None) }; N];
        for (own, size) in made.iter_mut().zip(sizes) {
            own.0 = Some(make(size)?);
        }
        Ok(made)
    }

    pub(super) fn told(mut self) -> P {
        self.0.take().expect("only `told` takes them, and once")
    }
}

impl<P: Pages> Drop for Untold<P> {
    fn drop(&mut self) {
        if let Some(pages) = self.0.take() {
            pages.give_back();
        }
    }
}

/// What an enumerated device needs before anybody knows of it.
pub(super) trait Setup {
    /// Its boot keyboard, if it has one. A device that fails here is given back, and the error
    /// is how that ended.
    fn keyboard(&mut self) -> Result<(), Attach>;
    /// What else the kernel drives.
    fn others(&mut self) -> Result<(), &'static str>;
    /// Tell everybody, or after an error nobody.
    fn publish(&mut self) -> Result<(), &'static str>;
    /// Take back all that was set up, with the slot.
    fn give_back(&mut self, why: &'static str) -> Attach;
}

/// Set up a device and publish it, or leave nothing of it behind.
pub(super) fn set_up(device: &mut impl Setup) -> Attach {
    if let Err(outcome) = device.keyboard() {
        return outcome;
    }
    match device.others().and_then(|()| device.publish()) {
        Ok(()) => Attach::Settled,
        Err(error) => device.give_back(error),
    }
}

/// The root ports, for the census.
pub(super) trait Ports {
    fn connected(&mut self, port: u8) -> bool;
    /// Enumerate the device on `port`, resetting it when that fails. False
    /// when it is still not enumerated.
    fn attach(&mut self, port: u8) -> bool;
    /// Whether the controller still completes a command.
    fn answers(&mut self) -> Result<(), &'static str>;
}

/// Enumerate the devices on ports 1 to `count`, and return how many ports are
/// connected. A device that stays unusable costs only its own port, unless the
/// controller stopped answering with it.
pub(super) fn census(ports: &mut impl Ports, count: u8) -> Result<u32, &'static str> {
    let mut connected = 0;
    for port in 1..=count {
        if ports.connected(port) {
            connected += 1;
            if !ports.attach(port) {
                ports.answers()?;
            }
        }
    }
    Ok(connected)
}

/// The worker's waiting events, for `dispatch`.
pub(super) trait Events {
    fn next_port(&mut self) -> Option<u8>;
    /// The ports whose change waits.
    fn waiting(&self) -> &VecDeque<u8>;
    /// Whether `port` still has a device that left it or was replaced there.
    fn departed(&self, port: u8) -> bool;
    /// Give up the device on `port`. The port's change goes on waiting, and
    /// what connected there is attached on its turn.
    fn detach(&mut self, port: u8);
    /// Act on a change of `port`. An attach waits for the controller, so more
    /// events arrive meanwhile, of input and of ports.
    fn port_changed(&mut self, port: u8);
    fn deliver_input(&mut self);
}

/// Act on one port's change, then deliver the input that is waiting. A device
/// that connects again and again during its own attach has the next change
/// waiting each time, so the devices that work get their turn between two.
/// Only an attach waits for its port's turn: a device that left goes at once,
/// because a key it held would repeat.
pub(super) fn dispatch(events: &mut impl Events) {
    if let Some(port) = events.next_port() {
        events.port_changed(port);
    }
    // Another device can leave during a detach, so look again after each one.
    while let Some(port) = events.waiting().iter().copied().find(|&port| events.departed(port)) {
        events.detach(port);
    }
    events.deliver_input();
}

/// A queue with room for each port number, so that `queue_port` needs no memory.
pub(super) fn port_queue() -> Result<VecDeque<u8>, alloc::collections::TryReserveError> {
    let mut waiting = VecDeque::new();
    waiting.try_reserve_exact(1 << u8::BITS)?;
    Ok(waiting)
}

/// Queue a change of `port`. What changed stays latched in its PORTSC, so a port
/// waits once however often it changes.
pub(super) fn queue_port(waiting: &mut VecDeque<u8>, port: u8) {
    if !waiting.contains(&port) {
        waiting.push_back(port);
    }
}

pub(super) trait Port {
    fn connected(&self) -> bool;
    /// Reset the device and enumerate and configure it again; `reset`
    /// counts from 1.
    fn reset(&mut self, reset: u32) -> Attach;
}

/// After a refused attach, reset the device and attach it again while it is
/// connected, until the attach has used `DEVICE_RESETS` resets, `used` of
/// them before this call (the census's, for a device configured after it).
/// Returns the attach's resets, `used` included.
pub(super) fn reset_while_refused(port: &mut impl Port, first: Attach, used: u32) -> u32 {
    let (mut outcome, mut resets) = (first, used);
    while outcome == Attach::Refused && resets < DEVICE_RESETS && port.connected() {
        resets += 1;
        outcome = port.reset(resets);
    }
    resets
}
