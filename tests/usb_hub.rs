//! What the driver does at the ports of a hub (`kernel/src/drivers/xhci/ports.rs`), with hubs
//! that are made up from USB 2.0, chapter 11, and devices that behave badly.

#[allow(dead_code)] // The speeds are the driver's.
#[path = "../kernel/src/drivers/xhci/ports.rs"]
mod ports;

use ports::{Ask, Attached, Ports, State, BUDGET, CONNECTED, ENABLED, FAILURES, HUB_OVER_CURRENT};
use ports::{MOST, NO_ROOM, OVER_CURRENT, PORT_ENABLE, PORT_POWER, PORT_RESET, POWER, RESETTING, TRIES};
use std::collections::{BTreeMap, BTreeSet};

const MS: u64 = 1_000_000;
const SECOND: u64 = 1000 * MS;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Works,
    /// It answers no request.
    Silent,
    /// It answers, and the driver can do nothing with it.
    Refuses,
    /// The controller does not give its slot back.
    Stuck,
    /// It takes too much current as long as it has any.
    Greedy,
    /// The hub does not end its reset.
    Endless,
}

#[derive(Clone, Copy)]
struct Plugged {
    kind: Kind,
    /// Its address, 0 from the reset on.
    address: u8,
}

#[derive(Clone, Copy, Default)]
struct Socket {
    device: Option<Plugged>,
    status: u32,
    reset_ends: u64,
}

/// How a request to reset a port ends badly.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    /// The hub resets the port, and its answer is lost.
    After,
    /// The hub does nothing.
    Before,
}

/// A hub, and the driver's side of it.
struct Made {
    /// The next requests for a reset that end badly.
    cuts: Vec<Cut>,
    /// It reports no change until then.
    says_from: u64,
    /// The driver has no memory for a request until then.
    full_until: u64,
    /// How long a reset takes that no request ends, not even the one that disables the port.
    stubborn: Option<u64>,
    ports: Option<Ports>,
    sockets: Vec<Socket>,
    shared: bool,
    /// Its own status and changes, as a port has them.
    own: u32,
    dead: bool,
}

#[derive(Default)]
struct World {
    now: u64,
    hubs: Vec<Made>,
    /// The addresses that the controller has given out.
    addresses: BTreeSet<u8>,
    /// What the driver uses, and its address.
    in_use: BTreeMap<(usize, u8), u8>,
    notes: Vec<(usize, u8, String)>,
    steps: usize,
}

/// One hub of the world.
struct At<'a>(&'a mut World, usize);

impl World {
    fn new(hubs: &[(u8, bool)]) -> Self {
        let mut world = Self::default();
        for (count, shared) in hubs {
            let ports = Ports::new(*count, *shared, 100 * MS, 0);
            let sockets = vec![Socket::default(); usize::from(*count) + 1];
            let (cuts, stubborn) = (vec![], None);
            let own = 0;
            world.hubs.push(Made {
                cuts, says_from: 0, full_until: 0, stubborn, ports: Some(ports), sockets, shared: *shared, own, dead: false,
            });
        }
        world
    }

    fn plug(&mut self, hub: usize, port: u8, kind: Kind) {
        let socket = &mut self.hubs[hub].sockets[usize::from(port)];
        socket.device = Some(Plugged { kind, address: 0 });
        if socket.status & POWER != 0 {
            socket.status |= CONNECTED | CONNECTED << 16;
        }
        self.currents(hub);
    }

    fn pull(&mut self, hub: usize, port: u8) {
        let socket = &mut self.hubs[hub].sockets[usize::from(port)];
        socket.device = None;
        if socket.status & CONNECTED != 0 {
            socket.status = socket.status & !(CONNECTED | ENABLED | RESETTING) | CONNECTED << 16;
        }
        self.currents(hub);
    }

    /// A fault of the port, after which it is disabled (11.8.1).
    fn fault(&mut self, hub: usize, port: u8) {
        let socket = &mut self.hubs[hub].sockets[usize::from(port)];
        assert_ne!(socket.status & ENABLED, 0);
        socket.status = socket.status & !ENABLED | ENABLED << 16;
    }

