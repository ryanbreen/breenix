//! The fixed clock, the record of what TCP sent, and a scripted peer.
//!
//! TCP keeps its connections in one kernel-wide table, so the checks take
//! `lock` and run one at a time, each on its own local port.

use crate::net::tcp::{self, ConnectionId, SenderInfo, TcpHeader};
use crate::net::ip::Ip;
use crate::net::ipv6::{self, Addr};
use crate::net::{inet6, LOCAL_IP};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

pub const PEER_IP: [u8; 4] = [10, 0, 2, 2];
/// The scripted peer over IPv6, on the same link.
pub const PEER6: Addr = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2];
pub const LOOPBACK_IP: [u8; 4] = [127, 0, 0, 1];
pub const PEER_PORT: u16 = 5001;
/// The MSS both ends offer, and so the connection's SMSS.
pub const SMSS: u32 = 1460;
const PEER_WINDOW: u16 = 65535;

static SERIAL: Mutex<()> = Mutex::new(());
static CLOCK_MS: AtomicU64 = AtomicU64::new(0);
static REFUSE: AtomicBool = AtomicBool::new(false);
static FULL: AtomicBool = AtomicBool::new(false);
/// How often TCP doubted the way to a peer.
pub static DOUBTS: AtomicU64 = AtomicU64::new(0);
static WIRE: Mutex<Vec<Sent>> = Mutex::new(Vec::new());
/// The largest TCP payload the route's device segments in one batch, if
/// the route has segmentation offload (by default it has not).
static BATCH_LIMIT: Mutex<Option<usize>> = Mutex::new(None);
/// Batches the device was given: (local port, sequence number, payload
/// length, MSS).
static BATCHES: Mutex<Vec<(u16, u32, usize, u16)>> = Mutex::new(Vec::new());

/// Run one check at a time, with the clock at `start_ms` and the record empty.
pub fn lock(start_ms: u64) -> MutexGuard<'static, ()> {
    let guard = SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    tcp::provision_packet_frames();
    CLOCK_MS.store(start_ms, Ordering::SeqCst);
    REFUSE.store(false, Ordering::SeqCst);
    FULL.store(false, Ordering::SeqCst);
    WIRE.lock().unwrap().clear();
    *BATCH_LIMIT.lock().unwrap() = None;
    BATCHES.lock().unwrap().clear();
    guard
}

/// Give the route a device that segments batches of up to `limit` payload
/// bytes, or take it away.
pub fn offer_batches(limit: Option<usize>) {
    *BATCH_LIMIT.lock().unwrap() = limit;
}

pub fn batch_limit() -> Option<usize> {
    *BATCH_LIMIT.lock().unwrap()
}

/// Fill the send queue of the route's device, or make room in it. A full one says so,
/// and what it gets all the same is thrown away: `ip_output` allows that for no data.
pub fn fill_device(full: bool) {
    FULL.store(full, Ordering::SeqCst);
}

pub fn device_full() -> bool {
    FULL.load(Ordering::SeqCst)
}

/// A batch TCP handed to the route's device: refused while output is refused,
/// or when the route has no segmentation offload; else recorded. Its checksum
/// field must hold the pseudo-header sum (RFC 9293 3.1) the device completes.
pub fn batch_output(
    src: [u8; 4],
    dst: [u8; 4],
    segment: &[u8],
    mss: u16,
) -> Result<(), crate::net::BatchError> {
    let limit = batch_limit().ok_or(crate::net::BatchError::Unavailable)?;
    if REFUSE.load(Ordering::SeqCst) {
        return Err(crate::net::BatchError::Refused);
    }
    assert_eq!(
        (src, dst),
        (LOCAL_IP, PEER_IP),
        "a batch left for an address no check uses"
    );
    let (header, payload) = TcpHeader::parse(segment).expect("TCP sent an unparseable batch");
    assert!(!device_full(), "a batch for a full device");
    assert!(
        payload.len() <= limit,
        "a {}-byte batch over the {limit}-byte limit",
        payload.len()
    );
    assert_eq!(
        payload.len() % usize::from(mss),
        0,
        "a batch of part segments"
    );
    let mut sum: u32 = 0;
    for word in [&src[..2], &src[2..], &dst[..2], &dst[2..]] {
        sum += u32::from(u16::from_be_bytes([word[0], word[1]]));
    }
    sum += 6 + segment.len() as u32;
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    assert_eq!(
        u16::from_be_bytes([segment[16], segment[17]]),
        sum as u16,
        "the checksum field does not hold the pseudo-header sum"
    );
    BATCHES
        .lock()
        .unwrap()
        .push((header.src_port, header.seq_num, payload.len(), mss));
    Ok(())
}

