//! The messages of ethtool's family, against the layouts of the kernel's netlink
//! specifications, and what they have a PHY do, against IEEE 802.3's registers.

use crate::errno::{EINVAL, ENOENT, EOPNOTSUPP, ERANGE};
use crate::net::ethtool::*;
use crate::net::mii::{self, Change, Fault, Keeper, Modes, Phy, Registers, Turn};
use crate::net::netlink::{requests_by, Answer, Refusal};
use crate::net::taskstats::{self, Record, Thread, Times, Whom};
use crate::netlink_checks::{message, only, random};

/// A gigabit PHY whose partner advertises 10 and 100 Mb/s, and 1000 at full duplex.
#[derive(Default)]
struct Card {
    registers: [u16; 16],
    writes: Vec<(u8, u16)>,
    /// The next reading of this register is this, and wrong.
    wrong: Option<(u8, u16)>,
    /// It does not answer.
    silent: bool,
    /// So many writes of this register fail.
    refuses: Option<(u8, u32)>,
    /// It does so many things more, and then no other.
    fails_after: Option<u32>,
    reads: u32,
    /// The bit that restarts negotiation stays for so many readings of its register.
    restarts_for: u32,
    /// What the first readings say after negotiation was restarted.
    after_restart: Vec<Result<u16, &'static str>>,
}

impl Card {
    fn new() -> Self {
        let mut card = Self::default();
        for (at, value) in [(0, 0x1140), (1, 0x796d), (4, 0x0de1), (5, 0x45e1), (9, 0x0200), (10, 0x3800), (15, 0x3000)] {
            card.registers[at] = value;
        }
        card
    }

    /// The link comes, by negotiation if that is on, or goes.
    fn link(&mut self, up: bool) {
        let negotiated = if self.registers[0] & 0x1000 != 0 { 1 << 5 } else { 0 };
        self.registers[1] = self.registers[1] & !0x24 | if up { 1 << 2 | negotiated } else { 0 };
    }

    fn cut(&mut self) -> Result<(), &'static str> {
        match &mut self.fails_after {
            Some(0) => Err("cut"),
            Some(left) => {
                *left -= 1;
                Ok(())
            }
            None => Ok(()),
        }
    }
}

impl Registers for Card {
    fn read(&mut self, register: u8) -> Result<u16, &'static str> {
        self.reads += 1;
        if self.silent {
            return Err("silent");
        }
        self.cut()?;
        if let Some((_, value)) = self.wrong.take_if(|(wrong, _)| *wrong == register) {
            return Ok(value);
        }
        let value = self.registers[usize::from(register)];
        if register != 0 || value & RESTART == 0 {
            return Ok(value);
        }
        let said = if self.after_restart.is_empty() { Ok(value) } else { self.after_restart.remove(0) };
        self.restarts_for = self.restarts_for.saturating_sub(1);
        if self.restarts_for == 0 && self.after_restart.is_empty() {
            self.registers[0] &= !RESTART;
        }
        said
    }

    fn write(&mut self, register: u8, value: u16) -> Result<(), &'static str> {
        if self.silent {
            return Err("silent");
        }
        self.cut()?;
        if let Some((_, left)) = self.refuses.as_mut().filter(|(refused, left)| *refused == register && *left > 0) {
            *left -= 1;
            return Err("refused");
        }
        self.writes.push((register, value));
        // A restart of negotiation is over at once, if nothing else was said.
        let over = register == 0 && self.restarts_for == 0 && self.after_restart.is_empty();
        self.registers[usize::from(register)] = if over { value & !RESTART } else { value };
        Ok(())
    }
}

const SECOND: u64 = 1_000_000_000;
/// The bit of register 0 that restarts negotiation, and clears itself.
const RESTART: u16 = 1 << 9;

fn look(card: &mut Card) -> Phy {
    Keeper::new().look(card).unwrap()
}

fn attribute(kind: u16, data: &[u8]) -> Vec<u8> {
    message(0, 0, &[], &[(kind, data)])[16..].to_vec()
}

/// A request of the family about `eth0`.
fn asks(command: u8, flags: u32, more: &[(u16, &[u8])]) -> Vec<u8> {
    let to = [attribute(2, b"eth0\0"), attribute(3, &flags.to_ne_bytes())].concat();
    let header = if command == GET_STATISTICS { 2 } else { 1 };
    message(FAMILY, 1, &[command, 1, 0, 0], &[&[(header, &to[..])], more].concat())
}

fn port(settings: Option<Settings>) -> Port {
    let mut name = [0; 16];
    name[..4].copy_from_slice(b"eth0");
    let features = Features { can: CHECKSUMS | SEGMENTS, wanted: GATHERS | CHECKSUMS | SEGMENTS, active: GATHERS };
    let counts = Some([10, 1140, 3, 0, 20, 2280, 0]);
    Port { index: 2, name, linked: true, settings, features, rings: Some((256, 128)), counts }
}

