//! What programs may do with a USB device: what it says of itself
//! (`kernel/src/drivers/usb_config.rs`), and who has its interfaces and what was asked of it
//! (`kernel/src/drivers/usbfs/desk.rs`).

extern crate alloc;

#[allow(dead_code)] // The hub's class is the driver's.
#[path = "../kernel/src/drivers/usb_config.rs"]
mod usb_config;
#[allow(dead_code)] // The rest is for the driver.
#[path = "../kernel/src/drivers/usbfs/desk.rs"]
mod desk;

use usb_config::{configuration, endpoints, interfaces, Endpoint, Kind, Path};
use desk::{interface_of, screen, Claim, Cut, Desk, Needs, LONGEST_CONTROL, MOST};

const FULL: u64 = 12_000_000;
const HIGH: u64 = 480_000_000;
const EPERM: i32 = 1;
const ENOENT: i32 = 2;
const ENOMEM: i32 = 12;
const EBUSY: i32 = 16;
const ENODEV: i32 = 19;
const EINVAL: i32 = 22;

fn interface(number: u8, setting: u8, class: u8) -> Vec<u8> {
    vec![9, 4, number, setting, 0, class, 0, 0, 0]
}

fn endpoint(address: u8, kind: u8, packet: u16, interval: u8) -> Vec<u8> {
    let [low, high] = packet.to_le_bytes();
    vec![7, 5, address, kind, low, high, interval]
}

fn config(value: u8, parts: &[Vec<u8>]) -> Vec<u8> {
    let body = parts.concat();
    let [low, high] = (body.len() as u16 + 9).to_le_bytes();
    [vec![9, 2, low, high, 1, value, 0, 0x80, 50], body].concat()
}

/// A reader for smart cards: the class descriptor, two bulk endpoints, and one that says
/// that a card came or went.
fn reader() -> Vec<u8> {
    let mut class = vec![0; 54];
    class[..2].copy_from_slice(&[54, 0x21]);
    let ends = [endpoint(0x81, 2, 64, 0), endpoint(2, 2, 64, 0), endpoint(0x83, 3, 8, 16)];
    config(1, &[interface(0, 0, 0x0b), class, ends.concat()])
}

#[test]
fn a_reader_has_its_three_endpoints() {
    let raw = [vec![18; 18], reader(), config(2, &[interface(5, 0, 3)])].concat();
    let own = configuration(&raw, 1).unwrap();
    assert_eq!(own, reader());
    assert_eq!(interfaces(own).map(|i| (i[2], i[5])).collect::<Vec<_>>(), [(0, 0x0b)]);
    let found = endpoints(own, FULL).unwrap();
    let shape = |e: &Endpoint| (e.address, e.kind, e.packet, e.dci());
    assert_eq!(found.iter().map(shape).collect::<Vec<_>>(), [
        (0x81, Kind::Bulk, 64, 3),
        (2, Kind::Bulk, 64, 4),
        (0x83, Kind::Interrupt, 8, 7),
    ]);
    assert_eq!(interface_of(&found, 0x83), Ok(0));
    assert_eq!(interface_of(&found, 0x82), Err(ENOENT));
    assert_eq!(configuration(&raw, 2).unwrap()[9..], interface(5, 0, 3));
    assert_eq!(configuration(&raw, 3), None);
}

