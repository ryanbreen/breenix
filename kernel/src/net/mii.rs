//! What a copper PHY says and is told about its link by the registers that IEEE
//! 802.3 gives every one: control and status (clause 22), negotiation (clause 28),
//! and 1000BASE-T (clause 40). The drivers reach them; `ethtool.rs` words them.

/// Link modes, each the bit of its number in the list that ethtool(8) has names for.
pub type Modes = u32;
pub const T10_HALF: Modes = 1 << 0;
pub const T10_FULL: Modes = 1 << 1;
pub const T100_HALF: Modes = 1 << 2;
pub const T100_FULL: Modes = 1 << 3;
pub const T1000_HALF: Modes = 1 << 4;
pub const T1000_FULL: Modes = 1 << 5;
pub const NEGOTIATES: Modes = 1 << 6;
pub const TWISTED_PAIR: Modes = 1 << 7;
pub const PAUSE: Modes = 1 << 13;
pub const ASYMMETRIC_PAUSE: Modes = 1 << 14;

/// The modes with a speed, best first (28B.3), each with its Mb/s and whether it is
/// full duplex.
pub const SPEEDS: [(Modes, u32, bool); 6] = [
    (T1000_FULL, 1000, true),
    (T1000_HALF, 1000, false),
    (T100_FULL, 100, true),
    (T100_HALF, 100, false),
    (T10_FULL, 10, true),
    (T10_HALF, 10, false),
];

const CONTROL: u8 = 0;
const STATUS: u8 = 1;
const ADVERTISED: u8 = 4;
const PARTNER: u8 = 5;
const GIGABIT_CONTROL: u8 = 9;
const GIGABIT_STATUS: u8 = 10;
pub const EXTENDED_STATUS: u8 = 15;

const CONTROL_100: u16 = 1 << 13;
const CONTROL_NEGOTIATE: u16 = 1 << 12;
const CONTROL_RESTART: u16 = 1 << 9;
const CONTROL_FULL: u16 = 1 << 8;
const CONTROL_1000: u16 = 1 << 6;
/// Reset, loopback, power down, and isolate, which nobody asks for here.
const CONTROL_APART: u16 = 1 << 15 | 1 << 14 | 1 << 11 | 1 << 10;
const STATUS_EXTENDED: u16 = 1 << 8;
const STATUS_NEGOTIATED: u16 = 1 << 5;
const STATUS_NEGOTIATES: u16 = 1 << 3;
/// Low once after the link was away, also when it is back.
const STATUS_LINK: u16 = 1 << 2;
/// The partner has seen what this end advertises.
const PARTNER_ACKNOWLEDGES: u16 = 1 << 14;
/// 1000BASE-T at full duplex, in the extended status.
pub const EXTENDED_T1000_FULL: u16 = 1 << 13;

type Bits = &'static [(u16, Modes)];
const IN_STATUS: Bits = &[
    (1 << 11, T10_HALF),
    (1 << 12, T10_FULL),
    (1 << 13, T100_HALF),
    (1 << 14, T100_FULL),
    (STATUS_NEGOTIATES, NEGOTIATES),
];
const IN_EXTENDED: Bits = &[(1 << 12, T1000_HALF), (EXTENDED_T1000_FULL, T1000_FULL)];
/// As both ends advertise.
const IN_PAGE: Bits = &[
    (1 << 5, T10_HALF),
    (1 << 6, T10_FULL),
    (1 << 7, T100_HALF),
    (1 << 8, T100_FULL),
    (1 << 10, PAUSE),
    (1 << 11, ASYMMETRIC_PAUSE),
];
/// The bits of the page that are written here: the modes, and what kind of page it is.
const PAGE_WRITTEN: u16 = 0x0dff;
const GIGABIT_WRITTEN: u16 = 3 << 8;
const IN_GIGABIT_CONTROL: Bits = &[(1 << 8, T1000_HALF), (1 << 9, T1000_FULL)];
const IN_GIGABIT_STATUS: Bits = &[(1 << 10, T1000_HALF), (1 << 11, T1000_FULL)];

fn modes(value: u16, bits: Bits) -> Modes {
    bits.iter().filter(|(bit, _)| value & bit != 0).map(|(_, mode)| mode).sum()
}

/// `value` with the bits of `modes`, and none of the others that `bits` has.
fn with(value: u16, modes: Modes, bits: Bits) -> u16 {
    bits.iter().fold(value, |value, (bit, mode)| if modes & mode != 0 { value | bit } else { value & !bit })
}

/// How a driver reaches the registers of a PHY.
pub trait Registers {
    fn read(&mut self, register: u8) -> Result<u16, &'static str>;
    fn write(&mut self, register: u8, value: u16) -> Result<(), &'static str>;

