//! Programs of socket filters: which ones are refused, and what the others take
//! of a packet, each as a Linux kernel answered (black-box runs).

use super::filter::{Filter, Packet, INSTRUCTION, MAX};
use crate::syscall::errno::EINVAL;

type Line = (u16, u8, u8, u32);

fn check(lines: &[Line]) -> Result<Filter, i32> {
    let mut bytes = Vec::with_capacity(lines.len() * INSTRUCTION);
    for &(code, yes, no, k) in lines {
        bytes.extend_from_slice(&code.to_ne_bytes());
        bytes.extend_from_slice(&[yes, no]);
        bytes.extend_from_slice(&k.to_ne_bytes());
    }
    Filter::check(&bytes)
}

const RET: Line = (0x06, 0, 0, 9);

#[test]
fn a_program_that_could_misbehave_is_refused() {
    let refused: &[(&str, &[Line])] = &[
        ("nothing", &[]),
        ("no return at the end", &[(0x00, 0, 0, 1)]),
        ("a jump past the end", &[(0x05, 0, 0, 1), RET]),
        ("a jump back", &[RET, (0x05, 0, 0, u32::MAX - 1), RET]),
        ("a branch past the end", &[(0x15, 0, 1, 0), RET]),
        ("a branch at the end", &[(0x15, 0, 0, 0)]),
        ("an unknown code", &[(0xffff, 0, 0, 0), RET]),
        ("an unknown code that nothing reaches", &[RET, (0x0d, 0, 0, 0), RET]),
        ("a division by 0", &[(0x34, 0, 0, 0), RET]),
        ("a remainder by 0", &[(0x94, 0, 0, 0), RET]),
        ("a shift by 32", &[(0x64, 0, 0, 32), RET]),
        ("a word past the memory", &[(0x02, 0, 0, 16), RET]),
        ("a word nobody wrote", &[(0x60, 0, 0, 3), RET]),
        ("a word written on one way", &[(0x15, 0, 1, 0), (0x02, 0, 0, 3), (0x61, 0, 0, 3), RET]),
        ("an unknown place", &[(0x20, 0, 0, 0xffff_f001), RET]),
    ];
    for (what, program) in refused {
        assert_eq!(check(program).err(), Some(EINVAL), "{what}");
    }
    let mut most = vec![(0x05, 0, 0, 0); MAX - 1];
    most.push(RET);
    assert!(check(&most).is_ok());
    most.push(RET);
    assert_eq!(check(&most).err(), Some(EINVAL));
}

#[test]
fn a_program_takes_what_it_says_of_a_packet() {
    // An IPv4 header of 24 bytes behind an Ethernet one, and a byte 0x35 after it.
    let mut frame = [0u8; 60];
    (frame[12], frame[14], frame[38]) = (8, 0x46, 0x35);
    let whole = Packet { frame: &frame, start: 0, network: 14, protocol: 0x0800, kind: 4, interface: 2, hardware: 1 };
    let inner = Packet { start: 14, ..whole };
    let takes = |program: &[Line], packet: &Packet| check(program).unwrap().run(packet);
    let a = (0x16, 0, 0, 0);
    let runs: &[(&str, &[Line], u32, u32)] = &[
        ("a constant", &[RET], 9, 9),
        ("the length", &[(0x80, 0, 0, 0), a], 60, 46),
        ("a load at the socket's start", &[(0x28, 0, 0, 12), a], 0x0800, 0),
        ("the last byte", &[(0x30, 0, 0, 59), (0x04, 0, 0, 1), a], 1, 0),
        ("a word past the end", &[(0x20, 0, 0, 57), (0x04, 0, 0, 1), a], 0, 0),
        ("from the network header", &[(0x30, 0, 0, 0xfff0_0000), a], 0x46, 0x46),
        ("from the link header", &[(0x28, 0, 0, 0xffe0_000c), a], 0x0800, 0x0800),
        ("the protocol", &[(0x28, 0, 0, 0xffff_f000), a], 0x0800, 0x0800),
        ("the direction", &[(0x20, 0, 0, 0xffff_f004), a], 4, 4),
        ("behind the IPv4 header", &[(0xb1, 0, 0, 14), (0x50, 0, 0, 14), a], 0x35, 0),
        ("an index that wraps", &[(0x01, 0, 0, 13), (0x48, 0, 0, u32::MAX), a], 0x0800, 0),
        ("a division by an X of 0", &[(0x00, 0, 0, 5), (0x3c, 0, 0, 0), RET], 0, 0),
        ("a shift by an X of 33", &[(0x00, 0, 0, 5), (0x01, 0, 0, 33), (0x6c, 0, 0, 0), a], 10, 10),
        ("a word from both ways", &[(0x15, 0, 2, 0), (0x02, 0, 0, 3), (0x05, 0, 0, 1), (0x03, 0, 0, 3), (0x60, 0, 0, 3), (0x04, 0, 0, 7), a], 7, 7),
        ("a test that holds", &[(0x00, 0, 0, 6), (0x45, 0, 1, 2), (0x06, 0, 0, 1), (0x06, 0, 0, 2)], 1, 1),
        ("a test that fails", &[(0x00, 0, 0, 6), (0x25, 0, 1, 6), (0x06, 0, 0, 1), (0x06, 0, 0, 2)], 2, 2),
    ];
    for (what, program, raw, cooked) in runs {
        assert_eq!((takes(program, &whole), takes(program, &inner)), (*raw, *cooked), "{what}");
    }
}
