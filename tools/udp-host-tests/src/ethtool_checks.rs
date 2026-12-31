//! The messages of ethtool's family, against the layouts of the kernel's netlink
//! specifications, and what they have a PHY do, against IEEE 802.3's registers.

use crate::errno::{EINVAL, ENOENT, EOPNOTSUPP};
use crate::net::ethtool::*;
use crate::net::mii::{self, Modes, Phy, Registers};
use crate::net::netlink::{requests_by, Answer, Refusal};
use crate::netlink_checks::{message, only, random};

/// A gigabit PHY whose partner advertises 10 and 100 Mb/s, and 1000 at full duplex.
struct Card([u16; 16], Vec<(u8, u16)>);

impl Card {
    fn new() -> Self {
        let mut registers = [0; 16];
        for (at, value) in [(0, 0x1140), (1, 0x796d), (4, 0x0de1), (5, 0x45e1), (9, 0x0200), (10, 0x3800), (15, 0x3000)] {
            registers[at] = value;
        }
        Self(registers, Vec::new())
    }
}

impl Registers for Card {
    fn read(&mut self, register: u8) -> Result<u16, &'static str> {
        Ok(self.0[usize::from(register)])
    }

    fn write(&mut self, register: u8, value: u16) -> Result<(), &'static str> {
        self.1.push((register, value));
        self.0[usize::from(register)] = value;
        Ok(())
    }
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
    let phy = mii::look(&mut card).unwrap();
    assert_eq!(phy.can, FAST | mii::T1000_FULL | mii::T1000_HALF | PORT);
    assert_eq!(phy.advertised, FAST | mii::T1000_FULL | mii::PAUSE | mii::ASYMMETRIC_PAUSE | PORT);
    assert_eq!(phy.partner, Some(FAST | mii::T1000_FULL | mii::PAUSE | mii::NEGOTIATES));
    assert_eq!((phy.negotiates, phy.speed), (true, Some((1000, true))));

    // What else the registers have stays: the selector of 802.3, and the rest of 9.
    mii::advertise(&mut card, mii::T100_FULL | PORT).unwrap();
    assert_eq!(card.1, [(4, 0x0101), (9, 0), (0, 0x1340)]);
    assert_eq!(mii::look(&mut card).unwrap().speed, Some((100, true)));

    card.1.clear();
    card.0[0] |= 1 << 11;
    mii::force(&mut card, true, false).unwrap();
    assert_eq!(card.1, [(0, 0x2000)], "powered, at 100 Mb/s and half duplex");
    let set = mii::look(&mut card).unwrap();
    assert_eq!((set.negotiates, set.speed, set.partner), (false, Some((100, false)), None));

    // While they negotiate there is no speed.
    let mut card = Card::new();
    card.0[1] &= !(1 << 5);
    let phy = mii::look(&mut card).unwrap();
    assert_eq!((phy.speed, phy.partner), (None, None));
}

fn told(phy: &Phy, more: &[(u16, &[u8])]) -> Result<Order, i32> {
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
    let phy = mii::look(&mut Card::new()).unwrap();
    let speed = |mbps: u32| mbps.to_ne_bytes();
    let rest = mii::PAUSE | mii::ASYMMETRIC_PAUSE | PORT;
    assert_eq!(told(&phy, &[]), Ok(Order::Nothing));
    assert_eq!(told(&phy, &[(2, &[1])]), Ok(Order::Nothing));
    assert_eq!(told(&phy, &[(5, &speed(100))]), Ok(Order::Advertise(mii::T100_HALF | mii::T100_FULL | rest)));
    assert_eq!(told(&phy, &[(5, &speed(1000)), (6, &[1])]), Ok(Order::Advertise(mii::T1000_FULL | rest)));
    assert_eq!(told(&phy, &[(2, &[0]), (5, &speed(100)), (6, &[1])]), Ok(Order::Force { fast: true, full: true }));
    assert_eq!(told(&phy, &[(2, &[0]), (5, &speed(10))]), Ok(Order::Force { fast: false, full: true }));

    // The same modes by words and by names.
    let without = phy.advertised & !mii::T1000_FULL;
    for set in [compact(32, 0, Some(1 << 5)), listed(&[(b"1000baseT/Full\0", false)])] {
        assert_eq!(told(&phy, &[(3, &set)]), Ok(Order::Advertise(without)));
    }
    assert_eq!(told(&phy, &[(3, &compact(15, 0x3, None))]), Ok(Order::Advertise(0x3 | PORT)));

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
    mii::force(&mut card, true, true).unwrap();
    let set = mii::look(&mut card).unwrap();
    assert_eq!(told(&set, &[(2, &[1])]), Ok(Order::Advertise(phy.can)));
    assert_eq!(told(&set, &[(5, &speed(100))]), Ok(Order::Nothing));
}

#[test]
fn answers_have_what_is_known_and_refuse_the_rest() {
    let copper = port(Some(Settings::Copper(mii::look(&mut Card::new()).unwrap())));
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
fn cut_and_random_requests_are_read_without_harm() {
    let phy = mii::look(&mut Card::new()).unwrap();
    let port = port(Some(Settings::Copper(phy)));
    let set = listed(&[(b"Autoneg\0", true), (b"TP\0", false)]);
    let sets = attribute(1, &attribute(1, &4u32.to_ne_bytes()));
    let whole = [
        asks(SET_LINK_MODES, 1, &[(2, &[1]), (3, &compact(32, 3, Some(7))), (5, &[100, 0, 0, 0])]),
        asks(SET_FEATURES, 0, &[(3, &set)]),
        asks(GET_STATISTICS, 0, &[(3, &compact(4, 0xf, None))]),
        asks(GET_STRINGS, 0, &[(2, &sets)]),
        message(CONTROLLER, 1, &[GET_FAMILY, 1, 0, 0], &[(2, b"ethtool\0")]),
    ];
    let read = |data: &[u8]| {
        for request in requests_by(data, Ask::reads) {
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
