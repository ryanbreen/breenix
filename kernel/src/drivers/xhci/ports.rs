//! What is done at each port of a hub, and when. Pure: `tests/usb_hub.rs` runs it with a
//! made-up hub.
//!
//! Source authority: USB 2.0, 7.1.7.3 and 7.1.7.5 (how long a connection has to stay, and a
//! device's rest after its reset), 11.11 and 11.12.5 (the ports' power, and too much current),
//! 11.24.2.2 (a port is disabled), and 11.24.2.7 (a port's status).
//!
//! A port is in one of six states. A report of the hub, or the port's own time, brings the
//! worker to it, and then the changes that the hub has latched are cleared first and the
//! status is read again. Only that status decides, so what happens between the two is
//! reported again and is not lost. Of the changes one alone counts: a connection that has
//! changed is another device, or a plug that bounces. The first line that fits holds:
//!
//! | The status says | In | What is done | Then |
//! |---|---|---|---|
//! | too much current, here or for a switch that this port shares | any | the device goes | NO POWER, until the hub says that it is over |
//! | no power | another state | the device goes | NO POWER, and power after a pause |
//! | no power, and the pause is over | NO POWER | power is given | NO POWER, a look once it is good |
//! | nothing connected | any | the device goes | EMPTY, and all is forgiven |
//! | connected | NO POWER, EMPTY | | SETTLING for 100 ms |
//! | connected, and that has changed | SETTLING | | SETTLING for another 100 ms, a failure after 2 s |
//! | connected, and that has changed | IN USE, GIVEN UP | the device goes | SETTLING for 100 ms, and all is forgiven |
//! | connected, and that has changed | RESETTING | the port is disabled | the same, once the hub says that the port is quiet |
//! | connected, and the time is over | SETTLING | reset, if no other port is in one | RESETTING, also if the request fails |
//! | enabled | RESETTING | the device gets its number and its drivers | IN USE, or a failure |
//! | not enabled after 500 ms | RESETTING | the port is disabled | a failure, once the hub says that the port is quiet |
//! | enabled | IN USE | | IN USE |
//! | not enabled | IN USE | the device goes | a failure |
//! | enabled | SETTLING, GIVEN UP | the port is disabled | the same |
//! | connected | GIVEN UP | | GIVEN UP |
//!
//! A failure disables the port, so that the device does not hear what is for the next one with
//! its address. The first two go to SETTLING, for 200 and for 400 ms, and the third one to
//! GIVEN UP, as does one after which the device has used up its time. A device in use that
//! the driver gives up is a failure too (`gave_up`), and commonly comes before the hub's word
//! of the same fault, which then finds no device in use. One that was in use for ten seconds
//! begins from none.
//!
//! A device has address 0 from its reset on until it gets its own, and two of them would both
//! answer, so one port at a time is in RESETTING, of all hubs together. A port is quiet if it
//! is not enabled and in no reset. A hub that does not say so within 500 ms of being asked for
//! it is given up.

const SECOND: u64 = 1_000_000_000;
/// The ports that a route string can name (xHCI 1.2, 6.2.2).
pub const MOST: u8 = 15;
/// How long numbering a device and giving it to its drivers may take, all tries together.
pub const BUDGET: u64 = 5 * SECOND;
/// The tries that a device has.
pub const TRIES: u8 = 3;
/// Requests in a row that a hub fails before it is given up.
pub const FAILURES: u8 = 3;
/// How long a connection has to stay.
const SETTLE: u64 = SECOND / 10;
const BOUNCES: u64 = 2 * SECOND;
/// The longest that a reset takes, and the time between two looks at it.
const RESET: u64 = SECOND / 2;
const LOOK: u64 = SECOND / 100;
/// In use for so long, a device has shown that it works.
const STABLE: u64 = 10 * SECOND;
/// The longest pause before a port gets power again.
const PAUSE: u64 = 8 * SECOND;
/// A port that had power for so long begins with the shortest pause.
const POWERED: u64 = 60 * SECOND;

/// A port's status (table 11-21). What has changed of the first five is 16 bits higher.
pub const CONNECTED: u32 = 1;
pub const ENABLED: u32 = 1 << 1;
pub const OVER_CURRENT: u32 = 1 << 3;
pub const RESETTING: u32 = 1 << 4;
pub const POWER: u32 = 1 << 8;
pub const LOW_SPEED: u32 = 1 << 9;
pub const HIGH_SPEED: u32 = 1 << 10;
/// The same bit of the hub's own status (table 11-19).
pub const HUB_OVER_CURRENT: u32 = 1 << 1;
/// Feature selectors (table 11-17). The changes' come after 16, and the hub's own after 0.
pub const PORT_ENABLE: u16 = 1;
pub const PORT_RESET: u16 = 4;
pub const PORT_POWER: u16 = 8;
const CHANGES: u16 = 16;