    /// Whether the driver had the PHY negotiate when it started the card.
    fn negotiated_at_first(&self) -> bool {
        true
    }
}

/// What a PHY says of its link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Phy {
    /// What it can do.
    pub can: Modes,
    pub advertised: Modes,
    /// What the other end advertises, once they have negotiated.
    pub partner: Option<Modes>,
    pub negotiates: bool,
    /// The Mb/s, and whether it is full duplex: what negotiation came to, or what is
    /// set without it. None while they negotiate, or without a common mode.
    pub speed: Option<(u32, bool)>,
}

/// The speed that a control register says is set without negotiation.
fn forced(control: u16) -> Option<Speed> {
    let mbps = match control & (CONTROL_1000 | CONTROL_100) {
        CONTROL_1000 => 1000,
        CONTROL_100 => 100,
        _ => 10,
    };
    (control & CONTROL_NEGOTIATE == 0).then_some((mbps, control & CONTROL_FULL != 0))
}

/// The same from the PHY itself, for as long as nobody else knows it.
#[cfg_attr(target_arch = "aarch64", allow(dead_code))] // For the BCM5720, which only x86-64 has.
pub fn forced_speed(phy: &mut dyn Registers) -> Result<Option<Speed>, &'static str> {
    steady(phy, CONTROL).map(forced)
}

/// Read a PHY's registers once. This clears what the status keeps of a link that was
/// away for a moment.
fn look(phy: &mut dyn Registers) -> Result<Phy, &'static str> {
    let status = phy.read(STATUS)?;
    // Nobody answered.
    if matches!(status, 0 | u16::MAX) {
        return Err("the PHY has no status");
    }
    let control = phy.read(CONTROL)?;
    let gigabit = status & STATUS_EXTENDED != 0;
    let mut can = modes(status, IN_STATUS) | TWISTED_PAIR;
    let mut advertised = modes(phy.read(ADVERTISED)?, IN_PAGE) | TWISTED_PAIR;
    if gigabit {
        can |= modes(phy.read(EXTENDED_STATUS)?, IN_EXTENDED);
        advertised |= modes(phy.read(GIGABIT_CONTROL)?, IN_GIGABIT_CONTROL);
    }
    let speed = forced(control);
    let negotiates = speed.is_none();
    if !negotiates {
        return Ok(Phy { can, advertised: advertised & TWISTED_PAIR, partner: None, negotiates, speed });
    }
    advertised |= NEGOTIATES;
    let partner = if status & STATUS_NEGOTIATED == 0 {
        None
    } else {
        let page = phy.read(PARTNER)?;
        let more = if gigabit { modes(phy.read(GIGABIT_STATUS)?, IN_GIGABIT_STATUS) } else { 0 };
        let answers = if page & PARTNER_ACKNOWLEDGES != 0 { NEGOTIATES } else { 0 };
        Some(modes(page, IN_PAGE) | more | answers)
    };
    let common = advertised & partner.unwrap_or(0);
    let speed = SPEEDS.iter().find(|(mode, ..)| common & mode != 0).map(|(_, mbps, full)| (*mbps, *full));
    Ok(Phy { can, advertised, partner, negotiates, speed })
}

/// The value of a register that two readings in a row agree on. A reading can be wrong.
fn steady(phy: &mut dyn Registers, register: u8) -> Result<u16, &'static str> {
    let mut last = phy.read(register)?;
    for _ in 1..READINGS {
        let next = phy.read(register)?;
        if next == last {
            return Ok(next);
        }
        last = next;
    }
    Err("the PHY's register does not keep still")
}

fn status(phy: &mut dyn Registers) -> Result<u16, &'static str> {
    // Nobody answered.
    steady(phy, STATUS).and_then(|status| if matches!(status, 0 | u16::MAX) { Err("the PHY has no status") } else { Ok(status) })
}

/// Whether a PHY has a link now, which it negotiated unless its speed is `set`.
fn has_link(phy: &mut dyn Registers, set: bool) -> Result<bool, &'static str> {
    let wanted = if set { STATUS_LINK } else { STATUS_LINK | STATUS_NEGOTIATED };
    Ok(status(phy)? & wanted == wanted)
}