/// The batches sent from `local_port` since the last look, as (sequence
/// number, payload length, MSS).
pub fn take_batches(local_port: u16) -> Vec<(u32, usize, u16)> {
    let mut batches = BATCHES.lock().unwrap();
    let (mine, rest): (Vec<_>, Vec<_>) = batches.drain(..).partition(|b| b.0 == local_port);
    *batches = rest;
    mine.into_iter()
        .map(|(_, seq, len, mss)| (seq, len, mss))
        .collect()
}

pub fn now_ms() -> u64 {
    CLOCK_MS.load(Ordering::SeqCst)
}

pub fn set_clock(ms: u64) {
    CLOCK_MS.store(ms, Ordering::SeqCst);
}

pub fn advance(ms: u64) {
    CLOCK_MS.fetch_add(ms, Ordering::SeqCst);
}

/// While set, IP output refuses each segment, as a full device queue does.
pub fn refuse_output(refuse: bool) {
    REFUSE.store(refuse, Ordering::SeqCst);
}

/// What `Sent` is told of, whole: both ends' addresses and the segment.
static WHOLE: Mutex<Vec<(Ip, Ip, Vec<u8>)>> = Mutex::new(Vec::new());

pub fn take_whole() -> Vec<(Ip, Ip, Vec<u8>)> {
    std::mem::take(&mut WHOLE.lock().unwrap())
}

/// One segment TCP handed to IP output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub src_port: u16,
    pub dst_port: u16,
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    pub len: usize,
    /// The window field, unscaled.
    pub window: u16,
    /// The MSS option's value.
    pub mss: Option<u16>,
    /// The window scale option's value.
    pub shift: Option<u8>,
    /// The SACK option's blocks (RFC 2018 §3), as (left edge, right edge).
    pub sack: Vec<(u32, u32)>,
}

/// The blocks of the SACK option (kind 5) in the segment's TCP options.
fn sack_blocks(segment: &[u8]) -> Vec<(u32, u32)> {
    let options = &segment[20..usize::from(segment[12] >> 4) * 4];
    let mut at = 0;
    while at < options.len() {
        match options[at] {
            0 => break,
            1 => at += 1,
            kind => {
                let len = usize::from(options[at + 1]);
                if kind == 5 {
                    return options[at + 2..at + len]
                        .chunks_exact(8)
                        .map(|block| {
                            let edge = |b: &[u8]| u32::from_be_bytes(b.try_into().unwrap());
                            (edge(&block[..4]), edge(&block[4..]))
                        })
                        .collect();
                }
                at += len;
            }
        }
    }
    Vec::new()
}

pub const FIN: u8 = 0x01;
const SYN: u8 = 0x02;
const ACK: u8 = 0x10;
const PSH: u8 = 0x08;
const URG: u8 = 0x20;

/// Another host's address, which a socket with IP_TRANSPARENT may have.
pub const ANOTHER_IP: [u8; 4] = [198, 51, 100, 77];

pub fn ip_output(
    src: impl Into<Ip>,
    dst: impl Into<Ip>,
    segment: &[u8],
) -> Result<(), &'static str> {
    let (src, dst) = (src.into(), dst.into());
    if REFUSE.load(Ordering::SeqCst) {
        return Err("No buffer space");
    }
    if let Some(result) = crate::packet_checks::wire_output(segment) {
        return result;
    }
    assert!(
        (src, dst) == (LOCAL_IP.into(), PEER_IP.into())
            || (src, dst) == (ANOTHER_IP.into(), PEER_IP.into())
            || (src, dst) == (LOOPBACK_IP.into(), LOOPBACK_IP.into())
            || (src, dst) == (inet6::LOCAL6.into(), PEER6.into())
            || src == dst && src == ipv6::LOOPBACK.into(),
        "a segment left for an address no check uses"
    );
    assert_eq!(
        tcp::tcp_checksum(src, dst, segment),
        0,
        "TCP sent a segment with a bad checksum"
    );
    let (header, payload) = TcpHeader::parse(segment).expect("TCP sent an unparseable segment");
    assert!(!device_full() || payload.is_empty(), "data for a full device");
    WHOLE.lock().unwrap().push((src, dst, segment.to_vec()));
    WIRE.lock().unwrap().push(Sent {
        src_port: header.src_port,
        dst_port: header.dst_port,
        seq: header.seq_num,
        ack: header.ack_num,
        flags: header.flags.to_byte(),
        len: payload.len(),
        window: header.window_size,
        mss: header.mss_option,
        shift: header.window_shift,
        sack: sack_blocks(segment),
    });
    Ok(())
}