    /// Switch off what has too much current (11.12.5). With its power gone the device takes
    /// none, and the current is right again when it is pulled out.
    fn currents(&mut self, hub: usize) {
        let made = &mut self.hubs[hub];
        for port in 1..made.sockets.len() {
            let socket = &mut made.sockets[port];
            let greedy = socket.device.is_some_and(|device| device.kind == Kind::Greedy);
            let is_over = socket.status & OVER_CURRENT != 0;
            if greedy && socket.status & POWER != 0 {
                socket.status = OVER_CURRENT | OVER_CURRENT << 16;
                if made.shared {
                    for other in made.sockets.iter_mut().skip(1).filter(|other| other.status & POWER != 0) {
                        other.status = 0;
                    }
                }
            } else if is_over && !greedy {
                socket.status = OVER_CURRENT << 16;
            }
        }
    }

    /// Too much current for the hub as a whole, or not any more.
    fn hub_over(&mut self, hub: usize, over: bool) {
        self.hubs[hub].own = if over { HUB_OVER_CURRENT } else { 0 } | HUB_OVER_CURRENT << 16;
        if over {
            self.hubs[hub].sockets.iter_mut().for_each(|socket| socket.status = 0);
        }
    }

    /// The hubs say what has changed, once all that they said was looked at.
    fn report(&mut self) {
        let now = self.now;
        for made in &mut self.hubs {
            for socket in made.sockets.iter_mut().filter(|socket| socket.status & RESETTING != 0) {
                if socket.reset_ends <= now {
                    socket.status = socket.status & !RESETTING | ENABLED | RESETTING << 16;
                }
            }
            let ports = made.sockets.iter().enumerate().skip(1).filter(|(_, socket)| socket.status >> 16 != 0);
            let bits = ports.fold(u16::from(made.own >> 16 != 0), |bits, (port, _)| bits | 1 << port);
            let speaks = !made.dead && made.says_from <= now;
            if let Some(ports) = made.ports.as_mut().filter(|ports| !ports.has_news() && speaks) {
                ports.tell(bits, now);
            }
        }
    }

    /// One turn of the worker's loop. False when there is nothing to do now.
    fn turn(&mut self) -> bool {
        self.report();
        let hubs = self.hubs.iter().enumerate().filter_map(|(hub, made)| Some((hub, made.ports.as_ref()?)));
        let Some(turn) = ports::next(hubs, self.now) else { return false };
        self.steps += 1;
        let _ = ports::step(&mut At(self, turn.hub), turn.port, turn.free);
        if self.hubs[turn.hub].ports.as_ref().is_some_and(|ports| ports.is_lost()) {
            // The driver gives the hub up, and what is behind it hears nothing any more.
            self.hubs[turn.hub].ports = None;
            self.hubs[turn.hub].sockets.iter_mut().for_each(|socket| socket.status = 0);
            for port in 0..=MOST {
                if let Some(address) = self.in_use.remove(&(turn.hub, port)) {
                    self.addresses.remove(&address);
                }
            }
        }
        true
    }

    /// Go on for `ns`, and return how many turns it took.
    fn run(&mut self, ns: u64) -> usize {
        let (end, before) = (self.now + ns, self.steps);
        while self.now < end {
            if !self.turn() {
                self.now += MS;
            }
        }
        self.steps - before
    }

    /// What the driver does when a device in use gives errors.
    fn driver_ends(&mut self, hub: usize, port: u8) {
        ports::Hub::detach(&mut At(self, hub), port, "interrupt-IN recovery failed");
    }

    /// The failures that were counted.
    fn failures(&self) -> usize {
        self.notes.iter().filter(|(_, _, what)| !what.starts_with("not used") && !what.contains("current")).count()
    }

    fn state(&self, hub: usize, port: u8) -> State {
        self.hubs[hub].ports.as_ref().unwrap().state(port)
    }

    fn is_in_use(&self, hub: usize, port: u8) -> bool {
        let there = self.in_use.contains_key(&(hub, port));
        assert_eq!(there, matches!(self.state(hub, port), State::InUse { .. }), "port {port}");
        there
    }

    fn status(&self, hub: usize, port: u8) -> u32 {
        self.hubs[hub].sockets[usize::from(port)].status
    }

