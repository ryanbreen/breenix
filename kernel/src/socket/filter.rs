//! Socket filters (socket(7) SO_ATTACH_FILTER): a program for the BSD Packet
//! Filter of McCanne and Jacobson ("The BSD Packet Filter: A New Architecture
//! for User-level Packet Capture", 1993) that says how many bytes of a packet
//! its socket takes, 0 for none.
//!
//! `Filter::check` admits a program once, so that a run needs no check but of
//! the packet's length:
//! - Every instruction is one that `run` knows, and the last one returns.
//! - Jumps go forward and stay in the program, so a run ends after at most as
//!   many steps as there are instructions, and those are at most `MAX`.
//! - A word of the scratch memory is written on every way to where it is read,
//!   so no program sees what the kernel had there.
//! - A constant divisor is not 0, and a constant shift is below 32.
//!
//! What a program does with the packet's own numbers ends it with 0 where it
//! has no answer: a load past the packet's end, and a division by an X of 0.
//!
//! Loads from the offsets SKF_AD_OFF and up tell what is known of a packet
//! besides its bytes, and those from SKF_NET_OFF and SKF_LL_OFF count from its
//! network and its link header. The numbers are the libc crate's. The offsets
//! for netlink's attributes, the processor, a random number, and the payload's
//! place are refused.
//!
//! Pure; `packet.rs` has the sockets.

use alloc::vec::Vec;

use crate::syscall::errno::{EINVAL, ENOMEM};

/// The most instructions of a program, the libc crate's BPF_MAXINSNS.
pub const MAX: usize = 4096;
/// sizeof(struct sock_filter): a code, two jump distances, and a constant.
pub const INSTRUCTION: usize = 8;
/// Words of scratch memory, BPF_MEMWORDS.
const WORDS: usize = 16;

const AD_OFF: u32 = 0xffff_f000;
const NET_OFF: u32 = 0xfff0_0000;
const LINK_OFF: u32 = 0xffe0_0000;

/// A place past `AD_OFF` that is told of here.
#[derive(Clone, Copy)]
enum Known {
    Protocol,
    Kind,
    Interface,
    Hardware,
    /// What no packet has here: a mark, a queue, a hash, and a VLAN's tag.
    Nothing,
    /// Not a load: A ^= X.
    XorX,
}

impl Known {
    fn at(k: u32) -> Option<Self> {
        Some(match k.checked_sub(AD_OFF)? {
            0 => Self::Protocol,
            4 => Self::Kind,
            8 => Self::Interface,
            20 | 24 | 32 | 44 | 48 | 60 => Self::Nothing,
            28 => Self::Hardware,
            40 => Self::XorX,
            _ => return None,
        })
    }
}

/// The packet as a program sees it.
#[derive(Clone, Copy, Debug)]
pub struct Packet<'a> {
    /// The frame, from its link header on.
    pub frame: &'a [u8],
    /// Where in it the socket's data starts, from which offsets count.
    pub start: usize,
    /// Where its network header is.
    pub network: usize,
    pub protocol: u16,
    pub kind: u8,
    pub interface: i32,
    pub hardware: u16,
}

impl Packet<'_> {
    /// `N` bytes at a program's offset; None past the end.
    fn load<const N: usize>(&self, k: u32) -> Option<[u8; N]> {
        let at = match k {
            AD_OFF.. => return None,
            NET_OFF.. => self.network + (k - NET_OFF) as usize,
            LINK_OFF.. => (k - LINK_OFF) as usize,
            _ => self.start.checked_add(k as usize)?,
        };
        self.frame.get(at..)?.first_chunk().copied()
    }

    fn known(&self, what: Known) -> u32 {
        match what {
            Known::Protocol => self.protocol.into(),
            Known::Kind => self.kind.into(),
            Known::Interface => self.interface as u32,
            Known::Hardware => self.hardware.into(),
            Known::Nothing | Known::XorX => 0,
        }
    }
}

#[derive(Clone, Copy)]
struct Instruction {
    code: u16,
    /// How many instructions a jump passes over when its test holds.
    yes: u8,
    no: u8,
    k: u32,
}