/// A connection this host opened to the scripted peer, which acknowledges what
/// the check tells it to and sends no data.
pub struct Flow {
    pub id: ConnectionId,
    /// The first sequence number of our data.
    pub data_start: u32,
    peer_seq: u32,
    window: u16,
}

impl Flow {
    /// connect() from `local_port`, answered with a SYN+ACK offering an MSS
    /// of `SMSS` and a 65535-byte window.
    pub fn connect(local_port: u16) -> Flow {
        Flow::open(local_port, SMSS as u16, false)
    }

    /// connect() from `local_port`, answered with a SYN+ACK offering an MSS
    /// of `mss` and a 65535-byte window. With `lose_syn`, the first SYN is
    /// lost and the SYN+ACK answers the one the retransmission timer resends.
    pub fn open(local_port: u16, mss: u16, lose_syn: bool) -> Flow {
        Self::open_to(local_port, PEER_IP, mss, lose_syn, false)
    }

    /// As `connect`, with SACK-permitted in the SYN+ACK (RFC 2018 §2), so
    /// our ACKs carry SACK blocks.
    pub fn connect_sack(local_port: u16) -> Flow {
        Self::open_to(local_port, PEER_IP, SMSS as u16, false, true)
    }

    /// As `connect`, with `meanwhile` run between the SYN and its answer.
    pub fn connect_while(local_port: u16, meanwhile: impl FnOnce()) -> Flow {
        let id = Self::start(local_port, PEER_IP).expect("connect");
        meanwhile();
        Self::complete_open(id, SMSS as u16, false, false)
    }

    pub fn loopback(local_port: u16) -> Flow {
        Self::open_to(local_port, LOOPBACK_IP, tcp::LOOPBACK_MSS, false, false)
    }

    /// connect() with a socket's default receive buffer to a peer `rtt_ms`
    /// away that scales its window too. Returns the shift this end offered.
    pub fn connect_far(local_port: u16, rtt_ms: u64) -> (Flow, u8) {
        Self::connect_over(local_port, rtt_ms, false)
    }

    /// As `connect_far`, to a peer that takes 8 MB at once and, with `sack`,
    /// says which segments arrived behind a hole (RFC 2018).
    pub fn connect_over(local_port: u16, rtt_ms: u64, sack: bool) -> (Flow, u8) {
        let id = tcp::tcp_connect(
            [0; 4],
            local_port,
            PEER_IP,
            PEER_PORT,
            crate::process::process::ProcessId(1),
            64,
            2 * tcp::DEFAULT_RCVBUF,
        )
        .expect("connect");
        let syn = take_sent(local_port).remove(0);
        let mut flow = Flow {
            id,
            data_start: syn.seq.wrapping_add(1),
            peer_seq: 0x4000_0000,
            window: PEER_WINDOW,
        };
        advance(rtt_ms);
        let [hi, lo] = (SMSS as u16).to_be_bytes();
        let options = [2, 4, hi, lo, 3, 3, 7, 1, 4, 2, 1, 1];
        let options = if sack { &options[..] } else { &options[..8] };
        flow.deliver(flow.peer_seq, flow.data_start, SYN | ACK, options);
        flow.peer_seq = flow.peer_seq.wrapping_add(1);
        (flow, syn.shift.expect("the SYN offers window scaling"))
    }

    pub fn connect_prepared(local_port: u16) -> Flow {
        let id = tcp::tcp_connect_socket(
            tcp::Ends {
                at: [0; 4].into(),
                port: local_port,
                from: [0; 4].into(),
                remote: (PEER_IP.into(), PEER_PORT),
            },
            crate::process::process::ProcessId(1),
            64u8,
            tcp::DEFAULT_RCVBUF,
            tcp::Claim::default(),
            None,
        )
        .expect("connect with socket stream capacity");
        Self::complete_open(id, SMSS as u16, false, false)
    }