/// Write a register, and see that it has the bits of `mask` as they were written, twice in a
/// row. The other bits are the PHY's: it clears the one that restarts negotiation when it
/// likes. One that has just been told to negotiate can need a while to answer, so a reading
/// that fails, or has other bits, is followed by another.
fn put(phy: &mut dyn Registers, register: u8, value: u16, mask: u16) -> Result<(), &'static str> {
    phy.write(register, value)?;
    let mut error = "the PHY did not take a setting";
    let mut taken = false;
    for _ in 0..READINGS_AFTER_A_WRITE {
        match phy.read(register) {
            Ok(read) if (read ^ value) & mask == 0 => {
                if taken {
                    return Ok(());
                }
                taken = true;
            }
            Ok(_) => (taken, error) = (false, "the PHY did not take a setting"),
            Err(failed) => (taken, error) = (false, failed),
        }
    }
    Err(error)
}

/// How often something is read, at most, for two readings in a row that agree.
const READINGS: u32 = 5;
/// How often a register is read, at most, after it was written: some milliseconds.
const READINGS_AFTER_A_WRITE: u32 = 50;

/// What a PHY is to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Advertise these modes, and negotiate with the other end.
    Advertise(Modes),
    /// Negotiate with the other end again.
    Restart,
    /// Stay at 100 Mb/s, or at 10, without negotiation. 1000BASE-T has none without it
    /// (40.5.1).
    Force { fast: bool, full: bool },
}

/// The speed in Mb/s, and whether it is full duplex.
pub type Speed = (u32, bool);

/// The settings of a port: the registers that a change writes, and the speed that the
/// port is `set` to without negotiation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Setting {
    control: u16,
    page: u16,
    gigabit: Option<u16>,
    set: Option<Speed>,
}

impl Setting {
    fn read(phy: &mut dyn Registers, set: Option<Speed>) -> Result<Self, &'static str> {
        let extended = status(phy)? & STATUS_EXTENDED != 0;
        let gigabit = if extended { Some(steady(phy, GIGABIT_CONTROL)?) } else { None };
        Ok(Self { control: steady(phy, CONTROL)?, page: steady(phy, ADVERTISED)?, gigabit, set })
    }

    fn advertise(&self, phy: &mut dyn Registers) -> Result<(), &'static str> {
        put(phy, ADVERTISED, self.page, PAGE_WRITTEN)?;
        match self.gigabit {
            Some(gigabit) => put(phy, GIGABIT_CONTROL, gigabit, GIGABIT_WRITTEN),
            None => Ok(()),
        }
    }

    /// Negotiate, or stay at the speed that is set.
    fn run(&self, phy: &mut dyn Registers) -> Result<(), &'static str> {
        let control = self.control & !CONTROL_APART;
        let Some((mbps, full)) = self.set else {
            return put(phy, CONTROL, control | CONTROL_NEGOTIATE | CONTROL_RESTART, CONTROL_NEGOTIATE);
        };
        const SPEED: Bits = &[(CONTROL_100, 1), (CONTROL_FULL, 2)];
        let control = control & !(CONTROL_NEGOTIATE | CONTROL_RESTART | CONTROL_1000);
        let control = with(control, u32::from(mbps == 100) | u32::from(full) << 1, SPEED);
        put(phy, CONTROL, control, CONTROL_NEGOTIATE | CONTROL_1000 | CONTROL_100 | CONTROL_FULL)
    }

    /// Have the PHY as it was, twice if need be. Its negotiation starts again only if it
    /// was `stopped`, since that costs the link.
    fn put_back(&self, phy: &mut dyn Registers, stopped: bool) -> Result<(), &'static str> {
        let mut once = || {
            self.advertise(phy)?;
            if stopped { self.run(phy) } else { Ok(()) }
        };
        once().or_else(|_| once())
    }
}

/// How long a setting that brings no link is left in place.
const PATIENCE_NS: u64 = 10_000_000_000;
/// By when a change that costs the link has cost it: negotiation that starts again breaks
/// the link at once, and for 1.5 s at most (28.3.2, break_link_timer).
const LOSS_NS: u64 = 2_000_000_000;
/// The time between two looks at the link of a setting on trial.
const SAMPLE_NS: u64 = 100_000_000;
/// The time before a PHY that has not settled is looked at again, and before the next try
/// to go back. It doubles.
const AGAIN_NS: u64 = 1_000_000_000;

