//! Bonds: two of them on two cables, whose messages this carries, and one with a partner that
//! says nothing, lies, or changes its mind. The clock is the checks' own.

use super::bonding::{Bond, Change, Plan};
use super::interface::{self, Link, Table};
use super::lacp::{self, Mac, FRAME};
use crate::errno::{EBUSY, EEXIST, EOPNOTSUPP};

const LACP: u32 = 4;
const MACS: [[Mac; 2]; 2] = [[[2, 0, 0, 0, 0, 0xa0], [2, 0, 0, 0, 0, 0xa1]], [[2, 0, 0, 0, 0, 0xb0], [2, 0, 0, 0, 0, 0xb1]]];

fn bond(macs: [Mac; 2], mode: u32, options: &[Change]) -> Bond {
    let mut bond = Bond::new([2, 9, 9, 9, 9, 9]);
    bond.change(Change::Mode(mode), 0).unwrap();
    options.iter().for_each(|option| bond.change(*option, 0).unwrap());
    macs.iter().enumerate().for_each(|(port, mac)| bond.add(port as u8, *mac, true, 0).unwrap());
    bond.set_up(true, 0);
    bond
}

/// Two bonds, port 0 to port 0 and port 1 to port 1.
struct Cables {
    ends: [Bond; 2],
    works: [bool; 2],
    now: u64,
}

impl Cables {
    fn new(options: &[Change]) -> Self {
        Self { ends: MACS.map(|macs| bond(macs, LACP, options)), works: [true; 2], now: 0 }
    }

    /// Let `ms` pass, and check at each step that `holds`.
    fn pass(&mut self, ms: u64, mut holds: impl FnMut(&mut [Bond; 2], u64)) {
        let end = self.now + ms;
        while self.now < end {
            self.now += 10;
            for from in 0..2 {
                while let Some((port, frame)) = self.ends[from].poll(self.now) {
                    assert_eq!(frame[6..12], self.ends[from].member(port).unwrap().mac);
                    if self.works[usize::from(port)] {
                        self.ends[1 - from].received(port, &frame, self.now);
                    }
                }
            }
            holds(&mut self.ends, self.now);
        }
    }

    fn ports(&mut self) -> [Vec<u8>; 2] {
        [0, 1].map(|end| self.ends[end].plan().ports().to_vec())
    }
}

/// Let `ms` pass for a bond that nobody speaks to. Returns how many messages it sent.
fn alone(bond: &mut Bond, now: &mut u64, ms: u64) -> usize {
    let (end, mut sent) = (*now + ms, 0);
    while *now < end {
        *now += 10;
        while bond.poll(*now).is_some() {
            sent += 1;
        }
    }
    sent
}

#[test]
fn two_bonds_find_each_other_and_a_cable_that_is_cut_takes_no_other_along() {
    let mut cables = Cables::new(&[]);
    cables.pass(2_500, |_, _| {});
    assert_eq!(cables.ports(), [[0, 1], [0, 1]]);
    let [end, _] = &cables.ends;
    let state = lacp::ACTIVE | lacp::AGGREGATES | lacp::IN_SYNC | lacp::COLLECTS | lacp::DISTRIBUTES;
    assert_eq!(end.members().map(|member| member.lacp.actor.state).collect::<Vec<_>>(), [state; 2]);
    let (number, count, group) = end.carrying().unwrap();
    assert_eq!((number, count, group.partner), (1, 2, MACS[1][0]));

    // The first port goes. The other carries at each moment.
    cables.works[0] = false;
    let now = cables.now;
    cables.ends.iter_mut().for_each(|end| end.link(0, false, now));
    assert_eq!(cables.ports(), [[1], [1]]);
    cables.pass(5_000, |ends, _| ends.iter_mut().for_each(|end| assert_eq!(end.plan().ports(), [1])));
    cables.works[0] = true;
    let now = cables.now;
    cables.ends.iter_mut().for_each(|end| end.link(0, true, now));
    cables.pass(5_000, |ends, _| ends.iter_mut().for_each(|end| assert!(end.plan().ports().contains(&1))));
    assert_eq!(cables.ports(), [[0, 1], [0, 1]]);
    assert_eq!(cables.ends[0].members().map(|member| member.failures).collect::<Vec<_>>(), [1, 0]);

    // In the steady state each end speaks every 30 seconds.
    let mut sent = 0;
    for _ in 0..6_000 {
        cables.now += 10;
        while let Some((port, frame)) = cables.ends[0].poll(cables.now) {
            sent += 1;
            cables.ends[1].received(port, &frame, cables.now);
        }
        while let Some((port, frame)) = cables.ends[1].poll(cables.now) {
            cables.ends[0].received(port, &frame, cables.now);
        }
    }
    assert!((2..=6).contains(&sent), "{sent} messages in a minute on two ports");
}