impl Instruction {
    fn decode(bytes: &[u8; INSTRUCTION]) -> Self {
        let [code_a, code_b, yes, no, a, b, c, d] = *bytes;
        Self {
            code: u16::from_ne_bytes([code_a, code_b]),
            yes,
            no,
            k: u32::from_ne_bytes([a, b, c, d]),
        }
    }

    fn encode(&self) -> [u8; INSTRUCTION] {
        let ([code_a, code_b], [a, b, c, d]) = (self.code.to_ne_bytes(), self.k.to_ne_bytes());
        [code_a, code_b, self.yes, self.no, a, b, c, d]
    }
}

// The codes: BPF_LD, BPF_LDX, and the others, with their sizes and modes.
const LD_IMM: u16 = 0x00;
const LD_W_ABS: u16 = 0x20;
const LD_H_ABS: u16 = 0x28;
const LD_B_ABS: u16 = 0x30;
const LD_W_IND: u16 = 0x40;
const LD_H_IND: u16 = 0x48;
const LD_B_IND: u16 = 0x50;
const LD_MEM: u16 = 0x60;
const LD_LEN: u16 = 0x80;
const LDX_IMM: u16 = 0x01;
const LDX_MEM: u16 = 0x61;
const LDX_LEN: u16 = 0x81;
const LDX_MSH: u16 = 0xb1;
const ST: u16 = 0x02;
const STX: u16 = 0x03;
/// Arithmetic, with a constant; `BY_X` is with X.
const ADD: u16 = 0x04;
const SUB: u16 = 0x14;
const MUL: u16 = 0x24;
const DIV: u16 = 0x34;
const OR: u16 = 0x44;
const AND: u16 = 0x54;
const LSH: u16 = 0x64;
const RSH: u16 = 0x74;
const NEG: u16 = 0x84;
const MOD: u16 = 0x94;
const XOR: u16 = 0xa4;
const JA: u16 = 0x05;
const JEQ: u16 = 0x15;
const JGT: u16 = 0x25;
const JGE: u16 = 0x35;
const JSET: u16 = 0x45;
const BY_X: u16 = 0x08;
const RET_K: u16 = 0x06;
const RET_A: u16 = 0x16;
const TAX: u16 = 0x07;
const TXA: u16 = 0x87;

/// A program that `check` admitted.
pub struct Filter(Vec<Instruction>);

impl Filter {
    /// The program that `check` read; ENOMEM without memory for it.
    pub fn program(&self) -> Result<Vec<u8>, i32> {
        let mut program = Vec::new();
        program.try_reserve_exact(self.0.len() * INSTRUCTION).map_err(|_| ENOMEM)?;
        self.0.iter().for_each(|instruction| program.extend_from_slice(&instruction.encode()));
        Ok(program)
    }

    /// Read and check `program`, an array of struct sock_filter.
    pub fn check(program: &[u8]) -> Result<Self, i32> {
        let (instructions, rest) = program.as_chunks::<INSTRUCTION>();
        let len = instructions.len();
        if len == 0 || len > MAX || !rest.is_empty() {
            return Err(EINVAL);
        }
        let mut list = Vec::new();
        list.try_reserve_exact(len).map_err(|_| ENOMEM)?;
        list.extend(instructions.iter().map(Instruction::decode));
        // For each instruction, the words written on every way there so far.
        // No way leads to one that nothing reaches, so it may read them all.
        let mut written: Vec<u16> = Vec::new();
        written.try_reserve_exact(len).map_err(|_| ENOMEM)?;
        written.resize(len, u16::MAX);
        written[0] = 0;
        for (at, &Instruction { code, yes, no, k }) in list.iter().enumerate() {
            let mut have = written[at];
            let word = |k: u32| (k < WORDS as u32).then(|| 1u16 << k).ok_or(EINVAL);
            match code {
                LD_W_ABS | LD_H_ABS | LD_B_ABS if k >= AD_OFF => {
                    Known::at(k).ok_or(EINVAL)?;
                }
                LD_IMM | LD_LEN | LD_W_ABS | LD_H_ABS | LD_B_ABS | LD_W_IND | LD_H_IND | LD_B_IND
                | LDX_IMM | LDX_LEN | LDX_MSH | NEG | TAX | TXA | RET_K | RET_A => {}
                LD_MEM | LDX_MEM if have & word(k)? == 0 => return Err(EINVAL),
                LD_MEM | LDX_MEM => {}
                ST | STX => have |= word(k)?,
                DIV | MOD if k == 0 => return Err(EINVAL),
                LSH | RSH if k >= 32 => return Err(EINVAL),
                JA => {}
                _ => match code & !BY_X {
                    ADD | SUB | MUL | DIV | OR | AND | LSH | RSH | MOD | XOR | JEQ | JGT | JGE | JSET => {}
                    _ => return Err(EINVAL),
                },
            }
            let nexts = match code {
                RET_K | RET_A => continue,
                JA => [k as usize; 2],
                _ if code & 0x07 == JA => [yes.into(), no.into()],
                _ => [0; 2],
            };
            for next in nexts {
                // Past the last instruction there is none, so that one returns.
                let to = (at + 1).checked_add(next).ok_or(EINVAL)?;
                *written.get_mut(to).ok_or(EINVAL)? &= have;
            }
        }
        Ok(Self(list))
    }