    /// The devices that hear packets for `address`.
    fn hearing(&self, address: u8) -> Vec<(usize, u8)> {
        let mut all = Vec::new();
        for (hub, made) in self.hubs.iter().enumerate() {
            for (port, socket) in made.sockets.iter().enumerate() {
                if socket.status & ENABLED != 0 && socket.device.is_some_and(|own| own.address == address) {
                    all.push((hub, port as u8));
                }
            }
        }
        all
    }
}

impl At<'_> {
    fn socket(&mut self, port: u8) -> &mut Socket {
        &mut self.0.hubs[self.1].sockets[usize::from(port)]
    }

    /// The driver gives the address back, once the device does not hear it any more.
    fn give_back(&mut self, port: u8) {
        ports::silence(self, port);
        let address = self.socket(port).device.map(|own| own.address);
        let heard = address.filter(|address| self.0.hearing(*address).contains(&(self.1, port)));
        assert!(heard.is_none() || self.0.hubs[self.1].dead, "port {port} still hears");
    }
}

impl ports::Hub for At<'_> {
    fn now(&self) -> u64 {
        self.0.now
    }

    fn ports(&mut self) -> Option<&mut Ports> {
        self.0.hubs[self.1].ports.as_mut()
    }

    fn request(&mut self, ask: Ask) -> Result<u32, &'static str> {
        if self.0.hubs[self.1].dead {
            self.0.now += SECOND;
            return Err("no answer");
        }
        self.0.now += MS / 4;
        let now = self.0.now;
        if now < self.0.hubs[self.1].full_until {
            return Err(NO_ROOM);
        }
        let stubborn = self.0.hubs[self.1].stubborn;
        let cuts = &mut self.0.hubs[self.1].cuts;
        let cut = if matches!(ask, Ask::Set(_, PORT_RESET)) { cuts.pop() } else { None };
        match ask {
            _ if cut == Some(Cut::Before) => {}
            Ask::Status(0) => return Ok(self.0.hubs[self.1].own),
            Ask::Clear(0, feature) => self.0.hubs[self.1].own &= !(1 << 16 << feature),
            Ask::Status(port) => return Ok(self.socket(port).status),
            Ask::Set(port, PORT_POWER) => {
                let hub_is_over = self.0.hubs[self.1].own & HUB_OVER_CURRENT != 0;
                let socket = self.socket(port);
                assert!(socket.status & OVER_CURRENT == 0 && !hub_is_over, "power too early");
                socket.status |= POWER;
                if socket.device.is_some() {
                    socket.status |= CONNECTED | CONNECTED << 16;
                }
                let hub = self.1;
                self.0.currents(hub);
            }
            Ask::Set(port, PORT_RESET) => {
                let resetting = |socket: &Socket| socket.status & RESETTING != 0;
                let socket = self.socket(port);
                if let Some(device) = socket.device.as_mut().filter(|_| socket.status & CONNECTED != 0) {
                    device.address = 0;
                    let took = stubborn.unwrap_or(if device.kind == Kind::Endless { 800 } else { 15 });
                    (socket.status, socket.reset_ends) = (socket.status & !ENABLED | RESETTING, now + took * MS);
                }
                let hubs = &self.0.hubs;
                let all = hubs.iter().flat_map(|made| &made.sockets).filter(|own| resetting(own)).count();
                assert!(all <= 1, "{all} ports in a reset");
            }
            Ask::Clear(port, PORT_ENABLE) => {
                let socket = self.socket(port);
                socket.status &= if stubborn.is_some() { !ENABLED } else { !(ENABLED | RESETTING) };
            }
            Ask::Clear(port, feature @ 16..=20) => self.socket(port).status &= !(1 << feature),
            _ => panic!("{ask:?}"),
        }
        if cut.is_some() { Err("no answer") } else { Ok(0) }
    }

    fn attach(&mut self, port: u8, limit: u64) -> Attached {
        assert!(limit - self.0.now <= BUDGET);
        let Some(Plugged { kind, .. }) = self.socket(port).device else {
            self.give_back(port);
            return Attached::Fails;
        };
        assert_eq!(self.0.hearing(0), [(self.1, port)], "two devices at address 0");
        let address = (1..).find(|address| !self.0.addresses.contains(address)).unwrap();
        assert_eq!(self.0.hearing(address), [], "two devices at address {address}");
        self.0.addresses.insert(address);
        self.socket(port).device.as_mut().unwrap().address = address;
        self.0.now = match kind {
            Kind::Silent => limit.min(self.0.now + 3 * SECOND),
            _ => self.0.now + 30 * MS,
        };
        match kind {
            Kind::Works => {
                self.0.in_use.insert((self.1, port), address);
                return Attached::Works;
            }
            Kind::Stuck => return Attached::Never,
            _ => {}
        }
        self.give_back(port);
        self.0.addresses.remove(&address);
        Attached::Fails
    }

    fn detach(&mut self, port: u8, _why: &str) {
        self.give_back(port);
        let address = self.0.in_use.remove(&(self.1, port)).unwrap();
        assert!(self.0.addresses.remove(&address));
        // The driver says so whoever asked for it.
        ports::gave_up(self, port);
    }

    fn note(&mut self, port: u8, what: &str) {
        self.0.notes.push((self.1, port, what.into()));
    }
}

