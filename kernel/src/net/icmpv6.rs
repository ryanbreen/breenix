//! ICMPv6 messages (RFC 4443): their checksum, what an error message tells a
//! socket, and the errors this host sends. Pure; `net/inet6.rs` handles them.

use alloc::vec::Vec;

use super::icmp::Cause;
use super::ipv6::{self, Addr, Ipv6Packet, HEADER_SIZE, ICMPV6, MIN_MTU};
use super::TxError;

pub const DESTINATION_UNREACHABLE: u8 = 1;
pub const PACKET_TOO_BIG: u8 = 2;
pub const TIME_EXCEEDED: u8 = 3;
pub const PARAMETER_PROBLEM: u8 = 4;
/// Types below this one are errors, and the rest are informational (section 2.1).
const FIRST_INFORMATIONAL: u8 = 128;
pub const ECHO_REQUEST: u8 = 128;
pub const ECHO_REPLY: u8 = 129;
/// RFC 4861 section 4.5.
const REDIRECT: u8 = 137;
/// Destination Unreachable's code for a neighbor that does not answer
/// (RFC 4861 section 7.2.2).
pub const ADDRESS_UNREACHABLE: u8 = 3;

/// Type, code, checksum, and four bytes that depend on the type.
pub const MESSAGE_HEADER: usize = 8;

/// Whether a message of type `kind` may be answered with an error (section
/// 2.4(e)).
pub fn draws_errors(kind: u8) -> bool {
    kind >= FIRST_INFORMATIONAL && kind != REDIRECT
}

/// Fill in the checksum of `message`, from `src` to `dst`.
pub fn seal(src: &Addr, dst: &Addr, message: &mut [u8]) {
    message[2..4].fill(0);
    let checksum = ipv6::checksum(src, dst, ICMPV6, message);
    message[2..4].copy_from_slice(&checksum.to_be_bytes());
}

/// Whether `message`, the payload of `ip`, is a whole header at least and its
/// checksum is right.
pub fn intact(ip: &Ipv6Packet, message: &[u8]) -> bool {
    message.len() >= MESSAGE_HEADER && ipv6::checksum(&ip.src, &ip.dst, ICMPV6, message) == 0
}

/// The identifier of an echo message of at least `MESSAGE_HEADER` bytes.
pub fn echo_ident(message: &[u8]) -> u16 {
    u16::from_be_bytes([message[4], message[5]])
}

/// The errnos and the hard errors are those Linux gave a datagram socket for
/// each type and code. Unknown errors are passed on too (section 2.4(a)).
/// `mtu` is the message's type-dependent word, which section 3 makes the MTU
/// of Packet Too Big and the pointer of Parameter Problem.
fn cause(message: &[u8]) -> Cause {
    use crate::syscall::errno::*;
    let (kind, code) = (message[0], message[1]);
    let (errno, hard) = match (kind, code) {
        (DESTINATION_UNREACHABLE, 0) => (ENETUNREACH, false),
        (DESTINATION_UNREACHABLE, 1 | 5 | 6) => (EACCES, true),
        (DESTINATION_UNREACHABLE, 2 | ADDRESS_UNREACHABLE) => (EHOSTUNREACH, false),
        (DESTINATION_UNREACHABLE, 4) => (ECONNREFUSED, true),
        (PACKET_TOO_BIG, _) => (EMSGSIZE, false),
        (TIME_EXCEEDED, _) => (EHOSTUNREACH, false),
        (DESTINATION_UNREACHABLE | PARAMETER_PROBLEM, _) => (EPROTO, true),
        _ => (EPROTO, false),
    };
    let mtu = u32::from_be_bytes([message[4], message[5], message[6], message[7]]);
    Cause { kind, code, errno, hard, mtu }
}

/// An error message and the echo request it quotes.
#[derive(Debug)]
pub struct Quote<'a> {
    pub cause: Cause,
    pub src: Addr,
    pub dst: Addr,
    pub ident: u16,
    /// The quoted request as far as it was returned, its header included.
    pub message: &'a [u8],
}

impl<'a> Quote<'a> {
    /// The quote in `message`, an intact message, when it is an error about an
    /// echo request. This host sends its requests without extension headers,
    /// so one quoted behind any is not its own. A quote may be shorter than
    /// its own length field says, so it is not parsed as a packet.
    pub fn of(message: &'a [u8]) -> Option<Self> {
        if message[0] >= FIRST_INFORMATIONAL {
            return None;
        }
        let packet = &message[MESSAGE_HEADER..];
        let header = packet.first_chunk::<HEADER_SIZE>()?;
        let len = usize::from(u16::from_be_bytes([header[4], header[5]]));
        let returned = &packet[HEADER_SIZE..];
        let request = &returned[..len.min(returned.len())];
        if header[0] >> 4 != 6
            || header[6] != ICMPV6
            || request.len() < MESSAGE_HEADER
            || request[0] != ECHO_REQUEST
        {
            return None;
        }
        let addr = |at: usize| -> Addr { core::array::from_fn(|n| header[at + n]) };
        Some(Self {
            cause: cause(message),
            src: addr(8),
            dst: addr(24),
            ident: echo_ident(request),
            message: request,
        })
    }
}

/// The error message `kind`/`code` about `packet`, from `src` to `dst`, with
/// `word` in its header: as much of the packet as keeps the error within the
/// minimum MTU (section 2.4(c)).
pub fn error(
    src: &Addr,
    dst: &Addr,
    (kind, code): (u8, u8),
    word: u32,
    packet: &[u8],
) -> Result<Vec<u8>, TxError> {
    let quoted = &packet[..packet.len().min(MIN_MTU - HEADER_SIZE - MESSAGE_HEADER)];
    let mut message = Vec::new();
    message.try_reserve_exact(MESSAGE_HEADER + quoted.len()).map_err(|_| TxError::NoBufs)?;
    message.extend_from_slice(&[kind, code, 0, 0]);
    message.extend_from_slice(&word.to_be_bytes());
    message.extend_from_slice(quoted);
    seal(src, dst, &mut message);
    Ok(message)
}