/// Whether the settings of a port are good, which is what brings a machine back that is
/// reached over that port alone. `then` has all that becomes of them:
///
/// | State | What comes | The next state |
/// | --- | --- | --- |
/// | `Good` | a change is written, and the port had a link, or its settings went back within 10 s | `OnTrial`, with the setting before the change as the good one |
/// | `Good` | a change is written, and the port had no link | `Good`: there is nothing to go back to |
/// | `OnTrial` | a change is written | `OnTrial` for 10 s more, with the same good setting |
/// | either | a change fails halfway, and the setting before it is written again, which costs the link | as for a change that is written |
/// | either | a change fails halfway, and the setting before it does not go back | `TakenBack` |
/// | `OnTrial` | the PHY says that it has no link | `OnTrial`: the old link is gone |
/// | `OnTrial` | the PHY says that it has a link, once the old one is gone or 2 s have passed | `Good`, however late |
/// | `OnTrial` | no such word in 10 s | `TakenBack` |
/// | `TakenBack` | the good setting is not in the registers | `TakenBack`: again after 1 s, 2 s, 4 s, and then each 8 s, with a link or without |
/// | `TakenBack` | it is | `Good` |
/// | `TakenBack` | a change is asked for | `TakenBack`: the change is refused as busy |
///
/// Nothing else changes the state. So a cable that is pulled takes no good setting back, and
/// a carrier that the driver still counts as up makes no setting good.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// A change before `until` counts as one of a port with a link, which is on its way.
    Good { until: u64 },
    OnTrial { good: Setting, written: u64, look: u64, lost: bool },
    TakenBack { good: Setting, at: u64, tries: u32 },
}

#[derive(Clone, Copy, Debug)]
enum Event {
    /// New settings are in the registers, in place of `before`.
    Written { before: Setting, linked: bool },
    /// The registers have a part of new settings, and `before` does not go back.
    Halfway { before: Setting },
    /// Whether the PHY says that it has a link. None when it says nothing.
    Link(Option<bool>),
    /// Whether the good setting is in the registers again.
    Back(bool),
}

impl State {
    fn then(self, event: Event, now: u64) -> Self {
        let after = |wait| now.saturating_add(wait);
        let trial = |good| State::OnTrial { good, written: now, look: after(SAMPLE_NS), lost: false };
        match (self, event) {
            (State::Good { until }, Event::Written { before, linked }) if linked || now < until => trial(before),
            (State::OnTrial { good, .. }, Event::Written { .. }) => trial(good),
            (State::Good { .. }, Event::Halfway { before: good }) | (State::OnTrial { good, .. }, Event::Halfway { .. }) => {
                State::TakenBack { good, at: now, tries: 0 }
            }
            (State::OnTrial { written, lost, .. }, Event::Link(Some(true)))
                if lost || now >= written.saturating_add(LOSS_NS) =>
            {
                State::Good { until: 0 }
            }
            (State::OnTrial { good, written, .. }, Event::Link(_)) if now >= written.saturating_add(PATIENCE_NS) => {
                State::TakenBack { good, at: now, tries: 0 }
            }
            (State::OnTrial { good, written, lost, .. }, Event::Link(up)) => {
                State::OnTrial { good, written, look: after(SAMPLE_NS), lost: lost || up == Some(false) }
            }
            (State::TakenBack { .. }, Event::Back(true)) => State::Good { until: after(PATIENCE_NS) },
            (State::TakenBack { good, tries, .. }, Event::Back(false)) => {
                State::TakenBack { good, at: after(AGAIN_NS << tries.min(3)), tries: tries.saturating_add(1) }
            }
            (state, _) => state,
        }
    }

    /// When the port's thread has something to do for it.
    fn due(self) -> Option<u64> {
        match self {
            State::Good { .. } => None,
            State::OnTrial { look, written, .. } => Some(look.min(written.saturating_add(PATIENCE_NS))),
            State::TakenBack { at, .. } => Some(at),
        }
    }
}

/// What a turn of the port's thread did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Nothing,
    /// The link did not come with a change, so the last good settings are back.
    PutBack,
    /// They are to go back, and the PHY did not take them, for the first time.
    Stuck(&'static str),
}

/// Why settings cannot be changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The last good ones are on their way back.
    Busy,
    Phy(&'static str),
}

impl From<&'static str> for Fault {
    fn from(error: &'static str) -> Self {
        Fault::Phy(error)
    }
}

/// What is known of a port's PHY. The port's thread keeps it, and who changes something.
/// Who only asks gets the last reading that settled.
pub struct Keeper {
    settled: Option<Phy>,
    /// The speed that an administrator set the port to here. Only then does the port not
    /// negotiate, whatever a reading says. It says nothing while settings go back.
    set: Option<Speed>,
    state: State,
    /// When to look again, and how often that has brought nothing.
    again: Option<u64>,
    misses: u32,
}

impl Keeper {
    pub const fn new() -> Self {
        Self { settled: None, set: None, state: State::Good { until: 0 }, again: None, misses: 0 }
    }

    pub fn settled(&self) -> Option<Phy> {
        self.settled
    }

    pub fn set(&self) -> Option<Speed> {
        self.set
    }