#[test]
fn a_device_is_plugged_in_and_out() {
    let mut world = World::new(&[(4, false)]);
    assert_eq!(world.state(0, 2), State::NoPower);
    world.run(300 * MS);
    for port in 1..=4 {
        assert_eq!((world.state(0, port), world.status(0, port)), (State::Empty, POWER));
    }
    assert!(world.hubs[0].ports.as_ref().unwrap().is_settled());
    assert_eq!(world.run(60 * SECOND), 0, "nothing to do, and nothing done");
    world.plug(0, 2, Kind::Works);
    world.run(50 * MS);
    assert!(matches!(world.state(0, 2), State::Settling { .. }));
    world.run(55 * MS);
    assert!(matches!(world.state(0, 2), State::Resetting { .. }));
    world.run(100 * MS);
    assert!(world.is_in_use(0, 2));
    assert_eq!(world.run(60 * SECOND), 0);
    world.pull(0, 2);
    world.run(10 * MS);
    assert_eq!(world.state(0, 2), State::Empty);
    assert!(world.addresses.is_empty() && world.notes.is_empty(), "{:?}", world.notes);
}

#[test]
fn a_plug_that_bounces_gets_a_limit_and_a_pause() {
    let mut world = World::new(&[(1, false)]);
    world.run(300 * MS);
    world.plug(0, 1, Kind::Works);
    // The contact opens for less than a look, so that the status always says connected.
    for _ in 0..15 {
        world.run(60 * MS);
        world.hubs[0].sockets[1].status |= CONNECTED << 16;
        assert!(matches!(world.state(0, 1), State::Settling { .. }));
    }
    world.run(300 * MS);
    assert!(world.is_in_use(0, 1), "once it stays");
    let mut world = World::new(&[(1, false)]);
    world.run(300 * MS);
    world.plug(0, 1, Kind::Works);
    let mut took = 0;
    while world.state(0, 1) != State::GivenUp {
        world.run(60 * MS);
        world.hubs[0].sockets[1].status |= CONNECTED << 16;
        took += 60;
        assert!(took < 10_000);
        assert!(!world.is_in_use(0, 1));
    }
    assert_eq!(world.status(0, 1) & ENABLED, 0);
}

#[test]
fn a_device_that_fails_has_three_tries_and_is_silenced() {
    for kind in [Kind::Silent, Kind::Refuses, Kind::Endless, Kind::Stuck] {
        let mut world = World::new(&[(2, false)]);
        world.plug(0, 1, kind);
        world.run(20 * SECOND);
        assert_eq!((world.state(0, 1), world.status(0, 1)), (State::GivenUp, POWER | CONNECTED), "{kind:?}");
        let tries = world.notes.iter().filter(|(_, _, what)| !what.starts_with("not used")).count();
        // A silent one has used up its time before the third try.
        let expected = match kind { Kind::Stuck => 1, Kind::Silent => 2, _ => usize::from(TRIES) };
        assert_eq!(tries, expected, "{kind:?}: {:?}", world.notes);
        assert_eq!(world.run(60 * SECOND), 0, "{kind:?} is left alone");
        // The next one gets the address that the first one had.
        world.plug(0, 2, Kind::Works);
        world.run(SECOND);
        assert!(world.is_in_use(0, 2));
        // Another one in its place is new, also if the hub says only that something changed.
        world.pull(0, 1);
        world.plug(0, 1, Kind::Works);
        world.run(SECOND);
        assert!(world.is_in_use(0, 1), "{kind:?}");
    }
}