#[test]
fn without_a_partner_one_port_works_until_there_is_one() {
    let mut end = bond(MACS[0], LACP, &[]);
    let mut now = 0;
    alone(&mut end, &mut now, 2_900);
    assert!(end.plan().ports().is_empty());
    alone(&mut end, &mut now, 200);
    let plan = end.plan();
    assert_eq!((plan.ports(), plan.takes(0), plan.takes(1)), (&[0][..], true, false));
    // It stays that one, and the switch hears when it is another.
    alone(&mut end, &mut now, 100_000);
    assert_eq!(end.plan().ports(), [0]);
    end.link(0, false, now);
    assert_eq!((end.plan().ports(), end.moves()), (&[1][..], true));
    end.link(0, true, now);
    alone(&mut end, &mut now, 10_000);
    assert_eq!(end.plan().ports(), [1]);

    // Then the switch learns the protocol.
    let mut cables = Cables { ends: [end, bond(MACS[1], LACP, &[])], works: [true; 2], now };
    cables.ends[1].link(0, true, now);
    cables.pass(3_000, |_, _| {});
    assert_eq!(cables.ports(), [[0, 1], [0, 1]]);
    assert!(!cables.ends[0].moves());
}

#[test]
fn a_partner_that_falls_silent_is_one_no_more() {
    for (fast, last) in [(1, 3_000), (0, 90_000)] {
        let mut cables = Cables::new(&[Change::Fast(fast)]);
        cables.pass(5_000, |_, _| {});
        assert_eq!(cables.ports()[0], [0, 1]);
        // The second cable has a link, and nothing comes through it.
        cables.works[1] = false;
        cables.pass(last + 1_100, |ends, _| assert!(ends[0].plan().ports().contains(&0)));
        assert_eq!(cables.ports()[0], [0], "fast: {fast}");
        // On its own it is no part of what works, though it could carry.
        cables.pass(10_000, |ends, _| assert_eq!(ends[0].plan().ports(), [0]));
    }
}

/// What a partner says by `port`: that it is `them`, and that the bond's port is `us`.
fn says(them: lacp::Side, us: lacp::Side) -> [u8; FRAME] {
    let mut frame = [0; FRAME];
    frame[..6].copy_from_slice(&lacp::SLOW_GROUP);
    frame[12..14].copy_from_slice(&lacp::ETHERTYPE_SLOW.to_be_bytes());
    frame[14..16].copy_from_slice(&[1, 1]);
    frame[56..58].copy_from_slice(&[3, 16]);
    for (at, kind, side) in [(16, 1, them), (36, 2, us)] {
        frame[at..at + 2].copy_from_slice(&[kind, 20]);
        frame[at + 2..at + 4].copy_from_slice(&side.system_priority.to_be_bytes());
        frame[at + 4..at + 10].copy_from_slice(&side.system);
        frame[at + 10..at + 12].copy_from_slice(&side.key.to_be_bytes());
        frame[at + 12..at + 14].copy_from_slice(&side.port_priority.to_be_bytes());
        frame[at + 14..at + 16].copy_from_slice(&side.port.to_be_bytes());
        frame[at + 16] = side.state;
    }
    frame
}

/// A partner that is all for it.
const ALL: u8 = lacp::ACTIVE | lacp::AGGREGATES | lacp::IN_SYNC | lacp::COLLECTS | lacp::DISTRIBUTES;

fn partner(port: u16, key: u16) -> lacp::Side {
    lacp::Side { system_priority: 1, system: [4; 6], key, port_priority: 1, port, state: ALL }
}

