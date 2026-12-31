//! Which HID interfaces programs may have as `/dev/hidraw<N>`
//! (`kernel/src/drivers/hid_boot/raw.rs`), and how their reports go out
//! (`interface.rs`, whose own tests run here). `kernel/src/drivers/hidraw/queues.rs` has
//! who reads an interface and what waits for it.

extern crate alloc;

#[allow(dead_code)] // The boot keyboard's requests are the driver's.
#[path = "../kernel/src/drivers/hid_boot/interface.rs"]
mod interface;
#[allow(dead_code)] // The driver decodes with it.
#[path = "../kernel/src/drivers/hid_boot/pointer.rs"]
mod pointer;
#[allow(dead_code)] // The driver uses all of it.
#[path = "../kernel/src/drivers/hidraw/queues.rs"]
mod queues;
#[path = "../kernel/src/drivers/hid_boot/raw.rs"]
mod raw;

use queues::{Line, Outgoing, Readers, Refusal, MOST_OUTGOING, PAUSE_NS};
use raw::Shape;

/// The report descriptor of CTAP 2.1, section 11.2.8.1: reports of 64 bytes each way.
const SECURITY_KEY: [u8; 34] = [
    0x06, 0xd0, 0xf1, 0x09, 0x01, 0xa1, 0x01, 0x09, 0x20, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x40, 0x81,
    0x02, 0x09, 0x21, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x40, 0x91, 0x02, 0xc0,
];

/// A collection of `usage` on `page`, with `body` in it.
fn application(page: u8, usage: u8, body: &[u8]) -> Vec<u8> {
    [&[0x05, page, 0x09, usage, 0xa1, 1], body, &[0xc0]].concat()
}

/// X and Y of a pointer in a physical collection, absolute or relative (HID 1.11 E.10).
fn axes(usage: u8, relative: bool) -> Vec<u8> {
    let axes = [
        0x09, 0x01, 0xa1, 0x00, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xff, 0x7f, 0x75, 0x10, 0x95,
        0x02, 0x81, if relative { 6 } else { 2 }, 0xc0,
    ];
    application(1, usage, &axes)
}

fn for_programs(descriptor: &[u8]) -> bool {
    let layout = pointer::Layout::parse(descriptor).ok();
    Shape::of(descriptor).is_for_programs(layout.as_ref().map(pointer::Layout::axes))
}

#[test]
fn a_security_key_and_a_tablet_are_for_programs_and_what_types_or_moves_is_not() {
    let key = Shape::of(&SECURITY_KEY);
    assert_eq!((key.numbered, key.input), (false, 64));
    assert!(for_programs(&SECURITY_KEY));
    assert!(for_programs(&axes(2, false)), "a tablet");
    assert!(!for_programs(&axes(2, true)), "a mouse");
    let keys = [0x05, 0x07, 0x19, 0, 0x29, 101, 0x75, 8, 0x95, 6, 0x81, 0];
    for (page, usage) in [(1, 6), (1, 7), (1, 0x80), (0x0c, 1)] {
        assert!(!for_programs(&application(page, usage, &keys)), "{page:#x} {usage:#x}");
    }
    // One collection of keys keeps the whole interface.
    assert!(!for_programs(&[&SECURITY_KEY[..], &application(1, 6, &keys)].concat()));
    // Behind two pages that were kept, and in a descriptor that keeps more than there is room
    // for, or gives back what it did not keep, nothing is hidden.
    let kept = |times: usize| [&vec![0xa4; times][..], &[0x05, 0x0c], &vec![0xb4; times]].concat();
    for times in [2, 8, 9] {
        assert!(!for_programs(&[&[0x05, 1][..], &kept(times), &[0x09, 6, 0xa1, 1, 0xc0]].concat()), "{times}");
    }
    assert!(for_programs(&[&kept(8), &SECURITY_KEY[..]].concat()));
    assert!(!for_programs(&[&kept(9), &SECURITY_KEY[..]].concat()));
    assert!(!for_programs(&[&[0xb4], &SECURITY_KEY[..]].concat()));
    // Whichever of two pages a reader takes for the usage, a keyboard is one.
    for pages in [[1, 7], [7, 1]] {
        assert!(!for_programs(&[0x05, pages[0], 0x09, 6, 0x05, pages[1], 0xa1, 1, 0xc0]), "{pages:?}");
    }
    // The usage may name its own page, and the page may be restored (6.2.2.7).
    assert!(!for_programs(&[0x05, 0x0c, 0x0b, 6, 0, 1, 0, 0xa1, 1, 0xc0]));
    assert!(!for_programs(&[0x05, 1, 0xa4, 0x05, 0x0c, 0xb4, 0x09, 6, 0xa1, 1, 0xc0]));
}