#[test]
fn a_silent_device_does_not_hold_up_the_others() {
    let mut world = World::new(&[(4, false), (4, false)]);
    for port in 1..=3 {
        world.plug(0, port, Kind::Silent);
    }
    world.plug(1, 4, Kind::Works);
    world.plug(0, 4, Kind::Works);
    // Each silent one has one request at most before both that work.
    world.run(11 * SECOND);
    assert!(world.is_in_use(0, 4) && world.is_in_use(1, 4));
    // Later ones wait for no more than the one that is on its way.
    world.run(20 * SECOND);
    world.pull(0, 1);
    world.plug(0, 1, Kind::Silent);
    world.run(200 * MS);
    world.plug(1, 1, Kind::Works);
    world.run(4 * SECOND);
    assert!(world.is_in_use(1, 1));
}

#[test]
fn a_port_that_lost_its_device_tries_again_and_not_for_ever() {
    let mut world = World::new(&[(1, false)]);
    world.plug(0, 1, Kind::Works);
    world.run(SECOND);
    let mut waited = Vec::new();
    for round in 1..=TRIES {
        assert!(world.is_in_use(0, 1), "{round}");
        world.fault(0, 1);
        let from = world.now;
        world.run(10 * MS);
        assert!(!world.is_in_use(0, 1));
        while world.now < from + SECOND && !world.is_in_use(0, 1) {
            world.run(MS);
        }
        waited.push(world.now - from);
    }
    assert_eq!(world.state(0, 1), State::GivenUp);
    assert!(waited[1] > waited[0] + 150 * MS, "the pause grows: {waited:?}");
    // One that worked for long has all its tries.
    world.pull(0, 1);
    world.plug(0, 1, Kind::Works);
    for _ in 0..10 {
        world.run(12 * SECOND);
        assert!(world.is_in_use(0, 1));
        world.fault(0, 1);
    }
}

#[test]
fn a_fault_that_the_driver_sees_too_is_one_failure() {
    // A keyboard is asked every few milliseconds, and the hub up to 256 ms later.
    for (driver, hub_says) in [(0, 0), (0, 5), (0, 120), (0, 205), (0, 256), (0, 400), (3, 0), (90, 0)] {
        let mut world = World::new(&[(2, false)]);
        world.plug(0, 1, Kind::Works);
        world.run(SECOND);
        for round in 1..=TRIES {
            assert!(world.is_in_use(0, 1), "{driver} {hub_says} {round}");
            world.fault(0, 1);
            world.hubs[0].says_from = world.now + hub_says * MS;
            world.run(driver * MS);
            // The hub can have been first.
            if world.in_use.contains_key(&(0, 1)) {
                world.driver_ends(0, 1);
            }
            assert!(!world.is_in_use(0, 1));
            world.run(SECOND);
            assert_eq!(world.failures(), usize::from(round), "{driver} {hub_says}: {:?}", world.notes);
        }
        assert_eq!((world.state(0, 1), world.status(0, 1)), (State::GivenUp, POWER | CONNECTED));
        assert_eq!(world.run(60 * SECOND), 0);
        world.pull(0, 1);
        world.plug(0, 1, Kind::Works);
        world.run(SECOND);
        assert!(world.is_in_use(0, 1));
        // One that worked for long has all its tries.
        for _ in 0..10 {
            world.run(12 * SECOND);
            assert!(world.is_in_use(0, 1));
            world.driver_ends(0, 1);
        }
    }
}

#[test]
fn a_reset_whose_request_ends_badly_is_a_reset() {
    for cut in [Cut::After, Cut::Before] {
        for cuts in 1..=4 {
            let mut world = World::new(&[(2, false), (2, false)]);
            for hub in 0..2 {
                world.hubs[hub].cuts = vec![cut; cuts];
                for port in 1..=2 {
                    world.plug(hub, port, Kind::Works);
                }
            }
            // `request` and `attach` look for a second one at address 0.
            world.run(8 * SECOND);
            assert_eq!(world.in_use.len(), 4, "{cut:?} {cuts}: {:?}", world.notes);
            assert_eq!(world.failures(), if cut == Cut::After { 0 } else { 2 * cuts }, "{:?}", world.notes);
        }
    }
}