const GONE: &str = "the hub is gone";
/// The kernel had no room for something. That says nothing of the hub or of the device.
pub const NO_ROOM: &str = "no room for it in memory";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    NoPower,
    Empty,
    /// The connection has bounced for too long at `until`.
    Settling { until: u64 },
    /// With `over` it is of no use any more, and the hub has until then to say that the port
    /// is quiet.
    Resetting { until: u64, over: bool },
    InUse { since: u64 },
    GivenUp,
}

/// A request to the hub. Port 0 is the hub itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    /// The status, and the changes from bit 16 on.
    Status(u8),
    Set(u8, u16),
    Clear(u8, u16),
}

/// What became of a device that was to be attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attached {
    Works,
    /// It is not there any more for the driver, and can be tried again.
    Fails,
    /// It is not to be tried again.
    Never,
}

/// The hub, and what the driver does for its ports.
pub trait Hub {
    fn now(&self) -> u64;
    /// None once the hub is gone.
    fn ports(&mut self) -> Option<&mut Ports>;
    fn request(&mut self, ask: Ask) -> Result<u32, &'static str>;
    /// Give the device at an enabled port its number and its drivers, until `limit`. What it
    /// fails takes the port through `silence` before the number is another's.
    fn attach(&mut self, port: u8, limit: u64) -> Attached;
    /// The device at the port is gone, or of no use.
    fn detach(&mut self, port: u8, why: &str);
    fn note(&mut self, port: u8, what: &str);
}

#[derive(Clone, Copy)]
struct Port {
    state: State,
    /// When the hub had something to say of it that nobody has looked at yet.
    news: Option<u64>,
    /// When its state is to go on by itself.
    due: Option<u64>,
    status: u32,
    /// The connection has changed since the last step that went through.
    moved: bool,
    /// It was disabled, and not reset since.
    quiet: bool,
    tries: u8,
    /// What is left of the device's `BUDGET`.
    left: u64,
    /// How often it got power in a row, and when it did last.
    powered: u8,
    since: u64,
}

pub struct Ports {
    count: u8,
    /// One switch gives power to all ports.
    shared: bool,
    /// The time from the switch until the power is good.
    good: u64,
    /// The hub as a whole has too much current.
    over: bool,
    /// Requests in a row that it failed.
    failures: u8,
    /// Port 0 is the hub itself.
    list: [Port; MOST as usize + 1],
}

/// The port to look at next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turn<T> {
    pub hub: T,
    pub port: u8,
    /// No port of any hub is in a reset.
    pub free: bool,
}

impl Ports {
    pub fn new(count: u8, shared: bool, good: u64, now: u64) -> Self {
        let port = Port {
            state: State::NoPower,
            news: None,
            due: Some(now),
            status: 0,
            moved: false,
            quiet: false,
            tries: 0,
            left: BUDGET,
            powered: 0,
            since: now,
        };
        Self { count: count.min(MOST), shared, good, over: false, failures: 0, list: [port; MOST as usize + 1] }
    }

    fn numbers(&self) -> impl Iterator<Item = u8> + use<> {
        0..=self.count
    }

    /// The hub's report: bit 0 for itself, and one for each port.
    pub fn tell(&mut self, bits: u16, now: u64) {
        for port in self.numbers().filter(|port| bits >> port & 1 != 0) {
            self.list[usize::from(port)].news.get_or_insert(now);
        }
    }

    /// Whether the hub has said something that nobody has looked at. Asked again it would say
    /// the same.
    pub fn has_news(&self) -> bool {
        self.numbers().any(|port| self.list[usize::from(port)].news.is_some())
    }

    /// Whether every port was looked at, and nothing goes on by itself.
    pub fn is_settled(&self) -> bool {
        !self.has_news() && self.numbers().all(|port| self.list[usize::from(port)].due.is_none())
    }

    pub fn state(&self, port: u8) -> State {
        self.list[usize::from(port)].state
    }

    /// The port's status when it was looked at last.
    pub fn status(&self, port: u8) -> u32 {
        self.list[usize::from(port)].status
    }

    /// The hub has answered a request, or not.
    pub fn answered(&mut self, well: bool) {
        self.failures = if well { 0 } else { self.failures.saturating_add(1) };
    }