#[test]
fn a_partner_that_does_not_agree_has_one_port() {
    let mut now = 0;
    let mut turn = |end: &mut Bond, them: &dyn Fn(u16) -> lacp::Side, us: &dyn Fn(lacp::Side) -> lacp::Side, ms: u64| {
        let mut sent = 0;
        for _ in 0..ms / 10 {
            now += 10;
            for port in 0..2 {
                let own = end.member(port).unwrap().lacp.actor;
                end.received(port, &says(them(u16::from(port)), us(own)), now);
            }
            while end.poll(now).is_some() {
                sent += 1;
            }
        }
        sent
    };
    // It is in sync, it says, with somebody else.
    let mut end = bond(MACS[0], LACP, &[]);
    let stranger = |own| lacp::Side { system: [6; 6], ..own };
    let sent = turn(&mut end, &|port| partner(port, 7), &stranger, 2_900);
    assert!(end.plan().ports().is_empty());
    let sent = sent + turn(&mut end, &|port| partner(port, 7), &stranger, 7_100);
    // It had as long as one that is silent. Then one port carries, and only one.
    let plan = end.plan();
    assert_eq!((plan.ports(), plan.takes(0), plan.takes(1), end.moves()), (&[0][..], true, false, true));
    assert_eq!(end.carrying(), None);
    // To correct it takes three messages a second for each port, and no more.
    assert!((40..=66).contains(&sent), "{sent} messages");
    // Without that port's link it is the other one, at once, and it stays that one.
    end.link(0, false, 10_000);
    assert_eq!(end.plan().ports(), [1]);
    end.link(0, true, 10_000);
    turn(&mut end, &|port| partner(port, 7), &stranger, 5_000);
    assert_eq!(end.plan().ports(), [1]);
    // Once it agrees, both carry.
    turn(&mut end, &|port| partner(port, 7), &|own| own, 2_500);
    assert_eq!(end.plan().ports(), [0, 1]);

    // It says that its port aggregates with nobody, and never comes into step.
    let mut end = bond(MACS[0], LACP, &[]);
    let single = |port| lacp::Side { state: lacp::ACTIVE, ..partner(port, 7) };
    turn(&mut end, &single, &|own| own, 3_100);
    assert_eq!(end.plan().ports(), [0]);

    // It does not take what comes yet.
    let mut end = bond(MACS[0], LACP, &[]);
    let deaf = |port| lacp::Side { state: ALL & !(lacp::COLLECTS | lacp::DISTRIBUTES), ..partner(port, 7) };
    turn(&mut end, &deaf, &|own| own, 5_000);
    assert_eq!(end.plan().ports(), [0]);
    turn(&mut end, &|port| partner(port, 7), &|own| own, 20);
    assert_eq!(end.plan().ports(), [0, 1]);
    assert!(end.plan().takes(0) && end.plan().takes(1));

    // The second port has another key now: a group of its own, and the first goes on.
    turn(&mut end, &|port| partner(port, 7 + port), &|own| own, 5_000);
    assert_eq!((end.plan().ports(), end.plan().takes(1)), (&[0][..], false));
    // Both have the other key. One carries until both agree on it.
    for _ in 0..250 {
        turn(&mut end, &|port| partner(port, 8), &|own| own, 10);
        assert!(!end.plan().ports().is_empty());
    }
    assert_eq!(end.plan().ports(), [0, 1]);
}