#[test]
fn a_plug_that_bounces_during_its_reset_is_silenced_first() {
    for moment in [RESETTING, ENABLED] {
        for stubborn in [None, Some(60)] {
            let mut world = World::new(&[(2, false)]);
            world.hubs[0].stubborn = stubborn;
            world.plug(0, 1, Kind::Works);
            world.plug(0, 2, Kind::Works);
            while world.status(0, 1) & moment == 0 {
                if !world.turn() {
                    world.now += MS;
                }
                world.report();
            }
            assert!(matches!(world.state(0, 1), State::Resetting { .. }));
            world.hubs[0].sockets[1].status |= CONNECTED << 16;
            world.run(SECOND);
            assert!(world.is_in_use(0, 1) && world.is_in_use(0, 2), "{moment} {stubborn:?}: {:?}", world.notes);
            assert_eq!(world.failures(), 0, "a plug that bounces is no failure");
        }
    }
}

#[test]
fn a_hub_that_does_not_end_a_reset_is_given_up() {
    // The first ends it late, and the port is disabled then.
    for (took, stays) in [(800, true), (20_000, false)] {
        let mut world = World::new(&[(2, false), (1, false)]);
        world.hubs[0].stubborn = Some(took);
        world.plug(0, 1, Kind::Works);
        world.run(300 * MS);
        world.plug(1, 1, Kind::Works);
        world.run(20 * SECOND);
        assert!(world.is_in_use(1, 1), "{took}");
        assert_eq!(world.hubs[0].ports.is_some(), stays, "{took}: {:?}", world.notes);
        if stays {
            assert_eq!((world.state(0, 1), world.status(0, 1)), (State::GivenUp, POWER | CONNECTED));
            assert_eq!(world.failures(), usize::from(TRIES));
        }
    }
}

#[test]
fn a_hub_is_not_blamed_for_a_full_memory() {
    let mut world = World::new(&[(2, false)]);
    world.plug(0, 1, Kind::Works);
    world.run(SECOND);
    world.plug(0, 2, Kind::Works);
    world.hubs[0].full_until = world.now + 3 * SECOND;
    let steps = world.run(3 * SECOND);
    assert!((10..40).contains(&steps), "asked again, and not all the time: {steps}");
    assert!(world.is_in_use(0, 1));
    world.run(SECOND);
    assert!(world.is_in_use(0, 1) && world.is_in_use(0, 2));
}

#[test]
fn too_much_current_that_is_over_already_took_the_power_from_all() {
    let mut world = World::new(&[(2, true)]);
    world.plug(0, 1, Kind::Works);
    world.run(SECOND);
    // Only the port with the fault says so.
    world.hubs[0].sockets[1].status = 0;
    world.hubs[0].sockets[2].status = OVER_CURRENT << 16;
    world.run(10 * MS);
    assert!(!world.is_in_use(0, 1));
    world.run(SECOND);
    assert!(world.is_in_use(0, 1));
}

#[test]
fn power_comes_back_after_too_much_current() {
    for shared in [false, true] {
        let mut world = World::new(&[(3, shared)]);
        world.plug(0, 1, Kind::Works);
        world.run(SECOND);
        world.plug(0, 2, Kind::Greedy);
        world.run(SECOND);
        // The one beside it keeps its power if the switch is not shared.
        assert_eq!(world.is_in_use(0, 1), !shared);
        assert_eq!((world.state(0, 2), world.status(0, 2)), (State::NoPower, OVER_CURRENT));
        assert_eq!(world.run(60 * SECOND), 0, "until the hub says that it is over");
        world.pull(0, 2);
        world.run(SECOND);
        assert!(world.is_in_use(0, 1));
        assert_eq!((world.state(0, 2), world.state(0, 3)), (State::Empty, State::Empty));
        world.plug(0, 2, Kind::Works);
        world.run(SECOND);
        assert!(world.is_in_use(0, 2));
    }
}

