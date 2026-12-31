//! Which HID interfaces programs may have as `/dev/hidraw<N>`
//! (`kernel/src/drivers/hid_boot/raw.rs`), and how their reports go out
//! (`interface.rs`, whose own tests run here).

#[allow(dead_code)] // The boot keyboard's requests are the driver's.
#[path = "../kernel/src/drivers/hid_boot/interface.rs"]
mod interface;
#[allow(dead_code)] // The driver decodes with it.
#[path = "../kernel/src/drivers/hid_boot/pointer.rs"]
mod pointer;
#[path = "../kernel/src/drivers/hid_boot/raw.rs"]
mod raw;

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