    /// Whether the hub is to be given up.
    pub fn is_lost(&self) -> bool {
        self.failures >= FAILURES
    }

    /// Whether the port is to have no power for now.
    fn blocked(&self, port: u8) -> bool {
        let over = |port: u8| self.status(port) & OVER_CURRENT != 0;
        self.over || over(port) || self.shared && self.numbers().skip(1).any(over)
    }

    fn pause(&self, port: u8) -> u64 {
        let times = self.list[usize::from(port)].powered.saturating_sub(1).min(7);
        (self.good.max(SETTLE) << times).min(PAUSE)
    }

    /// The ports without power get it again, after a pause, unless something is in the way.
    fn wake(&mut self, now: u64) {
        for port in self.numbers().skip(1) {
            let own = &self.list[usize::from(port)];
            if own.state == State::NoPower && own.due.is_none() && !self.blocked(port) {
                self.list[usize::from(port)].due = Some(now + self.pause(port));
            }
        }
    }

    fn is_resetting(&self) -> bool {
        self.list.iter().any(|port| matches!(port.state, State::Resetting { .. }))
    }

    /// When the port wants a look. One that would be reset waits until `free`.
    fn wants(&self, port: u8, free: bool) -> Option<u64> {
        let own = &self.list[usize::from(port)];
        let due = own.due.filter(|_| free || !matches!(own.state, State::Settling { .. }));
        own.news.into_iter().chain(due).min()
    }
}

fn wants<'a, T: Copy + 'a>(hubs: impl Iterator<Item = (T, &'a Ports)> + Clone) -> Option<(u64, Turn<T>)> {
    let free = !hubs.clone().any(|(_, ports)| ports.is_resetting());
    let all = hubs.flat_map(|(hub, ports)| {
        ports.numbers().filter_map(move |port| Some((ports.wants(port, free)?, Turn { hub, port, free })))
    });
    all.min_by_key(|(when, _)| *when)
}

/// The port that has waited longest for its look, of all hubs.
pub fn next<'a, T: Copy + 'a>(hubs: impl Iterator<Item = (T, &'a Ports)> + Clone, now: u64) -> Option<Turn<T>> {
    wants(hubs).filter(|(when, _)| *when <= now).map(|(_, turn)| turn)
}

/// When `next` has one.
pub fn due<'a, T: Copy + 'a>(hubs: impl Iterator<Item = (T, &'a Ports)> + Clone) -> Option<u64> {
    wants(hubs).map(|(when, _)| when)
}

fn ask(hub: &mut impl Hub, what: Ask) -> Result<u32, &'static str> {
    let answer = hub.request(what);
    if let Some(ports) = hub.ports().filter(|_| answer != Err(NO_ROOM)) {
        ports.answered(answer.is_ok());
    }
    answer
}

/// Read a status, clear what has changed, and read it again. Returns what had changed too.
fn look(hub: &mut impl Hub, port: u8, features: u16, first: u16) -> Result<(u32, u32), &'static str> {
    let status = ask(hub, Ask::Status(port))?;
    let changed = status >> 16 & ((1 << features) - 1);
    if changed == 0 {
        return Ok((status, 0));
    }
    if let Some(ports) = hub.ports() {
        ports.list[usize::from(port)].moved |= port != 0 && changed & CONNECTED != 0;
    }
    for feature in (0..features).filter(|feature| changed >> feature & 1 != 0) {
        ask(hub, Ask::Clear(port, first + feature))?;
    }
    Ok((ask(hub, Ask::Status(port))?, changed))
}

/// Disable the port of a device that is still plugged in, so that it hears nothing any more.
/// A hub that does not do it is of no use: the next device could get the same address.
pub fn silence(hub: &mut impl Hub, port: u8) {
    let hears = |own: &Port| own.status & CONNECTED != 0 && !own.quiet;
    if !hub.ports().is_some_and(|ports| hears(&ports.list[usize::from(port)])) {
        return;
    }
    let done = ask(hub, Ask::Clear(port, PORT_ENABLE));
    if let Err(error) = done {
        hub.note(port, error);
    }
    if let Some(ports) = hub.ports() {
        let own = &mut ports.list[usize::from(port)];
        (own.quiet, own.status) = (done.is_ok(), own.status & !ENABLED);
        if done.is_err() {
            ports.failures = FAILURES;
        }
    }
}

/// The driver has given up the device that is in use at the port.
pub fn gave_up(hub: &mut impl Hub, port: u8) {
    if let Some(State::InUse { since }) = hub.ports().map(|ports| ports.state(port)) {
        lose(hub, port, since, "the device does not answer any more");
    }
}

/// Look at a port, whose turn it is, and do one thing.
pub fn step(hub: &mut impl Hub, port: u8, free: bool) -> Result<(), &'static str> {
    let now = hub.now();
    let own = &mut hub.ports().ok_or(GONE)?.list[usize::from(port)];
    own.news = None;
    let is_due = own.due.take_if(|due| *due <= now).is_some();
    let done = if port == 0 { hub_step(hub) } else { port_step(hub, port, is_due, free) };
    if done.is_err() {
        // The hub did not answer, or refuses. What was found so far does not count, and until
        // then the hub would only say the same again.
        let again = hub.now() + SETTLE;
        if let Some(ports) = hub.ports() {
            let own = &mut ports.list[usize::from(port)];
            (own.news, own.due) = (Some(again), Some(own.due.map_or(again, |due| due.max(again))));
        }
    }
    done
}