#[test]
fn descriptors_that_lie_name_nothing() {
    // A configuration that says that it is longer than what there is, or shorter than its
    // own head.
    for total in [200u16, 8, 0] {
        let mut raw = [vec![18; 18], reader()].concat();
        raw[20..22].copy_from_slice(&total.to_le_bytes());
        assert_eq!(configuration(&raw, 1), None, "{total}");
    }
    assert_eq!(configuration(&[18; 10], 1), None);
    // A descriptor without a length, and one that leaves its configuration, end the list.
    for length in [0, 1, 100] {
        let mut own = config(1, &[interface(0, 0, 0xff), endpoint(0x81, 2, 64, 0), endpoint(2, 2, 64, 0)]);
        own[9 + 9 + 7] = length;
        let found = endpoints(&own, FULL).unwrap();
        assert_eq!(found.iter().map(|e| e.address).collect::<Vec<_>>(), [0x81], "{length}");
    }
    let bad = |end: Vec<u8>, speed| endpoints(&config(1, &[interface(0, 0, 0xff), end]), speed).unwrap().is_empty();
    // EP0, packets of no byte and of too many, an interval of 0, bulk at low speed, four
    // packets in a microframe, isochronous, and an endpoint without an interface.
    assert!(bad(endpoint(0x80, 2, 64, 0), FULL));
    assert!(bad(endpoint(1, 2, 0, 0), FULL));
    assert!(bad(endpoint(1, 2, 65, 0), FULL));
    assert!(bad(endpoint(1, 2, 513, 0), HIGH));
    assert!(bad(endpoint(1, 3, 8, 0), FULL));
    assert!(bad(endpoint(1, 2, 8, 0), 1_500_000));
    assert!(bad(endpoint(1, 3, 3 << 11 | 64, 4), HIGH));
    assert!(bad(endpoint(1, 1, 64, 1), FULL));
    assert!(endpoints(&config(1, &[endpoint(1, 2, 64, 0)]), FULL).unwrap().is_empty());
    // The first one to name an interface, or an endpoint, has it. Another setting's
    // endpoints are not there until it is chosen, which no program can do.
    let twice = config(1, &[
        interface(0, 0, 3),
        endpoint(0x81, 3, 8, 10),
        interface(1, 0, 0x0b),
        endpoint(0x81, 2, 64, 0),
        interface(0, 0, 0x0b),
        endpoint(0x82, 2, 64, 0),
        interface(1, 1, 0x0b),
        endpoint(0x83, 2, 64, 0),
    ]);
    assert_eq!(interfaces(&twice).map(|i| (i[2], i[5])).collect::<Vec<_>>(), [(0, 3), (1, 0x0b)]);
    let found = endpoints(&twice, FULL).unwrap();
    assert_eq!(found.iter().map(|e| (e.interface, e.address)).collect::<Vec<_>>(), [(0, 0x81)]);
}

#[test]
fn a_place_behind_hubs() {
    let root = Path::root(2);
    let deep = root.under(1).unwrap().under(4).unwrap();
    assert_eq!((deep.to_string().as_str(), deep.port(), deep.route()), ("2.1.4", 4, 0x41));
    assert_eq!((root.to_string().as_str(), root.route(), root.is_root()), ("2", 0, true));
    assert!(deep.is_behind(&root) && !root.is_behind(&deep) && !deep.is_behind(&deep));
    assert!(!Path::root(21).is_behind(&root));
    // Five hubs, and no sixth one.
    let last = (0..5).try_fold(root, |path, _| path.under(15)).unwrap();
    assert_eq!(last.route(), 0xf_ffff);
    assert_eq!(last.under(1), None);
    assert_eq!(root.under(0), None);
}

#[test]
fn an_interface_has_one_owner() {
    let mut desk = Desk::<u32>::new(2).unwrap();
    let (a, b) = (desk.open().unwrap(), desk.open().unwrap());
    assert_eq!(desk.claim(a, 0), Ok(Claim::New));
    assert_eq!(desk.claim(a, 0), Ok(Claim::Held));
    assert_eq!(desk.claim(b, 0), Err(EBUSY));
    assert_eq!(desk.claim(b, 1), Ok(Claim::New));
    // Nobody uses an endpoint of an interface that he does not have.
    assert_eq!(desk.submit(b, Some(0), 0x81, None, 1), Err(EBUSY));
    assert_eq!(desk.release(b, 0), Err(EINVAL));
    assert_eq!(desk.release(a, 0), Ok(()));
    assert_eq!(desk.submit(a, Some(0), 0x81, None, 1), Err(EBUSY));
    assert_eq!(desk.claim(b, 0), Ok(Claim::New));
}

#[test]
fn a_file_closed_in_the_middle_gives_all_back_once_nothing_runs() {
    let mut desk = Desk::new(1).unwrap();
    let (a, b) = (desk.open().unwrap(), desk.open().unwrap());
    desk.claim(a, 0).unwrap();
    for (end, request) in [(0x81, 1), (0x81, 2), (2, 3)] {
        desk.submit(a, Some(0), end, None, request).unwrap();
    }
    assert_eq!(desk.next(|_| true), Some(&1));
    // The next one of the same endpoint waits, and that of another does not.
    assert_eq!(desk.next(|_| true), Some(&3));
    assert_eq!(desk.next(|_| true), None);
    assert!(desk.close(a));
    assert_eq!(desk.claim(a, 0), Err(ENODEV));
    assert_eq!(desk.claim(b, 0), Ok(Claim::Soon));
    assert!(!desk.settle());
    assert_eq!(desk.cut_waiting(0), Some((2, Cut::Discarded)));
    assert_eq!(desk.cut_waiting(0), None);
    for request in [1, 3] {
        let (end, cut) = desk.cut_running(0).unwrap();
        assert_eq!((desk.ended(end), cut), (Some(request), Cut::Discarded));
    }
    assert_eq!(desk.cut_running(0), None);
    assert!(desk.settle());
    assert_eq!(desk.claim(b, 0), Ok(Claim::New));
    // One of which nothing runs leaves nothing to the worker.
    assert!(!desk.close(b));
    assert!(!desk.settle());
    assert_eq!(desk.holder(0), None);
}

