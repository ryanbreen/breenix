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
    let negotiates = control & CONTROL_NEGOTIATE != 0;
    if !negotiates {
        let mbps = match control & (CONTROL_1000 | CONTROL_100) {
            CONTROL_1000 => 1000,
            CONTROL_100 => 100,
            _ => 10,
        };
        let speed = Some((mbps, control & CONTROL_FULL != 0));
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

/// Write a register, and see that it has the bits of `mask` as they were written.
fn put(phy: &mut dyn Registers, register: u8, value: u16, mask: u16) -> Result<(), &'static str> {
    phy.write(register, value)?;
    if (steady(phy, register)? ^ value) & mask != 0 {
        return Err("the PHY did not take a setting");
    }
    Ok(())
}

/// How often something is read, at most, for two readings in a row that agree.
const READINGS: u32 = 5;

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

/// The registers that a change writes, as they were before it.
#[derive(Clone, Copy, Debug)]
struct Registered {
    control: u16,
    page: u16,
    gigabit: Option<u16>,
}

impl Registered {
    fn read(phy: &mut dyn Registers) -> Result<Self, &'static str> {
        let status = steady(phy, STATUS)?;
        if matches!(status, 0 | u16::MAX) {
            return Err("the PHY has no status");
        }
        let extended = status & STATUS_EXTENDED != 0;
        let gigabit = if extended { Some(steady(phy, GIGABIT_CONTROL)?) } else { None };
        Ok(Self { control: steady(phy, CONTROL)?, page: steady(phy, ADVERTISED)?, gigabit })
    }

    fn advertise(&self, phy: &mut dyn Registers) -> Result<(), &'static str> {
        put(phy, ADVERTISED, self.page, PAGE_WRITTEN)?;
        match self.gigabit {
            Some(gigabit) => put(phy, GIGABIT_CONTROL, gigabit, GIGABIT_WRITTEN),
            None => Ok(()),
        }
    }

    /// Negotiate, or stay at the speed `set`.
    fn run(&self, phy: &mut dyn Registers, set: Option<Speed>) -> Result<(), &'static str> {
        let control = self.control & !CONTROL_APART;
        let Some((mbps, full)) = set else {
            return put(phy, CONTROL, control | CONTROL_NEGOTIATE | CONTROL_RESTART, CONTROL_NEGOTIATE);
        };
        const SPEED: Bits = &[(CONTROL_100, 1), (CONTROL_FULL, 2)];
        let control = control & !(CONTROL_NEGOTIATE | CONTROL_RESTART | CONTROL_1000);
        let control = with(control, u32::from(mbps == 100) | u32::from(full) << 1, SPEED);
        put(phy, CONTROL, control, CONTROL_NEGOTIATE | CONTROL_1000 | CONTROL_100 | CONTROL_FULL)
    }

    /// Have the PHY as it was, twice if need be. Its negotiation starts again only if it
    /// was `stopped`, since that costs the link.
    fn put_back(&self, phy: &mut dyn Registers, set: Option<Speed>, stopped: bool) -> Result<(), &'static str> {
        let mut once = || {
            self.advertise(phy)?;
            if stopped { self.run(phy, set) } else { Ok(()) }
        };
        once().or_else(|_| once())
    }
}

/// What goes back into the PHY unless the link comes.
#[derive(Clone, Copy, Debug)]
struct Undo {
    /// When it does, in nanoseconds.
    at: u64,
    registers: Registered,
    set: Option<Speed>,
    /// The change failed, and could not be taken back: with a link too.
    failed: bool,
    tries: u32,
}

/// What a turn of the port's thread did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    Nothing,
    /// The link did not come with a change, so the settings before it are back.
    PutBack,
    /// They are to go back, and the PHY did not take them, for the first time.
    Stuck(&'static str),
}

/// How long a link may be away after a change.
pub const PATIENCE_NS: u64 = 10_000_000_000;
/// The time before a PHY that has not settled is looked at again. It doubles.
const AGAIN_NS: u64 = 1_000_000_000;

/// What is known of a port's PHY. The port's thread keeps it, and who changes something.
/// Who only asks gets the last reading that settled.
pub struct Keeper {
    patience: u64,
    settled: Option<Phy>,
    /// The speed that an administrator set the port to here. Only then does the port not
    /// negotiate, whatever a reading says.
    set: Option<Speed>,
    undo: Option<Undo>,
    /// When to look again, and how often that has brought nothing.
    again: Option<u64>,
    misses: u32,
}

impl Keeper {
    pub const fn new(patience: u64) -> Self {
        Self { patience, settled: None, set: None, undo: None, again: None, misses: 0 }
    }

    pub fn settled(&self) -> Option<Phy> {
        self.settled
    }

    pub fn set(&self) -> Option<Speed> {
        self.set
    }

    /// When the port's thread has something to do for the PHY.
    pub fn due(&self) -> Option<u64> {
        [self.again, self.undo.map(|undo| undo.at)].into_iter().flatten().min()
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

    /// Carry out `change`, or leave the PHY as it was with an error. With a port that is
    /// `linked`, the thread takes it back when the link stays away.
    pub fn change(&mut self, phy: &mut dyn Registers, change: Change, linked: bool, now: u64) -> Result<(), &'static str> {
        let old = Registered::read(phy)?;
        let mut new = old;
        let mut set = None;
        match change {
            Change::Advertise(modes) => {
                new.page = with(old.page, modes, IN_PAGE);
                new.gigabit = old.gigabit.map(|gigabit| with(gigabit, modes, IN_GIGABIT_CONTROL));
            }
            Change::Restart => {}
            Change::Force { fast, full } => set = Some((if fast { 100 } else { 10 }, full)),
        }
        let advertised = if matches!(change, Change::Advertise(_)) { new.advertise(phy) } else { Ok(()) };
        let stopped = advertised.is_ok();
        let at = now.saturating_add(self.patience);
        let before = Undo { at, registers: old, set: self.set, failed: false, tries: 0 };
        if let Err(error) = advertised.and_then(|()| new.run(phy, set)) {
            if old.put_back(phy, self.set, stopped).is_err() {
                self.undo = Some(Undo { failed: true, at: now, ..self.undo.unwrap_or(before) });
            }
            self.again = Some(now);
            return Err(error);
        }
        // Several changes in a row go back to the last settings that had a link.
        self.undo = match self.undo {
            Some(undo) => Some(Undo { at, failed: false, ..undo }),
            None => Some(before).filter(|_| linked),
        };
        self.set = set;
        let _ = self.look(phy);
        self.again = Some(now.saturating_add(AGAIN_NS));
        self.misses = 0;
        Ok(())
    }

    /// The port's thread has a turn, and its port is `linked` or not. It looks at the PHY
    /// when that is due, or when there is `doubt` whether the link is what it was.
    pub fn turn(&mut self, phy: &mut dyn Registers, linked: bool, doubt: bool, now: u64) -> Turn {
        let mut turn = Turn::Nothing;
        if let Some(undo) = self.undo.filter(|undo| undo.at <= now) {
            self.undo = None;
            if undo.failed || !linked {
                match undo.registers.put_back(phy, undo.set, true) {
                    Ok(()) => {
                        self.set = undo.set;
                        self.again = Some(now);
                        turn = Turn::PutBack;
                    }
                    Err(error) => {
                        let at = now.saturating_add(self.patience);
                        self.undo = Some(Undo { at, tries: undo.tries.saturating_add(1), ..undo });
                        if undo.tries == 0 {
                            turn = Turn::Stuck(error);
                        }
                    }
                }
            }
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