/// The hub's own state: its power supply, or too much current for all of it.
fn hub_step(hub: &mut impl Hub) -> Result<(), &'static str> {
    let (status, changed) = look(hub, 0, 2, 0)?;
    let now = hub.now();
    let ports = hub.ports().ok_or(GONE)?;
    let over = status & HUB_OVER_CURRENT != 0;
    let before = core::mem::replace(&mut ports.over, over);
    if changed != 0 || over != before {
        ports.tell(!1, now);
        ports.wake(now);
        hub.note(0, match (over, before) {
            (true, _) => "too much current for the hub",
            (_, true) => "the hub's current is right again",
            _ => "the hub's power supply changed",
        });
    }
    Ok(())
}

fn port_step(hub: &mut impl Hub, port: u8, is_due: bool, free: bool) -> Result<(), &'static str> {
    let (status, changed) = look(hub, port, 5, CHANGES)?;
    let now = hub.now();
    let at = usize::from(port);
    let ports = hub.ports().ok_or(GONE)?;
    let moved = core::mem::take(&mut ports.list[at].moved);
    let before = core::mem::replace(&mut ports.list[at].status, status);
    if status & ENABLED != 0 {
        ports.list[at].quiet = false;
    }
    if (status ^ before | changed) & OVER_CURRENT != 0 {
        let over = status & OVER_CURRENT != 0;
        if ports.shared && (over || before & OVER_CURRENT == 0) {
            // The others have lost their power too, and not each hub says so.
            ports.tell(!1 & !(1 << port), now);
        }
        if !over {
            ports.wake(now);
        }
        hub.note(port, if over { "too much current" } else { "the current is right again" });
    }
    let state = hub.ports().ok_or(GONE)?.state(port);
    let blocked = hub.ports().ok_or(GONE)?.blocked(port);
    if blocked || status & POWER == 0 {
        return no_power(hub, port, state, blocked, is_due);
    }
    if status & CONNECTED == 0 {
        detach(hub, port, state, "disconnected");
        let own = &mut hub.ports().ok_or(GONE)?.list[at];
        (own.state, own.due, own.tries, own.left) = (State::Empty, None, 0, BUDGET);
        return Ok(());
    }
    let own = &mut hub.ports().ok_or(GONE)?.list[at];
    if let State::Resetting { until, over } = state {
        let hears = status & (ENABLED | RESETTING);
        if hears != 0 && (over || moved || now >= until && hears != ENABLED) {
            return end_reset(hub, port, moved, if over { until } else { now + RESET });
        }
    }
    match state {
        State::Settling { until } if moved && now < until => (own.due, own.left) = (Some(now + SETTLE), BUDGET),
        State::Settling { .. } if moved => fail(hub, port, "the connection does not settle"),
        _ if moved || matches!(state, State::NoPower | State::Empty) => {
            detach(hub, port, state, "reconnected");
            let own = &mut hub.ports().ok_or(GONE)?.list[at];
            (own.tries, own.left) = (0, BUDGET);
            (own.state, own.due) = (State::Settling { until: now + BOUNCES }, Some(now + SETTLE));
        }
        State::Settling { .. } if is_due && !free => own.due = Some(now),
        State::Settling { .. } if is_due => {
            // The hub can begin with it and fail the request all the same.
            own.quiet = false;
            own.state = State::Resetting { until: now + RESET, over: false };
            let asked = ask(hub, Ask::Set(port, PORT_RESET));
            let now = hub.now();
            let own = &mut hub.ports().ok_or(GONE)?.list[at];
            (own.state, own.due) = (State::Resetting { until: now + RESET, over: false }, Some(now + LOOK));
            asked?;
        }
        State::Resetting { .. } if status & (ENABLED | RESETTING) == ENABLED => {
            let limit = now + own.left;
            let attached = hub.attach(port, limit);
            let now = hub.now();
            let own = &mut hub.ports().ok_or(GONE)?.list[at];
            own.left = limit.saturating_sub(now);
            match attached {
                Attached::Works => (own.state, own.due) = (State::InUse { since: now }, None),
                Attached::Fails => fail(hub, port, "the device cannot be used"),
                Attached::Never => {
                    own.tries = TRIES;
                    fail(hub, port, "the device cannot be used");
                }
            }
        }
        State::Resetting { until, over } if over || now >= until => fail(hub, port, "the reset does not end"),
        State::Resetting { .. } => own.due = Some(now + LOOK),
        State::InUse { since } if status & ENABLED == 0 => {
            detach(hub, port, state, "port disabled");
            lose(hub, port, since, "the port was disabled");
        }
        State::InUse { .. } => {}
        // A reset that ended late.
        State::Settling { .. } | State::GivenUp if status & ENABLED != 0 => silence(hub, port),
        _ => {}
    }
    Ok(())
}