#[test]
fn a_transfer_is_cut_when_its_time_is_up_or_it_is_taken_back() {
    let mut desk = Desk::new(1).unwrap();
    let file = desk.open().unwrap();
    desk.claim(file, 0).unwrap();
    desk.submit(file, Some(0), 0x81, Some(50), 1).unwrap();
    desk.submit(file, Some(0), 0x81, Some(40), 2).unwrap();
    desk.submit(file, Some(0), 2, None, 3).unwrap();
    assert_eq!(desk.due(), Some(40));
    // One that cannot begin is passed over.
    assert_eq!(desk.next(|request| *request == 3), Some(&3));
    assert_eq!(desk.next(|_| true), Some(&1));
    assert_eq!(desk.cut_waiting(39), None);
    assert_eq!(desk.cut_waiting(40), Some((2, Cut::Late)));
    assert_eq!(desk.cut_running(49), None);
    assert_eq!(desk.cut_running(50), Some((0x81, Cut::Late)));
    assert_eq!(desk.ended(0x81), Some(1));
    // It had ended before it was taken back.
    assert!(!desk.discard(|_, _, request| *request == 1));
    assert!(desk.discard(|_, _, request| *request == 3));
    assert!(!desk.discard(|_, _, request| *request == 3));
    assert_eq!(desk.cut_running(0), Some((2, Cut::Discarded)));
    assert!(desk.has(|_, end, _| end == 2));
    assert_eq!(desk.ended(2), Some(3));
    assert!(!desk.has(|_, _, _| true));
    assert_eq!(desk.due(), None);
}

#[test]
fn a_device_takes_so_many_requests_and_none_once_it_is_gone() {
    let mut desk = Desk::new(1).unwrap();
    let file = desk.open().unwrap();
    desk.claim(file, 0).unwrap();
    for request in 0..MOST {
        desk.submit(file, Some(0), 2, None, request).unwrap();
    }
    assert_eq!(desk.submit(file, None, 0, None, MOST), Err(ENOMEM));
    assert_eq!(desk.next(|_| true), Some(&0));
    desk.pull_out();
    assert_eq!(desk.submit(file, None, 0, None, 9), Err(ENODEV));
    assert_eq!(desk.open(), Err(ENODEV));
    let left: Vec<_> = core::iter::from_fn(|| desk.take_any()).collect();
    assert_eq!(left.len(), MOST);
}