/// The one message that `write` answers `data` with, from its attributes on.
fn answer(data: &[u8], write: impl Fn(&Ask, &mut Answer) -> Result<(), Refusal>) -> Result<Vec<u8>, i32> {
    let mut answer = Answer::new(9, usize::MAX);
    let request = requests_by(data, Ask::reads).next().unwrap();
    write(&Ask::read(&request).map_err(|refusal| refusal.errno)?, &mut answer).map_err(|refusal| refusal.errno)?;
    let all = answer.finish()?;
    Ok(all.concat()[20..].to_vec())
}

/// The data of the attribute at the end of `path`, each in the one before.
fn find<'a>(mut data: &'a [u8], path: &[u16]) -> Option<&'a [u8]> {
    for wanted in path {
        data = loop {
            let half = |at: usize| u16::from_ne_bytes([data[at], data[at + 1]]);
            if data.is_empty() {
                return None;
            }
            let (len, kind) = (usize::from(half(0)), half(2) & 0x3fff);
            if kind == *wanted {
                break &data[4..len];
            }
            data = &data[len.next_multiple_of(4).min(data.len())..];
        };
    }
    Some(data)
}

fn words(data: &[u8], path: &[u16]) -> Vec<u32> {
    find(data, path).unwrap().chunks(4).map(|word| u32::from_ne_bytes(word.try_into().unwrap())).collect()
}

const FAST: Modes = mii::T10_HALF | mii::T10_FULL | mii::T100_HALF | mii::T100_FULL;
const PORT: Modes = mii::TWISTED_PAIR | mii::NEGOTIATES;

#[test]
fn a_phy_says_what_its_registers_say_and_does_what_it_is_told() {
    let mut card = Card::new();
    let mut keeper = Keeper::new();
    let phy = keeper.look(&mut card).unwrap();
    assert_eq!(phy.can, FAST | mii::T1000_FULL | mii::T1000_HALF | PORT);
    assert_eq!(phy.advertised, FAST | mii::T1000_FULL | mii::PAUSE | mii::ASYMMETRIC_PAUSE | PORT);
    assert_eq!(phy.partner, Some(FAST | mii::T1000_FULL | mii::PAUSE | mii::NEGOTIATES));
    assert_eq!((phy.negotiates, phy.speed), (true, Some((1000, true))));

    // What else the registers have stays: the selector of 802.3, and the rest of 9.
    keeper.change(&mut card, Change::Advertise(mii::T100_FULL | PORT), true, 0).unwrap();
    assert_eq!(card.writes, [(4, 0x0101), (9, 0), (0, 0x1340)]);
    assert_eq!(keeper.look(&mut card).unwrap().speed, Some((100, true)));

    card.writes.clear();
    card.registers[0] |= 1 << 11;
    keeper.change(&mut card, Change::Force { fast: true, full: false }, true, 0).unwrap();
    assert_eq!(card.writes, [(0, 0x2000)], "powered, at 100 Mb/s and half duplex");
    let set = keeper.look(&mut card).unwrap();
    assert_eq!((set.negotiates, set.speed, set.partner), (false, Some((100, false)), None));

    // While they negotiate there is no speed.
    let mut card = Card::new();
    card.registers[1] &= !(1 << 5);
    let mut keeper = Keeper::new();
    let phy = keeper.look(&mut card).unwrap();
    assert_eq!((phy.speed, phy.partner), (None, None));
}

const FORCED: Change = Change::Force { fast: true, full: true };
const SLOW: Change = Change::Force { fast: false, full: false };
const LESS: Change = Change::Advertise(mii::T100_FULL | PORT);

/// The keeper of a port whose link was up, and `change` at 0, whose link is not there yet.
fn on_trial(card: &mut Card, change: Change) -> Keeper {
    let mut keeper = Keeper::new();
    keeper.look(card).unwrap();
    keeper.change(card, change, true, 0).unwrap();
    card.link(false);
    assert!(keeper.on_trial());
    keeper
}

/// The next turn that the keeper asks for, with a port that counts as `linked`.
fn next(keeper: &mut Keeper, card: &mut Card, linked: bool) -> (u64, Turn) {
    let at = keeper.due().unwrap();
    (at, keeper.turn(card, linked, false, at))
}