#[test]
fn a_short_circuit_that_stays_gets_power_less_and_less_often() {
    let mut world = World::new(&[(1, false)]);
    world.plug(0, 1, Kind::Greedy);
    let mut given = Vec::new();
    let end = 60 * SECOND;
    while world.now < end {
        world.run(MS);
        // Its power is gone, and so is the current.
        if world.status(0, 1) & OVER_CURRENT != 0 && world.status(0, 1) >> 16 == 0 {
            given.push(world.now);
            world.hubs[0].sockets[1].status = OVER_CURRENT << 16;
        }
    }
    let pauses: Vec<_> = given.windows(2).map(|two| (two[1] - two[0]) / (100 * MS)).collect();
    assert_eq!(pauses[..7], [1, 2, 4, 8, 16, 32, 64], "{pauses:?}");
    assert!(pauses[7..].iter().all(|pause| *pause == 80) && pauses.len() < 14, "{pauses:?}");
}

#[test]
fn a_hub_with_too_much_current_gives_all_power_again() {
    let mut world = World::new(&[(4, true)]);
    world.plug(0, 1, Kind::Works);
    world.plug(0, 4, Kind::Works);
    world.run(SECOND);
    world.hub_over(0, true);
    world.run(SECOND);
    for port in 1..=4 {
        assert_eq!(world.state(0, port), State::NoPower);
    }
    assert!(world.in_use.is_empty());
    assert_eq!(world.run(60 * SECOND), 0);
    world.hub_over(0, false);
    world.run(SECOND);
    assert!(world.is_in_use(0, 1) && world.is_in_use(0, 4));
}

#[test]
fn a_hub_that_says_255_ports_has_fifteen() {
    let mut world = World::new(&[(255, false)]);
    world.hubs[0].ports.as_mut().unwrap().tell(!0, 0);
    world.plug(0, 15, Kind::Works);
    world.plug(0, 16, Kind::Works);
    world.run(3 * SECOND);
    assert!(world.is_in_use(0, 15));
    assert_eq!(world.status(0, 16), 0);
    assert_eq!(world.in_use.len(), 1);
    // And one without any does nothing.
    let mut none = World::new(&[(0, false)]);
    none.run(SECOND);
    assert!(none.hubs[0].ports.as_ref().unwrap().is_settled());
}

#[test]
fn a_device_can_go_at_each_step() {
    for kind in [Kind::Works, Kind::Silent, Kind::Refuses, Kind::Greedy, Kind::Endless] {
        for again in [false, true] {
            for steps in 0..60 {
                let mut world = World::new(&[(2, true)]);
                world.plug(0, 1, kind);
                world.plug(0, 2, Kind::Works);
                while world.steps < steps && world.now < 30 * SECOND {
                    if !world.turn() {
                        world.now += MS;
                    }
                }
                world.pull(0, 1);
                if again {
                    world.plug(0, 1, Kind::Works);
                }
                world.run(12 * SECOND);
                assert_eq!(world.is_in_use(0, 1), again, "{kind:?} after {steps}");
                assert!(world.is_in_use(0, 2), "{kind:?} after {steps}");
                assert_eq!(world.addresses.len(), world.in_use.len());
            }
        }
    }
}

#[test]
fn a_hub_that_stops_answering_is_given_up() {
    for steps in 0..40 {
        let mut world = World::new(&[(2, false), (2, false)]);
        for (hub, port) in [(0, 1), (0, 2), (1, 1)] {
            world.plug(hub, port, Kind::Works);
        }
        while world.steps < steps && world.now < 5 * SECOND {
            if !world.turn() {
                world.now += MS;
            }
        }
        world.hubs[0].dead = true;
        // It has something to say, or its next look is due.
        let from = world.now;
        world.hubs[0].ports.as_mut().unwrap().tell(2, from);
        while world.hubs[0].ports.is_some() {
            assert!(world.now < from + u64::from(FAILURES) * 2 * SECOND, "{steps}");
            if !world.turn() {
                world.now += MS;
            }
        }
        world.run(SECOND);
        assert!(world.is_in_use(1, 1), "{steps}");
        assert_eq!(world.addresses.len(), 1);
    }
}
