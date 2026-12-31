//! What a connection tells of itself: `struct tcp_info` (tcp(7), TCP_INFO), with the
//! layout of the rust-lang libc crate. Each figure is the connection's own. A field that
//! TCP keeps nothing for here is 0: the timestamps' and ECN's options, pacing, the rate of
//! delivery, and how long what held the sender back.

use super::{now_ms, wire, ConnectionId, ListenSocket, ListenerId, TcpConnection, TcpState};
use super::{ACK_DELAY_MS, MAX_RETRIES, RTO_INITIAL_MS, TCP_HEADER_MIN_SIZE};
use crate::net::{ipv4::IPV4_HEADER_MIN_SIZE, ipv6};

/// The structure up to and with `tcpi_rcv_wnd`, and its padding.
pub const SIZE: usize = 240;
pub type Info = [u8; SIZE];

/// The segment size before any is known, and what a socket without a connection has.
pub const UNKNOWN_MSS: u16 = 536;
/// The states' numbers (kdoc networking/proc_net_tcp).
const CLOSE: u8 = 7;
const LISTEN: u8 = 10;
/// The segments that may come in another order before one counts as lost (RFC 6675's
/// DupThresh), and the initial window of RFC 6928, as Linux tells them of any socket.
const REORDERING: u32 = 3;
const INITIAL_WINDOW: u32 = 10;
/// A threshold or a rate that nothing has set.
const NO_THRESHOLD: u32 = 0x7fff_ffff;

/// Counts of what a connection has sent and received, and its round trips in
/// microseconds.
#[derive(Default)]
pub(super) struct Tally {
    pub segments_out: u32,
    pub segments_in: u32,
    pub data_segments_out: u32,
    pub data_segments_in: u32,
    pub segments_resent: u32,
    pub gap_segments: u32,
    /// Those sent again counted each time.
    pub bytes_sent: u64,
    pub bytes_resent: u64,
    /// With the SYN of an end that opened the connection, and the FIN, as on Linux.
    pub bytes_acked: u64,
    pub bytes_received: u64,
    /// The most data that a segment of the peer had.
    pub largest: u16,
    /// When data arrived last.
    pub data_ms: Option<u64>,
    /// When the first segment left.
    pub began_us: u64,
    rtt_us: u32,
    rttvar_us: u32,
    least_us: u32,
}

impl Tally {
    pub fn new(began_us: u64) -> Self {
        Self { began_us, ..Self::default() }
    }

    /// A segment, or some that were joined, with `len` bytes of data in all.
    pub fn arrived(&mut self, segments: u32, len: usize) {
        self.segments_in = self.segments_in.wrapping_add(segments);
        if len != 0 {
            self.data_segments_in = self.data_segments_in.wrapping_add(segments);
            self.largest = self.largest.max(len.div_ceil(segments.max(1) as usize).min(u16::MAX.into()) as u16);
        }
    }

    pub fn data_left(&mut self, segments: u32, len: usize) {
        self.segments_out = self.segments_out.wrapping_add(segments);
        self.data_segments_out = self.data_segments_out.wrapping_add(segments);
        self.bytes_sent += len as u64;
    }

    /// Smoothed as RFC 6298 section 2 has it.
    pub fn round_trip(&mut self, us: u64) {
        let us = us.clamp(1, u32::MAX.into()) as u32;
        if self.rtt_us == 0 {
            (self.rtt_us, self.rttvar_us, self.least_us) = (us, us / 2, us);
            return;
        }
        let (rtt, var) = (u64::from(self.rtt_us), u64::from(self.rttvar_us));
        self.rttvar_us = ((3 * var + rtt.abs_diff(us.into())) / 4) as u32;
        self.rtt_us = ((7 * rtt + u64::from(us)) / 8).max(1) as u32;
        self.least_us = self.least_us.min(us);
    }
}

struct Writer(Info);

impl Writer {
    fn n(&mut self, at: usize, value: u32) {
        self.0[at..at + 4].copy_from_slice(&value.to_ne_bytes());
    }

    fn long(&mut self, at: usize, value: u64) {
        self.0[at..at + 8].copy_from_slice(&value.to_ne_bytes());
    }

    /// What every socket has.
    fn of(state: u8) -> Self {
        let mut to = Self([0; SIZE]);
        to.0[0] = state;
        to.n(80, INITIAL_WINDOW);
        to.n(88, REORDERING);
        // Nothing paces it, up to any rate.
        to.long(112, u64::MAX);
        to
    }
}

/// A socket that has no connection, whose segments may carry `mss` bytes.
pub fn unconnected(mss: u16) -> Info {
    let mut to = Writer::of(CLOSE);
    to.n(8, (RTO_INITIAL_MS * 1000) as u32);
    to.n(16, mss.into());
    to.n(76, NO_THRESHOLD);
    to.n(148, u32::MAX);
    to.0
}

/// A listener: the connections that wait for accept, and its backlog.
pub(super) fn of_listener(listener: &ListenSocket) -> Info {
    let children = &listener.children;
    let mut to = Writer::of(LISTEN);
    to.n(24, children.waiting.len() as u32);
    to.n(28, children.backlog.load(core::sync::atomic::Ordering::Relaxed) as u32);
    to.0
}