#[test]
fn a_setting_without_a_link_goes_back_to_the_last_good_one() {
    for change in [FORCED, Change::Advertise(mii::T10_HALF | PORT), Change::Restart] {
        let mut card = Card::new();
        let mut keeper = on_trial(&mut card, change);
        assert_eq!(keeper.set().is_some(), change == FORCED);
        assert_eq!(keeper.turn(&mut card, false, true, 3 * SECOND), Turn::Nothing);
        // A second one on trial has 10 s of its own, and the same way back.
        assert_eq!(keeper.ready(&mut card, 4 * SECOND), Ok(false));
        keeper.change(&mut card, SLOW, false, 4 * SECOND).unwrap();
        assert_eq!(keeper.turn(&mut card, false, true, 14 * SECOND - 1), Turn::Nothing);
        assert_eq!(keeper.due(), Some(14 * SECOND), "{change:?}");
        card.writes.clear();
        assert_eq!(keeper.turn(&mut card, false, false, 14 * SECOND), Turn::PutBack);
        assert_eq!(card.writes, [(4, 0x0de1), (9, 0x0200), (0, 0x1340)], "{change:?}");
        assert_eq!((keeper.set(), keeper.on_trial(), keeper.going_back()), (None, false, false));
        // It is not on trial itself. Another change before its link is there again is.
        assert_eq!(keeper.turn(&mut card, false, true, 20 * SECOND), Turn::Nothing);
        keeper.change(&mut card, SLOW, false, 20 * SECOND).unwrap();
        assert_eq!(keeper.turn(&mut card, false, false, 30 * SECOND), Turn::PutBack);
        card.link(true);
        assert_eq!(keeper.turn(&mut card, true, true, 33 * SECOND), Turn::Nothing);
        assert_eq!((card.registers, keeper.settled()), (Card::new().registers, Some(look(&mut Card::new()))));
    }
    // One on a port that had no link stays, and is what the next one goes back to, without
    // negotiation.
    let mut card = Card::new();
    card.link(false);
    let mut keeper = Keeper::new();
    keeper.change(&mut card, Change::Force { fast: false, full: true }, false, 0).unwrap();
    assert!(!keeper.on_trial());
    card.link(true);
    assert_eq!(keeper.ready(&mut card, 60 * SECOND), Ok(true));
    keeper.change(&mut card, Change::Restart, true, 60 * SECOND).unwrap();
    card.link(false);
    assert_eq!(keeper.turn(&mut card, false, false, 70 * SECOND), Turn::PutBack);
    assert_eq!((keeper.set(), card.registers[0] & 0x3140), (Some((10, true)), 0x0100));
}

#[test]
fn a_link_after_a_change_makes_the_setting_good() {
    // Seen a moment before the cable is pulled, within the 10 s.
    let mut card = Card::new();
    let mut keeper = on_trial(&mut card, FORCED);
    assert_eq!(next(&mut keeper, &mut card, true), (SECOND / 10, Turn::Nothing));
    assert!(keeper.on_trial());
    card.link(true);
    next(&mut keeper, &mut card, false);
    assert!(!keeper.on_trial());
    card.link(false);
    for at in [1, 9, 10, 11, 1000] {
        assert_eq!(keeper.turn(&mut card, false, true, at * SECOND), Turn::Nothing);
    }
    assert_eq!((keeper.set(), card.registers[0]), (Some((100, true)), 0x2100));

    // The next one goes back to it, and not to what was before. A link that only the
    // command itself sees counts too.
    for seen in [true, false] {
        let mut card = Card::new();
        let mut keeper = on_trial(&mut card, FORCED);
        keeper.turn(&mut card, true, false, SECOND);
        card.link(true);
        if seen {
            keeper.turn(&mut card, true, false, 2 * SECOND);
        }
        assert_eq!(keeper.ready(&mut card, 3 * SECOND), Ok(true));
        keeper.change(&mut card, SLOW, true, 3 * SECOND).unwrap();
        card.link(false);
        assert_eq!(keeper.turn(&mut card, false, false, 13 * SECOND), Turn::PutBack);
        assert_eq!((keeper.set(), card.registers[0]), (Some((100, true)), 0x2100));
    }

    // The old link is not taken for the new one. One that never goes is, after 2 s.
    let mut card = Card::new();
    let mut keeper = Keeper::new();
    keeper.change(&mut card, FORCED, true, 0).unwrap();
    for (at, on_trial) in [(1, true), (19, true), (20, false)] {
        assert_eq!(keeper.turn(&mut card, true, false, at * SECOND / 10), Turn::Nothing);
        assert_eq!(keeper.on_trial(), on_trial, "{at}");
    }
    // Nor is one that is still being negotiated.
    let mut card = Card::new();
    let mut keeper = on_trial(&mut card, LESS);
    card.registers[1] |= 1 << 2;
    assert_eq!(keeper.turn(&mut card, true, false, 5 * SECOND), Turn::Nothing);
    assert_eq!(keeper.turn(&mut card, true, false, 10 * SECOND), Turn::PutBack);
}