    /// connect() from `local_port`, with no answer yet.
    pub fn start(local_port: u16, peer_ip: [u8; 4]) -> Result<ConnectionId, i32> {
        tcp::tcp_connect(
            [0; 4],
            local_port,
            peer_ip,
            PEER_PORT,
            crate::process::process::ProcessId(1),
            64,
            tcp::DEFAULT_RCVBUF,
        )
    }

    fn open_to(local_port: u16, peer_ip: [u8; 4], mss: u16, lose_syn: bool, sack: bool) -> Flow {
        let id = Self::start(local_port, peer_ip).expect("connect");
        Self::complete_open(id, mss, lose_syn, sack)
    }

    fn complete_open(id: ConnectionId, mss: u16, lose_syn: bool, sack: bool) -> Flow {
        let local_port = id.local_port;
        let sent = take_sent(local_port);
        assert_eq!(sent.len(), 1, "connect sent {sent:?}");
        assert_eq!(sent[0].flags & SYN, SYN);
        let isn = sent[0].seq;
        if lose_syn {
            let deadline = tcp::tcp_sender_info(&id)
                .expect("the connection")
                .rtx_deadline_ms;
            set_clock(deadline);
            tcp::run_timers();
            let resent = take_sent(local_port);
            assert_eq!(resent.len(), 1, "the SYN's timeout sent {resent:?}");
            assert_eq!((resent[0].flags & SYN, resent[0].seq), (SYN, isn));
        }
        let mut flow = Flow {
            id,
            data_start: isn.wrapping_add(1),
            peer_seq: 0x4000_0000,
            window: PEER_WINDOW,
        };
        let [hi, lo] = mss.to_be_bytes();
        let options = [2, 4, hi, lo, 1, 1, 4, 2];
        let options = if sack { &options[..] } else { &options[..4] };
        flow.deliver(flow.peer_seq, flow.data_start, SYN | ACK, options);
        flow.peer_seq = flow.peer_seq.wrapping_add(1);
        assert_eq!(tcp::tcp_get_state(&id), Some(tcp::TcpState::Established));
        let sent = take_sent(local_port);
        assert_eq!(sent.len(), 1, "the handshake's ACK: {sent:?}");
        flow
    }

    /// The window the peer's next ACKs advertise.
    pub fn set_window(&mut self, window: u16) {
        self.window = window;
    }

    /// The application writes `len` bytes.
    pub fn write(&self, len: usize) {
        let bytes = vec![0x5a; len];
        assert_eq!(tcp::tcp_sendmsg(&self.id, &bytes, false), Ok(len));
    }

    /// The peer sends a pure ACK of `ack`.
    pub fn ack(&self, ack: u32) {
        self.deliver(self.peer_seq, ack, ACK, &[]);
    }

    /// The peer sends a pure ACK of `ack` with the SACK blocks `blocks`, as
    /// (left edge, right edge), at most four (RFC 2018 section 3).
    pub fn ack_sacked(&self, ack: u32, blocks: &[(u32, u32)]) {
        let mut options = Vec::new();
        if !blocks.is_empty() {
            options.extend([1, 1, 5, 2 + 8 * blocks.len() as u8]);
            for (left, right) in blocks {
                options.extend(left.to_be_bytes());
                options.extend(right.to_be_bytes());
            }
        }
        self.deliver(self.peer_seq, ack, ACK, &options);
    }

    /// The peer sends `len` bytes of data, in order, acknowledging our
    /// initial sequence number: the checks here send it no data first.
    pub fn send(&mut self, len: usize) {
        let payload = vec![0xa5; len];
        self.send_at(self.peer_seq, &payload);
        self.peer_seq = self.peer_seq.wrapping_add(len as u32);
    }

    /// The peer's FIN at `seq`, with an acknowledgement of `ack`.
    pub fn fin(&self, seq: u32, ack: u32) {
        self.deliver(seq, ack, ACK | FIN, &[]);
    }

    /// The peer's `payload` at `seq`, with an acknowledgement of `ack`.
    pub fn send_acking(&self, seq: u32, ack: u32, payload: &[u8]) {
        self.deliver_payload(seq, ack, ACK | PSH, &[], payload, 0);
    }

    pub fn send_at(&self, seq: u32, payload: &[u8]) {
        self.deliver_payload(seq, self.data_start, ACK | PSH, &[], payload, 0);
    }

    /// As `send_at`, with URG and the urgent pointer `urgent` (RFC 9293
    /// §3.1: the urgent byte is at `seq + urgent - 1`, BSD's reading).
    pub fn send_urgent_at(&self, seq: u32, payload: &[u8], urgent: u16) {
        self.deliver_payload(seq, self.data_start, ACK | PSH | URG, &[], payload, urgent);
    }