/// Disable a port whose reset is of no use, and look at it until it is quiet.
fn end_reset(hub: &mut impl Hub, port: u8, moved: bool, until: u64) -> Result<(), &'static str> {
    let now = hub.now();
    let ports = hub.ports().ok_or(GONE)?;
    if now >= until {
        ports.failures = FAILURES;
        return Err("the hub does not end a reset");
    }
    let own = &mut ports.list[usize::from(port)];
    own.moved = moved;
    (own.state, own.due) = (State::Resetting { until, over: true }, Some(now + LOOK));
    silence(hub, port);
    Ok(())
}

fn no_power(hub: &mut impl Hub, port: u8, state: State, blocked: bool, is_due: bool) -> Result<(), &'static str> {
    detach(hub, port, state, "no power");
    let now = hub.now();
    let ports = hub.ports().ok_or(GONE)?;
    let own = &mut ports.list[usize::from(port)];
    if state != State::NoPower {
        (own.state, own.due, own.tries, own.left) = (State::NoPower, None, 0, BUDGET);
        if now - own.since >= POWERED {
            own.powered = 0;
        }
    }
    if blocked {
        own.due = None;
    } else if is_due && state == State::NoPower {
        ask(hub, Ask::Set(port, PORT_POWER))?;
        let ports = hub.ports().ok_or(GONE)?;
        let own = &mut ports.list[usize::from(port)];
        (own.powered, own.since) = (own.powered.saturating_add(1), now);
        let pause = ports.pause(port);
        ports.list[usize::from(port)].due = Some(now + pause);
    } else if own.due.is_none() {
        let pause = ports.pause(port);
        ports.list[usize::from(port)].due = Some(now + pause);
    }
    Ok(())
}

/// Its caller says what comes of the port, and not `gave_up`.
fn detach(hub: &mut impl Hub, port: u8, state: State, why: &str) {
    if matches!(state, State::InUse { .. }) {
        if let Some(ports) = hub.ports() {
            ports.list[usize::from(port)].state = State::GivenUp;
        }
        hub.detach(port, why);
    }
}

/// The device that was in use `since` then has failed.
fn lose(hub: &mut impl Hub, port: u8, since: u64, why: &str) {
    let now = hub.now();
    let Some(ports) = hub.ports() else { return };
    let own = &mut ports.list[usize::from(port)];
    if now - since >= STABLE {
        (own.tries, own.left) = (0, BUDGET);
    }
    fail(hub, port, why);
}

/// The device did not get into use, or not for long.
fn fail(hub: &mut impl Hub, port: u8, why: &str) {
    let now = hub.now();
    let Some(ports) = hub.ports() else { return };
    let own = &mut ports.list[usize::from(port)];
    own.tries = own.tries.saturating_add(1);
    let is_last = own.tries >= TRIES || own.left == 0;
    if is_last {
        (own.state, own.due) = (State::GivenUp, None);
    } else {
        let due = now + (SETTLE << own.tries);
        (own.state, own.due) = (State::Settling { until: due + BOUNCES }, Some(due));
    }
    hub.note(port, why);
    if is_last {
        hub.note(port, "not used until it is plugged in again");
    }
    silence(hub, port);
}
