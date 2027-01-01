/// What the datagram sockets' error queue keeps. No ICMP runs here.
#[derive(Clone, Copy)]
pub struct Cause {
    pub kind: u8,
    pub code: u8,
    pub errno: i32,
    pub hard: bool,
    pub mtu: u32,
}

/// What a report of a packet that was too big says of a segment, which checks make by hand.
#[path = "../../../../kernel/src/net/icmp/quote.rs"]
mod quote;
pub(crate) use quote::TcpMtuQuote;