#[test]
fn a_thread_that_looks_seldom_does_the_same() {
    // The carrier still counts as up, which says nothing.
    let mut card = Card::new();
    let mut keeper = on_trial(&mut card, FORCED);
    assert_eq!(keeper.turn(&mut card, true, false, 5 * SECOND), Turn::Nothing);
    assert_eq!(keeper.turn(&mut card, true, false, 15 * SECOND), Turn::PutBack);
    // It looks for the first time when the time is up: at a link, at none, and at a PHY that
    // does not say.
    for (at, linked) in [(10, true), (20, true), (10, false), (20, false)] {
        let mut card = Card::new();
        let mut keeper = on_trial(&mut card, FORCED);
        card.link(linked);
        let turn = if linked { Turn::Nothing } else { Turn::PutBack };
        assert_eq!(keeper.turn(&mut card, true, false, at * SECOND), turn);
        assert_eq!(keeper.set().is_some(), linked);
    }
    let mut card = Card::new();
    let mut keeper = on_trial(&mut card, FORCED);
    card.silent = true;
    assert_eq!(keeper.turn(&mut card, true, false, 5 * SECOND), Turn::Nothing);
    assert_eq!(keeper.turn(&mut card, true, false, 10 * SECOND), Turn::Stuck("silent"));
    // A command that comes before it does not start again.
    let mut card = Card::new();
    let mut keeper = on_trial(&mut card, FORCED);
    assert_eq!(keeper.ready(&mut card, 12 * SECOND), Err(Fault::Busy));
    assert_eq!(keeper.turn(&mut card, true, false, 12 * SECOND), Turn::PutBack);
}

#[test]
fn a_way_back_that_fails_at_any_step_is_done_again() {
    for change in [FORCED, LESS] {
        let mut steps = 0;
        loop {
            let mut card = Card::new();
            let mut keeper = on_trial(&mut card, change);
            keeper.turn(&mut card, false, false, SECOND);
            // The look at the link has two readings. What comes after it is the way back.
            card.fails_after = Some(2 + steps);
            let turn = keeper.turn(&mut card, false, false, 10 * SECOND);
            if turn == Turn::PutBack {
                break;
            }
            assert_eq!(turn, Turn::Stuck("cut"), "{change:?}, step {steps}");
            // Its link comes back, or not, and the MAC does as the PHY says, at any step.
            card.fails_after = None;
            card.link(steps % 2 == 0);
            let negotiates = card.registers[0] & 0x1000 != 0;
            assert_eq!(mii::forced_speed(&mut card), Ok((!negotiates).then_some((100, true))));
            assert!(keeper.going_back());
            assert_eq!(keeper.ready(&mut card, 10 * SECOND), Err(Fault::Busy));
            // The PHY fails again. The way back goes on, less often.
            card.silent = true;
            for (at, linked) in [(11, true), (13, false), (17, true), (25, false), (33, true)] {
                assert_eq!(keeper.due(), Some(at * SECOND), "{change:?}, step {steps}");
                assert_eq!(keeper.turn(&mut card, linked, false, at * SECOND), Turn::Nothing);
            }
            card.silent = false;
            card.link(steps % 2 == 0);
            assert_eq!(keeper.turn(&mut card, steps % 2 == 0, false, 41 * SECOND), Turn::PutBack);
            assert_eq!((keeper.set(), keeper.going_back()), (None, false));
            card.link(true);
            assert_eq!(card.registers, Card::new().registers, "{change:?}, step {steps}");
            assert_eq!(keeper.ready(&mut card, 42 * SECOND), Ok(true));
            steps += 1;
        }
        assert!(steps >= 9, "{steps} steps: a write and two readings of each of three registers");
    }
}

#[test]
fn a_change_that_fails_leaves_the_phy_as_it_was() {
    // The page is written and the rest is refused: negotiation does not start again.
    let mut card = Card { refuses: Some((9, 1)), ..Card::new() };
    let mut keeper = Keeper::new();
    assert_eq!(keeper.change(&mut card, LESS, true, 0), Err("refused"));
    assert_eq!((card.registers, card.writes.last()), (Card::new().registers, Some(&(9, 0x0200))));
    assert!(!keeper.on_trial());
    assert_eq!(keeper.turn(&mut card, true, false, 0), Turn::Nothing);
    // The speed is refused, and then the first try to go back. That costs the link, so a
    // change in the next moment still has its way back.
    let mut card = Card { refuses: Some((0, 2)), ..Card::new() };
    assert_eq!(keeper.change(&mut card, FORCED, true, 0), Err("refused"));
    assert_eq!((card.registers, keeper.set(), keeper.on_trial()), (Card::new().registers, None, true));
    // The thread does what the change could not, with a link too.
    let mut card = Card { refuses: Some((0, 4)), ..Card::new() };
    let mut keeper = Keeper::new();
    assert_eq!(keeper.change(&mut card, LESS, true, 0), Err("refused"));
    assert_eq!((keeper.due(), keeper.going_back()), (Some(0), true));
    card.writes.clear();
    assert_eq!(keeper.turn(&mut card, true, false, 0), Turn::PutBack);
    assert_eq!(card.registers, Card::new().registers);
    // On trial, back to the last good one, and not to the one that was on trial.
    let mut card = Card::new();
    let mut keeper = on_trial(&mut card, FORCED);
    card.refuses = Some((0, 3));
    assert_eq!(keeper.change(&mut card, SLOW, false, SECOND), Err("refused"));
    assert!(keeper.going_back());
    assert_eq!(keeper.turn(&mut card, false, false, SECOND), Turn::PutBack);
    card.link(true);
    assert_eq!((card.registers, keeper.set()), (Card::new().registers, None));
}