/// Neither what a message says nor when it comes matters for these: they change nothing.
#[test]
fn what_is_no_message_of_a_partner_changes_nothing() {
    let zero = says(lacp::Side::default(), lacp::Side::default());
    let bad = |change: &dyn Fn(&mut [u8; FRAME])| {
        let mut frame = zero;
        change(&mut frame);
        frame.to_vec()
    };
    let own = bond(MACS[0], LACP, &[]).member(1).unwrap().lacp.actor;
    let frames = [
        zero[..60].to_vec(),
        zero[..FRAME - 1].to_vec(),
        vec![0xff; FRAME],
        // To the bond itself, and to all: neither stays on the link.
        bad(&|frame| frame[..6].copy_from_slice(&MACS[0][0])),
        bad(&|frame| frame[..6].fill(0xff)),
        bad(&|frame| frame[14] = 3),
        // The lengths of the three parts.
        bad(&|frame| frame[17] = 0),
        bad(&|frame| frame[37] = 21),
        bad(&|frame| frame[57] = 0),
        // From this bond's other port.
        says(lacp::Side { state: ALL, ..own }, partner(0, 7)).to_vec(),
    ];
    for frame in &frames {
        // One port carries when nobody speaks, and both when somebody does.
        let mut end = bond(MACS[0], LACP, &[]);
        let mut cables = Cables::new(&[]);
        cables.pass(2_500, |_, _| {});
        for now in (0..10_000).step_by(10) {
            (0..2).for_each(|port| end.received(port, frame, now));
            while end.poll(now).is_some() {}
            assert_eq!(end.plan().ports(), if now < 3_000 { &[][..] } else { &[0] }, "{now}: {frame:x?}");
            let at = cables.now;
            (0..2).for_each(|port| cables.ends[0].received(port, frame, at));
            cables.pass(10, |ends, _| assert_eq!(ends[0].plan().ports(), [0, 1], "{frame:x?}"));
        }
    }
    // A later version has its own parts behind the ones of the first.
    let mut end = bond(MACS[0], LACP, &[]);
    for now in (0..2_500).step_by(10) {
        for port in 0..2 {
            let mut frame = says(partner(port.into(), 7), end.member(port).unwrap().lacp.actor);
            (frame[15], frame[58], frame[70]) = (2, 9, 4);
            end.received(port, &frame, now);
        }
        while end.poll(now).is_some() {}
    }
    assert_eq!(end.plan().ports(), [0, 1]);
}

/// Both cables are in a switch that knows nothing of the protocol and passes its messages on
/// to all, so that each port hears the other.
#[test]
fn a_bond_that_hears_itself_has_one_port() {
    for fast in [0, 1] {
        let mut end = bond(MACS[0], LACP, &[Change::Fast(fast)]);
        for now in (0..200_000).step_by(10) {
            while let Some((port, frame)) = end.poll(now) {
                end.received(1 - port, &frame, now);
            }
            assert_eq!(end.plan().ports(), if now < 3_000 { &[][..] } else { &[0] });
        }
    }
}

/// Whatever a partner says and whenever, and however the links come and go: once a port has
/// had a link for three seconds, some port with a link carries. As in the kernel, the bond is
/// asked again only when something comes, or at the time that it names.
#[test]
fn a_bond_with_a_link_always_carries() {
    let (mut both, mut one, mut alone) = (0, 0, 0);
    for seed in 1..=400u64 {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut random = |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 20) % n
        };
        let options = [Change::Fast(random(2) as u32), Change::Select(random(3) as u32)];
        let mut end = bond(MACS[0], LACP, &options);
        let mut since = [Some(0), Some(0)];
        // How a partner is for a while: how often it speaks, and how much of it is true.
        let (mut often, mut honest) = (100, 0);
        let mut plan = end.plan();
        let mut due = Some(0);
        for now in (0..60_000).step_by(10) {
            let mut news = due.is_some_and(|due| due <= now);
            if random(300) == 0 {
                (often, honest) = ([1, 5, 100, 3_000][random(4) as usize], random(4) * 33);
            }
            for port in 0..2u8 {
                let at = usize::from(port);
                if random(1_500) == 0 {
                    since[at] = if since[at].is_some() { None } else { Some(now) };
                    end.link(port, since[at].is_some(), now);
                    news = true;
                }
                if since[at].is_none() || random(often) != 0 {
                    continue;
                }
                let own = end.member(port).unwrap().lacp.actor;
                let mut frame = says(partner(port.into(), 7), own);
                if random(100) >= honest {
                    let systems = [[4; 6], [6; 6], [0; 6], MACS[0][0]];
                    let them = lacp::Side {
                        system: systems[random(4) as usize],
                        state: random(256) as u8,
                        ..partner(random(3) as u16, 7 + random(2) as u16)
                    };
                    let us = lacp::Side { port: random(3) as u16, state: random(256) as u8, ..own };
                    frame = says(them, us);
                    if random(4) == 0 {
                        frame[random(FRAME as u64) as usize] = random(256) as u8;
                    }
                }
                end.received(port, &frame, now);
                news = true;
            }
            if news {
                let mut sent = 0;
                while end.poll(now).is_some() {
                    sent += 1;
                    assert!(sent < 10, "it never ends");
                }
                (plan, due) = (end.plan(), end.due());
            }
            let ports = plan.ports();
            let waited = since.iter().flatten().any(|since| now - since > 3_000);
            assert!(!waited || !ports.is_empty(), "seed {seed} at {now}: {since:?} {end:?}");
            for port in 0..2 {
                let carries = ports.contains(&port);
                assert!(since[usize::from(port)].is_some() || !carries && !plan.takes(port), "seed {seed} at {now}");
                assert!(!carries || plan.takes(port), "seed {seed} at {now}");
            }
            match (ports.len(), end.carrying()) {
                (2, _) => both += 1,
                (1, Some(_)) => one += 1,
                (1, None) => alone += 1,
                _ => {}
            }
        }
    }
    // Each kind of carrying was there.
    assert!(both > 10_000 && one > 10_000 && alone > 10_000, "{both} {one} {alone}");
}

