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

/// Read a PHY's registers. This clears what the status keeps of a link that was away
/// for a moment.
pub fn look(phy: &mut dyn Registers) -> Result<Phy, &'static str> {
    let status = phy.read(STATUS)?;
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

/// Advertise `modes`, and negotiate with the other end.
pub fn advertise(phy: &mut dyn Registers, modes: Modes) -> Result<(), &'static str> {
    let page = phy.read(ADVERTISED)?;
    phy.write(ADVERTISED, with(page, modes, IN_PAGE))?;
    if phy.read(STATUS)? & STATUS_EXTENDED != 0 {
        let control = phy.read(GIGABIT_CONTROL)?;
        phy.write(GIGABIT_CONTROL, with(control, modes, IN_GIGABIT_CONTROL))?;
    }
    restart(phy)
}

/// Negotiate with the other end again.
pub fn restart(phy: &mut dyn Registers) -> Result<(), &'static str> {
    let control = phy.read(CONTROL)? & !CONTROL_APART;
    phy.write(CONTROL, control | CONTROL_NEGOTIATE | CONTROL_RESTART)
}

/// Stay at 100 Mb/s, or at 10, without negotiation. 1000BASE-T has none without it
/// (40.5.1).
pub fn force(phy: &mut dyn Registers, fast: bool, full: bool) -> Result<(), &'static str> {
    let control = phy.read(CONTROL)?;
    let control = control & !(CONTROL_APART | CONTROL_NEGOTIATE | CONTROL_RESTART | CONTROL_1000);
    let control = with(control, u32::from(fast), &[(CONTROL_100, 1)]);
    phy.write(CONTROL, with(control, u32::from(full), &[(CONTROL_FULL, 1)]))
}
