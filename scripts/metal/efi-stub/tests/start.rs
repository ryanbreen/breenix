//! What the manager starts at each answer, how long it fetches, and its port in a switch's group.
use core::cell::Cell;

use crate::answer::{parse_answer, Answer, Entry, SlotAction, Start};
use crate::group::{Member, State, PATIENCE, SILENCE};
use crate::http::fill;
use crate::lacp::FRAME;
use crate::uefi::{DEVICE_ERROR, LOAD_ERROR, TIMEOUT};

#[test]
fn only_a_wish_of_the_lab_keeps_the_newest_kernel_from_its_start() {
    use Entry::*;
    for (answer, rescue, start) in [
        ("persistent boot-1", false, Start::Newest),
        ("persistent boot-1 current\n", true, Start::Newest),
        ("busy boot-1", true, Start::Newest),
        ("", true, Start::Newest),
        ("<html>", true, Start::Newest),
        ("test", true, Start::Newest),
        ("test boot-1\ntest boot-2", true, Start::Newest),
        ("test boot-1 current", true, Start::Newest),
        ("persistent boot-1 newest", true, Start::Newest),
        ("persistent boot-1 rescue", false, Start::Newest),
        ("test boot-1\n", true, Start::TestLoop),
        ("persistent boot-1 rescue", true, Start::Slot(Rescue, SlotAction::None)),
        ("persistent boot-1 previous", true, Start::Slot(Previous, SlotAction::None)),
        ("persistent boot-1 current commit", true, Start::Slot(Current, SlotAction::Commit)),
        ("persistent boot-1 current rollback", true, Start::Slot(Current, SlotAction::Rollback)),
    ] {
        assert_eq!(parse_answer(answer.as_bytes()).start(rescue), start, "{answer:?}, rescue {rescue}");
    }
    assert_eq!(parse_answer(b"\xff\xfe boot-1").start(true), Start::Newest);
    assert_eq!(Answer::None("DHCP gave no address").start(true), Start::Newest);
}

#[test]
fn a_peer_that_gives_a_byte_at_a_time_has_one_time_for_the_whole_image() {
    let clock = Cell::new(7_000);
    let mut image = vec![0; 3 << 20];
    let mut given = 0;
    let slow = fill(&mut image, 127_000, || clock.get(), |piece| {
        clock.set(clock.get() + 100);
        given += 1;
        piece[0] = 1;
        Ok(1)
    });
    assert_eq!((slow, given, clock.get()), (Err(TIMEOUT), 1_200, 127_000));

    // One that gives what it is asked for, and less now and then, has given all of it long before.
    let mut pieces = 0;
    let clock = Cell::new(7_000);
    let quick = fill(&mut image, 127_000, || clock.get(), |piece| {
        clock.set(clock.get() + 100);
        pieces += 1;
        let got = if pieces == 2 { 5 } else { piece.len() };
        piece[..got].fill(2);
        Ok(got)
    });
    assert_eq!((quick, pieces), (Ok(()), 4));
    assert!(image.iter().all(|&byte| byte == 2));
    assert_eq!(fill(&mut image, 127_000, || 0, |_| Ok(0)), Err(LOAD_ERROR));
    assert_eq!(fill(&mut image, 127_000, || 0, |_| Err(DEVICE_ERROR)), Err(DEVICE_ERROR));
}

const PORT: [u8; 6] = [2, 0, 0, 0, 0, 1];
const SWITCH: [u8; 6] = [2, 0, 0, 0, 0, 9];
const IN_SYNC: u8 = 0x08;
const BOTH_WAYS: u8 = 0x30;
/// Where a frame has the state of who sends it, and what it says of itself and of the other.
const STATE: usize = 32;
const SELF: core::ops::Range<usize> = 18..33;
const OTHER: core::ops::Range<usize> = 38..53;

/// A switch's message with its `state`, after it heard `heard`. Written out byte for byte from the tables of IEEE
/// 802.1AX-2008 section 5.4.2, and not by the code under test.
fn message(state: u8, heard: &[u8; FRAME]) -> [u8; FRAME] {
    let mut frame = [0; FRAME];
    frame[..6].copy_from_slice(&[0x01, 0x80, 0xc2, 0, 0, 2]);
    frame[6..12].copy_from_slice(&SWITCH);
    frame[12..18].copy_from_slice(&[0x88, 0x09, 1, 1, 1, 20]);
    frame[18..20].copy_from_slice(&[0x80, 0]);
    frame[20..26].copy_from_slice(&SWITCH);
    frame[26..33].copy_from_slice(&[0x03, 0xe8, 0x80, 0, 0, 7, state]);
    frame[36..38].copy_from_slice(&[2, 20]);
    frame[OTHER].copy_from_slice(&heard[SELF]);
    frame[56..58].copy_from_slice(&[3, 16]);
    frame
}