#[test]
fn the_least_number_of_links_is_kept() {
    let mut cables = Cables::new(&[Change::LeastLinks(2)]);
    cables.pass(3_000, |_, _| {});
    assert_eq!(cables.ports()[0], [0, 1]);
    let now = cables.now;
    cables.ends[0].link(1, false, now);
    assert!(cables.ports()[0].is_empty());
}

#[test]
fn one_port_is_active_and_another_stands_by() {
    const ACTIVE_BACKUP: u32 = 1;
    let mut end = bond(MACS[0], ACTIVE_BACKUP, &[]);
    assert_eq!((end.mac, end.plan().ports()), (MACS[0][0], &[0][..]));
    assert!(end.plan().takes(0) && !end.plan().takes(1));
    end.link(0, false, 100);
    assert_eq!(end.plan().ports(), [1]);
    // It stays the active one, but for a primary one.
    end.link(0, true, 200);
    assert_eq!(end.plan().ports(), [1]);
    end.change(Change::Primary(Some(0)), 200).unwrap();
    assert_eq!(end.plan().ports(), [0]);
    end.change(Change::Primary(None), 200).unwrap();
    end.change(Change::Active(Some(1)), 200).unwrap();
    assert_eq!(end.plan().ports(), [1]);
    assert!(end.change(Change::Primary(Some(3)), 200).is_err());

    // Delays are whole looks: 250 is 200. A link that comes back sooner never went.
    end.change(Change::DownDelay(250), 200).unwrap();
    end.change(Change::UpDelay(300), 200).unwrap();
    assert_eq!(end.settings.down_delay, 200);
    end.link(1, false, 1_000);
    assert_eq!((end.plan().ports(), end.due()), (&[1][..], Some(1_200)));
    end.link(1, true, 1_100);
    end.link(1, false, 1_150);
    assert!(end.poll(1_340).is_none());
    assert_eq!(end.plan().ports(), [1]);
    assert!(end.poll(1_350).is_none());
    assert_eq!(end.plan().ports(), [0]);
    end.link(1, true, 2_000);
    end.change(Change::Primary(Some(1)), 2_000).unwrap();
    assert_eq!(end.plan().ports(), [0]);
    assert!(end.poll(2_300).is_none());
    assert_eq!(end.plan().ports(), [1]);
    // With no other one, the first that comes back does not wait.
    end.link(0, false, 3_000);
    end.link(1, false, 3_000);
    assert!(end.poll(3_200).is_none());
    assert!(end.plan().ports().is_empty());
    end.link(0, true, 3_300);
    assert_eq!(end.plan().ports(), [0]);
}