#[test]
fn a_wrong_reading_changes_nothing() {
    let phy = look(&mut Card::new());
    for (register, value) in [(0, 0), (1, 0x7969), (4, 0), (5, 0xffff), (9, 0), (10, 0), (15, 0)] {
        let mut card = Card { wrong: Some((register, value)), ..Card::new() };
        assert_eq!(look(&mut card), phy, "register {register}");
        // Nor what is written, which keeps the bits that are nobody's to change.
        let mut card = Card { wrong: Some((register, value)), ..Card::new() };
        Keeper::new().change(&mut card, Change::Advertise(mii::T100_FULL | PORT), true, 0).unwrap();
        assert_eq!(card.writes, [(4, 0x0101), (9, 0), (0, 0x1340)], "register {register}");
    }
    // The port was not set to a speed here, so one that says so is not believed.
    let mut card = Card::new();
    let mut keeper = Keeper::new();
    keeper.look(&mut card).unwrap();
    card.registers[0] = 0;
    keeper.turn(&mut card, true, true, 0);
    assert_eq!((keeper.settled(), keeper.set()), (Some(phy), None));
    assert!(keeper.due().is_some(), "it is read again");
    card.registers[0] = 0x1140;
    keeper.turn(&mut card, true, false, keeper.due().unwrap());
    assert_eq!(keeper.due(), None);
}

#[test]
fn negotiation_restarts_however_long_the_phy_takes_over_it() {
    const LOST: Result<u16, &str> = Err("lost");
    let readings: [&[Result<u16, &str>]; 5] = [&[], &[Ok(0)], &[LOST], &[Ok(0xffff), LOST, Ok(0), Ok(0)], &[LOST; 20]];
    for (restarts_for, after_restart) in [0, 1, 2, 3, 7, u32::MAX].into_iter().flat_map(|n| readings.map(|first| (n, first))) {
        for (change, page) in [(Change::Restart, 0x0de1), (LESS, 0x0101)] {
            let mut card = Card { restarts_for, after_restart: after_restart.to_vec(), ..Card::new() };
            let mut keeper = Keeper::new();
            let case = format!("{change:?}, {restarts_for}, {after_restart:?}");
            assert_eq!(keeper.change(&mut card, change, true, 0), Ok(()), "{case}");
            assert_eq!(card.writes.iter().filter(|(register, _)| *register == 0).count(), 1, "{case}");
            assert_eq!((card.registers[4], keeper.going_back()), (page, false), "{case}");
        }
    }
    // One that never says that it negotiates did not take it, and the reason is its own.
    for (says, error) in [(Ok(0), "the PHY did not take a setting"), (LOST, "lost")] {
        let mut card = Card { after_restart: vec![says; 1000], ..Card::new() };
        assert_eq!(Keeper::new().change(&mut card, Change::Restart, true, 0), Err(error));
    }
}

#[test]
fn a_silent_phy_is_asked_less_and_less() {
    let mut card = Card { silent: true, ..Card::new() };
    let mut keeper = Keeper::new();
    assert_eq!(keeper.change(&mut card, FORCED, true, 0), Err("silent"));
    assert_eq!((keeper.settled(), keeper.set()), (None, None));
    let (mut now, mut doubt, mut turns) = (0, true, 0);
    while now < 3600 * 1_000_000_000 {
        assert_eq!(keeper.turn(&mut card, false, doubt, now), Turn::Nothing);
        (now, doubt, turns) = (keeper.due().unwrap(), false, turns + 1);
    }
    assert!((50..100).contains(&turns), "{turns} times in an hour");
}

fn told(phy: &Phy, more: &[(u16, &[u8])]) -> Result<Option<Change>, i32> {
    let data = asks(SET_LINK_MODES, 0, more);
    let ask = Ask::read(&only(&data)).unwrap();
    order(&ask, phy).map_err(|refusal| refusal.errno)
}

/// A set of bits as words.
fn compact(size: u32, value: u32, mask: Option<u32>) -> Vec<u8> {
    let mut set = [attribute(2, &size.to_ne_bytes()), attribute(4, &value.to_ne_bytes())].concat();
    match mask {
        Some(mask) => set.extend(attribute(5, &mask.to_ne_bytes())),
        None => set.extend(attribute(1, &[])),
    }
    set
}

/// One as a list, with each bit by its name.
fn listed(bits: &[(&[u8], bool)]) -> Vec<u8> {
    let list: Vec<u8> = bits
        .iter()
        .flat_map(|(name, on)| {
            let on = if *on { attribute(3, &[]) } else { Vec::new() };
            attribute(1, &[attribute(2, name), on].concat())
        })
        .collect();
    attribute(3, &list)
}