    /// How many bytes of `packet` its socket takes: 0 drops it, and more than
    /// it has takes all.
    pub fn run(&self, packet: &Packet) -> u32 {
        self.follow(packet).unwrap_or(0)
    }

    fn follow(&self, packet: &Packet) -> Option<u32> {
        let len = packet.frame.len().saturating_sub(packet.start) as u32;
        let (mut a, mut x) = (0u32, 0u32);
        let mut words = [0u32; WORDS];
        let mut at = 0;
        loop {
            let Instruction { code, yes, no, k } = *self.0.get(at)?;
            at += 1;
            match code {
                LD_W_ABS | LD_H_ABS | LD_B_ABS if k >= AD_OFF => match Known::at(k)? {
                    Known::XorX => a ^= x,
                    what => a = packet.known(what),
                },
                LD_W_ABS => a = u32::from_be_bytes(packet.load(k)?),
                LD_H_ABS => a = u16::from_be_bytes(packet.load(k)?).into(),
                LD_B_ABS => a = u8::from_be_bytes(packet.load(k)?).into(),
                LD_W_IND => a = u32::from_be_bytes(packet.load(x.wrapping_add(k))?),
                LD_H_IND => a = u16::from_be_bytes(packet.load(x.wrapping_add(k))?).into(),
                LD_B_IND => a = u8::from_be_bytes(packet.load(x.wrapping_add(k))?).into(),
                LD_IMM => a = k,
                LD_LEN => a = len,
                LD_MEM => a = *words.get(k as usize)?,
                LDX_IMM => x = k,
                LDX_LEN => x = len,
                LDX_MEM => x = *words.get(k as usize)?,
                // The length of an IPv4 header, from its first byte.
                LDX_MSH => x = 4 * u32::from(packet.load::<1>(k)?[0] & 0xf),
                ST => *words.get_mut(k as usize)? = a,
                STX => *words.get_mut(k as usize)? = x,
                TAX => x = a,
                TXA => a = x,
                NEG => a = a.wrapping_neg(),
                RET_K => return Some(k),
                RET_A => return Some(a),
                JA => at += k as usize,
                _ => {
                    let by = if code & BY_X != 0 { x } else { k };
                    let holds = match code & !BY_X {
                        ADD => { a = a.wrapping_add(by); continue }
                        SUB => { a = a.wrapping_sub(by); continue }
                        MUL => { a = a.wrapping_mul(by); continue }
                        DIV => { a = a.checked_div(by)?; continue }
                        MOD => { a = a.checked_rem(by)?; continue }
                        OR => { a |= by; continue }
                        AND => { a &= by; continue }
                        XOR => { a ^= by; continue }
                        LSH => { a = a.wrapping_shl(by); continue }
                        RSH => { a = a.wrapping_shr(by); continue }
                        JEQ => a == by,
                        JGT => a > by,
                        JGE => a >= by,
                        JSET => a & by != 0,
                        _ => return None,
                    };
                    at += usize::from(if holds { yes } else { no });
                }
            }
        }
    }
}