/// The start of a frame with an IPv4 packet from 10.0.0.1 to 10.0.0.2.
fn frame4(protocol: u8, ports: [u16; 2], fragment: u16) -> Vec<u8> {
    let mut frame = vec![2, 0, 0, 0, 0, 0xb0, 2, 0, 0, 0, 0, 0xa0, 8, 0, 0x45, 0, 0, 40, 0, 0];
    frame.extend(fragment.to_be_bytes());
    frame.extend([64, protocol, 0, 0, 10, 0, 0, 1, 10, 0, 0, 2]);
    ports.iter().for_each(|port| frame.extend(port.to_be_bytes()));
    frame
}

/// Defect: /proc/net/bonding/ said that nobody knows the speed of a port.
#[test]
fn the_text_has_the_speed_of_each_port_and_of_the_bond() {
    let bond = bond(MACS[0], 1, &[]);
    let speed = |port| match port {
        None => Some((1000, true)),
        Some(0) => Some((100, false)),
        Some(_) => None,
    };
    let mut text = String::new();
    bond.show(&mut text, true, &|_| interface::name("eth0"), &speed).unwrap();
    let lines: Vec<_> = text.lines().filter(|line| line.starts_with("Speed") || line.starts_with("Duplex")).collect();
    let [whole, first, second] = [["Speed: 1000 Mbps", "Duplex: full"], ["Speed: 100 Mbps", "Duplex: half"], ["Speed: Unknown", "Duplex: Unknown"]];
    assert_eq!(lines, [whole, first, second].concat());
}

#[test]
fn a_connection_keeps_to_its_port() {
    const XOR: u32 = 2;
    let pick = |hash: u32, frame: &[u8]| {
        let mut end = bond(MACS[0], XOR, &[Change::Hash(hash)]);
        let plan = Plan::unpack(end.plan().pack());
        assert_eq!(plan, end.plan());
        let [port] = *plan.picks(frame, || panic!("a turn")) else { panic!("not one port") };
        // TCP asks for the port before there is a frame, with the addresses and ports alone.
        let mut bare = frame.to_vec();
        bare.iter_mut().take(12).for_each(|byte| *byte = 0);
        assert_eq!(plan.picks_by_ports(&bare), (hash == 1).then_some(port));
        port
    };
    let (layer2, layer34, layer23) = (0, 1, 2);
    let tcp = |port| frame4(6, [port, 22], 0x4000);
    // The document's formulas: hardware addresses and the type, 0xb0 ^ 0xa0 ^ 0x0800, and
    // with the addresses 0x810 ^ 3 ^ 8, whose upper half is 0.
    assert_eq!((pick(layer2, &tcp(1)), pick(layer23, &tcp(1))), (0, 1));
    // 0x9c40_0016 ^ 3 is 0x9c40_0015. That ^ >> 16 is 0x9c40_9c55, ^ >> 8 ends in 0xc9, and
    // >> 1 is even. With the source port 0x9c42 it is odd.
    assert_eq!((pick(layer34, &tcp(0x9c40)), pick(layer34, &tcp(0x9c42))), (0, 1));
    // The fragments of a packet stay together, the first one with its ports too.
    let parts = [frame4(17, [0x9c42, 22], 0x2000), frame4(17, [1, 2], 0x00b9)];
    assert_eq!(pick(layer34, &parts[0]), pick(layer34, &parts[1]));
    // Connections of one host spread over both.
    let spread: Vec<u8> = (0..100).map(|port| pick(layer34, &tcp(40_000 + port * 2))).collect();
    let second = spread.iter().filter(|port| **port == 1).count();
    assert!((30..=70).contains(&second), "{second} of 100");
    // IPv6's too, and what is no IP, or cut, has a port all the same.
    let mut six = vec![0; 14 + 44];
    (six[12], six[13], six[20]) = (0x86, 0xdd, 6);
    let other = [&six[..56], &[0, 2]].concat();
    assert_ne!(pick(layer34, &six), pick(layer34, &other));
    for len in 0..34 {
        pick(layer34, &tcp(1)[..len]);
    }
}