#[test]
fn a_control_request_does_not_change_what_the_kernel_set() {
    let setup = |kind, request, value: u16, index: u16, length: u16| {
        let ([a, b], [c, d], [e, f]) = (value.to_le_bytes(), index.to_le_bytes(), length.to_le_bytes());
        screen([kind, request, a, b, c, d, e, f])
    };
    // SET_ADDRESS, SET_DESCRIPTOR, SET_CONFIGURATION, SET_INTERFACE, and a test mode.
    assert_eq!(setup(0, 5, 9, 0, 0), Err(EPERM));
    assert_eq!(setup(0, 7, 0x100, 0, 18), Err(EPERM));
    assert_eq!(setup(0, 9, 1, 0, 0), Err(EPERM));
    assert_eq!(setup(1, 11, 1, 0, 0), Err(EPERM));
    // To whomever they say they go, and whatever is in the bits that have no meaning.
    assert_eq!(setup(3, 9, 1, 0, 0), Err(EPERM));
    assert_eq!(setup(0, 3, 2, 0x100, 0), Err(EPERM));
    // Its descriptors are everyone's.
    assert_eq!(setup(0x80, 6, 0x300, 0, 255), Ok(Needs::Nothing));
    assert_eq!(setup(0xa1, 2, 0, 3, 4), Ok(Needs::Interface(3)));
    assert_eq!(setup(0x21, 1, 0, 3, 0), Ok(Needs::Interface(3)));
    assert_eq!(setup(0x40, 9, 0, 0, 0), Ok(Needs::WholeDevice));
    assert_eq!(setup(0x23, 3, 8, 1, 0), Ok(Needs::WholeDevice));
    assert_eq!(setup(2, 1, 0, 0x81, 0), Ok(Needs::ClearHalt(0x81)));
    assert_eq!(setup(0x82, 0, 0, 0x81, 2), Ok(Needs::Endpoint(0x81)));
    assert_eq!(setup(0x82, 0, 0, 0, 2), Ok(Needs::Nothing));
    assert_eq!(setup(0xc0, 1, 0, 0, LONGEST_CONTROL as u16 + 1), Err(EINVAL));
    assert_eq!(setup(0x84, 1, 0, 0, 0), Err(EINVAL));
    // The direction says nothing without a length, and does not hide what a request does.
    assert_eq!(setup(0x80, 9, 2, 0, 0), Err(EPERM));
    assert_eq!(setup(0x80, 5, 9, 0, 0), Err(EPERM));
    assert_eq!(setup(0x81, 11, 1, 0, 0), Err(EPERM));
    assert_eq!(setup(0x80, 3, 2, 0x100, 0), Err(EPERM));
    assert_eq!(setup(0x82, 1, 0, 0x81, 0), Ok(Needs::ClearHalt(0x81)));
    assert_eq!(setup(0xa3, 1, 1, 2, 0), Ok(Needs::WholeDevice));
    assert_eq!(setup(0xa3, 0, 0, 2, 4), Ok(Needs::Nothing));
    // What a maker's own request does is not known, whatever its direction.
    assert_eq!(setup(0xc0, 6, 0, 0, 16), Ok(Needs::WholeDevice));
}

/// Each type, request, and length of 0 or 1, by what USB 2.0 has them do (tables 9-2 to 9-4,
/// and 11-15 and 11-16 for a hub).
#[test]
fn no_way_to_write_a_request_gets_it_past_the_list() {
    for (kind, request, length) in
        (0..=255u8).flat_map(|kind| (0..=255u8).flat_map(move |request| [0, 1].map(|length| (kind, request, length))))
    {
        // Feature 2 is a test mode, and endpoint 1, or interface 1, is whom it goes to.
        for feature in [0, 1, 2] {
            let answer = screen([kind, request, feature, 0, 1, 0, length, 0]);
            let (class, to) = (kind & 0x60, kind & 0x1f);
            let what = format!("{kind:#04x} {request} {feature} {length}: {answer:?}");
            if class == 0x60 || to > 3 {
                assert_eq!(answer, Err(EINVAL), "{what}");
                continue;
            }
            let changes = class == 0 && (matches!(request, 5 | 7 | 9 | 11) || request == 3 && feature == 2);
            assert_eq!(answer == Err(EPERM), changes, "{what}");
            if changes {
                continue;
            }
            let clears = class == 0 && request == 1 && feature == 0 && to == 2;
            let harmless = matches!((class, request), (0, 0 | 6 | 8 | 10 | 12) | (0x20, 0 | 6));
            let expected = match to {
                1 => Needs::Interface(1),
                2 if clears => Needs::ClearHalt(1),
                2 => Needs::Endpoint(1),
                _ if harmless && kind >= 0x80 && length == 1 => Needs::Nothing,
                _ => Needs::WholeDevice,
            };
            assert_eq!(answer, Ok(expected), "{what}");
        }
    }
}

#[test]
fn an_endpoint_that_cannot_be_used_ends_what_waits_for_it() {
    let mut desk = Desk::new(1).unwrap();
    let file = desk.open().unwrap();
    desk.claim(file, 0).unwrap();
    for (end, request) in [(0x81, 1), (0x81, 2), (2, 3), (0x81, 4)] {
        desk.submit(file, Some(0), end, None, request).unwrap();
    }
    assert_eq!(desk.next(|_| true), Some(&1));
    assert_eq!(desk.ended(0x81), Some(1));
    let ended: Vec<_> = core::iter::from_fn(|| desk.take_waiting(0x81)).collect();
    assert_eq!(ended, [2, 4]);
    assert_eq!(desk.next(|_| true), Some(&3));
}