#[test]
fn settings_that_are_asked_for_become_orders() {
    let phy = look(&mut Card::new());
    let speed = |mbps: u32| mbps.to_ne_bytes();
    let rest = mii::PAUSE | mii::ASYMMETRIC_PAUSE | PORT;
    assert_eq!(told(&phy, &[]), Ok(None));
    assert_eq!(told(&phy, &[(2, &[1])]), Ok(None));
    assert_eq!(told(&phy, &[(5, &speed(100))]), Ok(Some(Change::Advertise(mii::T100_HALF | mii::T100_FULL | rest))));
    assert_eq!(told(&phy, &[(5, &speed(1000)), (6, &[1])]), Ok(Some(Change::Advertise(mii::T1000_FULL | rest))));
    assert_eq!(told(&phy, &[(2, &[0]), (5, &speed(100)), (6, &[1])]), Ok(Some(Change::Force { fast: true, full: true })));
    assert_eq!(told(&phy, &[(2, &[0]), (5, &speed(10))]), Ok(Some(Change::Force { fast: false, full: true })));

    // The same modes by words and by names.
    let without = phy.advertised & !mii::T1000_FULL;
    for set in [compact(32, 0, Some(1 << 5)), listed(&[(b"1000baseT/Full\0", false)])] {
        assert_eq!(told(&phy, &[(3, &set)]), Ok(Some(Change::Advertise(without))));
    }
    assert_eq!(told(&phy, &[(3, &compact(15, 0x3, None))]), Ok(Some(Change::Advertise(0x3 | PORT))));

    for (more, errno) in [
        (&[(5, &speed(1000)[..]), (2, &[0])][..], EINVAL),
        (&[(5, &speed(2500))], EINVAL),
        (&[(6, &[2])], EINVAL),
        (&[(3, &compact(32, 1 << 20, None))], EOPNOTSUPP),
        (&[(3, &compact(32, 1 << 12, None))], EINVAL),
        (&[(3, &compact(32, 0, None))], EINVAL),
        (&[(3, &compact(32, 2, Some(1)))], EINVAL),
        (&[(3, &compact(64, 1, None))], EINVAL),
        (&[(3, &listed(&[(b"40000baseCR4/Full\0", true)]))], EOPNOTSUPP),
        (&[(2, &[0]), (3, &compact(32, 1, None))], EINVAL),
        // The other end's clock, and lanes.
        (&[(7, &[1])], EOPNOTSUPP),
        (&[(9, &[0; 4])], EOPNOTSUPP),
    ] {
        assert_eq!(told(&phy, more), Err(errno), "{more:?}");
    }
    // One that is set negotiates again with all that it has.
    let mut card = Card::new();
    let mut keeper = Keeper::new();
    keeper.change(&mut card, Change::Force { fast: true, full: true }, true, 0).unwrap();
    let set = keeper.look(&mut card).unwrap();
    assert_eq!(told(&set, &[(2, &[1])]), Ok(Some(Change::Advertise(phy.can))));
    assert_eq!(told(&set, &[(5, &speed(100))]), Ok(None));
}

#[test]
fn answers_have_what_is_known_and_refuse_the_rest() {
    let copper = port(Some(Settings::Copper(look(&mut Card::new()))));
    let get = |command, flags, more: &[(u16, &[u8])], port: &Port| answer(&asks(command, flags, more), |ask, to| tell(ask, port, to));
    let modes = get(GET_LINK_MODES, 1, &[], &copper).unwrap();
    assert_eq!((words(&modes, &[1, 1]), find(&modes, &[1, 2])), (vec![2], Some(&b"eth0\0"[..])));
    assert_eq!(words(&modes, &[3, 2]), [15]);
    assert_eq!((words(&modes, &[3, 4]), words(&modes, &[3, 5])), (vec![0x60ef], vec![0x60ff]));
    assert_eq!((words(&modes, &[5]), find(&modes, &[6]), find(&modes, &[2])), (vec![1000], Some(&[1][..]), Some(&[1][..])));
    // As names too, and there the first of them.
    let modes = get(GET_LINK_MODES, 0, &[], &copper).unwrap();
    assert_eq!(find(&modes, &[3, 3, 1, 2]), Some(&b"10baseT/Half\0"[..]));

    let plain = port(Some(Settings::Plain(None)));
    let modes = get(GET_LINK_MODES, 1, &[], &plain).unwrap();
    assert_eq!((words(&modes, &[5]), find(&modes, &[6])), (vec![u32::MAX], Some(&[0xff][..])));

    let none = Port { rings: None, counts: None, ..port(None) };
    for command in [GET_LINK_INFO, GET_LINK_MODES, GET_RINGS, 13, 19, 25] {
        assert_eq!(get(command, 0, &[], &none), Err(EOPNOTSUPP), "{command}");
    }
    assert_eq!(find(&get(GET_LINK_STATE, 0, &[], &none).unwrap(), &[2]), Some(&[1][..]));
    let rings = get(GET_RINGS, 0, &[], &copper).unwrap();
    assert_eq!((words(&rings, &[2]), words(&rings, &[9])), (vec![256], vec![128]));

    // IEEE 802.3's octets have no header: 1140 less 10 times 14.
    let groups = compact(4, 0xf, None);
    let mac = get(GET_STATISTICS, 0, &[(3, &groups)], &copper).unwrap();
    assert_eq!((words(&mac, &[4, 2]), words(&mac, &[4, 3])), (vec![1], vec![18]));
    let octets = attribute(4, &attribute(12, &1000u64.to_ne_bytes()));
    assert!(mac.windows(octets.len()).any(|part| part == octets));
}