#[test]
fn the_longest_input_report_is_counted_with_its_number() {
    // Report 1 has 3 bytes in two fields, report 2 has 9 bits, and an output counts for none.
    let numbered = [
        0x06, 0, 0xff, 0x09, 1, 0xa1, 1, 0x85, 1, 0x75, 8, 0x95, 1, 0x81, 2, 0x95, 2, 0x81, 2, 0x85, 2, 0x75, 9, 0x95,
        1, 0x81, 2, 0x75, 8, 0x95, 60, 0x91, 2, 0xc0,
    ];
    let shape = Shape::of(&numbered);
    assert_eq!((shape.numbered, shape.input), (true, 4));
    // A long item is stepped over, whatever its bytes are.
    let long = [&[0xfe, 3, 0x10, 0xa1, 1, 0x85][..], &SECURITY_KEY].concat();
    assert_eq!(Shape::of(&long), Shape::of(&SECURITY_KEY));
    // Cut anywhere, a descriptor is read as far as it is whole.
    for end in 0..numbered.len() {
        assert!(Shape::of(&numbered[..end]).input <= 4);
    }
    assert_eq!(Shape::of(&[0xfe]), Shape::default());
    assert_eq!(Shape::of(&[0x77, 0xff, 0xff, 0xff, 0xff, 0x97, 0xff, 0xff, 0xff, 0xff, 0x81, 2]).input, 1 << 29);
}

/// Readers are woken one after another, and may be closed by what the first of them does.
#[test]
fn a_reader_that_closes_while_all_are_woken_hides_no_other() {
    for closes in 1..=4 {
        for at in 1..=4 {
            let mut readers = Readers::new();
            let numbers: Vec<u64> = ["a", "b", "c", "d"].map(|name| readers.add(name).unwrap()).into();
            assert_eq!(numbers, [1, 2, 3, 4]);
            let (mut last, mut woken) = (0, Vec::new());
            while let Some((number, _)) = readers.after(last) {
                woken.push(number);
                last = number;
                if number == at {
                    readers.remove(closes);
                }
            }
            let expected: Vec<u64> = (1..=4).filter(|number| *number != closes || closes <= at).collect();
            assert_eq!(woken, expected, "{closes} closes at {at}");
            assert_eq!(readers.add("e").unwrap(), 5, "a number is not given again");
        }
    }
}

/// One device with a keyboard and two interfaces for programs, whose reports go by EP0. The
/// first never answers. The worker starts and ends reports and waits for none, so each of its
/// steps here is one in which the keyboard has its turn.
#[test]
fn a_device_that_never_answers_holds_its_other_interface_up_once() {
    const PATIENCE: u64 = 5;
    let mut line: Line<(usize, usize)> = Line::new();
    let mut waiting = [Outgoing::new().unwrap(), Outgoing::new().unwrap()];
    let mut trb = 0;
    let (mut sent, mut failed) = (Vec::new(), Vec::new());
    for report in 0..MOST_OUTGOING {
        waiting[0].add(report, 0).unwrap();
        waiting[1].add(report, 0).unwrap();
    }
    assert_eq!(waiting[0].add(99, 0), Err(Refusal::Full));
    for now in 0..200 {
        if let Some(((interface, report), _)) = line.overdue(now) {
            waiting[interface].unanswered(now);
            failed.push(report);
            failed.extend(core::iter::from_fn(|| waiting[interface].next()));
        }
        // The second one's is there by the next step.
        if let Some(trbs) = line.trbs().filter(|_| line.due() != Some(now)) {
            if trb % 2 == 0 {
                sent.extend(line.ended(trbs[2]).map(|(_, report)| (now, report)));
            }
        }
        for interface in line.turns(2) {
            if let Some(report) = waiting[interface].next() {
                // An even number is the second one's.
                trb = if interface == 1 { trb + 2 - trb % 2 } else { trb + 1 + trb % 2 };
                line.send(interface, (interface, report), [trb * 100, trb * 100 + 1, trb * 100 + 2], now + PATIENCE);
                break;
            }
        }
        assert!(line.due().is_none_or(|due| due <= now + PATIENCE));
    }
    assert_eq!(failed, (0..MOST_OUTGOING).collect::<Vec<_>>());
    assert_eq!(sent.iter().map(|(_, report)| *report).collect::<Vec<_>>(), (0..MOST_OUTGOING).collect::<Vec<_>>());
    // Held up once for the time that one report has, and then never.
    let steps: Vec<u64> = sent.windows(2).map(|pair| pair[1].0 - pair[0].0).collect();
    assert_eq!(steps.iter().filter(|step| **step != 1).collect::<Vec<_>>(), [&(1 + PATIENCE)]);
    // It is sent nothing more until it says something.
    assert_eq!(waiting[0].add(1, 200), Err(Refusal::Silent));
    waiting[0].answered();
    assert_eq!(waiting[0].add(1, 200), Ok(()));
    assert_eq!(line.ended(1), None, "an event of nobody's report ends none");
}

#[test]
fn a_silent_device_gets_one_report_after_each_pause() {
    let mut waiting = Outgoing::new().unwrap();
    waiting.unanswered(5);
    assert_eq!(waiting.add('a', 4 + PAUSE_NS), Err(Refusal::Silent));
    let mut now = 5 + PAUSE_NS;
    for trial in ['b', 'c'] {
        assert_eq!(waiting.add(trial, now), Ok(()));
        // The others wait for what becomes of it.
        assert_eq!(waiting.add('d', now + 1), Err(Refusal::Silent));
        assert_eq!(waiting.next(), Some(trial));
        waiting.unanswered(now + 2);
        assert_eq!(waiting.add('e', now + 1 + PAUSE_NS), Err(Refusal::Silent));
        now += 2 + PAUSE_NS;
    }
    // The device takes this one, and no longer has to be spared.
    assert_eq!(waiting.add('f', now), Ok(()));
    waiting.answered();
    assert_eq!([waiting.add('g', now), waiting.add('h', now)], [Ok(()); 2]);
}