fn micros(ms: u64) -> u32 {
    u32::try_from(ms.saturating_mul(1000)).unwrap_or(u32::MAX)
}

impl TcpConnection {
    pub(super) fn info(&self) -> Info {
        let now = now_ms();
        let tally = &self.tally;
        let smss = u32::from(self.mss).max(1);
        let segments = |bytes: u32| bytes.div_ceil(smss);
        // Its socket sees the end of it, and the peer's last FIN is not its concern.
        let state = match self.state {
            TcpState::TimeWait | TcpState::Closed => CLOSE,
            state => state.number(),
        };
        let mut to = Writer::of(state);
        let handshake = matches!(self.state, TcpState::SynSent | TcpState::SynReceived);
        to.0[1] = if self.retries != 0 && !handshake && self.send_window != 0 {
            4 // Loss
        } else if self.recovery.active() {
            3 // Recovery
        } else {
            u8::from(self.recovery.dupacks() != 0 || !self.sacked.is_empty()) // Disorder
        };
        let least = |n: u32| n.min(MAX_RETRIES.max(u8::MAX.into())) as u8;
        to.0[2] = least(self.retries);
        to.0[3] = least(self.probes + self.keepalive_probes);
        to.0[4] = least(self.retries.max(self.probes));
        if !handshake {
            to.0[5] = u8::from(self.sack_permitted) << 1;
            if let (Some(theirs), Some(ours)) = (self.peer_shift, self.recv_shift) {
                to.0[5] |= 4;
                to.0[6] = theirs & 15 | ours << 4;
            }
        }
        to.n(8, micros(self.rto_ms));
        to.n(12, if tally.data_ms.is_some() { micros(ACK_DELAY_MS) } else { 0 });
        to.n(16, smss);
        to.n(20, u32::from(tally.largest).max(u32::from(self.recv_mss.min(UNKNOWN_MSS))));
        let flight = self.send_max.wrapping_sub(self.send_unack);
        to.n(24, segments(flight));
        to.n(28, segments(self.sacked.held()));
        if self.recovery.by_sack() {
            let known = self.sacked.held() + self.in_flight() as u32;
            to.n(32, segments(flight.saturating_sub(known)));
        }
        to.n(36, u32::from(self.again.is_some()));
        let since = |then: u64| u32::try_from(now.saturating_sub(then)).unwrap_or(u32::MAX);
        to.n(44, since(self.last_send_ms));
        to.n(52, since(tally.data_ms.unwrap_or(tally.began_us / 1000)));
        to.n(56, since(self.last_recv_ms));
        let ip = if self.id.remote_ip.is_v4() { IPV4_HEADER_MIN_SIZE } else { ipv6::HEADER_SIZE };
        let path = wire::local_mss(self.id.local_ip, self.id.remote_ip, self.marks.wish);
        to.n(60, u32::from(path) + (ip + TCP_HEADER_MIN_SIZE) as u32);
        to.n(64, self.advertised_space() as u32);
        to.n(68, tally.rtt_us);
        to.n(72, tally.rttvar_us);
        to.n(76, if self.cc.ssthresh() >= NO_THRESHOLD { NO_THRESHOLD } else { segments(self.cc.ssthresh()) });
        to.n(80, if handshake { INITIAL_WINDOW } else { (self.cc.cwnd() / smss).max(1) });
        to.n(84, self.recv_mss.into());
        to.n(96, self.rcv_limit() as u32);
        to.n(100, tally.segments_resent);
        to.long(120, tally.bytes_acked);
        to.long(128, tally.bytes_received);
        to.n(136, tally.segments_out);
        to.n(140, tally.segments_in);
        to.n(144, (self.tx_buffer.len() - self.tx_sent) as u32);
        to.n(148, if tally.least_us == 0 { u32::MAX } else { tally.least_us });
        to.n(152, tally.data_segments_in);
        to.n(156, tally.data_segments_out);
        to.long(200, tally.bytes_sent);
        to.long(208, tally.bytes_resent);
        to.n(224, tally.gap_segments);
        to.n(228, self.send_window);
        to.n(232, self.advertised_space() as u32);
        to.0
    }
}

/// The connection `id`, if the table still holds it.
pub fn of_connection(id: &ConnectionId) -> Option<Info> {
    super::with_tcp_connections(|connections| connections.get(id).map(TcpConnection::info))
}

/// The listener `id`, if it still listens.
pub fn of_listening(id: ListenerId) -> Option<Info> {
    super::with_tcp(|tables| tables.listener(id).map(|listener| of_listener(listener)))
}

/// The most data that a segment of `id` carries now, while it is open.
pub fn segment_size(id: &ConnectionId) -> Option<u16> {
    super::with_tcp_connections(|connections| {
        let conn = connections.get(id)?;
        (!matches!(conn.state, TcpState::Closed | TcpState::TimeWait)).then_some(conn.mss)
    })
}