#[test]
fn features_change_where_they_can_and_say_what_became_of_them() {
    let before = Features { active: GATHERS | CHECKSUMS | SEGMENTS, ..port(None).features };
    let set = listed(&[(b"tx-tcp-segmentation\0", false), (b"rx-gro\0", true)]);
    let data = asks(SET_FEATURES, 1, &[(3, &set)]);
    let asked = features(&Ask::read(&only(&data)).unwrap(), &before).unwrap();
    assert_eq!(asked, (GATHERS | CHECKSUMS | 1 << 7, SEGMENTS | 1 << 7));
    let reply = answer(&data, |ask, to| {
        features_set(ask, &port(None), asked, &before, to);
        Ok(())
    })
    .unwrap();
    // Asked for and not had, then what is off now.
    assert_eq!((words(&reply, &[3, 4]), words(&reply, &[3, 5])), (vec![1 << 7], vec![1 << 7]));
    assert_eq!((words(&reply, &[4, 4]), words(&reply, &[4, 5])), (vec![0], vec![CHECKSUMS | SEGMENTS]));
}

#[test]
fn a_feature_that_cannot_change_now_stays_as_it_was_wanted() {
    let segments = CHECKSUMS | SEGMENTS;
    let none = Features { can: 0, wanted: GATHERS, active: GATHERS };
    assert_eq!(none.want(segments, segments), segments);
    assert_eq!(none.want(0, segments), 0);
    let both = Features { can: segments, ..none };
    assert_eq!((both.want(segments, GATHERS), both.want(0, segments)), (0, segments));
}

#[test]
fn a_set_of_names_is_told_once() {
    let one = attribute(1, &attribute(1, &4u32.to_ne_bytes()));
    let names = |sets: usize| {
        let data = asks(GET_STRINGS, 0, &[(2, &one.repeat(sets))]);
        answer(&data, |ask, to| strings(ask, None, to)).unwrap()
    };
    assert_eq!(names(5000), names(1));
}

#[test]
fn the_family_is_found_by_its_name_and_by_its_number() {
    let list = |fixed, more: &[(u16, &[u8])]| answer(&message(CONTROLLER, 1, &[fixed, 1, 0, 0], more), |ask, to| families(ask, to));
    for more in [(2, &b"ethtool\0"[..]), (1, &FAMILY.to_ne_bytes())] {
        let found = list(GET_FAMILY, &[more]).unwrap();
        assert_eq!(find(&found, &[1]), Some(&FAMILY.to_ne_bytes()[..]));
        assert_eq!(words(&found, &[7, 1, 2]), [MONITOR]);
        assert_eq!(words(&found, &[6, 5, 1]), [GET_LINK_STATE.into()]);
    }
    assert_eq!(list(GET_FAMILY, &[(2, b"nl80211\0")]), Err(ENOENT));
    assert_eq!(list(GET_FAMILY, &[]), Err(EINVAL));
    assert_eq!(list(9, &[]), Err(EOPNOTSUPP));
}

