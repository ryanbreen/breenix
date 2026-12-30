//! The line that `log` writes of a packet, in the form that published
//! collections of firewall logs show (the Shorewall FAQ, and Ubuntu's page on
//! UFW): `IN=eth0 OUT= SRC=192.0.2.1 DST=192.0.2.2 LEN=60 …`. It has no `MAC=`,
//! because rules do not see the frame that a packet came in.

use core::fmt::{Display, Formatter, Result};
use core::net::{Ipv4Addr, Ipv6Addr};

use super::expr::{Log, LOG_IP_OPTIONS, LOG_TCP_OPTIONS, LOG_TCP_SEQUENCE};
use super::run::{transport, Packet};

pub struct Line<'a> {
    pub log: &'a Log,
    pub packet: &'a Packet<'a>,
}

/// Text from a user or a device up to its NUL, without what breaks a line.
struct Text<'a>(&'a [u8]);

impl Display for Text<'_> {
    fn fmt(&self, f: &mut Formatter) -> Result {
        let text = self.0.split(|&byte| byte == 0).next().unwrap_or(&[]);
        let printable = |byte: u8| if (b' '..=b'~').contains(&byte) { char::from(byte) } else { '?' };
        text.iter().try_for_each(|&byte| write!(f, "{}", printable(byte)))
    }
}

impl Display for Line<'_> {
    fn fmt(&self, f: &mut Formatter) -> Result {
        let (input, output) = (Text(&self.packet.input.name), Text(&self.packet.output.name));
        write!(f, "{}IN={input} OUT={output} ", Text(&self.log.prefix))?;
        self.ip(f, 0, true)
    }
}

impl Line<'_> {
    /// The options from `at` to `end`, in hexadecimal.
    fn options(&self, f: &mut Formatter, at: usize, end: usize) -> Result {
        if at >= end {
            return Ok(());
        }
        write!(f, "OPT (")?;
        (at..end).filter_map(|at| self.packet.bytes(at)).try_for_each(|[byte]: [u8; 1]| write!(f, "{byte:02X}"))?;
        write!(f, ") ")
    }

    /// The IP packet at `at`. One that an ICMP error quotes is not `outer`, and
    /// what that one quotes is left out.
    fn ip(&self, f: &mut Formatter, at: usize, outer: bool) -> Result {
        let packet = self.packet;
        if packet.v6 {
            let Some(head) = packet.bytes::<40>(at) else { return write!(f, "INCOMPLETE") };
            let address = |at: usize| Ipv6Addr::from(<[u8; 16]>::try_from(&head[at..at + 16]).unwrap_or([0; 16]));
            let first = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
            write!(f, "SRC={} DST={} ", address(8), address(24))?;
            write!(f, "LEN={} ", 40 + usize::from(u16::from_be_bytes([head[4], head[5]])))?;
            write!(f, "TC={} HOPLIMIT={} FLOWLBL={} ", first >> 20 & 0xff, head[7], first & 0xf_ffff)?;
        } else {
            let Some(head) = packet.bytes::<20>(at) else { return write!(f, "INCOMPLETE") };
            let address = |at: usize| Ipv4Addr::new(head[at], head[at + 1], head[at + 2], head[at + 3]);
            let half = |at: usize| u16::from_be_bytes([head[at], head[at + 1]]);
            write!(f, "SRC={} DST={} LEN={} ", address(12), address(16), half(2))?;
            write!(f, "TOS=0x{:02X} PREC=0x{:02X} TTL={} ID={} ", head[1] & 0x1e, head[1] & 0xe0, head[8], half(4))?;
            let flags = half(6);
            for (bit, name) in [(0x8000, "CE "), (0x4000, "DF "), (0x2000, "MF ")] {
                write!(f, "{}", if flags & bit != 0 { name } else { "" })?;
            }
            if flags & 0x1fff != 0 {
                write!(f, "FRAG:{} ", flags & 0x1fff)?;
            }
            if self.log.flags & LOG_IP_OPTIONS != 0 {
                self.options(f, at + 20, at + usize::from(head[0] & 15) * 4)?;
            }
        }
        let load = |place: usize, out: &mut [u8]| packet.load(at + place, out);
        match transport(packet.v6, &load) {
            Some((protocol, header)) => self.transport(f, protocol, at + header, outer),
            None => Ok(()),
        }
    }

    fn transport(&self, f: &mut Formatter, protocol: u8, at: usize, outer: bool) -> Result {
        let packet = self.packet;
        let half = |place: usize| packet.bytes(at + place).map(u16::from_be_bytes);
        let name = match protocol {
            1 => "ICMP",
            6 => "TCP",
            17 => "UDP",
            58 => "ICMPv6",
            _ => return write!(f, "PROTO={protocol} "),
        };
        write!(f, "PROTO={name} ")?;
        let Some([kind, code, _, _]) = packet.bytes(at) else { return write!(f, "INCOMPLETE") };
        if !matches!(protocol, 6 | 17) {
            write!(f, "TYPE={kind} CODE={code} ")?;
            let echo = matches!((protocol, kind), (1, 0 | 8) | (58, 128 | 129));
            let error = matches!((protocol, kind), (1, 3 | 4 | 5 | 11 | 12) | (58, 1..=4));
            if let (true, Some(ident), Some(sequence)) = (echo, half(4), half(6)) {
                write!(f, "ID={ident} SEQ={sequence} ")?;
            }
            if error && outer {
                write!(f, "[")?;
                self.ip(f, at + 8, false)?;
                write!(f, "] ")?;
            }
            return Ok(());
        }
        let (Some(from), Some(to)) = (half(0), half(2)) else { return Ok(()) };
        write!(f, "SPT={from} DPT={to} ")?;
        if protocol == 17 {
            return half(4).map_or(Ok(()), |len| write!(f, "LEN={len} "));
        }
        // An error may quote no more of it than 8 bytes.
        let Some(head) = packet.bytes::<20>(at) else { return Ok(()) };
        let word = |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        if self.log.flags & LOG_TCP_SEQUENCE != 0 {
            write!(f, "SEQ={} ACK={} ", word(4), word(8))?;
        }
        write!(f, "WINDOW={} RES=0x{:02x} ", u16::from_be_bytes([head[14], head[15]]), (head[12] & 15) << 2)?;
        for (bit, name) in [(128, "CWR "), (64, "ECE "), (32, "URG "), (16, "ACK "), (8, "PSH "), (4, "RST "), (2, "SYN "), (1, "FIN ")] {
            write!(f, "{}", if head[13] & bit != 0 { name } else { "" })?;
        }
        write!(f, "URGP={} ", u16::from_be_bytes([head[18], head[19]]))?;
        if self.log.flags & LOG_TCP_OPTIONS != 0 {
            self.options(f, at + 20, at + usize::from(head[12] >> 4) * 4)?;
        }
        Ok(())
    }
}