    /// The peer's next sequence number.
    pub fn peer_next(&self) -> u32 {
        self.peer_seq
    }

    /// The application reads up to `len` bytes; returns how many it got.
    pub fn read(&self, len: usize) -> usize {
        let mut buf = vec![0u8; len];
        tcp::tcp_recv(&self.id, &mut buf).expect("the connection is in the table")
    }

    /// Our data's sequence number `n` SMSS in.
    pub fn at(&self, n: u32) -> u32 {
        self.data_start.wrapping_add(n * SMSS)
    }

    /// The segments sent since the last look.
    pub fn sent(&self) -> Vec<Sent> {
        take_sent(self.id.local_port)
    }

    pub fn info(&self) -> SenderInfo {
        tcp::tcp_sender_info(&self.id).expect("the connection is in the table")
    }

    /// Hand the segment to TCP as the receive path does, then run deferred
    /// output as the receive path does once it has processed its batch.
    /// The peer resets the connection.
    pub fn reset(&self) {
        self.deliver(self.peer_seq, self.data_start, 0x04 | ACK, &[]);
    }

    fn deliver(&self, seq: u32, ack: u32, flags: u8, options: &[u8]) {
        self.deliver_payload(seq, ack, flags, options, &[], 0);
    }

    /// The peer's in-order segments of `lens` bytes, taken in one receive
    /// pass: deferred output runs once, after the last, as the x86-64 receive
    /// drain runs it.
    pub fn send_pass(&mut self, lens: &[usize]) {
        for &len in lens {
            let payload = vec![0xa5; len];
            self.handle_payload(self.peer_seq, self.data_start, ACK | PSH, &[], &payload, 0);
            self.peer_seq = self.peer_seq.wrapping_add(len as u32);
        }
        tcp::drain_deferred_tx();
    }

    fn deliver_payload(
        &self,
        seq: u32,
        ack: u32,
        flags: u8,
        options: &[u8],
        payload: &[u8],
        urgent: u16,
    ) {
        self.handle_payload(seq, ack, flags, options, payload, urgent);
        tcp::drain_deferred_tx();
    }

    fn handle_payload(
        &self,
        seq: u32,
        ack: u32,
        flags: u8,
        options: &[u8],
        payload: &[u8],
        urgent: u16,
    ) {
        let mut segment = Vec::new();
        segment.extend_from_slice(&PEER_PORT.to_be_bytes());
        segment.extend_from_slice(&self.id.local_port.to_be_bytes());
        segment.extend_from_slice(&seq.to_be_bytes());
        segment.extend_from_slice(&ack.to_be_bytes());
        segment.push((((20 + options.len()) / 4) as u8) << 4);
        segment.push(flags);
        segment.extend_from_slice(&self.window.to_be_bytes());
        segment.extend_from_slice(&[0, 0]);
        segment.extend_from_slice(&urgent.to_be_bytes());
        segment.extend_from_slice(options);
        segment.extend_from_slice(payload);
        let checksum = tcp::tcp_checksum(self.id.remote_ip, self.id.local_ip, &segment);
        segment[16..18].copy_from_slice(&checksum.to_be_bytes());
        let ip = tcp::Arrived {
            src: self.id.remote_ip,
            dst: self.id.local_ip,
            link: crate::net::interface::Link::Ethernet(0),
        };
        tcp::handle_tcp(ip, segment.as_slice());
    }
}

pub(crate) fn take_sent(local_port: u16) -> Vec<Sent> {
    let mut wire = WIRE.lock().unwrap();
    let (mine, rest): (Vec<_>, Vec<_>) = wire.drain(..).partition(|s| s.src_port == local_port);
    *wire = rest;
    mine
}

/// Data segments in `sent`, as (sequence number, length).
pub fn data(sent: &[Sent]) -> Vec<(u32, usize)> {
    sent.iter()
        .filter(|s| s.len != 0)
        .map(|s| (s.seq, s.len))
        .collect()
}

/// A counter from /proc/net/tcp_stats.
pub fn stat(name: &str) -> u64 {
    let text = tcp::proc_net_tcp_stats().expect("tcp_stats");
    text.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(": ")?.parse().ok())
        .unwrap_or_else(|| panic!("/proc/net/tcp_stats has no {name}: {text}"))
}