#[test]
fn a_record_is_asked_for_by_one_number_and_has_the_headers_layout() {
    let whom = |command, more: &[(u16, &[u8])]| {
        let data = message(taskstats::FAMILY, 1, &[command, 1, 0, 0], more);
        let request = requests_by(&data, Ask::reads).next().unwrap();
        taskstats::read(&request).map_err(|refusal| refusal.errno)
    };
    let seven = 7u32.to_ne_bytes();
    assert_eq!(whom(taskstats::GET, &[(1, &seven)]), Ok(Whom::Thread(7)));
    assert_eq!(whom(taskstats::GET, &[(2, &seven)]), Ok(Whom::Process(7)));
    assert_eq!(whom(taskstats::GET, &[(1, &seven[..3])]), Err(ERANGE));
    assert_eq!(whom(taskstats::GET, &[]), Err(EINVAL));
    // Who registers for the records of those that end.
    assert_eq!(whom(taskstats::GET, &[(3, b"0-3\0")]), Err(EOPNOTSUPP));
    assert_eq!(whom(9, &[(1, &seven)]), Err(EOPNOTSUPP));

    let times = Times { delays: [[1, 2], [3, 4], [5, 6], [7, 8]], user: 9000, system: 1000, elapsed: 11000, switches: [12, 13] };
    let thread = Thread { name: &[b'n'; 40], nice: -5, process: 14, began: 1 << 33, io: [0, 0, 0, 0, 15, 16], ..Thread::default() };
    let record = Record { times, thread: Some(thread) }.bytes();
    let at = |place: usize| u64::from_ne_bytes(record[place..place + 8].try_into().unwrap());
    assert_eq!([16, 24, 32, 40, 48, 56, 312, 320].map(at), [1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!([144, 152, 160, 272, 280, 248, 256, 344].map(at), [11, 9, 1, 12, 13, 15, 16, 1 << 33]);
    assert_eq!((record[0], record[9] as i8, record[368], &record[80..112]), (14, -5, 14, &[&[b'n'; 31][..], &[0]].concat()[..]));
}

#[test]
fn cut_and_random_requests_are_read_without_harm() {
    let phy = look(&mut Card::new());
    let port = port(Some(Settings::Copper(phy)));
    let set = listed(&[(b"Autoneg\0", true), (b"TP\0", false)]);
    let sets = attribute(1, &attribute(1, &4u32.to_ne_bytes()));
    let whole = [
        asks(SET_LINK_MODES, 1, &[(2, &[1]), (3, &compact(32, 3, Some(7))), (5, &[100, 0, 0, 0])]),
        asks(SET_FEATURES, 0, &[(3, &set)]),
        asks(GET_STATISTICS, 0, &[(3, &compact(4, 0xf, None))]),
        asks(GET_STRINGS, 0, &[(2, &sets)]),
        message(CONTROLLER, 1, &[GET_FAMILY, 1, 0, 0], &[(2, b"ethtool\0")]),
        message(taskstats::FAMILY, 1, &[taskstats::GET, 1, 0, 0], &[(1, &[7, 0, 0, 0])]),
    ];
    let read = |data: &[u8]| {
        for request in requests_by(data, Ask::reads) {
            let _ = taskstats::read(&request);
            let Ok(ask) = Ask::read(&request) else { continue };
            let mut to = Answer::new(9, 1 << 16);
            let _ = (order(&ask, &phy), features(&ask, &port.features), families(&ask, &mut to));
            let _ = (tell(&ask, &port, &mut to), strings(&ask, Some(&port), &mut to), strings(&ask, None, &mut to));
        }
    };
    for message in &whole {
        for len in 0..=message.len() {
            let mut cut = message[..len].to_vec();
            if len >= 4 {
                cut[..4].copy_from_slice(&(len as u32).to_ne_bytes());
            }
            read(&cut);
        }
    }
    let mut random = random();
    for _ in 0..100_000 {
        let mut message = whole[random() as usize % whole.len()].clone();
        for _ in 0..random() % 6 {
            let at = 16 + random() as usize % (message.len() - 16);
            message[at] = random() as u8;
        }
        read(&message);
    }
}

#[test]
fn the_older_calls_have_the_kernels_layouts() {
    let port = port(None);
    let mut at = [0; TEXT];
    at[..12].copy_from_slice(b"0000:00:02.0");
    let driver = Driver { name: "virtio-net", at };
    let ask = |head: [u32; 4]| {
        let mut bytes = [0; Call::HEAD];
        bytes.chunks_mut(4).zip(head).for_each(|(to, word)| to.copy_from_slice(&word.to_ne_bytes()));
        let record = record(Call::read(&bytes)?, &port, Some(&driver), Some([2, 0, 0, 0, 0, 7]), "1.2.3")?;
        Ok::<_, i32>((record.at, record.bytes))
    };
    let (start, about) = ask([3, 0, 0, 0]).unwrap();
    assert_eq!((start, about.len()), (4, 192));
    assert_eq!((&about[..11], &about[32..38], &about[96..109]), (&b"virtio-net\0"[..], &b"1.2.3\0"[..], &b"0000:00:02.0\0"[..]));
    assert_eq!(about[176], 7, "n_stats, 180 bytes into the record");
    assert_eq!(ask([10, 0, 0, 0]).unwrap(), (4, vec![1, 0, 0, 0]));
    assert_eq!(ask([32, 32, 0, 0]).unwrap(), (4, vec![6, 0, 0, 0, 2, 0, 0, 0, 0, 7]));
    assert_eq!(ask([32, 5, 0, 0]), Err(EINVAL));
    // The driver's counters and the features, of the three sets asked for.
    let (start, sizes) = ask([55, 0, 0b10110, 0]).unwrap();
    assert_eq!((start, sizes), (8, [[0b10010, 0], [7, 15]].concat().iter().flat_map(|word: &u32| word.to_ne_bytes()).collect()));
    let (_, names) = ask([27, 1, 0, 0]).unwrap();
    assert_eq!((names[0], names.len(), &names[4..15]), (7, 4 + 7 * TEXT, &b"rx_packets\0"[..]));
    let (_, counts) = ask([29, 7, 0, 0]).unwrap();
    assert_eq!((counts[0], &counts[4..12]), (7, &10u64.to_ne_bytes()[..]));
    assert_eq!(ask([5, 0, 0, 0]), Err(EOPNOTSUPP));
}