#[test]
fn round_robin_takes_turns_and_broadcast_takes_all() {
    let frame = frame4(6, [1, 2], 0);
    let plan = bond(MACS[0], 0, &[]).plan();
    assert_eq!([4, 5].map(|turn| plan.picks(&frame, || turn).to_vec()), [[0], [1]]);
    assert_eq!(bond(MACS[0], 3, &[]).plan().picks(&frame, || 0), [0, 1]);
    // Nothing leaves by a bond that is down, or without a link.
    let mut end = bond(MACS[0], 0, &[]);
    end.link(0, false, 0);
    assert_eq!(end.plan().ports(), [1]);
    end.set_up(false, 0);
    assert!(end.plan().picks(&frame, || 0).is_empty());
}

#[test]
fn an_option_is_set_when_linux_let_it() {
    // As `ip link set bond0 type bond` answered in a container.
    let mut end = bond(MACS[0], LACP, &[]);
    assert_eq!(end.change(Change::Mode(1), 0).unwrap_err().1, "The bond has ports, and this option is set without any");
    assert_eq!(end.change(Change::Fast(1), 0).unwrap_err().1, "The bond is up, and this option is set while it is down");
    assert_eq!(end.change(Change::Select(1), 0).unwrap_err().0, EBUSY);
    assert_eq!(end.change(Change::Primary(Some(0)), 0).unwrap_err().0, EOPNOTSUPP);
    assert_eq!(end.change(Change::Mode(6), 0).unwrap_err().0, EOPNOTSUPP);
    end.change(Change::Monitor(200), 0).unwrap();
    end.change(Change::UpDelay(450), 0).unwrap();
    end.change(Change::Hash(1), 0).unwrap();
    assert_eq!(end.settings.up_delay, 400);
}

#[test]
fn the_table_has_a_bond_in_place_of_its_ports() {
    let mut table = Table::new();
    table.set_ports(2);
    let lease = interface::Lease {
        ip: [10, 1, 0, 9],
        mask: [255, 255, 255, 0],
        gateway: [10, 1, 0, 1],
        routes: [None; interface::LEASE_EXTRA_ROUTES],
        mtu: None,
        expires_at: u64::MAX,
    };
    let (eth0, eth1) = (Link::Ethernet(0), Link::Ethernet(1));
    table.set_lease(eth0, lease, false).unwrap();
    assert_eq!(table.add_bond(&interface::name("eth1")), Err(EEXIST));
    let bond0 = table.add_bond(&interface::name("bond0")).unwrap();
    assert_eq!((bond0.index(), table.names().text(bond0), table.is_up(bond0)), (4, "bond0", false));
    assert_eq!(table.add_bond(&interface::name("bond1")), Err(EOPNOTSUPP));
    assert_eq!(table.may_join(eth0), Err(EBUSY), "it is up");
    for port in [eth0, eth1] {
        table.set_up(&interface::name(table.names().text(port).to_owned().as_str()), false).unwrap();
        table.may_join(port).unwrap();
        table.join(port);
        assert!(table.may_join(port).is_err() && table.is_up(port));
    }
    // The first port's lease is gone, a late one is refused, and the bond gets it.
    assert!(table.addresses().iter().all(|address| address.link == Link::Loopback) && table.routes().is_empty());
    assert!(table.set_lease(eth0, lease, false).is_err());
    assert_eq!(table.set_address(&interface::name("eth0"), [10, 1, 0, 8]), Err(EBUSY));
    table.set_up(&interface::name("bond0"), true).unwrap();
    table.set_linked(bond0, true);
    table.set_lease(bond0, lease, false).unwrap();
    let config = table.config(|| 0);
    let way = config.way([0; 4], [8, 8, 8, 8], None).unwrap();
    assert_eq!((way.link, way.source, table.routes()[0].metric), (bond0, lease.ip, 0));
    // DHCP's own packets go by the bond too: its ports have no part in a broadcast.
    assert_eq!(config.ports().collect::<Vec<_>>(), [bond0]);
    assert_eq!(config.way([0; 4], [255; 4], None).unwrap().link, bond0);

    table.part(eth1);
    assert!(!table.is_up(eth1) && !table.is_bonded(eth1) && table.is_bonded(eth0));
    table.part(eth0);
    table.remove_bond();
    assert!(table.bond().is_none() && table.names().exactly(&interface::name("bond0")).is_err());
    assert!(table.routes().is_empty());
}