    /// Whether a setting has still to bring a link.
    pub fn on_trial(&self) -> bool {
        matches!(self.state, State::OnTrial { .. })
    }

    /// Whether settings go back, and only the PHY itself says what it does.
    pub fn going_back(&self) -> bool {
        matches!(self.state, State::TakenBack { .. })
    }

    /// When the port's thread has something to do for the PHY.
    pub fn due(&self) -> Option<u64> {
        [self.again, self.state.due()].into_iter().flatten().min()
    }

    /// Read the PHY until two readings in a row agree with each other, and with whether
    /// the port negotiates.
    pub fn look(&mut self, phy: &mut dyn Registers) -> Result<Phy, &'static str> {
        let mut last = None;
        for _ in 0..READINGS {
            let now = look(phy)?;
            if last.replace(now) != Some(now) {
                continue;
            }
            if self.settled.is_none() && !phy.negotiated_at_first() && !now.negotiates {
                self.set = now.speed;
            }
            if now.negotiates == self.set.is_none() {
                self.settled = Some(now);
                return Ok(now);
            }
        }
        Err("the PHY's registers do not keep still")
    }

    /// Whether the PHY has a link, which settles a trial that is over.
    fn link(&mut self, phy: &mut dyn Registers, now: u64) -> Result<bool, &'static str> {
        let up = has_link(phy, self.set.is_some());
        self.state = self.state.then(Event::Link(up.ok()), now);
        up
    }

    /// Before a change: whether the PHY has a link, or why nothing can be changed.
    pub fn ready(&mut self, phy: &mut dyn Registers, now: u64) -> Result<bool, Fault> {
        let up = self.link(phy, now);
        if self.going_back() { Err(Fault::Busy) } else { Ok(up?) }
    }

    /// Carry out `change`, or leave the PHY as it was with an error. With a port that is
    /// `linked`, the thread takes it back when the link stays away. After `ready`.
    pub fn change(&mut self, phy: &mut dyn Registers, change: Change, linked: bool, now: u64) -> Result<(), &'static str> {
        let before = Setting::read(phy, self.set)?;
        let mut new = Setting { set: None, ..before };
        match change {
            Change::Advertise(modes) => {
                new.page = with(before.page, modes, IN_PAGE);
                new.gigabit = before.gigabit.map(|gigabit| with(gigabit, modes, IN_GIGABIT_CONTROL));
            }
            Change::Restart => {}
            Change::Force { fast, full } => new.set = Some((if fast { 100 } else { 10 }, full)),
        }
        let advertised = if matches!(change, Change::Advertise(_)) { new.advertise(phy) } else { Ok(()) };
        let stopped = advertised.is_ok();
        let written = Event::Written { before, linked };
        self.misses = 0;
        if let Err(error) = advertised.and_then(|()| new.run(phy)) {
            match before.put_back(phy, stopped) {
                Ok(()) if stopped => self.state = self.state.then(written, now),
                Ok(()) => {}
                Err(_) => self.state = self.state.then(Event::Halfway { before }, now),
            }
            self.again = Some(now);
            return Err(error);
        }
        self.state = self.state.then(written, now);
        self.set = new.set;
        let _ = (self.link(phy, now), self.look(phy));
        self.again = Some(now.saturating_add(AGAIN_NS));
        Ok(())
    }

    /// The port's thread has a turn, and its port is `linked` or not. It looks at the PHY
    /// when that is due, or when there is `doubt` whether the link is what it was.
    pub fn turn(&mut self, phy: &mut dyn Registers, linked: bool, doubt: bool, now: u64) -> Turn {
        let mut turn = Turn::Nothing;
        if self.on_trial() {
            let _ = self.link(phy, now);
        }
        match self.state {
            State::TakenBack { good, at, tries } if at <= now => {
                let back = good.put_back(phy, true);
                self.state = self.state.then(Event::Back(back.is_ok()), now);
                match back {
                    Ok(()) => {
                        self.set = good.set;
                        (self.again, self.misses) = (Some(now), 0);
                        turn = Turn::PutBack;
                    }
                    Err(error) if tries == 0 => turn = Turn::Stuck(error),
                    Err(_) => {}
                }
            }
            _ => {}
        }
        if doubt {
            self.misses = 0;
        }
        if doubt || self.again.is_some_and(|at| at <= now) {
            // One with a link says soon what it came to.
            let done = self.look(phy).is_ok_and(|phy| !linked || phy.speed.is_some());
            self.again = (!done).then(|| now.saturating_add(AGAIN_NS << self.misses.min(6)));
            self.misses = self.misses.saturating_add(1);
        }
        turn
    }
}