/// Ten ticks a second from `from` to `until`. Each frame goes to `switch`, whose answer comes back at once. Returns
/// the first time that the member no longer waits.
fn run(
    member: &mut Member,
    from: u64,
    until: u64,
    link: impl Fn(u64) -> bool,
    mut switch: impl FnMut(&[u8; FRAME]) -> Option<[u8; FRAME]>,
) -> Option<u64> {
    let mut settled = None;
    for now in (from..until).step_by(100) {
        if let Some(frame) = member.tick(link(now), now) {
            if let Some(answer) = switch(&frame).filter(|_| link(now)) {
                member.received(&answer, now);
            }
        }
        if member.state(now) != State::Waiting {
            settled.get_or_insert(now);
        }
    }
    settled
}

/// A switch that is in sync once it heard the port, and passes frames both ways once the port is in sync too.
fn willing(frame: &[u8; FRAME]) -> Option<[u8; FRAME]> {
    let both = if frame[STATE] & IN_SYNC != 0 { BOTH_WAYS } else { 0 };
    Some(message(0x07 | IN_SYNC | both, frame))
}

#[test]
fn a_switch_that_groups_the_port_gets_what_it_asks_for() {
    let mut member = Member::new(PORT, 0);
    let mut first = None;
    let mut last = [0; FRAME];
    let settled = run(&mut member, 0, 5_000, |_| true, |frame| {
        first.get_or_insert(*frame);
        last = *frame;
        willing(frame)
    });
    assert_eq!(member.state(5_000), State::Grouped);
    assert!(settled.unwrap() < SILENCE, "{settled:?}");

    let first = first.unwrap();
    assert_eq!(first[..18], [0x01, 0x80, 0xc2, 0, 0, 2, 2, 0, 0, 0, 0, 1, 0x88, 0x09, 1, 1, 1, 20]);
    assert_eq!(first[20..26], PORT);
    // Active, with the short time, and able to aggregate; in the end also in sync, collecting, and distributing,
    // with the switch's own words about itself.
    assert_eq!(first[STATE] & 0x3f, 0x07);
    assert_eq!(last[STATE], 0x3f);
    assert_eq!(last[OTHER], message(0x3f, &last)[SELF]);
}

#[test]
fn a_port_without_a_willing_partner_is_a_plain_one() {
    let mut silent = Member::new(PORT, 0);
    assert_eq!(run(&mut silent, 0, 5_000, |_| true, |_| None), Some(SILENCE));
    assert_eq!(silent.state(5_000), State::Plain);

    // One that speaks and is never in sync has its time, and does not keep the machine from its start.
    let mut stubborn = Member::new(PORT, 0);
    let settled = run(&mut stubborn, 0, 12_000, |_| true, |frame| Some(message(0x07, frame)));
    assert_eq!(settled, Some(PATIENCE));
    assert_eq!(stubborn.state(12_000), State::Plain);

    let mut unplugged = Member::new(PORT, 0);
    assert_eq!(run(&mut unplugged, 0, 12_000, |_| false, willing), Some(PATIENCE));
}

#[test]
fn a_link_that_comes_late_has_its_time() {
    let late = |now| now >= 5_000;
    let mut member = Member::new(PORT, 0);
    let settled = run(&mut member, 0, 9_000, late, willing).unwrap();
    assert!((5_000..8_000).contains(&settled), "{settled}");
    assert_eq!(member.state(9_000), State::Grouped);

    let mut silent = Member::new(PORT, 0);
    assert_eq!(run(&mut silent, 0, 9_500, late, |_| None), Some(5_000 + SILENCE));
}

#[test]
fn what_is_no_message_changes_nothing() {
    let mut heard = [0; FRAME];
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut noise = |frame: &[u8; FRAME]| {
        heard = *frame;
        let mut frame = message(0x3f, frame);
        for byte in &mut frame[14..] {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            *byte = seed as u8;
        }
        Some(frame)
    };
    let mut alone = Member::new(PORT, 0);
    assert_eq!(run(&mut alone, 0, 4_000, |_| true, &mut noise), Some(SILENCE));

    let mut member = Member::new(PORT, 0);
    run(&mut member, 0, 4_000, |_| true, willing);
    let good = message(0x07, &heard);
    for length in 0..FRAME {
        member.received(&good[..length], 4_000);
    }
    // The three parts' lengths, and a message that was sent to this port alone.
    for (at, byte) in [(17, 21), (37, 0), (57, 255), (0, 2)] {
        let mut wrong = good;
        wrong[at] = byte;
        member.received(&wrong, 4_000);
    }
    assert!(member.tick(true, 4_000).is_none_or(|frame| frame[STATE] == 0x3f));
    assert_eq!(member.state(4_000), State::Grouped);
}
