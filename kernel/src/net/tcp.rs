//! TCP (Transmission Control Protocol) implementation
//!
//! Implements TCP packet parsing, construction, and connection state machine (RFC 793).
//!
//! Each connection keeps the bytes it has not seen acknowledged in a bounded send
//! buffer, which grows with what a distant line carries, and transmits new data only
//! within both the peer's advertised window and its congestion window, which Limited
//! Transmit (RFC 3042) exceeds by one segment on each of the first two duplicate
//! ACKs. Its congestion policy (`tcp/congestion.rs`, CUBIC) sets that window. Loss
//! recovery (`tcp/recovery.rs`) begins with the third duplicate ACK, or when SACK
//! blocks show a segment lost. It repairs what those show lost (`tcp/sack.rs`, RFC
//! 6675) or, without them, each further hole a partial ACK reveals (RFC 6582). A
//! probe finds the loss of a flight's last segments (RFC 8985). A retransmission
//! timeout resends only the oldest segment and slow start resumes. Bytes IP output
//! could not take stay queued and go out again from `drain_deferred_tx`, or from the
//! retransmission timer when no other path runs the connection's output. Received
//! bytes go into a bounded receive buffer whose free space is the advertised window.
//!
//! A SYN to a listener makes a child connection in SYN_RECEIVED, which retransmits
//! its SYN+ACK on its own timer and is dropped by a reset or when its retries run
//! out. accept takes only children whose handshake has finished, oldest first.
//!
//! A segment is checked in the order RFC 9293 3.10.7.4 gives: its checksum, then
//! whether its sequence numbers fall in the receive window, then RST (RFC 5961:
//! only an exact match resets, another in-window RST draws a challenge ACK), SYN
//! and the acknowledgement, and only then its data.
//!
//! Every table lives behind one lock, `TCP_CONNECTIONS`, and grows only through
//! fallible reservations: a segment or call that finds no memory is dropped or
//! fails with ENOBUFS before send admission.
//!
//! Nobody looks through all connections for the one he wants, however many there
//! are. A segment finds its connection or its listener by its addresses and ports,
//! and a bind finds the counts of who holds a port (`tcp/ports.rs`). The timers
//! take the connection with the earliest deadline, accept takes the first of its
//! listener's queue, and what has output, a gap, or a signal due stands in a
//! queue for that (`tcp/queues.rs`). `ConnTable::settle` brings all of this in
//! line after each change of a connection. One in TIME_WAIT that its socket has
//! left is only a record, whose time ends in turn (`tcp/time_wait.rs`).

use alloc::boxed::Box;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use spin::Mutex;

#[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
#[path = "tcp/aggregate.rs"]
mod aggregate;
#[path = "tcp/buckets.rs"]
mod buckets;
#[path = "tcp/congestion.rs"]
mod congestion;
#[cfg(test)]
#[path = "tcp/lookup_probe.rs"]
pub(crate) mod lookup_probe;
#[path = "tcp/info.rs"]
pub mod info;
#[path = "tcp/ports.rs"]
mod ports;
#[path = "tcp/queues.rs"]
mod queues;
#[path = "tcp/receive.rs"]
mod receive;
#[path = "tcp/recovery.rs"]
mod recovery;
#[path = "tcp/sack.rs"]
mod sack;
#[path = "tcp/signature.rs"]
pub mod signature;
#[path = "tcp/stream.rs"]
mod stream;
#[path = "tcp/time_wait.rs"]
pub(crate) mod time_wait;
#[path = "tcp/wire.rs"]
mod wire;

#[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
pub use aggregate::RxBatch;
use buckets::{Buckets, Room};

use super::counters::{self, Mib};
use super::flow;
use super::icmp::TcpMtuQuote;
use super::interface::{Link, Wish};
use super::ip::{Bound, Ip};
use super::ipv6::Marks;
use super::socket_rows::{Inet, LISTEN};
use super::packet::{Fragment, Fragments, Frame, FramePool, FramePoolBuilder, Head, FRAME_SIZE, MAX_FRAGMENTS};
use ports::{Holder, PortRoom, Ports};
use queues::{Deadlines, Link as Place, Queue, NEVER};
use signature::{Key, Keys, Signature};
use stream::Stream;
use time_wait::{TimeWait, Waiting};
pub use wire::{Arrived, IpFields};

// Bulk queues share the main pools. Keep a slice for independent progress
// when the bulk pools are full. TX grants one frame; RX covers one segment.
struct PacketFrames {
    send: FramePool<64>,
    copy_rx: FramePool<32>,
}

pub(crate) const COPY_RX_FRAMES: usize = 1024;

static PACKET_FRAMES: spin::Once<PacketFrames> = spin::Once::new();

fn send_frames() -> &'static FramePool<64> {
    static EMPTY: FramePool<64> = FramePool::empty();
    PACKET_FRAMES.get().map_or(&EMPTY, |frames| &frames.send)
}

fn copy_rx_frames() -> &'static FramePool<32> {
    static EMPTY: FramePool<32> = FramePool::empty();
    PACKET_FRAMES.get().map_or(&EMPTY, |frames| &frames.copy_rx)
}
// Charge retained fragment entries as well as bytes. The normal Ethernet
// receive window fits in this budget, with room to bring a gap back in order.
const RX_FRAGMENTS_PER_CONNECTION: usize = 96;
const RX_GAP_FRAGMENTS: usize = 32;
/// How often a connection's receive buffer may double (`grow_window`), and these
/// two budgets with it. The copy pool holds two and a half connections that
/// grew all the way.
const RX_DOUBLINGS: u8 = 2;
/// The shortest round trip over which the buffer grows. Below it, the first
/// size already carries 50 MB/s.
const RX_GROWS_FROM_MS: u64 = 2;
const TX_FRAGMENTS_PER_CONNECTION: usize = 64;
/// The shortest smoothed round trip whose last segments a probe follows, and
/// how much longer it waits for the acknowledgement of a lone segment, which a
/// peer may delay (RFC 8985 section 7.2).
const PROBE_FROM_MS: u64 = 2;
const PROBE_LONE_MS: u64 = 200;
/// How often a connection's send buffer may double (`grow_tx`), and the
/// fragment budget with it.
const TX_DOUBLINGS: u8 = 3;
/// The shortest smoothed round trip over which it does.
const TX_GROWS_FROM_MS: u64 = 2;
/// What all connections together may hold beyond their first buffers: half the
/// frames of the send pool, so that new connections always find some.
const TX_GROWN_MAX: usize = 512 * FRAME_SIZE;
const TX_POOL_RETRY_MS: u64 = 1;
/// The least time between two acknowledgements that answer a segment without
/// data outside the window, so that two ends whose numbers disagree do not
/// answer each other without end (RFC 5961 section 7). Linux's
/// net.ipv4.tcp_invalid_ratelimit has the same value.
const UNWANTED_ACK_MS: u64 = 500;

pub(crate) fn provision_packet_frames() {
    if PACKET_FRAMES.get().is_some() {
        return;
    }
    let mut send = FramePoolBuilder::<1024>::new();
    let mut copy_rx = FramePoolBuilder::<COPY_RX_FRAMES>::new();
    send.provision(1024);
    copy_rx.provision(COPY_RX_FRAMES);
    let frames = PacketFrames { send: send.finish(), copy_rx: copy_rx.finish() };
    PACKET_FRAMES.call_once(|| frames);
}
use crate::socket::object::Socket;
use crate::socket::opts::Keepalive;
use crate::task::first_use::FirstUse;
use crate::task::kthread::{service, KthreadHandle};
use crate::syscall::errno::{
    EADDRINUSE, EADDRNOTAVAIL, EAGAIN, ECONNABORTED, ECONNREFUSED, ECONNRESET, EINVAL, ENOBUFS, ENOMEM, ENOTCONN,
    EPIPE, ETIMEDOUT,
};

static TCP_WAKE_REJECTED: AtomicU64 = AtomicU64::new(0);
static RX_CHECKSUM_REJECTED: AtomicU64 = AtomicU64::new(0);
static RX_OUTSIDE_WINDOW: AtomicU64 = AtomicU64::new(0);
static RX_ADMISSION_DROPS: AtomicU64 = AtomicU64::new(0);
static RX_GAP_SEGMENTS: AtomicU64 = AtomicU64::new(0);
static RX_ACK_OUTPUT_FAILED: AtomicU64 = AtomicU64::new(0);
/// Segments carrying data that passed the checksum, as they came off the wire.
static RX_DATA_SEGMENTS: AtomicU64 = AtomicU64::new(0);
/// Receive units carrying data that TCP processed: one wire segment each, or
/// several that receive aggregation joined.
static RX_UNITS: AtomicU64 = AtomicU64::new(0);
/// Readable notices delivered to sockets: each one wakes the socket's readers.
static RX_READER_NOTICES: AtomicU64 = AtomicU64::new(0);
/// Reads that took data from a connection's receive stream.
static RX_RECV_READS: AtomicU64 = AtomicU64::new(0);
/// Pure ACKs sent: segments with no data, SYN, FIN or RST.
static TX_PURE_ACKS: AtomicU64 = AtomicU64::new(0);
/// Retransmission timeouts that sent again: a SYN, a SYN+ACK or unacknowledged data.
/// Zero-window probes and retries of output IP refused are not retransmissions.
static TX_RETRANSMIT_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
/// Segments sent again: data, a FIN, a SYN or a SYN+ACK whose sequence space
/// had already been sent, whatever the cause.
static TX_RETRANSMITTED_SEGMENTS: AtomicU64 = AtomicU64::new(0);
/// Of those: fast retransmits, the repair three duplicate ACKs start.
static TX_FAST_RETRANSMITS: AtomicU64 = AtomicU64::new(0);
/// Of those: repairs a partial ACK in fast recovery asks for (RFC 6582).
static TX_PARTIAL_ACK_RETRANSMITS: AtomicU64 = AtomicU64::new(0);
/// Of those: holes the peer's SACK blocks show lost (RFC 6675).
static TX_SACK_RETRANSMITS: AtomicU64 = AtomicU64::new(0);
/// Of those: tail loss probes that sent the last segment again (RFC 8985).
static TX_TAIL_PROBES: AtomicU64 = AtomicU64::new(0);
/// Of those: resends after a retransmission timeout, the oldest segment and
/// what slow start sends again behind it.
static TX_TIMEOUT_RETRANSMITS: AtomicU64 = AtomicU64::new(0);
/// Of the timeouts: those of a SYN or a SYN+ACK. A scanner that never answers
/// ours makes six.
static TX_SYN_RETRANSMITS: AtomicU64 = AtomicU64::new(0);
/// Probes of a window that the peer keeps shut. These are not timeouts.
static TX_WINDOW_PROBES: AtomicU64 = AtomicU64::new(0);
/// Connections given up because the peer stopped answering.
static TIMEOUT_ABORTS: AtomicU64 = AtomicU64::new(0);
/// Connections that left at the start of TIME_WAIT, with as many waiting as may.
static TIME_WAIT_OVERFLOWS: AtomicU64 = AtomicU64::new(0);
/// Fast recoveries begun.
static TX_FAST_RECOVERIES: AtomicU64 = AtomicU64::new(0);
/// Batches of new data the device was given to cut into segments, and the
/// segments on the wire those batches stand for.
static TX_OFFLOAD_BATCHES: AtomicU64 = AtomicU64::new(0);
static TX_OFFLOAD_SEGMENTS: AtomicU64 = AtomicU64::new(0);

/// Why `send_next` stands behind `send_max`, for counting what goes out again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Resend {
    /// A retransmission timeout went back to the oldest unacknowledged byte.
    Timeout,
    /// A shut window, or a smaller path MTU, did.
    Other,
}

/// A repair of the first unacknowledged segment the sender owes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Repair {
    /// The third duplicate ACK started fast retransmit.
    Fast,
    /// A partial ACK in fast recovery found the next hole.
    PartialAck,
    /// SACK blocks name data sent after the segment was sent again, so it was
    /// lost again.
    Again,
}

/// A segment that a timer sent a second time, until it is clear whether that was in vain:
/// the peer says that this very range arrived twice (RFC 2883), or acknowledges something
/// sent later without having said so. How soon it answers proves nothing.
struct Again {
    from: u32,
    to: u32,
    /// The end of all that had been sent by then.
    sent_to: u32,
    /// FlightSize then.
    flight: u32,
    /// The policy before a timeout, which cut the window. A tail loss probe does not.
    before: Option<congestion::Controller>,
}

pub struct ReceiveCounters {
    pub checksum_rejected: u64,
    pub outside_window: u64,
    pub gap_segments: u64,
    pub ack_output_failed: u64,
}

pub fn receive_counters() -> ReceiveCounters {
    ReceiveCounters {
        checksum_rejected: RX_CHECKSUM_REJECTED.load(Ordering::Relaxed),
        outside_window: RX_OUTSIDE_WINDOW.load(Ordering::Relaxed),
        gap_segments: RX_GAP_SEGMENTS.load(Ordering::Relaxed),
        ack_output_failed: RX_ACK_OUTPUT_FAILED.load(Ordering::Relaxed),
    }
}

/// Set when a connection has come into `ConnTable::output`: one that holds output it
/// could not send, data that waits for room in the device or a FIN that IP output
/// refused, or data a newly opened peer window lets out, or owes an ACK at the end of the receive pass
/// (`TcpConnection::output_due`). `drain_deferred_tx` runs its output again.
static TX_RETRY: AtomicBool = AtomicBool::new(false);
/// The connections whose output IP refuses before a pass over them gives up.
const REFUSALS: usize = 64;

pub fn tcp_wake_rejected() -> u64 {
    TCP_WAKE_REJECTED.load(Ordering::Relaxed)
}

/// Whether a connection has asked for its output to run again.
pub(crate) fn output_waits() -> bool {
    TX_RETRY.load(Ordering::SeqCst)
}

/// Run the output of each connection that asked for it, in the order in which they
/// did. One that IP refuses goes to the end, for the next pass. Called after
/// process_rx() completes and after each round of loopback delivery.
pub fn drain_deferred_tx() {
    if !TX_RETRY.swap(false, Ordering::SeqCst) {
        return;
    }
    let mut left = usize::MAX;
    let mut refused = 0;
    while left != 0 && refused < REFUSALS {
        with_tcp_connections(|connections| {
            left = left.min(connections.output.len());
            for _ in 0..left.min(AT_ONCE) {
                left -= 1;
                let Some(at) = connections.output.first() else { break };
                let mut conn = connections.hold(at);
                conn.output_due = false;
                if conn.has_output() && !conn.output() {
                    conn.output_due = true;
                    refused += 1;
                }
                // Data just sent carried the ACK and cleared the flag. A
                // refused ACK keeps its delay-timer deadline.
                if core::mem::take(&mut conn.ack_after_rx) && conn.ack_deadline_ms.is_some() {
                    conn.try_send_ack();
                }
                drop(conn);
                connections.to_the_end(at);
            }
        });
    }
    if refused != 0 {
        TX_RETRY.store(true, Ordering::Release);
    }
}

/// TCP header minimum size (without options)
pub const TCP_HEADER_MIN_SIZE: usize = 20;

/// TCP option kinds (RFC 793, RFC 9293 3.2).
const TCP_OPT_END: u8 = 0;
const TCP_OPT_NOP: u8 = 1;
const TCP_OPT_MSS: u8 = 2;
const TCP_OPT_WINDOW_SCALE: u8 = 3;
const TCP_OPT_SACK_PERMITTED: u8 = 4;
const SYN_OPTION_CAPACITY: usize = 12;
const MAX_WINDOW_SHIFT: u8 = 14;
const ACK_DELAY_MS: u64 = 10;

/// Maximum segment size over Ethernet: a 1500-byte MTU less the IPv4 and TCP headers.
pub const ETHERNET_MSS: u16 = 1460;
/// Maximum segment size on loopback. Loopback carries IPv4 packets of any size, so
/// this only balances per-segment cost against the window: four full segments fit
/// in the largest window a connection advertises.
pub const LOOPBACK_MSS: u16 = 16384;

/// Fallback receive budget for callers without a socket.
pub const DEFAULT_RCVBUF: usize = 106_496;
/// Send buffer of a connection: unacknowledged and unsent bytes together. It is
/// what a socket that never set SO_SNDBUF asks for, and only that one grows.
pub const DEFAULT_SNDBUF: usize = 106_496;

/// The 2 MSL of RFC 9293 3.6.1, for segments that live 30 seconds at most.
pub const TIME_WAIT_MS: u64 = 60_000;
/// How long a closed socket's connection waits for a FIN the peer may never
/// send. RFC 9293 sets no limit; without one the row would stay for good.
pub(crate) const ORPHAN_FIN_WAIT2_MS: u64 = 60_000;

/// SOMAXCONN, the most connections a listener holds for accept.
const MAX_BACKLOG: usize = 4096;
/// Children of one listener whose handshake has not finished, or that wait for
/// data (TCP_DEFER_ACCEPT), which its backlog does not count (listen(2)).
pub(crate) const MAX_HALF_OPEN: usize = 256;
/// A deferred child whose time is up while accept is behind tries again after this.
const DEFER_AGAIN_MS: u64 = 1_000;

/// The retransmission timeout before any round trip is measured (RFC 6298 2.1).
const RTO_INITIAL_MS: u64 = 1_000;
/// The least that a timeout goes beyond the smoothed round trip. RFC 6298 2.4 rounds all of
/// it up to a second. Linux documents 200 ms (ip-sysctl's `tcp_rto_min_us`), which is about
/// as long as a peer holds an acknowledgement back.
const RTO_MIN_MS: u64 = 200;
/// The timeout data transmission starts with when the handshake's own timer
/// expired (RFC 6298 5.7).
const RTO_AFTER_HANDSHAKE_TIMEOUT_MS: u64 = 3_000;
/// RFC 6298 2.5 allows a ceiling of 60 seconds or more.
const RTO_MAX_MS: u64 = 120_000;
/// The timeouts in a row that may pass before a connection, or one still
/// opening, is given up (R2 of RFC 9293 3.8.3).
pub(crate) const MAX_RETRIES: u32 = 15;
pub(crate) const MAX_SYN_RETRIES: u32 = 6;
/// The least time IP output refuses every keepalive probe before the connection
/// is given up, so that short probe times do not end it over a link that is
/// down for a moment: the 100 seconds RFC 9293 3.8.3 asks of R2.
const KEEPALIVE_REFUSED_MIN_MS: u64 = 100_000;

// ============================================================================
// Timers: one kernel thread, `ktcptimerd`, sleeps until the earliest deadline of
// any connection (a retransmission timeout, a keepalive probe, the end of
// TIME_WAIT, an orphan's FIN_WAIT_2 limit) and runs the timers that are due.
// It lives for the rest of the boot, so boot starts it with the other network
// threads; the first connection or listener starts it only if that failed.
// ============================================================================

static TIMER_THREAD: FirstUse<KthreadHandle> = FirstUse::new();
/// The deadline `ktcptimerd` sleeps until, u64::MAX when it sleeps with none.
static TIMER_SLEEP_UNTIL_MS: AtomicU64 = AtomicU64::new(u64::MAX);
/// Set when a deadline earlier than the one slept for was armed.
static TIMER_KICK: AtomicBool = AtomicBool::new(false);

/// Start `ktcptimerd` at boot, once kernel threads can be made.
pub fn init_timer_thread() {
    if ensure_timer_thread().is_err() {
        log::error!("failed to start ktcptimerd; the first TCP socket retries");
    }
}

/// Start `ktcptimerd` if it is not running. Thread context, no TCP lock held.
/// ENOMEM when the thread cannot be made; the next caller tries again.
fn ensure_timer_thread() -> Result<(), i32> {
    TIMER_THREAD.start(|| service(tcp_timer_thread, "ktcptimerd")).map(|_| ()).map_err(|_| ENOMEM)
}

/// A timer is due at `deadline`: wake `ktcptimerd` if it sleeps past it. Called
/// with the connection table held, from thread or softirq.
fn note_timer_deadline(deadline: u64) {
    if deadline >= TIMER_SLEEP_UNTIL_MS.load(Ordering::Acquire) {
        return;
    }
    TIMER_KICK.store(true, Ordering::Release);
    if let Some(thread) = TIMER_THREAD.get() {
        crate::task::scheduler::wake_thread_any_context(thread.tid());
    }
}

/// tcp(7), TCP_CORK: "there is a 200 millisecond ceiling on the time for which
/// output is corked".
const CORK_MS: u64 = 200;

/// Notices `run_timers` takes per hold of the table; a full batch ends the hold,
/// so a notice never needs memory.
const NOTICE_BATCH: usize = 16;

/// Run the connection timers that are due, and let go of what has expired, a few per
/// hold of the table. Returns the earliest deadline still pending. Each hold
/// publishes the earliest there is as the one `ktcptimerd` sleeps until, so that
/// an earlier arm finds it, also one between two holds. The host checks in
/// `tools/tcp-host-tests` run it as `ktcptimerd` would.
pub(crate) fn run_timers() -> Option<u64> {
    loop {
        let mut notices: [Option<Notice>; NOTICE_BATCH] = Default::default();
        let mut taken = 0;
        let (next, more) = with_tcp_connections(|connections| {
            let now = now_ms();
            // What this hold arms, it counts below: no kick for it.
            TIMER_SLEEP_UNTIL_MS.store(0, Ordering::Release);
            let mut tx_available = None;
            let mut left = AT_ONCE.saturating_sub(connections.end_waiting(now));
            while left != 0 && taken < NOTICE_BATCH {
                let Some((deadline, at)) = connections.deadlines.first() else { break };
                left -= 1;
                if connections.established.get(at).expired(now) {
                    connections.remove_at(at);
                    continue;
                }
                let mut conn = connections.hold(at);
                if conn.next_deadline().is_some_and(|next| next <= now) {
                    conn.run_due(now, &mut tx_available);
                    notices[taken] = take_notice(&mut conn);
                    taken += usize::from(notices[taken].is_some());
                } else if conn.next_deadline() == Some(deadline) {
                    break;
                }
                conn.rekey = Some(now);
            }
            let next = connections.first_deadline();
            TIMER_SLEEP_UNTIL_MS.store(next.unwrap_or(u64::MAX), Ordering::Release);
            (next, left == 0 || taken == NOTICE_BATCH)
        });
        for notice in notices.into_iter().flatten() {
            notice.deliver();
        }
        if !more {
            return next;
        }
    }
}

/// Set when a table is nearly full or nearly empty, or was too full for a connection.
static ROOM_WANTED: AtomicBool = AtomicBool::new(false);

/// Have `ktcptimerd` resize the tables. Called with them held, from thread or softirq.
fn want_room() {
    if !ROOM_WANTED.swap(true, Ordering::AcqRel) {
        note_timer_deadline(0);
    }
}

/// Give the tables that are nearly full or nearly empty their next size. The memory
/// comes and goes without the lock. Without memory they stay as they are, and the
/// next connection or listener that comes or goes asks again.
pub(crate) fn make_room() {
    if !ROOM_WANTED.swap(false, Ordering::AcqRel) {
        return;
    }
    let [conns, waiting, ports, listeners] = with_tcp(|tables| {
        let conns = &tables.conns;
        [conns.established.wants_room(), conns.waiting.table.wants_room(), conns.ports.wants_room(),
            tables.listeners.wants_room()]
    });
    if let Some(size) = conns {
        let mut deadlines = Vec::new();
        if let (Ok(mut room), Ok(())) = (Room::new(size), deadlines.try_reserve_exact(size)) {
            with_tcp_connections(|table| {
                table.established.move_into(&mut room);
                table.deadlines.move_into(&mut deadlines);
            });
        }
    }
    if let Some(size) = waiting {
        let mut ends = Vec::new();
        if let (Ok(mut room), Ok(())) = (Room::new(size), ends.try_reserve_exact(size)) {
            with_tcp_connections(|table| table.waiting.move_into(&mut room, &mut ends));
        }
    }
    if let Some(Ok(mut room)) = ports.map(PortRoom::new) {
        with_tcp_connections(|table| table.ports.move_into(&mut room));
    }
    if let Some(Ok(mut room)) = listeners.map(Room::new) {
        with_tcp(|tables| tables.listeners.move_into(&mut room));
    }
}

fn tcp_timer_thread() {
    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return;
    };
    loop {
        TIMER_KICK.store(false, Ordering::Release);
        let next = run_timers();
        make_room();
        // Retransmissions over loopback are queued for delivery; deliver them
        // and send what the deferred queue holds.
        crate::net::drain_loopback_queue();
        send_owed_signals();

        crate::arch_without_interrupts(|| {
            crate::task::scheduler::with_current(|sched| match next {
                Some(deadline) => {
                    sched.block_current_for_timer(deadline.saturating_mul(1_000_000))
                }
                None => sched.block_current(),
            });
            if TIMER_KICK.load(Ordering::Acquire) {
                crate::task::scheduler::unblock_thread(tid);
            }
        });
        // A halting waiter keeps its CPU until it yields: yield before halting.
        crate::task::scheduler::yield_current();
        crate::arch_halt_while_blocked();
    }
}

/// `TcpConnection::segment_acceptable`, for a receiver that waits for `next`.
fn sequence_acceptable(seq: u32, len: u32, next: u32, window: u32, mss: u16) -> bool {
    match (len, window) {
        (0, 0) => seq.wrapping_sub(next) <= u32::from(mss),
        (0, _) => seq.wrapping_sub(next) < window,
        (_, 0) => false,
        _ => seq.wrapping_sub(next) < window || (seq_lt(seq, next) && next.wrapping_sub(seq) < len),
    }
}

/// Whether `header` has a sequence number that no peer sends which is still in this connection:
/// beyond the `window` from `next` on and one segment more, or from before the largest window
/// that a scale of `shift` offers. What is between the two gets an answer: data that came, and
/// whose acknowledgment was lost, and a probe of the window or of the connection. So does a SYN,
/// of a peer that lost the connection (RFC 5961 section 4).
fn is_far(header: &TcpHeader, next: u32, window: u32, shift: u8, mss: u16) -> bool {
    let before = u32::from(u16::MAX) << shift;
    let from = next.wrapping_sub(before);
    !header.flags.syn && header.seq_num.wrapping_sub(from) > before + window + u32::from(mss)
}

/// Whether a segment with `len` bytes of data ends with the peer's FIN that this end has
/// taken, the last number before `next`: the peer did not see its acknowledgment. Only
/// this has TIME_WAIT begin again (RFC 9293 3.6.1 and 3.10.7.4). For another FIN outside
/// the window nobody needs to know the numbers.
fn is_fin_again(header: &TcpHeader, len: usize, next: u32) -> bool {
    let flags = &header.flags;
    flags.fin && flags.ack && !flags.syn && !flags.rst && header.seq_num.wrapping_add(len as u32 + 1) == next
}

/// `a` precedes `b` in sequence space (RFC 9293 3.4).
#[inline]
fn seq_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// Monotonic milliseconds, on the clock the scheduler's timed sleeps use.
#[inline]
fn now_ms() -> u64 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    secs.saturating_mul(1_000).saturating_add(nanos / 1_000_000)
}

/// The same clock in microseconds, which time the round trips.
#[inline]
fn now_us() -> u64 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    secs.saturating_mul(1_000_000).saturating_add(nanos / 1_000)
}

/// TCP flags
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpFlags {
    pub fin: bool,
    pub syn: bool,
    pub rst: bool,
    pub psh: bool,
    pub ack: bool,
    pub urg: bool,
}

impl TcpFlags {
    /// Parse flags from the flags byte
    pub fn from_byte(byte: u8) -> Self {
        TcpFlags {
            fin: byte & 0x01 != 0,
            syn: byte & 0x02 != 0,
            rst: byte & 0x04 != 0,
            psh: byte & 0x08 != 0,
            ack: byte & 0x10 != 0,
            urg: byte & 0x20 != 0,
        }
    }

    /// Convert flags to byte
    pub fn to_byte(&self) -> u8 {
        let mut byte = 0u8;
        if self.fin {
            byte |= 0x01;
        }
        if self.syn {
            byte |= 0x02;
        }
        if self.rst {
            byte |= 0x04;
        }
        if self.psh {
            byte |= 0x08;
        }
        if self.ack {
            byte |= 0x10;
        }
        if self.urg {
            byte |= 0x20;
        }
        byte
    }

    /// Create SYN flag set
    pub fn syn() -> Self {
        TcpFlags {
            fin: false,
            syn: true,
            rst: false,
            psh: false,
            ack: false,
            urg: false,
        }
    }

    /// Create SYN+ACK flag set
    pub fn syn_ack() -> Self {
        TcpFlags {
            fin: false,
            syn: true,
            rst: false,
            psh: false,
            ack: true,
            urg: false,
        }
    }

    /// Create ACK flag set
    pub fn ack() -> Self {
        TcpFlags {
            fin: false,
            syn: false,
            rst: false,
            psh: false,
            ack: true,
            urg: false,
        }
    }

    /// Create ACK+PSH flag set (for data)
    pub fn ack_psh() -> Self {
        TcpFlags {
            fin: false,
            syn: false,
            rst: false,
            psh: true,
            ack: true,
            urg: false,
        }
    }

    /// Create FIN+ACK flag set
    pub fn fin_ack() -> Self {
        TcpFlags {
            fin: true,
            syn: false,
            rst: false,
            psh: false,
            ack: true,
            urg: false,
        }
    }

    /// Create RST flag set
    pub fn rst() -> Self {
        TcpFlags {
            fin: false,
            syn: false,
            rst: true,
            psh: false,
            ack: false,
            urg: false,
        }
    }

    /// Create RST+ACK flag set: the reset a synchronized connection sends.
    pub fn rst_ack() -> Self {
        TcpFlags {
            fin: false,
            syn: false,
            rst: true,
            psh: false,
            ack: true,
            urg: false,
        }
    }
}

/// Parsed TCP header
///
/// All fields are parsed from the TCP header for completeness and protocol conformance.
#[derive(Debug)]
#[allow(dead_code)] // All TCP header fields are part of RFC 793 protocol structure
pub struct TcpHeader {
    /// Source port
    pub src_port: u16,
    /// Destination port
    pub dst_port: u16,
    /// Sequence number
    pub seq_num: u32,
    /// Acknowledgment number
    pub ack_num: u32,
    /// Data offset in 32-bit words (header length)
    pub data_offset: u8,
    /// TCP flags
    pub flags: TcpFlags,
    /// Window size
    pub window_size: u16,
    /// Checksum
    pub checksum: u16,
    /// Urgent pointer
    pub urgent_ptr: u16,
    /// The MSS option's value, when the segment carries one.
    pub mss_option: Option<u16>,
    /// The window scale option's value.
    pub window_shift: Option<u8>,
    sack_permitted: bool,
    /// What a segment other than a SYN says of data beyond `ack_num`.
    sack: sack::Blocks,
    signature: Option<Signature>,
    /// Bytes of data after the header.
    pub payload_len: usize,
}

impl TcpHeader {
    /// Parse a TCP header from raw bytes
    pub fn parse(data: &[u8]) -> Option<(Self, &[u8])> {
        if data.len() < TCP_HEADER_MIN_SIZE {
            return None;
        }

        let src_port = u16::from_be_bytes([data[0], data[1]]);
        let dst_port = u16::from_be_bytes([data[2], data[3]]);
        let seq_num = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        let ack_num = u32::from_be_bytes([data[8], data[9], data[10], data[11]]);

        // Data offset is upper 4 bits of byte 12, in 32-bit words
        let data_offset = (data[12] >> 4) & 0x0F;
        let header_len = (data_offset as usize) * 4;

        if header_len < TCP_HEADER_MIN_SIZE || header_len > data.len() {
            return None;
        }

        let flags = TcpFlags::from_byte(data[13]);
        let window_size = u16::from_be_bytes([data[14], data[15]]);
        let checksum = u16::from_be_bytes([data[16], data[17]]);
        let urgent_ptr = u16::from_be_bytes([data[18], data[19]]);
        let options = &data[TCP_HEADER_MIN_SIZE..header_len];
        let (options, sack) = if flags.syn {
            (SynOptions::parse(options), sack::Blocks::default())
        } else {
            (SynOptions::default(), sack::Blocks::parse(options))
        };
        let signature = if header_len == TCP_HEADER_MIN_SIZE { None } else { Signature::of(&data[..header_len]) };

        let payload = &data[header_len..];

        Some((
            TcpHeader {
                src_port,
                dst_port,
                seq_num,
                ack_num,
                data_offset,
                flags,
                window_size,
                checksum,
                urgent_ptr,
                mss_option: options.mss,
                window_shift: options.window_shift,
                sack_permitted: options.sack_permitted,
                sack,
                signature,
                payload_len: payload.len(),
            },
            payload,
        ))
    }
}

#[derive(Default)]
struct SynOptions {
    mss: Option<u16>,
    window_shift: Option<u8>,
    sack_permitted: bool,
}

impl SynOptions {
    fn parse(mut bytes: &[u8]) -> Self {
        let mut options = Self::default();
        while let Some(&kind) = bytes.first() {
            match kind {
                TCP_OPT_END => break,
                TCP_OPT_NOP => bytes = &bytes[1..],
                _ => {
                    let Some(&len) = bytes.get(1) else { break };
                    let len = usize::from(len);
                    if len < 2 || len > bytes.len() {
                        break;
                    }
                    match (kind, len) {
                        (TCP_OPT_MSS, 4) if options.mss.is_none() => {
                            options.mss = Some(u16::from_be_bytes([bytes[2], bytes[3]]));
                        }
                        (TCP_OPT_WINDOW_SCALE, 3) if options.window_shift.is_none() => {
                            options.window_shift = Some(bytes[2].min(MAX_WINDOW_SHIFT));
                        }
                        (TCP_OPT_SACK_PERMITTED, 2) => options.sack_permitted = true,
                        _ => {}
                    }
                    bytes = &bytes[len..];
                }
            }
        }
        options
    }
}

/// Build a TCP packet (header + payload)
#[cfg(any(test, feature = "boot_tests", feature = "btrt"))]
pub fn build_tcp_packet(
    src_port: u16,
    dst_port: u16,
    seq_num: u32,
    ack_num: u32,
    flags: TcpFlags,
    window_size: u16,
    payload: &[u8],
) -> Vec<u8> {
    let header_len = TCP_HEADER_MIN_SIZE; // No options for now
    let data_offset = (header_len / 4) as u8;

    let mut packet = Vec::new();
    packet.try_reserve_exact(header_len + payload.len()).expect("test: TCP fixture packet");

    // Source port
    packet.extend_from_slice(&src_port.to_be_bytes());
    // Destination port
    packet.extend_from_slice(&dst_port.to_be_bytes());
    // Sequence number
    packet.extend_from_slice(&seq_num.to_be_bytes());
    // Acknowledgment number
    packet.extend_from_slice(&ack_num.to_be_bytes());
    // Data offset (4 bits) + reserved (4 bits)
    packet.push(data_offset << 4);
    // Flags
    packet.push(flags.to_byte());
    // Window size
    packet.extend_from_slice(&window_size.to_be_bytes());
    // Checksum (placeholder, will be calculated)
    packet.extend_from_slice(&0u16.to_be_bytes());
    // Urgent pointer
    packet.extend_from_slice(&0u16.to_be_bytes());

    // Payload
    packet.extend_from_slice(payload);

    packet
}

/// Add `data` to a ones'-complement sum as big-endian 16-bit words (RFC 1071).
fn checksum_words(mut sum: u64, data: &[u8]) -> u64 {
    let mut words = data.chunks_exact(2);
    for word in &mut words {
        sum += u16::from_be_bytes([word[0], word[1]]) as u64;
    }
    if let [last] = words.remainder() {
        sum += (*last as u64) << 8;
    }
    sum
}

/// Calculate TCP checksum with pseudo-header
pub fn tcp_checksum(src_ip: impl Into<Ip>, dst_ip: impl Into<Ip>, tcp_packet: &[u8]) -> u16 {
    let seed = wire::pseudo_header(src_ip.into(), dst_ip.into(), tcp_packet.len());
    let mut sum = checksum_words(seed, tcp_packet);
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Build a TCP packet with correct checksum
#[cfg(any(test, feature = "boot_tests", feature = "btrt"))]
pub fn build_tcp_packet_with_checksum(
    src_ip: impl Into<Ip>,
    dst_ip: impl Into<Ip>,
    src_port: u16,
    dst_port: u16,
    seq_num: u32,
    ack_num: u32,
    flags: TcpFlags,
    window_size: u16,
    payload: &[u8],
) -> Vec<u8> {
    let mut packet = build_tcp_packet(
        src_port,
        dst_port,
        seq_num,
        ack_num,
        flags,
        window_size,
        payload,
    );

    // Calculate checksum
    let checksum = tcp_checksum(src_ip, dst_ip, &packet);

    // Insert checksum at offset 16-17
    packet[16] = (checksum >> 8) as u8;
    packet[17] = (checksum & 0xFF) as u8;

    packet
}

/// The addressing and control fields of one outgoing segment.
#[derive(Clone, Copy)]
struct Segment {
    src_ip: Ip,
    dst_ip: Ip,
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: TcpFlags,
    window: u16,
    /// The urgent pointer, meaningful when `flags.urg` is set.
    urgent: u16,
    /// The time to live, or the hop limit and traffic class, it leaves with.
    marks: Marks,
}

fn write_segment_header(seg: &Segment, options: &[u8], header: &mut [u8]) {
    header[..2].copy_from_slice(&seg.src_port.to_be_bytes());
    header[2..4].copy_from_slice(&seg.dst_port.to_be_bytes());
    header[4..8].copy_from_slice(&seg.seq.to_be_bytes());
    header[8..12].copy_from_slice(&seg.ack.to_be_bytes());
    header[12] = ((header.len() / 4) as u8) << 4;
    header[13] = seg.flags.to_byte();
    header[14..16].copy_from_slice(&seg.window.to_be_bytes());
    header[16..18].fill(0);
    header[18..20].copy_from_slice(&seg.urgent.to_be_bytes());
    header[20..].copy_from_slice(options);
}

/// Build a contiguous segment without data for the existing routing path.
fn try_build_segment(seg: &Segment, options: &[u8]) -> Option<Vec<u8>> {
    let header_len = TCP_HEADER_MIN_SIZE + options.len();
    let mut packet = Vec::new();
    packet.try_reserve_exact(header_len).ok()?;
    packet.resize(header_len, 0);
    write_segment_header(seg, options, &mut packet);
    let checksum = tcp_checksum(seg.src_ip, seg.dst_ip, &packet);
    packet[16..18].copy_from_slice(&checksum.to_be_bytes());
    Some(packet)
}

/// The ones'-complement sum of the pseudo-header for a TCP segment of
/// `tcp_len` bytes, folded and not complemented: what a device that completes
/// the checksum expects in the checksum field (virtio 1.2 section 5.1.6.2).
fn pseudo_header_sum(src_ip: Ip, dst_ip: Ip, tcp_len: usize) -> u16 {
    let mut sum = wire::pseudo_header(src_ip, dst_ip, tcp_len);
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    sum as u16
}

/// Fold separate chunks with each byte in its original even/odd position
/// (RFC 1071 §2). Swap the low 16 bits of a folded chunk starting at an odd
/// offset, including the padding byte of an odd-length chunk.
fn checksum_fragments(seed: u16, chunks: impl Iterator<Item = impl AsRef<[u8]>>) -> u16 {
    let mut sum = u64::from(seed);
    let mut odd = false;
    for chunk in chunks {
        let bytes = chunk.as_ref();
        let mut part = checksum_words(0, bytes);
        if odd {
            while part >> 16 != 0 {
                part = (part & 0xffff) + (part >> 16);
            }
            part = u64::from((part as u16).swap_bytes());
        }
        sum += part;
        odd ^= bytes.len() % 2 != 0;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Hand `seg`, which has no data, to IP output. With a `key` for the peer it is signed first,
/// once the TCP table, which the caller then holds, is free. False when it was not sent: no
/// memory for it, or IP output refused it.
fn transmit(seg: &Segment, options: &[u8], key: Option<&Arc<Key>>) -> bool {
    let sent = match key {
        None => output_segment(seg, options),
        Some(key) => signature::queue(key, seg, options, 0, |_| ()),
    };
    if sent {
        counters::count(Mib::TcpSegmentsSent);
        if seg.flags.rst {
            counters::count(Mib::TcpOutRsts);
        }
    }
    sent
}

fn output_segment(seg: &Segment, options: &[u8]) -> bool {
    let mut head = Head::new();
    let header = head.prepend(TCP_HEADER_MIN_SIZE + options.len());
    write_segment_header(seg, options, header);
    let checksum = tcp_checksum(seg.src_ip, seg.dst_ip, header);
    header[16..18].copy_from_slice(&checksum.to_be_bytes());
    match wire::send_fragments(seg.src_ip, seg.dst_ip, seg.marks, head, &Fragments::new(), None) {
        Ok(()) => return true,
        Err(super::BatchError::Refused) => return false,
        Err(super::BatchError::Unavailable) => {}
    }
    try_build_segment(seg, options)
        .is_some_and(|packet| wire::send(seg.src_ip, seg.dst_ip, seg.marks, &packet))
}

/// Encode MSS, optional window scale, and optional SACK-Permitted (RFC 2018 §2).
fn syn_options(
    mss: u16,
    shift: Option<u8>,
    sack_permitted: bool,
    bytes: &mut [u8; SYN_OPTION_CAPACITY],
) -> &[u8] {
    let [hi, lo] = mss.to_be_bytes();
    bytes[..4].copy_from_slice(&[TCP_OPT_MSS, 4, hi, lo]);
    let mut len = 4;
    if let Some(shift) = shift {
        bytes[len..len + 3].copy_from_slice(&[TCP_OPT_WINDOW_SCALE, 3, shift]);
        len += 3;
    }
    if sack_permitted {
        bytes[len..len + 2].copy_from_slice(&[TCP_OPT_SACK_PERMITTED, 2]);
        len += 2;
    }
    let padded_len = len.next_multiple_of(4);
    bytes[len..padded_len].fill(TCP_OPT_END);
    &bytes[..padded_len]
}

fn window_shift(capacity: usize) -> u8 {
    (0..MAX_WINDOW_SHIFT)
        .find(|shift| (capacity >> shift) <= u16::MAX as usize)
        .unwrap_or(MAX_WINDOW_SHIFT)
}


/// TCP connection state (RFC 793)
///
/// All variants are part of the complete TCP state machine as defined in RFC 793.
/// Some states may not be actively used yet as the implementation matures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // RFC 793 state machine - all states are part of the complete protocol
pub enum TcpState {
    Closed,
    Listen,
    SynSent,
    SynReceived,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
}

impl TcpState {
    /// Its number in `/proc/net/tcp` (kdoc networking/proc_net_tcp).
    fn number(self) -> u8 {
        match self {
            TcpState::Established => 1,
            TcpState::SynSent => 2,
            TcpState::SynReceived => 3,
            TcpState::FinWait1 => 4,
            TcpState::FinWait2 => 5,
            TcpState::TimeWait => 6,
            TcpState::Closed => 7,
            TcpState::CloseWait => 8,
            TcpState::LastAck => 9,
            TcpState::Listen => LISTEN,
            TcpState::Closing => 11,
        }
    }
}

/// Connection identifier (4-tuple)
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ConnectionId {
    pub local_ip: Ip,
    pub local_port: u16,
    pub remote_ip: Ip,
    pub remote_port: u16,
}

/// TCP connection state
pub struct TcpConnection {
    id: ConnectionId,
    incarnation: u64,
    pub state: TcpState,
    /// Our sequence number (next byte to send)
    pub send_next: u32,
    /// Initial send sequence number: the SYN or SYN+ACK this end sends again.
    pub send_initial: u32,
    /// Send unacknowledged (oldest unacked seq)
    pub send_unack: u32,
    /// Remote's sequence number (next byte expected)
    pub recv_next: u32,
    /// Initial receive sequence number
    pub recv_initial: u32,
    /// Furthest right edge this end has advertised, including any bytes lost
    /// to scaling's rounding. It only moves forward.
    recv_right: u32,
    recv_offered_right: u32,
    /// Local shift offered on SYN and peer shift if both sides offered one.
    recv_shift: Option<u8>,
    peer_shift: Option<u8>,
    /// Remote's window size in bytes.
    send_window: u32,
    /// The peer permits us to report selectively received data.
    sack_permitted: bool,
    pending_rx: receive::Pending,
    ack_deadline_ms: Option<u64>,
    /// The delayed ACK is owed when the current receive pass ends:
    /// `drain_deferred_tx` sends it, and the delay timer if that fails.
    ack_after_rx: bool,
    /// Pending data to receive.
    ///
    /// #693: private, and written only by `publish_rx`. The instant bytes enter
    /// this buffer is the readiness-publication instant a blocking `poll()` has
    /// to be scored against, so there is exactly one place that appends to it
    /// and exactly one place that stamps `rx_publish_ns`. Making the field
    /// private is what keeps those two facts from drifting apart: a new append
    /// site outside this module does not compile.
    rx_buffer: Stream,
    rx_fragment_limit: usize,
    // A receive snapshot borrows stream fragments across user copy.
    rx_reader: u64,
    /// How many bytes at the front of the stream that reader leaves out: the
    /// urgent byte, 1, or none.
    rx_skip: usize,
    /// Monotonic nanoseconds at which `publish_rx` last put bytes into
    /// `rx_buffer`; `0` before the first publication on this connection.
    rx_publish_ns: u64,
    /// Every byte from `send_unack` on: the first `tx_sent` are on the wire
    /// unacknowledged, the rest are not yet sent.
    tx_buffer: Stream,
    // At most one copy-in may hold staged frames against this queue's space.
    // Some(true) means another sender needs a wake when the lease ends.
    tx_preparing: Option<bool>,
    tx_pool_retry_ms: Option<u64>,
    /// Bytes at the front of `tx_buffer` that have been sent.
    tx_sent: usize,
    /// The most data a segment to the peer carries, and one from it.
    pub mss: u16,
    recv_mss: u16,
    /// Process ID that owns this connection (for cleanup on process exit)
    #[allow(dead_code)] // Needed for connection ownership tracking
    pub owner_pid: crate::process::process::ProcessId,
    /// True if SHUT_WR was called (no more sending)
    pub send_shutdown: bool,
    /// True if SHUT_RD was called (no more receiving)
    pub recv_shutdown: bool,
    /// Threads waiting for recv data or connection state change, for the boot
    /// fixtures that drive a connection without a socket.
    pub waiting_threads: Mutex<Vec<u64>>,
    /// The errno a reset left. With an owner it moves to the socket's SO_ERROR
    /// at the next notice; without one, the next operation reports it once.
    pub error: Option<i32>,
    /// The socket this connection belongs to, told of every change that can
    /// end a wait: data, space, a FIN, a reset, the handshake's end.
    owner: Option<Weak<Socket>>,
    /// Changes the owner has not been told of yet: `CHANGED_RX`, `CHANGED_TX`.
    notify_pending: u8,
    /// The listener this connection came from, until accept takes it.
    parent: Option<ListenerId>,
    /// The listening socket, told once the handshake finishes.
    parent_owner: Option<Weak<Socket>>,
    /// The listener's queues, one of which it is in while it has a parent: which one,
    /// and whether it goes ahead of the others.
    children: Option<Arc<Children>>,
    turn: Option<Turn>,
    ahead: bool,
    /// Its places in the queues of the table, and among the deadlines.
    places: [Place; PLACES],
    deadline_at: usize,
    /// Its deadline has to be looked at anew, by the timers at this time.
    rekey: Option<u64>,
    /// `drain_deferred_tx` is to run its output.
    output_due: bool,
    /// What it holds its port with, by the counts.
    held: Claim,
    /// It counts as open.
    counted: bool,
    /// The listener's TCP_DEFER_ACCEPT seconds, and until when accept leaves
    /// this child for want of data.
    defer_seconds: u16,
    defer_until_ms: Option<u64>,
    /// Bytes the receive buffer holds at most, before `rx_doublings`.
    rcv_cap: usize,
    /// How often `grow_window` doubled that.
    rx_doublings: u8,
    /// A right edge that was on offer, and since when `grow_window` waits for
    /// the peer to reach it.
    rx_mark: (u32, u64),
    /// The handshake's round trip, 0 if its SYN was sent again.
    handshake_ms: u64,
    /// Bytes the send buffer holds at most, before `tx_growth`.
    snd_cap: usize,
    tx_growth: TxGrowth,
    claim: Claim,
    /// The owner's IP_TTL: the time to live of every segment it sends.
    /// What its packets' headers carry of the socket's options.
    marks: Marks,
    /// What signs the segments of both ends, if the owner has a key for the peer.
    key: Option<Arc<Key>>,
    /// Whether it is an IPv6 socket's, which may speak IPv4 too.
    v6_socket: bool,
    /// The probes' timing, while the owner has SO_KEEPALIVE set.
    keepalive: Option<Keepalive>,
    /// TCP_NODELAY disables Nagle for new data on this connection.
    nodelay: bool,
    /// TCP_CORK holds a short segment, until this instant once one is held.
    cork: bool,
    cork_deadline_ms: Option<u64>,
    /// The end of the data that was asked to go though its last segment is
    /// short, until it has gone.
    push_end: Option<u32>,
    /// When the last acceptable segment arrived, for keepalive.
    last_recv_ms: u64,
    /// Keepalive probes sent without an answer.
    keepalive_probes: u32,
    /// When one was last tried, sent or not. None since the peer was last heard.
    last_probe_ms: Option<u64>,
    /// When IP output refused the first of the probes it has refused in a row.
    probes_refused_since_ms: Option<u64>,
    /// The owner has finished sending: a FIN follows the queued data.
    fin_queued: bool,
    /// The sequence number our FIN occupies, once it has been sent.
    fin_seq: Option<u32>,
    /// The peer acknowledged the FIN.
    fin_acked: bool,
    /// The highest sequence number sent: `send_next` falls back to `send_unack`
    /// when a retransmission timeout resends, and an ACK up to here is valid.
    send_max: u32,
    /// The largest window the peer has offered, which bounds how old an
    /// acceptable ACK may be (RFC 5961 5.2).
    max_send_window: u32,
    /// IP output refused a segment of queued output: the retransmission timer
    /// tries it again if nothing else does.
    tx_blocked: bool,
    /// The congestion policy (`tcp/congestion.rs`).
    cc: congestion::Controller,
    /// Duplicate-ACK counting and the fast recovery episode (`tcp/recovery.rs`).
    recovery: recovery::Recovery,
    /// What the peer holds beyond `send_unack` (`tcp/sack.rs`).
    sacked: sack::Scoreboard,
    /// When a tail loss probe goes, and whether a round trip was timed since the last one.
    probe_deadline_ms: Option<u64>,
    timed_since_probe: bool,
    /// How long the peer may hold the acknowledgement of a lone segment, as far as a probe
    /// allows for that (RFC 8985's TLP.max_ack_delay).
    ack_delay_ms: u64,
    /// When the oldest hole is lost, however little was held behind it.
    late_deadline_ms: Option<u64>,
    /// A repair of the first unacknowledged segment not yet sent: output
    /// sends it before new data, and keeps it owed if IP output refuses it.
    repair: Option<Repair>,
    /// Why `send_next` was last moved back behind `send_max`.
    resend: Option<Resend>,
    /// When data or a FIN last left, for the restart after idle (RFC 5681 4.1).
    last_send_ms: u64,
    /// Retransmission timeout (RFC 6298).
    rto_ms: u64,
    /// Smoothed round-trip time and its variation, 0 before the first sample.
    srtt_ms: u64,
    rttvar_ms: u64,
    /// The segment being timed: the sequence number its ACK reaches, and when it
    /// was sent, in microseconds. Retransmitted segments are never timed (Karn's rule).
    rtt_probe: Option<(u32, u64)>,
    /// What a timeout or a tail loss probe sent a second time.
    again: Option<Again>,
    /// When the retransmission timer fires, 0 when it is not running.
    rtx_deadline_ms: u64,
    /// Consecutive timeouts without progress.
    retries: u32,
    /// `begin_again` has sent the SYN since the last of them.
    begun_again: bool,
    /// Window probes sent since the peer's window shut, for their backoff.
    probes: u32,
    /// When a segment without data outside the window was last answered.
    unwanted_ack_ms: Option<u64>,
    /// The sequence number after the last urgent byte sent (MSG_OOB), until the
    /// peer acknowledges it.
    snd_up: Option<u32>,
    /// The sequence number of an urgent byte the peer announced and that has
    /// not arrived yet.
    rcv_up: Option<u32>,
    /// The urgent byte that arrived last, until a read goes past it.
    urgent: Option<Urgent>,
    /// SO_OOBINLINE: reads return the urgent byte in its place in the stream.
    oobinline: bool,
    /// The owner has asked for SIGURG (`F_SETOWN`).
    signals_urgent: bool,
    /// SIGURG is due for an announced urgent byte: `send_owed_signals`.
    signal_owed: bool,
    /// The peer's FIN arrived: after the queued bytes, the stream is at its end.
    peer_fin: bool,
    /// No descriptor refers to the connection any more.
    orphaned: bool,
    /// Monotonic ms at which the connection entered TIME_WAIT, or at which an
    /// orphan began waiting in FIN_WAIT_2.
    timer_since_ms: u64,
    /// What it tells of itself (`tcp/info.rs`).
    tally: info::Tally,
}

/// The bytes by which `TxGrowth`s have grown send buffers.
static TX_GROWN: AtomicUsize = AtomicUsize::new(0);

/// How far a connection's send buffer has grown, and its part of `TX_GROWN`.
#[derive(Default)]
struct TxGrowth {
    doublings: u8,
    bytes: usize,
}

impl TxGrowth {
    /// Double a buffer that was `cap` bytes at first, if `TX_GROWN_MAX` allows.
    fn double(&mut self, cap: usize) {
        let more = cap << self.doublings;
        if TX_GROWN.fetch_add(more, Ordering::Relaxed) + more > TX_GROWN_MAX {
            TX_GROWN.fetch_sub(more, Ordering::Relaxed);
        } else {
            self.doublings += 1;
            self.bytes += more;
        }
    }
}

impl Drop for TxGrowth {
    fn drop(&mut self) {
        if self.bytes != 0 {
            TX_GROWN.fetch_sub(self.bytes, Ordering::Relaxed);
        }
    }
}

/// An urgent byte in the receive stream, which `take_payload` appends alone.
#[derive(Clone, Copy)]
struct Urgent {
    /// Its sequence number, which names it.
    seq: u32,
    /// How many queued bytes come before it.
    at: usize,
    /// recv(MSG_OOB) has read it, so no other read returns it.
    taken: bool,
    /// An ordinary read has asked for what comes after it, and found nothing.
    passed: bool,
}

/// A connection has come into `ConnTable::signals`.
static SIGNALS_OWED: AtomicBool = AtomicBool::new(false);

/// The number of the next connection. A connection has its own from within the
/// hold of the table that enters it (`snapshot`).
static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);
static NEXT_READER: AtomicU64 = AtomicU64::new(1);

impl TcpConnection {
    /// Ordinary packets fit the default window without metadata growth.
    /// Larger windows and unusually short segments may grow on demand.
    fn try_prepare_stream(&mut self) -> Result<(), i32> {
        self.tx_buffer.try_reserve(64).map_err(|_| ENOMEM)?;
        self.rx_buffer.try_reserve(128).map_err(|_| ENOMEM)
    }

    /// The one path by which received bytes enter `rx_buffer`, and the one
    /// place the publication instant is stamped.
    ///
    /// #693 turned on whether readiness had been published inside a blocking
    /// `poll()`'s window or only after it expired, and the kernel held no
    /// record that could answer it: the buffer records what arrived, not when.
    /// This records when, so `sys_poll` can state the answer from kernel state
    /// at the moment it gives up instead of leaving it to be reconstructed from
    /// two userspace stamps and the ordering of console prints.
    ///
    /// An empty payload is not a publication and does not move the stamp: TCP
    /// segments carrying only flags reach several of the call sites, and a
    /// stamp moved by one of those would report a readiness no byte created.
    ///
    /// Returns how many bytes fit in the receive window; the caller reserves
    /// the stream capacity before publishing any part of the segment.
    fn publish_rx(&mut self, bytes: &Fragments, offset: usize, len: usize) -> usize {
        let take = len.min(self.rcv_space().max(self.advertised_space()));
        if take == 0 {
            return 0;
        }
        for (piece, range) in bytes.ranges(offset, take) {
            self.rx_buffer.push_reserved(piece.slice(range));
        }
        self.stamp_publication();
        take
    }

    fn stamp_publication(&mut self) {
        let (secs, nanos) = crate::time::get_monotonic_time_ns();
        self.rx_publish_ns = secs.saturating_mul(1_000_000_000).saturating_add(nanos);
    }

    /// The out-of-band data mark (POSIX XSH 2.10.12): how many bytes of the
    /// stream come before the urgent byte, from the segment that announced it
    /// until a read goes past it.
    fn mark(&self) -> Option<usize> {
        match self.rcv_up {
            Some(up) => Some(self.rx_buffer.len() + up.wrapping_sub(self.recv_next) as usize),
            None => self.urgent.map(|urgent| urgent.at),
        }
    }

    /// 1 while the stream holds an urgent byte that ordinary reads leave out:
    /// SO_OOBINLINE is off, or recv(MSG_OOB) has read it.
    fn apart(&self) -> usize {
        usize::from(self.urgent.is_some_and(|urgent| urgent.taken || !self.oobinline))
    }

    /// How many bytes at the front of the stream a read that starts now leaves
    /// out.
    fn skip(&self) -> usize {
        match self.urgent {
            Some(Urgent { at: 0, .. }) => self.apart(),
            _ => 0,
        }
    }

    /// How many bytes a read that leaves out the first `skip` may take: those
    /// before the mark, or what is queued when the read starts at the mark or
    /// the stream has none.
    fn readable(&self, skip: usize) -> usize {
        let len = self.rx_buffer.len();
        let end = self.mark().filter(|&at| at > 0).map_or(len, |at| at.min(len));
        end.saturating_sub(skip)
    }

    /// A read left out the first `skip` bytes and took the next `len`. One that
    /// started at the mark has gone past it, which gives up an urgent byte not
    /// yet read, as on Linux.
    fn consume_rx(&mut self, skip: usize, len: usize) {
        if len == 0 {
            return;
        }
        RX_RECV_READS.fetch_add(1, Ordering::Relaxed);
        self.rx_buffer.consume(skip + len);
        match &mut self.urgent {
            Some(Urgent { at: 0, .. }) => self.urgent = None,
            Some(urgent) => urgent.at -= skip + len,
            None => {}
        }
    }

    /// An ordinary read found nothing. At the mark it asked for what comes after
    /// the urgent byte, which stays there for recv(MSG_OOB) meanwhile.
    fn note_empty_read(&mut self) {
        if self.rx_reader == 0 && self.skip() != 0 {
            if let Some(urgent) = &mut self.urgent {
                urgent.passed = true;
            }
        }
    }

    /// A read that began at the mark while SO_OOBINLINE was on is copying the
    /// urgent byte, which is that read's whatever the option says now.
    fn promised(&self) -> bool {
        self.rx_reader != 0
            && self.rx_skip == 0
            && self.urgent.is_some_and(|urgent| urgent.at == 0)
    }

    /// The urgent byte, while recv(MSG_OOB) may have it.
    fn urgent_for_oob(&mut self) -> Option<&mut Urgent> {
        let promised = self.promised();
        self.urgent.as_mut().filter(|urgent| !urgent.taken && !promised)
    }

    /// The peer named an urgent byte it has not sent before, at `up`. The one
    /// before it is ordinary data from now on, in its place in the stream, so
    /// that no byte is lost: unless recv(MSG_OOB) has read it, or an ordinary
    /// read has asked for what comes after it. A read that is copying what comes
    /// after it goes past it, as it would have if it had ended just before.
    fn announce_urgent(&mut self, up: u32) {
        if let Some(Urgent { at, taken, passed, .. }) = self.urgent {
            if taken || (passed && !self.oobinline && !self.promised()) {
                self.rx_buffer.remove_single(at);
                if at == 0 {
                    self.rx_skip = 0;
                }
            }
        }
        self.urgent = None;
        self.rcv_up = Some(up);
        self.signal_owed |= self.signals_urgent;
    }

    /// True when no byte waits for an ordinary read. This is the predicate
    /// `poll()` reports `POLLIN` from.
    pub fn rx_is_empty(&self) -> bool {
        self.rx_len() == 0
    }

    /// Bytes that wait for an ordinary read.
    pub fn rx_len(&self) -> usize {
        self.rx_buffer.len() - self.apart()
    }

    /// The stream's entries. The urgent byte's own is left out, so that one
    /// nobody reads cannot stop the data after it.
    fn rx_entries(&self) -> usize {
        self.rx_buffer.fragment_count() - usize::from(self.urgent.is_some())
    }

    /// Monotonic nanoseconds of the most recent `publish_rx`, or `0` before
    /// the first publication on this connection.
    pub fn rx_publish_ns(&self) -> u64 {
        self.rx_publish_ns
    }

    /// True once the peer's FIN has arrived.
    pub fn peer_fin(&self) -> bool {
        self.peer_fin
    }

    /// Bytes the send buffer can take now.
    pub fn tx_space(&self) -> usize {
        (self.snd_cap << self.tx_growth.doublings)
            .saturating_sub(self.tx_buffer.len())
            .min(self.tx_fragment_space() * FRAME_SIZE)
    }

    fn tx_fragment_space(&self) -> usize {
        (TX_FRAGMENTS_PER_CONNECTION << self.tx_growth.doublings)
            .min(send_frames().capacity() / 2)
            .saturating_sub(self.tx_buffer.fragment_count())
    }

    /// Whether a third of the send buffer is free, which is when poll tells of room, as
    /// Linux's does. With less, a program that hears of it and sends with a call that
    /// blocks could stand there until the peer reads, deaf to what the peer says.
    fn tx_has_room(&self) -> bool {
        let (held, pieces) = (self.tx_buffer.len(), self.tx_buffer.fragment_count());
        let free = (self.snd_cap << self.tx_growth.doublings).saturating_sub(held);
        self.tx_space() != 0 && 2 * free >= held && 2 * self.tx_fragment_space() >= pieces
    }

    /// Double the send buffer where it is what holds the sender back: poll tells of
    /// no room, all but a short tail is on its way, and both windows would take
    /// more. One buffer goes per round trip, so over a long one a small buffer
    /// sets the rate, whatever the line takes. A connection keeps what it gained
    /// until the peer has acknowledged everything (`process_ack`).
    fn grow_tx(&mut self) {
        let windows = self.send_window.min(self.cc.cwnd()) as usize;
        if self.tx_growth.doublings < TX_DOUBLINGS
            && self.snd_cap == DEFAULT_SNDBUF
            && self.srtt_ms >= TX_GROWS_FROM_MS
            && !self.tx_has_room()
            && self.tx_buffer.len() - self.tx_sent < usize::from(self.mss)
            && self.tx_sent < windows
        {
            self.tx_growth.double(self.snd_cap);
        }
    }

    fn has_tx_backing(&self, shared_free: bool) -> bool {
        shared_free || (self.tx_buffer.is_empty() && send_frames().has_progress(self.incarnation, 1))
    }

    fn wait_for_tx_pool(&mut self) {
        if self.tx_pool_retry_ms.is_none() && send_frames().capacity() != 0 {
            // The last reference may be released by the DMA completion path.
            // The TCP timer retries outside the frame release path.
            self.tx_pool_retry_ms = Some(now_ms() + TX_POOL_RETRY_MS);
        }
    }

    /// Whether `tcp_send_permit` would answer now rather than have the sender
    /// wait, and has room to spare (`tx_has_room`). When it would not, the wake
    /// that ends the wait is asked for here too, since a poller never calls it.
    fn send_ready(&mut self) -> bool {
        if !self.may_send_data() {
            return false;
        }
        if send_frames().capacity() == 0 {
            // It fails with ENOBUFS.
            return true;
        }
        if !self.tx_has_room() {
            // The ACK that makes room tells the owner.
            return false;
        }
        if let Some(waiting) = &mut self.tx_preparing {
            *waiting = true;
            return false;
        }
        let ready = self.has_tx_backing(send_frames().has_free());
        if !ready {
            self.wait_for_tx_pool();
        }
        ready
    }

    /// Bytes queued in the send buffer, sent or not.
    pub fn tx_len(&self) -> usize {
        self.tx_buffer.len()
    }

    /// Set the receive and send buffer sizes, as SO_RCVBUF and SO_SNDBUF do.
    pub fn set_buffer_sizes(&mut self, rcvbuf: usize, sndbuf: usize) {
        let rcv_cap = rcvbuf.max(1);
        if rcv_cap != self.rcv_cap {
            self.rcv_cap = rcv_cap;
            self.rx_doublings = 0;
        }
        let snd_cap = sndbuf.max(1);
        if snd_cap != self.snd_cap {
            self.snd_cap = snd_cap;
            self.tx_growth = TxGrowth::default();
        }
    }

    /// Take what the socket's options say of the packets of this connection,
    /// whose handshake begins.
    fn start_as(&mut self, fields: &IpFields) {
        self.marks = fields.to(self.id.local_ip, self.id.remote_ip);
        self.mss = self.mss.min(fields.path_mss(self.id.local_ip, self.id.remote_ip));
        if let Some(most) = fields.segment {
            self.mss = self.mss.min(most);
            self.recv_mss = self.recv_mss.min(most);
        }
    }

    /// Hand IP a segment without data. False when it was not sent.
    fn emit(&mut self, seg: &Segment, options: &[u8]) -> bool {
        let sent = transmit(seg, options, self.key.as_ref());
        self.tally.segments_out = self.tally.segments_out.wrapping_add(u32::from(sent));
        sent
    }

    /// As `is_far`, of a connection that knows its peer's numbers.
    fn is_far(&self, header: &TcpHeader) -> bool {
        // The peer's FIN can be just beyond the window.
        let window = (self.recv_right.wrapping_sub(self.recv_next) as i32).max(0) as u32;
        self.state != TcpState::SynSent && is_far(header, self.recv_next, window, self.recv_shift(false), self.recv_mss)
    }

    /// The bytes of options in each segment with data: a signature, and no other.
    fn options_beside_data(&self) -> u16 {
        signature::room(self.key.as_ref()) as u16
    }

    /// How much data of a segment that `mss` bytes would fit in is left beside its options.
    fn beside_options(&self, mss: u16) -> u16 {
        mss.saturating_sub(self.options_beside_data()).max(1)
    }

    /// Send no more than `mss` bytes in a segment from now on.
    fn cut_to(&mut self, mss: u16) {
        let sent = self.send_max.wrapping_sub(self.send_unack) as usize;
        if self.tx_buffer.len().min(sent) == 0 {
            self.mss = mss;
        } else {
            self.resegment(mss);
        }
    }

    /// Count a segment with `len` bytes of data that was sent again.
    fn count_resend(&mut self, cause: Option<Resend>, len: usize) {
        TX_RETRANSMITTED_SEGMENTS.fetch_add(1, Ordering::Relaxed);
        self.tally.segments_resent = self.tally.segments_resent.wrapping_add(1);
        self.tally.bytes_resent += len as u64;
        if cause == Some(Resend::Timeout) {
            TX_TIMEOUT_RETRANSMITS.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A connection in `state` whose first sequence number is `initial_seq`:
    /// SYN_SENT for connect, SYN_RECEIVED for a listener's child. The SYN or
    /// SYN+ACK at `initial_seq` is outstanding.
    pub fn new(
        id: ConnectionId,
        state: TcpState,
        initial_seq: u32,
        owner_pid: crate::process::process::ProcessId,
        wish: Wish,
    ) -> Self {
        let recv_mss = wire::local_mss(id.local_ip, id.remote_ip, wish);
        TcpConnection {
            id,
            state,
            send_next: initial_seq.wrapping_add(1), // SYN consumes a sequence number
            send_initial: initial_seq,
            send_unack: initial_seq,
            recv_next: 0,
            recv_initial: 0,
            recv_right: DEFAULT_RCVBUF.min(u16::MAX as usize) as u32,
            recv_offered_right: DEFAULT_RCVBUF.min(u16::MAX as usize) as u32,
            recv_shift: None,
            peer_shift: None,
            send_window: 0,
            sack_permitted: false,
            pending_rx: receive::Pending::default(),
            ack_deadline_ms: None,
            ack_after_rx: false,
            incarnation: NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed),
            rx_buffer: Stream::default(),
            rx_fragment_limit: RX_FRAGMENTS_PER_CONNECTION,
            rx_reader: 0,
            rx_skip: 0,
            rx_publish_ns: 0,
            tx_buffer: Stream::default(),
            tx_preparing: None,
            tx_pool_retry_ms: None,
            tx_sent: 0,
            mss: recv_mss,
            recv_mss,
            owner_pid,
            send_shutdown: false,
            recv_shutdown: false,
            waiting_threads: Mutex::new(Vec::new()),
            error: None,
            owner: None,
            notify_pending: 0,
            parent: None,
            parent_owner: None,
            children: None,
            turn: None,
            ahead: false,
            places: [Place::OFF; PLACES],
            deadline_at: 0,
            rekey: None,
            output_due: false,
            held: Claim::default(),
            counted: false,
            defer_seconds: 0,
            defer_until_ms: None,
            rcv_cap: DEFAULT_RCVBUF,
            rx_doublings: 0,
            rx_mark: (0, 0),
            handshake_ms: 0,
            snd_cap: DEFAULT_SNDBUF,
            tx_growth: TxGrowth::default(),
            claim: Claim::default(),
            marks: super::ipv4::DEFAULT_TTL.into(),
            key: None,
            v6_socket: false,
            keepalive: None,
            nodelay: false,
            cork: false,
            cork_deadline_ms: None,
            push_end: None,
            last_recv_ms: now_ms(),
            keepalive_probes: 0,
            last_probe_ms: None,
            probes_refused_since_ms: None,
            fin_queued: false,
            fin_seq: None,
            fin_acked: false,
            send_max: initial_seq.wrapping_add(1),
            max_send_window: 0,
            tx_blocked: false,
            cc: congestion::Controller::new(),
            recovery: recovery::Recovery::new(),
            sacked: sack::Scoreboard::new(),
            probe_deadline_ms: None,
            timed_since_probe: true,
            ack_delay_ms: PROBE_LONE_MS,
            late_deadline_ms: None,
            repair: None,
            resend: None,
            last_send_ms: now_ms(),
            rto_ms: RTO_INITIAL_MS,
            srtt_ms: 0,
            rttvar_ms: 0,
            rtt_probe: None,
            again: None,
            rtx_deadline_ms: 0,
            retries: 0,
            begun_again: false,
            probes: 0,
            unwanted_ack_ms: None,
            snd_up: None,
            rcv_up: None,
            urgent: None,
            oobinline: false,
            signals_urgent: false,
            signal_owed: false,
            peer_fin: false,
            orphaned: false,
            timer_since_ms: 0,
            tally: info::Tally::new(now_us()),
        }
    }

    /// Free space in the receive buffer.
    fn rcv_space(&self) -> usize {
        self.rcv_limit().saturating_sub(self.rx_len())
    }

    fn rcv_limit(&self) -> usize {
        self.rcv_cap << self.rx_doublings
    }

    /// The buffer of a socket that never set SO_RCVBUF may grow.
    fn may_grow(&self) -> bool {
        self.rcv_cap == DEFAULT_RCVBUF
    }

    /// The window shift to offer. It holds for the connection's life, so it
    /// has to fit the largest window.
    fn shift_to_offer(&self) -> u8 {
        let doublings = if self.may_grow() { RX_DOUBLINGS } else { 0 };
        window_shift(self.rcv_cap.min(self.rx_fragment_space()) << doublings)
    }

    /// Double the receive buffer where the window is what holds the peer back.
    /// A peer can send one window per round trip, so over a long one a small
    /// window sets the rate, whatever the line takes. Such a peer reaches the
    /// right edge that was on offer one round trip after it was offered; any
    /// other takes longer. Two are allowed, since the handshake's may have
    /// been a quick one. A reader that leaves half the buffer full would only
    /// get more of the same.
    fn grow_window(&mut self) {
        let (edge, since) = self.rx_mark;
        if seq_lt(self.recv_next, edge) {
            return;
        }
        let now = now_ms();
        if self.rx_doublings < RX_DOUBLINGS
            && self.may_grow()
            && self.handshake_ms >= RX_GROWS_FROM_MS
            && now.saturating_sub(since) <= 2 * self.handshake_ms
            && self.rx_len() < self.rcv_limit() / 2
        {
            self.rx_doublings += 1;
        }
        self.rx_mark = (self.recv_right, now);
    }

    fn advertised_space(&self) -> usize {
        self.space_to(self.recv_right)
    }

    fn offered_space(&self) -> usize {
        self.space_to(self.recv_offered_right)
    }

    fn space_to(&self, right: u32) -> usize {
        if seq_lt(self.recv_next, right) {
            right.wrapping_sub(self.recv_next) as usize
        } else {
            0
        }
    }

    fn rx_fragment_room(&self) -> usize {
        self.rx_fragment_limit
            .saturating_sub(self.rx_entries() + self.pending_rx.len())
    }

    fn rx_fragment_space(&self) -> usize {
        // Advertise room for full-sized segments (one frame per 4 KiB of a
        // loopback segment). Short segments can use the slots sooner.
        self.rx_fragment_room() * usize::from(self.recv_mss).min(FRAME_SIZE)
    }

    fn receive_full(&self) -> bool {
        self.rx_fragment_room() == 0 || self.rcv_space() == 0
    }

    /// No byte can arrive until the reader consumes: the queues are full, or
    /// the peer has reached the right edge (admission stops there) and the
    /// next window update would still offer 0, as receiver SWS avoidance
    /// keeps it after a short read of a byte-full buffer.
    fn receive_held(&self) -> bool {
        self.receive_full() || (self.advertised_space() == 0 && self.rcv_window(false) == 0)
    }

    fn recv_shift(&self, syn: bool) -> u8 {
        if syn || self.peer_shift.is_none() {
            0
        } else {
            self.recv_shift.unwrap_or(0)
        }
    }

    /// RFC 1122 4.2.3.3 receiver-side silly-window avoidance. Keep the previous
    /// right edge until the reader earns at least an MSS (or half a small
    /// buffer) of bytes. A tight fragment limit can reduce that offer. One
    /// exemption: a closed window whose bytes already meet the threshold, held
    /// closed only by the fragment cap, reopens by the whole slots free, at
    /// least one slot. The first SYN is unscaled.
    fn rcv_window(&self, syn: bool) -> u16 {
        let fragment_space = self.rx_fragment_space();
        let available = self.rcv_space().min(fragment_space);
        let offered = self.offered_space();
        let threshold = (self.mss as usize).min(self.rcv_limit() / 2).max(1);
        let fragment_closed = offered == 0 && self.rcv_space() >= threshold && fragment_space != 0;
        let space = if syn || fragment_closed || available >= offered + threshold {
            available
        } else {
            offered.min(fragment_space)
        };
        (space >> self.recv_shift(syn)).min(u16::MAX as usize) as u16
    }

    /// Record the current offer for window updates, while allowing data
    /// already in flight against an earlier offer through admission.
    fn record_window(&mut self, seg: &Segment) {
        let right = seg.ack.wrapping_add((seg.window as u32) << self.recv_shift(seg.flags.syn));
        self.recv_offered_right = right;
        if seq_lt(self.recv_right, right) {
            self.recv_right = right;
        }
        if seg.flags.ack {
            self.ack_deadline_ms = None;
            self.ack_after_rx = false;
        }
    }

    fn segment(&self, seq: u32, flags: TcpFlags) -> Segment {
        Segment {
            src_ip: self.id.local_ip,
            dst_ip: self.id.remote_ip,
            src_port: self.id.local_port,
            dst_port: self.id.remote_port,
            seq,
            ack: self.recv_next,
            flags,
            window: self.rcv_window(flags.syn),
            urgent: 0,
            marks: self.marks,
        }
    }

    /// The number of an acknowledgement without data. After a timeout,
    /// `send_next` is behind what the peer has, which it would not accept. At a
    /// shut window, `send_max` counts the byte of a probe that the peer dropped.
    fn ack_seq(&self) -> u32 {
        if self.send_window == 0 { self.send_next } else { self.send_max }
    }

    fn try_send_ack(&mut self) -> bool {
        let seg = self.segment(self.ack_seq(), TcpFlags::ack());
        let mut stack = [0; 36];
        let room = if self.key.is_some() { 20 } else { stack.len() };
        // With the smallest MTUs the option would not fit beside the headers.
        let options = if self.sack_permitted && usize::from(self.mss) >= stack.len() {
            self.pending_rx.sack_option(&mut stack[..room])
        } else {
            &[]
        };
        if !self.emit(&seg, options) {
            RX_ACK_OUTPUT_FAILED.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        TX_PURE_ACKS.fetch_add(1, Ordering::Relaxed);
        self.record_window(&seg);
        true
    }

    fn schedule_ack(&mut self) {
        self.ack_deadline_ms = Some(now_ms().saturating_add(ACK_DELAY_MS));
    }

    /// Acknowledge immediately; if output is transiently full, try once more
    /// from the timer with the latest cumulative ACK and window.
    fn send_ack(&mut self) {
        if !self.try_send_ack() {
            self.schedule_ack();
        }
    }

    /// Acknowledge a segment that is not acceptable. One without data can be
    /// such an answer itself, so it gets one only now and then.
    fn answer_unwanted(&mut self, has_data: bool) {
        let now = now_ms();
        if !has_data {
            if self.unwanted_ack_ms.is_some_and(|last| now - last < UNWANTED_ACK_MS) {
                return;
            }
            self.unwanted_ack_ms = Some(now);
        }
        self.send_ack();
    }

    /// Send the SYN+ACK again. False when IP output refused it.
    fn send_syn_ack(&mut self) -> bool {
        let seg = self.segment(self.send_initial, TcpFlags::syn_ack());
        let mut stack = [0; SYN_OPTION_CAPACITY];
        let options = syn_options(
            self.recv_mss,
            self.recv_shift,
            self.sack_permitted,
            &mut stack,
        );
        let sent = self.emit(&seg, options);
        if sent {
            self.record_window(&seg);
        }
        sent
    }

    /// Reset the connection from this end (RFC 9293 3.5.2): RST at `send_next`.
    fn send_reset(&mut self) {
        let seg = self.segment(self.send_next, TcpFlags::rst_ack());
        self.emit(&seg, &[]);
    }

    /// Answer an unacceptable acknowledgement with <SEQ=SEG.ACK><CTL=RST>
    /// (RFC 9293 3.10.7.3 and 3.10.7.4).
    fn send_reset_at(&mut self, seq: u32) {
        let seg = Segment { ack: 0, window: 0, ..self.segment(seq, TcpFlags::rst()) };
        self.emit(&seg, &[]);
    }

    /// True in the states in which this end may still send data.
    fn may_send_data(&self) -> bool {
        matches!(self.state, TcpState::Established | TcpState::CloseWait) && !self.fin_queued
    }

    /// True in the states in which the peer may still send data.
    fn may_receive_data(&self) -> bool {
        matches!(
            self.state,
            TcpState::Established | TcpState::FinWait1 | TcpState::FinWait2
        )
    }

    /// True for a listener's child that accept may take: its handshake has
    /// finished and it has not closed.
    fn acceptable(&self) -> bool {
        !matches!(self.state, TcpState::SynReceived | TcpState::Closed) && self.defer_until_ms.is_none()
    }

    /// Whether a segment with `header`, and with `data` or not, would have accept
    /// find this child of a listener.
    fn would_be_acceptable(&self, header: &TcpHeader, data: bool) -> bool {
        let flags = &header.flags;
        let speaks = data || flags.fin;
        let ends = match self.state {
            TcpState::SynReceived => header.ack_num == self.send_next && (speaks || self.defer_seconds == 0),
            _ => self.defer_until_ms.is_some() && speaks,
        };
        ends && flags.ack && !flags.syn && !flags.rst
    }

    /// A deferred child has data, or its time is up: accept may take it.
    fn end_deferral(&mut self) {
        self.defer_until_ms = None;
    }

    /// The queue of its listener that it belongs in.
    fn turn(&self) -> Option<Turn> {
        if self.parent.is_none() {
            return None;
        }
        Some(if self.acceptable() { Turn::Accept } else { Turn::HalfOpen })
    }

    /// Whether more connections wait for accept at this child's listener than its
    /// backlog: no other may join them.
    fn accept_is_behind(&self) -> bool {
        self.children.as_ref().is_some_and(|children| children.accept_is_behind())
    }

    /// True when a segment occupying `len` sequence numbers from `seq` falls in
    /// the receive window (RFC 9293 3.10.7.4), including any earlier offer
    /// that could still have data in flight. At a shut window, a segment without
    /// data may come from behind a probe of up to one segment, whose bytes this
    /// end dropped: its acknowledgement and its window count (RFC 9293 3.4).
    fn segment_acceptable(&self, seq: u32, len: u32) -> bool {
        sequence_acceptable(seq, len, self.recv_next, self.advertised_space() as u32, self.recv_mss)
    }

    /// True once the FIN is on the wire past `send_next`'s current value: sent and
    /// not yet due for retransmission.
    fn fin_in_flight(&self) -> bool {
        self.fin_seq.is_some_and(|fin| seq_lt(fin, self.send_next))
    }

    /// True when queued data or a queued FIN has not been sent, a repair is
    /// owed, or SACK blocks show something lost that has not gone again.
    fn has_output(&self) -> bool {
        let sending = matches!(
            self.state,
            TcpState::Established
                | TcpState::CloseWait
                | TcpState::FinWait1
                | TcpState::Closing
                | TcpState::LastAck
        );
        sending
            && (self.tx_buffer.len() > self.tx_sent
                || (self.fin_queued && !self.fin_in_flight() && !self.fin_acked)
                || self.owes_repair())
    }

    /// Something lost has not gone again.
    fn owes_repair(&self) -> bool {
        self.repair.is_some()
            || self.recovery.by_sack()
                && self.sacked.next_lost(self.send_unack, u32::from(self.mss)).is_some()
    }

    /// Data bytes sent and not yet acknowledged: FlightSize (RFC 5681 2),
    /// counted to the highest byte sent whatever `send_next` says, without the
    /// SYN or FIN.
    fn data_in_flight(&self) -> usize {
        (self.send_max.wrapping_sub(self.send_unack) as usize).min(self.tx_buffer.len())
    }

    /// Queue as much of `data` as the send buffer takes: the count, 0 when the
    /// buffer is full, ENOBUFS when there is room but no memory for it.
    fn queue_tx(&mut self, fragments: &Fragments) -> Result<usize, i32> {
        let fragment_bytes = fragments
            .iter()
            .take(self.tx_fragment_space())
            .map(|piece| piece.len())
            .sum();
        let take = self.tx_space().min(fragment_bytes);
        if take == 0 {
            return Ok(0);
        }
        let pieces = fragments.try_slice(0, take).map_err(|_| ENOBUFS)?;
        self.tx_buffer
            .try_reserve(pieces.count())
            .map_err(|_| ENOBUFS)?;
        for piece in pieces.iter() {
            self.tx_buffer.push_reserved(piece.clone());
        }
        Ok(take)
    }

    /// Send `len` queued bytes starting `offset` bytes after `send_unack`, which
    /// is sequence number `send_unack + offset`, marked urgent while they
    /// precede the urgent pointer. False when IP output refused them.
    fn send_data(&mut self, offset: usize, len: usize) -> bool {
        let seq = self.send_unack.wrapping_add(offset as u32);
        let mut seg = self.segment(seq, TcpFlags::ack_psh());
        if let Some(up) = self.snd_up {
            if seq_lt(seg.seq, up) {
                seg.flags.urg = true;
                seg.urgent = up.wrapping_sub(seg.seq).min(u16::MAX as u32) as u16;
            }
        }
        let sent = self.transmit_data(&seg, offset, len, None).is_ok();
        if sent {
            self.record_window(&seg);
        }
        sent
    }

    fn send_batch(&mut self, offset: usize, len: usize, mss: u16) -> Option<bool> {
        let seq = self.send_unack.wrapping_add(offset as u32);
        let seg = self.segment(seq, TcpFlags::ack_psh());
        match self.transmit_data(&seg, offset, len, Some(mss)) {
            Ok(()) => {
                self.record_window(&seg);
                Some(true)
            }
            Err(super::BatchError::Unavailable) => None,
            Err(super::BatchError::Refused) => Some(false),
        }
    }

    fn transmit_data(
        &mut self,
        seg: &Segment,
        offset: usize,
        len: usize,
        mss: Option<u16>,
    ) -> Result<(), super::BatchError> {
        let sent = self.output_data(seg, offset, len, mss);
        if sent.is_ok() {
            let segments = mss.map_or(1, |mss| len.div_ceil(usize::from(mss)));
            counters::add(Mib::TcpSegmentsSent, segments as u64);
            self.tally.data_left(segments as u32, len);
        }
        sent
    }

    /// Whether the device has no room for `seg`, whose data or FIN then stays queued: nothing is
    /// built for a card that would refuse it. The second look is for room that came
    /// before `drain_deferred_tx` could know that someone waits for it.
    fn must_wait(&self, seg: &Segment) -> bool {
        let [[a, b], [c, d]] = [seg.src_port, seg.dst_port].map(u16::to_be_bytes);
        let full = || wire::is_full(seg.src_ip, seg.dst_ip, [a, b, c, d], seg.marks.wish);
        full() && {
            TX_RETRY.store(true, Ordering::SeqCst);
            full()
        }
    }

    fn output_data(
        &self,
        seg: &Segment,
        offset: usize,
        len: usize,
        mss: Option<u16>,
    ) -> Result<(), super::BatchError> {
        use super::BatchError;
        if self.key.is_some() && mss.is_some() {
            // Each segment has a signature of its own.
            return Err(BatchError::Unavailable);
        }
        if self.must_wait(seg) {
            return Err(BatchError::Refused);
        }
        if let Some(key) = &self.key {
            let sent = signature::queue(key, seg, &[], len, |data| self.tx_buffer.copy_to(offset, data));
            return sent.then_some(()).ok_or(BatchError::Refused);
        }
        if let Some(fragments) = self.tx_buffer.gather(offset, len) {
            let mut head = Head::new();
            let header = head.prepend(TCP_HEADER_MIN_SIZE);
            write_segment_header(seg, &[], header);
            let seed = pseudo_header_sum(seg.src_ip, seg.dst_ip, TCP_HEADER_MIN_SIZE + len);
            let csum = if mss.is_some() {
                seed
            } else {
                checksum_fragments(
                    seed,
                    core::iter::once(&*header).chain(fragments.iter().map(|piece| piece.bytes())),
                )
            };
            header[16..18].copy_from_slice(&csum.to_be_bytes());
            match wire::send_fragments(seg.src_ip, seg.dst_ip, seg.marks, head, &fragments, mss) {
                Ok(()) => return Ok(()),
                Err(e) if e != BatchError::Unavailable || mss.is_some() => return Err(e),
                Err(_) => {}
            }
        } else if mss.is_some() {
            return Err(BatchError::Unavailable);
        }

        // Devices without gather, unresolved routes, and the current loopback
        // queue still take a contiguous TCP packet.
        let mut packet = super::packet::try_packet_buffer(TCP_HEADER_MIN_SIZE + len)
            .map_err(|_| BatchError::Refused)?;
        write_segment_header(seg, &[], &mut packet[..TCP_HEADER_MIN_SIZE]);
        self.tx_buffer
            .copy_to(offset, &mut packet[TCP_HEADER_MIN_SIZE..]);
        let checksum = tcp_checksum(seg.src_ip, seg.dst_ip, &packet);
        packet[16..18].copy_from_slice(&checksum.to_be_bytes());
        wire::send(seg.src_ip, seg.dst_ip, seg.marks, &packet)
            .then_some(())
            .ok_or(BatchError::Refused)
    }

    /// Note that sequence space up to `send_next` has been sent: time it if it is
    /// new and nothing else is being timed, and run the retransmission timer.
    fn sent_through_next(&mut self) {
        self.last_send_ms = now_ms();
        self.cork_deadline_ms = None;
        self.push_end = self.push_end.filter(|&end| seq_lt(self.send_next, end));
        if seq_lt(self.send_max, self.send_next) {
            self.send_max = self.send_next;
            if self.rtt_probe.is_none() && self.retries == 0 {
                self.rtt_probe = Some((self.send_next, now_us()));
            }
            self.arm_probe();
        }
        self.arm_retransmit();
    }

    /// Send what the peer's window allows of the unsent data, then the FIN once
    /// every byte before it is out. False when IP output refused a segment: the
    /// bytes stay queued, and `drain_deferred_tx` or, failing that, the
    /// retransmission timer sends them later. For a repair that is the timer for
    /// late segments, since no acknowledgement may be left to come.
    fn output(&mut self) -> bool {
        let sent = self.output_now();
        self.tx_blocked = !sent;
        if !sent {
            self.arm_retransmit();
            if self.owes_repair() && self.late_deadline_ms.is_none() {
                self.late_deadline_ms = Some(self.quarter_round_trip());
            }
        }
        sent
    }

    /// Send what is owed, in order: a repair of the first unacknowledged
    /// segment, then new data within both the peer's window and the congestion
    /// window, then the FIN once the bytes before it are out.
    fn output_now(&mut self) -> bool {
        if !self.has_output() {
            return true;
        }
        if let Some(repair) = self.repair {
            if !self.send_repair(repair) {
                return false;
            }
            self.repair = None;
        }
        let smss = u32::from(self.mss);
        let mss = usize::from(self.mss);
        if self.recovery.by_sack() && !self.send_lost() {
            return false;
        }
        if self.tx_sent < self.tx_buffer.len()
            && self.send_unack == self.send_max
            && now_ms().saturating_sub(self.last_send_ms) > self.rto_ms
        {
            // No data or FIN has left for longer than a timeout: the ACK clock is gone,
            // so start again from at most the initial window (RFC 5681 4.1).
            self.cc.on_idle_restart(smss);
            // The window before an earlier timeout does not come back after that.
            self.again.take_if(|again| again.before.is_some());
        }
        while self.tx_sent < self.tx_buffer.len() {
            let room = (self.send_window as usize).saturating_sub(self.tx_sent);
            if room == 0 {
                // The peer's window is full. Its next ACK opens it and sets
                // `output_due`; the retransmission timer probes it meanwhile.
                self.arm_retransmit();
                return true;
            }
            let seq = self.send_next;
            let new_data = !seq_lt(seq, self.send_max);
            let mut want = (self.tx_buffer.len() - self.tx_sent).min(mss);
            if !new_data {
                // A rewound cursor may reach the end of the old flight
                // mid-segment. Admit any subsequent new data separately.
                want = want.min(self.send_max.wrapping_sub(seq) as usize);
            }
            let len = want.min(room);
            // RFC 9293 3.7.4: hold short new data while any is in flight, and
            // while corked for up to CORK_MS. Urgent notification, the data
            // ahead of a FIN, and what `push_held` asked for bypass both.
            if new_data
                && len < mss
                && (self.cork || self.send_unack != self.send_max && !self.nodelay)
                && !self.fin_queued
                && !self.snd_up.is_some_and(|up| seq_lt(seq, up))
                && !self.push_end.is_some_and(|end| seq_lt(seq, end))
            {
                if self.cork && self.cork_deadline_ms.is_none() {
                    self.cork_deadline_ms = Some(now_ms() + CORK_MS);
                }
                return true;
            }
            // `tx_sent` is what has left from `send_unack` to `send_next`: the
            // flight the congestion window admits against, but where the peer
            // says what arrived. A segment goes only whole; one may whenever
            // the flight is empty, so a window below the SMSS cannot stall the
            // connection.
            let flight = if self.recovery.by_sack() { self.in_flight() } else { self.tx_sent };
            let allowance = (self.cc.cwnd() as usize).saturating_sub(flight);
            let limited = allowance < want && self.tx_sent != 0;
            if limited && (!new_data || !self.recovery.limited_transmit_allows(want as u32, smss)) {
                // The congestion window is full, and Limited Transmit does not
                // apply: it sends only new data, one segment for each of the
                // first two duplicates. The next ACK opens the window.
                return true;
            }
            // New data with at least two whole segments allowed by both windows
            // goes to a device that segments as one batch, debiting the flight
            // for the batch and counting the segments it stands for. A short
            // tail, a resend, urgent data and Limited Transmit go segment by
            // segment, as the data does when the route cannot take a batch.
            if !limited && new_data && len == mss && self.snd_up.is_none() {
                if let Some(limit) = wire::batch_limit(self.id.local_ip, self.id.remote_ip, self.marks.wish) {
                    let queued = self.tx_buffer.len() - self.tx_sent;
                    let segments = room.min(allowance).min(queued).min(limit) / len;
                    if segments >= 2 {
                        let batch = segments * len;
                        match self.send_batch(self.tx_sent, batch, self.mss) {
                            Some(true) => {
                                TX_OFFLOAD_BATCHES.fetch_add(1, Ordering::Relaxed);
                                TX_OFFLOAD_SEGMENTS.fetch_add(segments as u64, Ordering::Relaxed);
                                self.recovery.sent(batch as u32);
                                self.tx_sent += batch;
                                self.send_next = self.send_next.wrapping_add(batch as u32);
                                self.sent_through_next();
                                continue;
                            }
                            Some(false) => return false,
                            None => {}
                        }
                    }
                }
            }
            if !self.send_data(self.tx_sent, len) {
                return false;
            }
            if limited {
                self.recovery.limited_transmit_sent(len as u32);
            }
            self.recovery.sent(len as u32);
            if !new_data {
                self.count_resend(self.resend, len);
            }
            self.tx_sent += len;
            self.send_next = self.send_next.wrapping_add(len as u32);
            self.sent_through_next();
        }
        if self.fin_queued && !self.fin_in_flight() && !self.fin_acked {
            let seg = self.segment(self.send_next, TcpFlags::fin_ack());
            if self.must_wait(&seg) || !self.emit(&seg, &[]) {
                return false;
            }
            self.record_window(&seg);
            if seq_lt(self.send_next, self.send_max) {
                self.count_resend(self.resend, 0);
            }
            self.fin_seq = Some(self.send_next);
            self.send_next = self.send_next.wrapping_add(1);
            self.sent_through_next();
        }
        true
    }

    /// Something beyond `send_unack` arrived: three times is a loss, or once
    /// where SACK blocks show one.
    fn note_duplicate(&mut self) {
        let (ack, smss) = (self.send_unack, u32::from(self.mss));
        let flight = self.data_in_flight() as u32;
        let highest_sent = self.send_max.wrapping_sub(1);
        let lost = self.sacked.oldest_lost(ack, smss);
        if self.recovery.duplicate(&mut self.cc, ack, highest_sent, flight, smss, lost) {
            self.sacked.restart();
            // The window answers this loss, whatever the timer did before.
            self.again = None;
            TX_FAST_RECOVERIES.fetch_add(1, Ordering::Relaxed);
            self.repair = Some(Repair::Fast);
        }
    }

    /// Where the peer has something sent after the oldest hole, or after that
    /// was sent again, but too little to call it lost, only time tells it from
    /// late: a quarter of a round trip (RFC 8985 section 6.2, step 4) without
    /// progress.
    fn arm_late(&mut self) {
        let wanted = if self.recovery.active() {
            self.recovery.by_sack()
                && self.repair.is_none()
                && self.sacked.oldest_late(self.send_unack, u32::from(self.mss))
        } else {
            !self.sacked.is_empty()
        };
        if !wanted {
            self.late_deadline_ms = None;
        } else if self.late_deadline_ms.is_none() {
            self.late_deadline_ms = Some(self.quarter_round_trip());
        }
    }

    /// A deadline for a timer that starts now.
    fn quarter_round_trip(&self) -> u64 {
        now_ms() + (self.srtt_ms / 4).max(1)
    }

    /// That time is over.
    fn count_late_as_lost(&mut self) {
        self.late_deadline_ms = None;
        if self.tx_blocked && self.owes_repair() {
            // It ran for a repair that IP output refused.
            self.push_output();
            if !self.tx_blocked {
                self.arm_late();
            }
            return;
        }
        if self.recovery.by_sack() && self.sacked.oldest_resent(self.send_unack) {
            self.repair = Some(Repair::Again);
        } else if self.sacked.is_empty() {
            // The end of the flight is missing, however much that is. What the
            // peer says of its last segment tells (RFC 6675's rescue).
            if !self.send_probe() {
                self.late_deadline_ms = Some(self.quarter_round_trip());
            }
        } else {
            self.sacked.all_lost();
            self.note_duplicate();
        }
        self.push_output();
    }

    /// Ask for a tail loss probe in two round trips (RFC 8985 section 7.2). When
    /// the last segments of a flight are lost, nothing arrives behind them to
    /// say so, and without it they wait for the retransmission timer. Where that would be
    /// over first, the probe goes at that time and in its place. The next one waits until
    /// the last is settled and a round trip was timed (section 7.3), so that needless ones
    /// do not keep the timeout from growing.
    fn arm_probe(&mut self) {
        let probing = self.again.as_ref().is_some_and(|again| again.before.is_none());
        let wanted = self.sack_permitted
            && self.timed_since_probe
            && !probing
            && self.srtt_ms >= PROBE_FROM_MS
            && self.send_unack != self.send_max
            && self.send_window != 0
            && self.sacked.is_empty()
            && !self.sacked.probing()
            && !self.recovery.active()
            && self.retries == 0
            // Nor while what a timeout lost still goes again.
            && self.recovery.recover().is_none_or(|last| seq_lt(last, self.send_unack));
        self.probe_deadline_ms = wanted.then(|| {
            let lone = self.data_in_flight() <= usize::from(self.mss);
            let timeout = if self.rtx_deadline_ms == 0 { now_ms() + self.rto_ms } else { self.rtx_deadline_ms };
            (now_ms() + 2 * self.srtt_ms + if lone { self.ack_delay_ms } else { 0 }).min(timeout)
        });
    }

    /// Send a new segment, or without one the last again (RFC 8985 section
    /// 7.3), be it a FIN alone, so that the peer's answer says what is missing before it. Data
    /// that Nagle's rule holds stays held. False when IP output refused it.
    fn send_probe(&mut self) -> bool {
        self.probe_deadline_ms = None;
        let mss = usize::from(self.mss);
        let fresh = self.tx_buffer.len() - self.tx_sent >= mss
            && self.send_window as usize >= self.tx_sent + mss
            && self.send_next == self.send_max;
        let flight = self.data_in_flight();
        let len = flight.min(mss);
        let offset = if fresh { self.tx_sent } else { flight - len };
        let len = if fresh { mss } else { len };
        let end = if len != 0 {
            if !self.send_data(offset, len) {
                return false;
            }
            self.send_unack.wrapping_add((offset + len) as u32)
        } else if self.fin_seq.is_none() || self.fin_acked {
            return true;
        } else if self.send_fin_again() {
            self.send_max
        } else {
            return false;
        };
        if fresh {
            self.tx_sent += len;
            self.send_next = self.send_next.wrapping_add(len as u32);
            self.send_max = self.send_next;
        } else {
            self.rtt_probe = None;
            // In a recovery the window has answered.
            if !self.recovery.active() {
                let from = end.wrapping_sub(len.max(1) as u32);
                self.again =
                    Some(Again { from, to: end, sent_to: self.send_max, flight: flight as u32, before: None });
            }
            self.count_resend(None, len);
            TX_TAIL_PROBES.fetch_add(1, Ordering::Relaxed);
        }
        self.recovery.sent(len as u32);
        self.timed_since_probe = false;
        self.last_send_ms = now_ms();
        self.sacked.probe(end);
        self.restart_retransmit();
        true
    }

    /// Send the FIN that is in flight again. False when IP output refused it.
    fn send_fin_again(&mut self) -> bool {
        let seg = self.segment(self.fin_seq.unwrap_or(self.send_next), TcpFlags::fin_ack());
        let sent = self.emit(&seg, &[]);
        if sent {
            self.record_window(&seg);
        }
        sent
    }

    /// Bytes in the network, as far as the peer's SACK blocks say.
    fn in_flight(&self) -> usize {
        self.sacked.in_flight(self.send_unack, self.send_max, u32::from(self.mss)) as usize
    }

    /// Send again what the peer's SACK blocks show lost, as far as the
    /// congestion window allows (RFC 6675 section 5, step C). The oldest goes
    /// whatever that allows, as after a partial acknowledgement (RFC 6582
    /// section 3.2): once short segments have earned less than a whole one,
    /// nothing else may be left to arrive. False when IP output refused a
    /// segment.
    fn send_lost(&mut self) -> bool {
        let smss = u32::from(self.mss);
        while let Some((seq, len)) = self.sacked.next_lost(self.send_unack, smss) {
            let offset = seq.wrapping_sub(self.send_unack) as usize;
            let len = (len as usize).min(self.tx_buffer.len().saturating_sub(offset));
            let allowed = self.in_flight() + usize::from(self.mss) <= self.cc.cwnd() as usize;
            if len == 0 || offset != 0 && !allowed {
                break;
            }
            if !self.send_data(offset, len) {
                return false;
            }
            self.sacked.resent(seq.wrapping_add(len as u32), self.send_max, offset == 0);
            self.recovery.sent(len as u32);
            (self.rtt_probe, self.again) = (None, None);
            self.last_send_ms = now_ms();
            self.count_resend(None, len);
            TX_SACK_RETRANSMITS.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// Retransmit the first unacknowledged segment, leaving `send_next` and
    /// the flight as they are (RFC 5681 3.2 step 2, RFC 6582 3.2 step 3). A FIN
    /// alone outstanding is sent again. False when IP output refused it: the
    /// repair stays owed.
    fn send_repair(&mut self, repair: Repair) -> bool {
        let len = self.data_in_flight().min(self.mss as usize);
        if len != 0 {
            if !self.send_data(0, len) {
                return false;
            }
            self.sacked.resent(self.send_unack.wrapping_add(len as u32), self.send_max, true);
            self.recovery.sent(len as u32);
        } else if self.fin_seq.is_none() || self.fin_acked {
            return true;
        } else if !self.send_fin_again() {
            return false;
        }
        // Karn's rule: an ACK may now answer either copy, so it is not timed.
        (self.rtt_probe, self.again) = (None, None);
        self.last_send_ms = now_ms();
        self.count_resend(None, len);
        let counter = match repair {
            Repair::Fast => &TX_FAST_RETRANSMITS,
            Repair::PartialAck => &TX_PARTIAL_ACK_RETRANSMITS,
            Repair::Again => &TX_SACK_RETRANSMITS,
        };
        counter.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Run `output`, asking `drain_deferred_tx` to finish what it could not send.
    fn push_output(&mut self) {
        if !self.output() {
            self.output_due = true;
        }
    }

    /// Send what the cork or Nagle holds. What the windows have no room for now
    /// goes when they do, and only data written later is held again.
    fn push_held(&mut self) {
        self.cork_deadline_ms = None;
        let queued = self.tx_buffer.len() - self.tx_sent;
        self.push_end = Some(self.send_next.wrapping_add(queued as u32));
        self.push_output();
    }

    /// Stop sending: queue a FIN after the buffered data and move to the state
    /// that waits for its acknowledgement.
    fn queue_fin(&mut self) {
        self.send_shutdown = true;
        match self.state {
            TcpState::Established => self.state = TcpState::FinWait1,
            TcpState::CloseWait => self.state = TcpState::LastAck,
            _ => return,
        }
        self.fin_queued = true;
        self.push_output();
    }

    /// The peer reset the connection (RFC 9293 3.10.7.3 and 3.10.7.4): leave
    /// the errno the application is to see, and close. A refused open is
    /// ECONNREFUSED. After the peer's FIN the reader has its end of file, and
    /// only a write can still fail: EPIPE. Once both ends have finished, the
    /// reset ends nothing anyone waits for.
    fn reset_by_peer(&mut self) {
        let errno = match self.state {
            TcpState::SynSent | TcpState::SynReceived => Some(ECONNREFUSED),
            TcpState::Established | TcpState::FinWait1 | TcpState::FinWait2 => Some(ECONNRESET),
            TcpState::CloseWait => Some(EPIPE),
            _ => None,
        };
        self.error = errno.or(self.error);
        self.close_now();
    }

    /// Enter CLOSED, dropping whatever was waiting to be sent.
    fn close_now(&mut self) {
        match self.state {
            TcpState::SynSent | TcpState::SynReceived => counters::count(Mib::TcpAttemptFails),
            TcpState::Established | TcpState::CloseWait => counters::count(Mib::TcpEstabResets),
            _ => {}
        }
        self.state = TcpState::Closed;
        self.pending_rx.clear();
        self.ack_deadline_ms = None;
        self.cork_deadline_ms = None;
        self.defer_until_ms = None;
        self.tx_buffer.clear();
        self.tx_pool_retry_ms = None;
        self.tx_sent = 0;
        self.send_shutdown = true;
        self.tx_blocked = false;
        self.repair = None;
        self.rtx_deadline_ms = 0;
        wake_connection_waiters(self);
    }

    /// The handshake's SYN was acknowledged. If its timer expired on the way,
    /// data starts with a three-second timeout (RFC 6298 5.7) and a
    /// one-segment congestion window (RFC 5681 3.1); no round trip was timed,
    /// since a retransmitted SYN is not (Karn's rule).
    fn handshake_done(&mut self) {
        if self.retries > 0 {
            self.rto_ms = RTO_AFTER_HANDSHAKE_TIMEOUT_MS;
            self.cc.on_handshake_loss(u32::from(self.mss));
        } else {
            // Nothing has left since the SYN.
            self.handshake_ms = now_ms().saturating_sub(self.last_send_ms);
            self.tally.round_trip(now_us().saturating_sub(self.tally.began_us));
        }
        self.retries = 0;
    }

    /// Send the outstanding data again in segments of at most `mss` bytes.
    /// `send_max` stays, so ACKs for already sent data remain valid; output
    /// restarts from the oldest byte when the receive path drains.
    fn resegment(&mut self, mss: u16) {
        self.mss = mss;
        self.sacked.clear();
        self.send_next = self.send_unack;
        self.tx_sent = 0;
        self.resend = Some(Resend::Other);
        (self.rtt_probe, self.again) = (None, None);
        self.restart_retransmit();
        self.output_due = true;
    }

    fn enter_time_wait(&mut self) {
        self.state = TcpState::TimeWait;
        self.timer_since_ms = now_ms();
        self.rtx_deadline_ms = 0;
        self.release_finished_stream();
    }

    /// An orphan whose FIN the peer has acknowledged (FIN_WAIT2, TIME_WAIT)
    /// gives up its stream buffers: every byte it sent is acknowledged, and
    /// its owner, the only reader, has closed. The row stays for its state's
    /// timer, TIME_WAIT's for the 2 MSL of RFC 9293 3.6.1; the memory accept
    /// or connect reserved for the owner's data goes now. A segment that
    /// still brings data reserves its own room, as every receive does.
    fn release_finished_stream(&mut self) {
        if self.orphaned && matches!(self.state, TcpState::FinWait2 | TcpState::TimeWait) {
            self.tx_buffer = Stream::default();
            self.rx_buffer = Stream::default();
            self.urgent = None;
        }
    }

    /// The handshake finished: an acceptable ACK of our SYN came in SYN_RECEIVED.
    /// A listener's child becomes one accept may take.
    fn establish(&mut self, header: &TcpHeader) {
        self.state = TcpState::Established;
        self.send_unack = header.ack_num;
        self.take_peer_window(header);
        self.handshake_done();
        self.restart_retransmit();
        if self.parent.is_some() && self.defer_seconds != 0 {
            self.defer_until_ms = Some(now_ms() + u64::from(self.defer_seconds) * 1000);
        }
        wake_connection_waiters(self);
    }

    fn take_peer_window(&mut self, header: &TcpHeader) {
        let shift = if header.flags.syn { 0 } else { self.peer_shift.unwrap_or(0) };
        let window = u32::from(header.window_size) << shift;
        self.send_window = window;
        self.max_send_window = self.max_send_window.max(window);
    }

    fn take_peer_syn(&mut self, header: &TcpHeader) {
        let syn_window = if self.state == TcpState::SynSent {
            self.recv_right
        } else {
            u32::from(self.rcv_window(true))
        };
        self.recv_initial = header.seq_num;
        self.recv_next = header.seq_num.wrapping_add(1);
        self.recv_right = self.recv_next.wrapping_add(syn_window);
        self.recv_offered_right = self.recv_right;
        self.rx_mark = (self.recv_right, now_ms());
        self.peer_shift = header.window_shift;
        if self.peer_shift.is_none() {
            self.recv_shift = None;
        }
        self.sack_permitted = header.sack_permitted;
        self.take_peer_window(header);
        // What the path takes (`start_as`, `limit_mss`), and now the peer.
        let peer = header.mss_option.unwrap_or_else(|| wire::default_mss(self.id.remote_ip));
        self.mss = self.beside_options(self.mss.min(peer));
        // The SMSS is known: the congestion window starts at the initial
        // window for it (RFC 5681 3.1).
        self.cc.start(u32::from(self.mss));
    }

    /// Fold a round trip of `us` microseconds into the timeout (RFC 6298 2.2-2.4).
    fn sample_rtt(&mut self, us: u64) {
        self.tally.round_trip(us);
        let rtt = us / 1000;
        self.timed_since_probe = true;
        if self.srtt_ms == 0 {
            self.srtt_ms = rtt.max(1);
            self.rttvar_ms = rtt / 2;
        } else {
            let delta = self.srtt_ms.abs_diff(rtt);
            self.rttvar_ms = (3 * self.rttvar_ms + delta) / 4;
            self.srtt_ms = ((7 * self.srtt_ms + rtt) / 8).max(1);
        }
        self.rto_ms = (self.srtt_ms + (4 * self.rttvar_ms).max(RTO_MIN_MS)).min(RTO_MAX_MS);
    }

    /// True while something sent awaits its acknowledgement, the peer's window
    /// is shut on data waiting to go, or IP output refused queued output.
    fn needs_retransmit_timer(&self) -> bool {
        let outstanding = self.send_unack != self.send_max;
        let probing = self.send_window == 0 && self.tx_buffer.len() > self.tx_sent;
        outstanding || probing || self.tx_blocked
    }

    /// Start the retransmission timer if it should run and is not running, or
    /// stop it if nothing needs it (RFC 6298 5.1).
    fn arm_retransmit(&mut self) {
        if !self.needs_retransmit_timer() {
            self.rtx_deadline_ms = 0;
        } else if self.rtx_deadline_ms == 0 {
            self.rtx_deadline_ms = now_ms() + self.rto_ms;
        }
    }

    /// Restart the retransmission timer: an ACK acknowledged new data
    /// (RFC 6298 5.3).
    fn restart_retransmit(&mut self) {
        self.rtx_deadline_ms = 0;
        self.arm_retransmit();
    }

    /// The timeout after `doublings` more expiries (RFC 6298 5.5).
    fn backed_off(&self, doublings: u32) -> u64 {
        (self.rto_ms << doublings.min(16)).min(RTO_MAX_MS)
    }

    /// Run the timers that are due. `tx_available` keeps whether the send pool has
    /// frames, once somebody has asked.
    fn run_due(&mut self, now: u64, tx_available: &mut Option<bool>) {
        // A probe starts the retransmission timer again (RFC 8985 section 7.3).
        if self.probe_deadline_ms.is_some_and(|deadline| now >= deadline) && !self.send_probe() {
            self.probe_deadline_ms = Some(self.quarter_round_trip());
        }
        if self.rtx_deadline_ms != 0 && now >= self.rtx_deadline_ms {
            self.retransmit_timeout(now);
        }
        if self.late_deadline_ms.is_some_and(|deadline| now >= deadline) {
            self.count_late_as_lost();
        }
        if self.ack_deadline_ms.is_some_and(|deadline| now >= deadline) {
            self.ack_deadline_ms = None;
            self.try_send_ack();
        }
        if self.cork_deadline_ms.is_some_and(|deadline| now >= deadline) {
            self.push_held();
        }
        if self.defer_until_ms.is_some_and(|deadline| now >= deadline) {
            if self.accept_is_behind() {
                self.defer_until_ms = Some(now + DEFER_AGAIN_MS);
            } else {
                self.end_deferral();
            }
        }
        if self.keepalive_due(now) {
            self.keepalive_timeout();
        }
        if self.tx_pool_retry_ms.is_some_and(|deadline| now >= deadline) {
            let shared_free = *tx_available.get_or_insert_with(|| send_frames().has_free());
            if self.has_tx_backing(shared_free) {
                self.tx_pool_retry_ms = None;
                wake_connection_writers(self);
            } else {
                self.tx_pool_retry_ms = Some(now + TX_POOL_RETRY_MS);
            }
        }
    }

    /// The retransmission timer expired. The peer has not answered this many
    /// tries in a row: give up (R2 of RFC 9293 3.8.3), or do again what the
    /// timer runs for and set its next deadline.
    fn retransmit_timeout(&mut self, now: u64) {
        self.rtx_deadline_ms = 0;
        self.probe_deadline_ms = None;
        self.late_deadline_ms = None;
        if !self.needs_retransmit_timer() {
            return;
        }
        let handshake = matches!(self.state, TcpState::SynSent | TcpState::SynReceived);
        if self.retries >= if handshake { MAX_SYN_RETRIES } else { MAX_RETRIES } {
            TIMEOUT_ABORTS.fetch_add(1, Ordering::Relaxed);
            self.error = Some(ETIMEDOUT);
            self.close_now();
            return;
        }
        wire::doubt(self.id.local_ip, self.id.remote_ip, self.marks.wish);
        if handshake {
            self.resend_syn(now);
        } else if self.send_window == 0 && !self.tx_buffer.is_empty() {
            self.probe_window(now);
        } else if self.send_unack != self.send_max {
            self.resend_oldest();
        } else {
            self.retry_refused(now);
        }
    }

    /// Send the SYN again. False when IP output refused it.
    fn send_syn(&mut self) -> bool {
        let seg = self.segment(self.send_initial, TcpFlags::syn());
        let mut stack = [0; SYN_OPTION_CAPACITY];
        let options = syn_options(self.recv_mss, self.recv_shift, true, &mut stack);
        let sent = self.emit(&seg, options);
        if sent {
            self.record_window(&seg);
        }
        sent
    }

    /// The peer answered our SYN for an older connection between these ports, in
    /// TIME_WAIT say, to which its number belonged. Our reset has ended that one, so
    /// the SYN goes again now (RFC 9293 3.5.1, Figure 9, line 7): it was not lost, and
    /// there is no timeout to wait for. A peer that keeps the old one all the same,
    /// or did not get the reset, is asked again when the timer says so.
    fn begin_again(&mut self) {
        if !core::mem::replace(&mut self.begun_again, true) && self.send_syn() {
            self.last_send_ms = now_ms();
            self.restart_retransmit();
            TX_SYN_RETRANSMITS.fetch_add(1, Ordering::Relaxed);
            self.count_resend(None, 0);
        }
    }

    /// Send the SYN or SYN+ACK again as it was, and back off.
    fn resend_syn(&mut self, now: u64) {
        let sent = if self.state == TcpState::SynSent { self.send_syn() } else { self.send_syn_ack() };
        if sent {
            TX_RETRANSMIT_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
            TX_SYN_RETRANSMITS.fetch_add(1, Ordering::Relaxed);
            self.count_resend(Some(Resend::Timeout), 0);
        }
        self.begun_again = false;
        self.rtt_probe = None;
        self.retries += 1;
        self.rto_ms = self.backed_off(1);
        self.rtx_deadline_ms = now + self.rto_ms;
    }

    /// Send the oldest byte into the peer's shut window, so that its answer
    /// carries the window (RFC 9293 3.8.6.1). The interval between probes
    /// doubles, but the timeout itself stays: nothing says a segment was lost.
    /// The peer may take the byte, but `send_next` stays before it: the peer
    /// that dropped it expects acknowledgements with that number.
    fn probe_window(&mut self, now: u64) {
        if self.send_data(0, 1) {
            let end = self.send_unack.wrapping_add(1);
            if seq_lt(self.send_max, end) {
                self.send_max = end;
            }
            self.last_send_ms = now;
            TX_WINDOW_PROBES.fetch_add(1, Ordering::Relaxed);
        }
        self.rtt_probe = None;
        self.retries += 1;
        self.probes = self.probes.saturating_add(1);
        self.rtx_deadline_ms = now + self.backed_off(self.probes);
    }

    /// Go back to the oldest unacknowledged byte or FIN with a congestion
    /// window of one segment and twice the timeout (RFC 6298 5.4 to 5.6,
    /// RFC 5681 3.1). What follows goes again as ACKs open the window.
    fn resend_oldest(&mut self) {
        let highest_sent = self.send_max.wrapping_sub(1);
        let flight = self.data_in_flight() as u32;
        let first = self.retries == 0;
        // After a probe that is not acknowledged, or in a recovery, more than this one
        // segment went again.
        let probed = self.again.take().is_some_and(|again| seq_lt(self.send_unack, again.to));
        let before = (first && !probed && !self.recovery.active()).then(|| self.cc.clone());
        self.recovery.timeout(&mut self.cc, highest_sent, flight, u32::from(self.mss), first);
        self.sacked.clear();
        self.repair = None;
        self.resend = Some(Resend::Timeout);
        self.send_next = self.send_unack;
        self.tx_sent = 0;
        // Karn's rule: what goes twice is not timed. The doubled timeout stays until
        // something that went once was (RFC 6298 section 5).
        self.rtt_probe = None;
        self.retries += 1;
        self.rto_ms = self.backed_off(1);
        let sent_to = self.send_max;
        self.push_output();
        if self.send_next != self.send_unack {
            TX_RETRANSMIT_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
            // One segment, or a FIN alone. What follows it here was never sent before.
            let len = (flight.min(u32::from(self.mss)) as usize).min(self.tx_sent).max(1) as u32;
            let from = self.send_unack;
            let to = from.wrapping_add(len);
            self.again = before.map(|before| Again { from, to, sent_to, flight, before: Some(before) });
        }
        self.arm_retransmit();
    }

    /// Nothing is outstanding, but IP output refused what was queued: try it
    /// again. What leaves now leaves for the first time, so it is timed.
    fn retry_refused(&mut self, now: u64) {
        let refusals = core::mem::take(&mut self.retries);
        self.push_output();
        if self.tx_blocked && self.send_unack == self.send_max {
            self.retries = refusals + 1;
            self.rtx_deadline_ms = now + self.backed_off(self.retries);
        } else {
            self.arm_retransmit();
        }
    }

    /// What `ack`, with the blocks `sack`, says of the segment that a timer sent a second
    /// time. `repeated` is for one that has nothing new and no blocks.
    fn settle_again(&mut self, ack: u32, sack: &sack::Blocks, repeated: bool) {
        let Some(again) = &self.again else { return };
        let twice = sack.repeats(again.from, again.to, ack);
        let passed = seq_lt(again.sent_to, ack);
        // A peer that says nothing of what comes twice answers a probe so (RFC 8985
        // section 7.4.2, case 2). An acknowledgement of just the probe leaves it open.
        let settled = twice || passed || repeated && again.before.is_none() && ack == again.sent_to;
        let Some(again) = self.again.take_if(|_| settled) else { return };
        if twice && again.flight <= u32::from(self.mss) {
            // The peer holds what it says of a lone segment for longer than was allowed.
            self.ack_delay_ms = (2 * self.ack_delay_ms).min(RTO_MAX_MS);
        }
        match again.before {
            // The timeout was in vain.
            Some(before) if twice => {
                let whole = !seq_lt(ack, again.sent_to);
                self.cc.undo_timeout(before, whole);
                if whole {
                    self.recovery.forget_timeout();
                }
            }
            // The probe filled a hole that nothing else showed: the line lost a segment,
            // and the window answers.
            None if passed && !twice => {
                self.cc.on_enter_recovery(again.flight, u32::from(self.mss), false);
            }
            _ => {}
        }
    }

    /// Process the acknowledgement field of a segment in a synchronized state,
    /// once the caller has found it acceptable. `payload_len` is the data the
    /// segment carries.
    fn process_ack(&mut self, header: &TcpHeader, payload_len: usize) {
        let ack = header.ack_num;
        if seq_lt(ack, self.send_unack) {
            // An old duplicate: it carries no window information worth taking.
            return;
        }
        let window_was = self.send_window;
        let cwnd_was = self.cc.cwnd();
        self.take_peer_window(header);
        if self.send_window == 0 || window_was == 0 {
            // The peer answers while its window is shut, or by opening it: it
            // is alive, so the probes it answers do not count toward giving up.
            self.retries = 0;
        }
        let acked = ack.wrapping_sub(self.send_unack) as usize;
        let held_was = self.sacked.held();
        let smss = u32::from(self.mss);
        let mut freed = false;
        // The acknowledgement and its window as they were, without data.
        let repeated = acked == 0
            && payload_len == 0
            && !header.flags.syn
            && !header.flags.fin
            && self.send_window == window_was;
        self.settle_again(ack, &header.sack, repeated && header.sack.is_empty());
        // A duplicate ACK in RFC 5681 section 2's sense: data is outstanding,
        // and the segment carries no data, no SYN or FIN, and neither moves the
        // cumulative ACK nor changes the window. A window update is not one,
        // and neither is the answer to a zero-window probe: persist is
        // separate from loss recovery.
        // With SACK blocks it is one that names bytes not known before, and
        // whatever else it carries (RFC 6675 section 2).
        let duplicate = acked == 0
            && self.data_in_flight() != 0
            && if header.sack.is_empty() {
                repeated && self.send_window != 0
            } else {
                self.sacked.take(&header.sack, ack, self.send_max)
            };
        if duplicate {
            self.note_duplicate();
        } else if acked > 0 {
            self.tally.bytes_acked += acked as u64;
            let data = acked.min(self.tx_buffer.len());
            self.tx_buffer.consume(data);
            self.send_unack = ack;
            self.late_deadline_ms = None;
            self.sacked.advance(ack, self.send_max);
            self.sacked.take(&header.sack, ack, self.send_max);
            if seq_lt(self.send_next, ack) {
                self.send_next = ack;
            }
            self.tx_sent = (self.send_next.wrapping_sub(self.send_unack) as usize)
                .min(self.tx_buffer.len());
            freed = data > 0;
            if self.tx_buffer.is_empty() {
                self.tx_growth = TxGrowth::default();
            }
            if self.fin_seq.is_some_and(|fin| seq_lt(fin, ack)) {
                self.fin_acked = true;
            }
            if self.snd_up.is_some_and(|up| !seq_lt(ack, up)) {
                self.snd_up = None;
            }
            if let Some((end, sent)) = self.rtt_probe {
                if !seq_lt(ack, end) {
                    self.rtt_probe = None;
                    self.sample_rtt(now_us().saturating_sub(sent));
                }
            }
            self.retries = 0;
            let flight = self.data_in_flight() as u32;
            let clock = (now_ms(), self.srtt_ms);
            let response = self.recovery.advance(&mut self.cc, ack, data as u32, flight, smss, clock);
            if response.repair {
                self.repair = Some(Repair::PartialAck);
            }
            if response.restart_timer {
                self.restart_retransmit();
            } else {
                self.arm_retransmit();
            }
            self.arm_probe();
        } else if self.send_window != window_was {
            self.arm_retransmit();
        }
        if self.recovery.by_sack() {
            let delivered = (acked as u32).wrapping_add(self.sacked.held()).wrapping_sub(held_was);
            let pipe = self.in_flight() as u32;
            let safe = acked > 0 && self.sacked.next_lost(self.send_unack, smss).is_none();
            let window = self.recovery.window(delivered, pipe, self.cc.ssthresh(), smss, safe);
            self.cc.set_recovery_window(window);
            if self.repair.is_none() && self.sacked.oldest_lost_again(self.send_unack, smss) {
                self.repair = Some(Repair::Again);
            }
        }
        self.arm_late();
        if self.send_window > 0 {
            self.probes = 0;
            if window_was == 0 && self.send_unack != self.send_max {
                // The shut window dropped whatever was sent past it: send it
                // again from the oldest unacknowledged byte now that it opened.
                self.sacked.clear();
                self.again = None;
                self.send_next = self.send_unack;
                self.tx_sent = 0;
                self.resend = Some(Resend::Other);
            }
        }
        if self.fin_acked {
            match self.state {
                TcpState::FinWait1 => {
                    self.state = TcpState::FinWait2;
                    self.timer_since_ms = now_ms();
                    self.release_finished_stream();
                    // A close lingering on the FIN's acknowledgement may end.
                    wake_connection_waiters(self);
                }
                TcpState::Closing => {
                    self.enter_time_wait();
                    wake_connection_waiters(self);
                }
                TcpState::LastAck => self.close_now(),
                _ => {}
            }
        }
        // Output that may go now: freed or newly windowed bytes, a repair,
        // room a duplicate made by inflating the window in fast recovery, or
        // a Limited Transmit segment a duplicate allows.
        let opened = freed
            || self.send_window > window_was
            || self.repair.is_some()
            || self.cc.cwnd() > cwnd_was
            || duplicate;
        if opened && self.has_output() {
            self.output_due = true;
        }
        if freed {
            wake_connection_writers(self);
        }
    }

    /// Take in-sequence `payload` at `seq` (== `recv_next`): the urgent byte, if
    /// it is among them, gets an entry of its own, which keeps no frame while it
    /// waits for its reader. Returns the sequence space taken, which ends short
    /// when the receive buffer fills.
    fn take_payload(&mut self, seq: u32, payload: &Fragments, offset: usize, len: usize) -> usize {
        if let Some(up) = self.rcv_up {
            let at = up.wrapping_sub(seq) as usize;
            if at < len {
                let before = self.publish_rx(payload, offset, at);
                if before < at {
                    return before;
                }
                let (piece, range) = payload.ranges(offset + at, 1).next().unwrap();
                let byte = piece.bytes()[range.start];
                self.rcv_up = None;
                self.urgent = Some(Urgent { seq: up, at: self.rx_buffer.len(), taken: false, passed: false });
                self.rx_buffer.push_reserved(Fragment::of_byte(byte));
                if self.oobinline {
                    self.stamp_publication();
                }
                return at + 1 + self.publish_rx(payload, offset + at + 1, len - at - 1);
            }
        }
        self.publish_rx(payload, offset, len)
    }

    /// Append in-order bytes and any newly contiguous queued spans. A queued
    /// span that lies inside the incoming segment gives way to the incoming
    /// copy; a span it reaches only in part keeps the first copy we received.
    fn receive_payload(
        &mut self,
        seq: u32,
        payload: &Fragments,
        fin: Option<u32>,
        others: receive::Others<'_>,
    ) -> Result<u32, ()> {
        let start = self.recv_next;
        if seq != start {
            let room = self.rx_fragment_limit.saturating_sub(self.rx_entries());
            RX_GAP_SEGMENTS.fetch_add(1, Ordering::Relaxed);
            self.tally.gap_segments = self.tally.gap_segments.wrapping_add(1);
            // Share the gap budget across connections and both RX sources.
            // A gap-only workload must leave enough backing for in-order data,
            // and the connection keeps one slot for the segment at RCV.NXT.
            self.pending_rx.insert(
                seq,
                payload,
                room.saturating_sub(1).min(RX_GAP_FRAGMENTS << self.rx_doublings),
                copy_rx_frames().capacity() / 4,
                others,
            )?;
            return Ok(0);
        }
        let end = start.wrapping_add(payload.len() as u32);
        let spans = self.pending_rx.contiguous_spans(end);
        // Stream capacity: for each saved span, one entry holds the span and at
        // most one more holds part of an incoming fragment split by it. An
        // urgent byte takes one, and may split one more. Slots are counted below
        // as the bytes are taken, so this only sizes the allocation.
        let new_entries = payload.count() + spans + 2 * usize::from(self.rcv_up.is_some());
        self.rx_buffer.try_reserve(new_entries + spans)?;
        // In-order bytes are admitted even with no slot free (DEV-84(2)):
        // wherever the bytes at RCV.NXT do not fit, the highest queued span
        // is discarded (RFC 2018 §8) and the fit is tried again. In-order
        // bytes advance the ACK and let the reader drain; spans do neither.
        // The discards come after the reservation, so a reservation that
        // fails for memory leaves the spans intact.
        loop {
            let cursor = self.recv_next;
            let until_fin = fin.map_or(usize::MAX, |at| at.wrapping_sub(cursor) as usize);
            if until_fin == 0 {
                break;
            }
            // Queued spans that lie inside the incoming bytes give way to them,
            // so the segment stays one entry per fragment and each span's
            // slot returns as those bytes are taken.
            let incoming = seq_lt(cursor, end);
            let reach = cursor.wrapping_add((end.wrapping_sub(cursor) as usize).min(until_fin) as u32);
            let (covered, next) = if incoming {
                self.pending_rx.covered(reach)
            } else {
                (0, self.pending_rx.next_seq())
            };
            if next == Some(cursor) {
                let span = self.pending_rx.take_front();
                let len = span.bytes.len().min(until_fin);
                let pieces = Fragments::from_fragment(span.bytes.clone());
                // A span taken whole moves its slot to the stream. An urgent
                // byte can split it into two entries; the farther spans give
                // way until it fits.
                let mut fit = self.fit_entries(cursor, &pieces, 0, len, self.rx_fragment_room());
                while fit < len && self.pending_rx.len() != 0 {
                    self.pending_rx.discard_last();
                    fit = self.fit_entries(cursor, &pieces, 0, len, self.rx_fragment_room());
                }
                if fit < len {
                    // A part left queued keeps one slot of its own.
                    let room = self.rx_fragment_room().saturating_sub(1);
                    fit = self.fit_entries(cursor, &pieces, 0, len, room);
                }
                if fit == 0 && incoming {
                    // It is the highest span left: the incoming bytes take
                    // its slot.
                    drop(span);
                    continue;
                }
                let taken = self.take_payload(cursor, &pieces, 0, fit);
                self.recv_next = cursor.wrapping_add(taken as u32);
                if taken < len {
                    self.pending_rx.restore_front(span, taken);
                    break;
                }
                continue;
            }
            if !incoming {
                break;
            }
            let until_span = next.map_or(usize::MAX, |at| at.wrapping_sub(cursor) as usize);
            let len = (end.wrapping_sub(cursor) as usize).min(until_span).min(until_fin);
            let offset = cursor.wrapping_sub(start) as usize;
            let room = self.rx_fragment_room();
            // Count back only the covered spans the fitted prefix passes.
            let mut refund = covered;
            let fit = loop {
                let fit = self.fit_entries(cursor, payload, offset, len, room + refund);
                let passed = self.pending_rx.covered(cursor.wrapping_add(fit as u32)).0;
                if passed == refund {
                    break fit;
                }
                refund = passed;
            };
            // A covered span returns its slot only once the prefix passes it,
            // so the bytes before it may need a slot it holds.
            if fit < len && self.pending_rx.len() != 0 {
                self.pending_rx.discard_last();
                continue;
            }
            let taken = self.take_payload(cursor, payload, offset, fit);
            self.recv_next = cursor.wrapping_add(taken as u32);
            self.pending_rx.discard_through(self.recv_next);
            if taken < len {
                break;
            }
        }
        if self.recv_next == start {
            return Err(());
        }
        Ok(self.recv_next.wrapping_sub(start))
    }

    /// The longest prefix of `len` bytes at `offset` that `take_payload` can
    /// publish as at most `entries` new stream entries. Whenever a slot is
    /// free, the piece at RCV.NXT fits, so a segment at RCV.NXT in an
    /// open window moves it forward. The pieces on either side of an urgent byte
    /// count separately, and its own entry does not count (`rx_entries`), but it
    /// too needs a free slot unless there is nothing to read: a peer that sends
    /// only urgent bytes is held to the same limit.
    fn fit_entries(
        &self,
        seq: u32,
        payload: &Fragments,
        offset: usize,
        len: usize,
        entries: usize,
    ) -> usize {
        let fit = |offset: usize, len: usize, mut entries: usize| {
            let mut bytes = 0;
            for (_, range) in payload.ranges(offset, len) {
                if entries == 0 {
                    break;
                }
                entries -= 1;
                bytes += range.len();
            }
            (bytes, entries)
        };
        if let Some(up) = self.rcv_up {
            let at = up.wrapping_sub(seq) as usize;
            if at < len {
                let (before, left) = fit(offset, at, entries);
                if before < at || (left == 0 && (at > 0 || !self.rx_is_empty())) {
                    return before;
                }
                return at + 1 + fit(offset + at + 1, len - at - 1, left).0;
            }
        }
        fit(offset, len, entries).0
    }

    /// When the next keepalive probe is due, while SO_KEEPALIVE is on and the
    /// connection sits idle and waits for no ACK: the first after the idle time,
    /// and a later one an interval after the one before it was tried.
    fn keepalive_deadline(&self) -> Option<u64> {
        let times = self.keepalive?;
        if !matches!(self.state, TcpState::Established | TcpState::CloseWait)
            || self.rtx_deadline_ms != 0
        {
            return None;
        }
        let (since, seconds) = match self.last_probe_ms {
            None => (self.last_recv_ms, times.idle),
            Some(tried) => (tried, times.interval),
        };
        Some(since + u64::from(seconds) * 1000)
    }

    fn keepalive_due(&self, now: u64) -> bool {
        self.keepalive_deadline().is_some_and(|deadline| now >= deadline)
    }

    /// Probe an idle connection with an empty segment at the last sequence
    /// number the peer acknowledged, which it must answer with an ACK (RFC 9293
    /// 3.8.4), or give up on a peer that left every probe unanswered. A probe IP
    /// output refused asked the peer nothing, so it does not count (tcp(7)), but
    /// a peer that no probe can leave for is given up as well: once output has
    /// refused them all for as long as the full count of probes takes, and for
    /// `KEEPALIVE_REFUSED_MIN_MS` at least.
    fn keepalive_timeout(&mut self) {
        let Some(times) = self.keepalive else {
            return;
        };
        let now = now_ms();
        let mut give_up = self.keepalive_probes >= times.count;
        if !give_up {
            let seg = self.segment(self.send_next.wrapping_sub(1), TcpFlags::ack());
            if self.emit(&seg, &[]) {
                self.record_window(&seg);
                self.keepalive_probes += 1;
                self.probes_refused_since_ms = None;
            } else {
                let since = *self.probes_refused_since_ms.get_or_insert(now);
                let round = u64::from(times.count) * u64::from(times.interval) * 1000;
                give_up = now - since >= round.max(KEEPALIVE_REFUSED_MIN_MS);
            }
        }
        if give_up {
            TIMEOUT_ABORTS.fetch_add(1, Ordering::Relaxed);
            self.error = Some(ETIMEDOUT);
            self.send_reset();
            self.close_now();
        } else {
            self.last_probe_ms = Some(now);
        }
    }

    /// The peer was heard, or SO_KEEPALIVE was just set: the idle time starts
    /// now, and no probe is outstanding.
    fn restart_keepalive(&mut self) {
        self.last_recv_ms = now_ms();
        self.keepalive_probes = 0;
        self.last_probe_ms = None;
        self.probes_refused_since_ms = None;
    }

    /// The next instant a timer of this connection is due, if any runs.
    fn next_deadline(&self) -> Option<u64> {
        let other = match self.state {
            TcpState::TimeWait if self.orphaned => Some(self.timer_since_ms + TIME_WAIT_MS),
            TcpState::FinWait2 if self.orphaned => {
                Some(self.timer_since_ms + ORPHAN_FIN_WAIT2_MS)
            }
            _ => {
                let rtx = (self.rtx_deadline_ms != 0).then_some(self.rtx_deadline_ms);
                [rtx, self.keepalive_deadline()]
                    .into_iter()
                    .flatten()
                    .min()
            }
        };
        other
            .into_iter()
            .chain(self.ack_deadline_ms)
            .chain(self.probe_deadline_ms)
            .chain(self.late_deadline_ms)
            .chain(self.tx_pool_retry_ms)
            .chain(self.cork_deadline_ms)
            .chain(self.defer_until_ms)
            .min()
    }

    /// True when the connection has served its purpose and can leave the table:
    /// an orphan whose time is up, or a listener's child that closed before
    /// accept took it.
    fn expired(&self, now: u64) -> bool {
        match self.state {
            TcpState::Closed => self.orphaned || self.parent.is_some(),
            TcpState::TimeWait => {
                self.orphaned && now.saturating_sub(self.timer_since_ms) >= TIME_WAIT_MS
            }
            TcpState::FinWait2 => {
                self.orphaned && now.saturating_sub(self.timer_since_ms) >= ORPHAN_FIN_WAIT2_MS
            }
            _ => false,
        }
    }
}

/// What a socket's options say of the local port it holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Claim {
    /// SO_REUSEADDR: a later bind with it may share the port.
    pub reuse: bool,
    /// The SO_REUSEPORT group it bound in (`SocketCommon::port_group`). Only
    /// that group's sockets may join it, listening or not.
    pub group: Option<crate::fs::attrs::Kuid>,
    /// SO_BINDTODEVICE: segments from another interface are not for it.
    pub device: Option<Link>,
}

/// A claim of a socket whose only such option is SO_REUSEADDR.
impl From<bool> for Claim {
    fn from(reuse: bool) -> Self {
        Self { reuse, ..Self::default() }
    }
}

impl Claim {
    fn takes_from(&self, link: Link) -> bool {
        self.device.is_none_or(|device| device == link)
    }
}

/// A listener, named by its endpoint and the incarnation that owns it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListenerId {
    at: Bound,
    port: u16,
    generation: u64,
}

/// The generation of the next listener, taken as a connection's number is.
static NEXT_LISTENER_ID: AtomicU64 = AtomicU64::new(1);

/// Which of its listener's queues a child is in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Turn {
    /// Its handshake has not finished, or it waits for data.
    HalfOpen,
    /// Accept may take it (`TcpConnection::acceptable`).
    Accept,
}

/// The children of a listener, so that no segment, timer, or accept looks for them
/// among the connections of its port. They change under the table lock alone.
struct Children {
    /// listen(2)'s backlog: while more children than this wait for accept, no
    /// other connection begins.
    backlog: AtomicUsize,
    half_open: Queue,
    /// From the one whose handshake finished first.
    waiting: Queue,
}

impl Children {
    fn new(backlog: usize) -> Self {
        Self { backlog: AtomicUsize::new(backlog), half_open: Queue::new(), waiting: Queue::new() }
    }

    fn accept_is_behind(&self) -> bool {
        self.waiting.len() > self.backlog.load(Ordering::Relaxed)
    }

    fn queue(&self, turn: Turn) -> &Queue {
        match turn {
            Turn::HalfOpen => &self.half_open,
            Turn::Accept => &self.waiting,
        }
    }
}

/// Listening socket info.
struct ListenSocket {
    id: ListenerId,
    children: Arc<Children>,
    owner_pid: crate::process::process::ProcessId,
    /// Its children inherit it.
    claim: Claim,
    /// What the listening socket's options say of its packets, which its
    /// SYN+ACKs and children take.
    fields: IpFields,
    /// Whether the listening socket is an IPv6 one.
    v6_socket: bool,
    rcv_cap: usize,
    /// TCP_DEFER_ACCEPT's seconds.
    defer_seconds: u16,
    /// Its children take the one of their peer.
    keys: Option<Arc<Keys>>,
    /// The listening socket, told when a connection is ready for accept.
    owner: Option<Weak<Socket>>,
}

impl ListenSocket {
    /// Its row in `rows`.
    fn row(&self) -> Inet {
        let (tx, rx) = (self.children.backlog.load(Ordering::Relaxed), self.children.waiting.len());
        Inet { tx, rx, ..Inet::new((self.id.at.addr, self.id.port), LISTEN) }
    }
}

fn tuple_key(id: &ConnectionId) -> flow::Flow {
    flow::flow((id.local_ip, id.local_port), (id.remote_ip, id.remote_port))
}

fn listener_key(addr: Ip, port: u16) -> [u8; 18] {
    let mut key = [0; 18];
    key[..16].copy_from_slice(&addr.as_v6());
    key[16..].copy_from_slice(&port.to_be_bytes());
    key
}

// The queues that a connection can be in, and its listener's.
const OUTPUT: usize = 0;
const SIGNALS: usize = 1;
const GAPS: usize = 2;
const CHILDREN: usize = 3;
const PLACES: usize = 4;

/// The place of a connection in queue `which`.
fn place(which: usize) -> impl Fn(&mut Box<TcpConnection>) -> &mut Place {
    move |conn| &mut conn.places[which]
}

/// The connections, and what finds one of them, under the same TCP table lock.
pub(crate) struct ConnTable {
    established: Buckets<Box<TcpConnection>>,
    /// Those in TIME_WAIT that no socket has any more. A connection is here or above.
    waiting: TimeWait,
    ports: Ports,
    deadlines: Deadlines,
    /// Those with `output_due`, and with `signal_owed`.
    output: Queue,
    signals: Queue,
    /// Those that keep data from beyond a gap.
    gaps: Queue,
    /// How many are in ESTABLISHED or CLOSE_WAIT.
    open: usize,
}

/// A connection that is being changed. When this goes, the table is settled.
pub(crate) struct Held<'a> {
    table: &'a mut ConnTable,
    at: usize,
}

impl core::ops::Deref for Held<'_> {
    type Target = TcpConnection;

    fn deref(&self) -> &TcpConnection {
        self.table.established.get(self.at)
    }
}

impl core::ops::DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut TcpConnection {
        self.table.established.get_mut(self.at)
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.table.settle(self.at);
    }
}

impl ConnTable {
    const fn new() -> Self {
        Self {
            established: Buckets::new(),
            waiting: TimeWait::new(),
            ports: Ports::new(),
            deadlines: Deadlines::new(),
            output: Queue::new(),
            signals: Queue::new(),
            gaps: Queue::new(),
            open: 0,
        }
    }

    fn position(&self, id: &ConnectionId) -> Option<usize> {
        self.established.position(tuple_key(id).bytes(), |conn| {
            #[cfg(test)]
            lookup_probe::visit(lookup_probe::Index::Established);
            conn.id == *id
        })
    }

    pub fn get(&self, id: &ConnectionId) -> Option<&TcpConnection> {
        self.position(id).map(|index| &**self.established.get(index))
    }

    pub fn get_mut(&mut self, id: &ConnectionId) -> Option<Held<'_>> {
        let index = self.position(id)?;
        Some(self.hold(index))
    }

    fn hold(&mut self, at: usize) -> Held<'_> {
        Held { table: self, at }
    }

    pub fn contains_key(&self, id: &ConnectionId) -> bool {
        self.position(id).is_some()
    }

    /// The connection at `at` has changed: bring what finds it in line, and let go of
    /// one that has ended. All that changes a connection ends here (`Held`), and
    /// each step costs the same however many others there are.
    fn settle(&mut self, at: usize) {
        let conn = self.established.get_mut(at);
        if conn.state == TcpState::Closed && (conn.orphaned || conn.parent.is_some()) {
            return self.remove_at(at);
        }
        let reuse = conn.claim.reuse;
        if reuse != conn.held.reuse {
            let (id, held) = (conn.id, conn.held);
            conn.held.reuse = reuse;
            self.ports.set_reuse(id.local_ip.into(), id.local_port, &held, reuse);
        }
        let conn = self.established.get(at);
        if conn.state == TcpState::TimeWait && conn.orphaned && self.keep_record(at) {
            return;
        }
        let conn = self.established.get_mut(at);
        let (wanted, turn) = (conn.wants_places(), conn.turn());
        let open = matches!(conn.state, TcpState::Established | TcpState::CloseWait);
        let next = conn.next_deadline().unwrap_or(NEVER);
        let (deadline_at, rekey) = (conn.deadline_at, conn.rekey.take());
        let differs = [OUTPUT, SIGNALS, GAPS].into_iter().any(|which| conn.places[which].on != wanted[which]);
        if differs || turn != conn.turn {
            self.set_places(at, wanted, turn);
        }
        let conn = self.established.get_mut(at);
        if open != conn.counted {
            conn.counted = open;
            self.open = if open { self.open + 1 } else { self.open - 1 };
        }
        // A deadline that is later now stays where it was until the timers come to
        // it: most are set again before that. None is due twice at one time.
        let next = rekey.map_or(next, |now| next.max(now + 1));
        if next < self.deadlines.at(deadline_at) || rekey.is_some() {
            let established = &mut self.established;
            self.deadlines.set(deadline_at, next, |entry, place| established.get_mut(entry).deadline_at = place);
            note_timer_deadline(next);
        }
    }

    /// Put the connection at `at` in the queues of the table that `wanted` says and the
    /// queue of its listener that `turn` says, and take it out of the others.
    fn set_places(&mut self, at: usize, wanted: [bool; CHILDREN], turn: Option<Turn>) {
        for (which, queue) in [&self.output, &self.signals, &self.gaps].into_iter().enumerate() {
            let on = self.established.get(at).places[which].on;
            if on && !wanted[which] {
                queue.remove(&mut self.established, at, place(which));
            } else if wanted[which] && !on {
                queue.push(&mut self.established, at, place(which), false);
                match which {
                    OUTPUT => TX_RETRY.store(true, Ordering::Release),
                    SIGNALS => {
                        SIGNALS_OWED.store(true, Ordering::Release);
                        // This may be a softirq, which cannot send it: `ktcptimerd` does.
                        note_timer_deadline(0);
                    }
                    _ => {}
                }
            }
        }
        let conn = self.established.get_mut(at);
        let ahead = core::mem::take(&mut conn.ahead);
        let was = core::mem::replace(&mut conn.turn, turn);
        if was == turn {
            return;
        }
        let Some(children) = conn.children.clone() else { return };
        if turn.is_none() {
            conn.children = None;
        }
        if let Some(was) = was {
            children.queue(was).remove(&mut self.established, at, place(CHILDREN));
        }
        if let Some(turn) = turn {
            children.queue(turn).push(&mut self.established, at, place(CHILDREN), ahead);
        }
    }

    /// `drain_deferred_tx` has had its turn at the connection that is at `at`.
    fn to_the_end(&mut self, at: usize) {
        if self.output.first() == Some(at) {
            self.output.remove(&mut self.established, at, place(OUTPUT));
            self.output.push(&mut self.established, at, place(OUTPUT), false);
        }
    }

    /// Have the tables resized once one is nearly full or nearly empty.
    fn note_size(&self) {
        let conns = self.established.wants_room().or(self.waiting.table.wants_room());
        if conns.or(self.ports.wants_room()).is_some() {
            want_room();
        }
    }

    /// Everything must have room before a connection takes ownership of its port.
    fn reserve_connection(&mut self, id: &ConnectionId, claim: &Claim) -> Result<(), i32> {
        #[cfg(test)]
        lookup_probe::reserve(lookup_probe::Index::Established)?;
        self.established.try_reserve_one()?;
        self.deadlines.try_reserve_one()?;
        self.ports.try_reserve(id.local_ip.into(), claim)
    }

    fn insert_reserved(&mut self, mut conn: Box<TcpConnection>) {
        let id = conn.id;
        conn.arm_retransmit();
        conn.held = conn.claim;
        self.ports.take(id.local_ip.into(), id.local_port, &conn.held, Holder::Connection);
        self.established.push_reserved(tuple_key(&id).bytes(), conn);
        let at = self.established.len() - 1;
        let established = &mut self.established;
        self.deadlines.push_reserved(at, |entry, place| established.get_mut(entry).deadline_at = place);
        self.settle(at);
        self.note_size();
    }

    /// Take the connection at `at` out of everything but the counts of its port.
    fn detach(&mut self, at: usize) -> Box<TcpConnection> {
        self.set_places(at, [false; CHILDREN], None);
        let deadline_at = self.established.get(at).deadline_at;
        let established = &mut self.established;
        self.deadlines.remove(deadline_at, |entry, place| established.get_mut(entry).deadline_at = place);
        let gone = self.established.remove(at);
        self.open -= usize::from(gone.counted);
        if at < self.established.len() {
            // The last one has its place now.
            let conn = self.established.get(at);
            self.deadlines.moved(conn.deadline_at, at);
            let children = conn.children.clone().zip(conn.turn);
            let places = conn.places;
            for (which, queue) in [&self.output, &self.signals, &self.gaps].into_iter().enumerate() {
                if places[which].on {
                    queue.moved(&mut self.established, at, place(which));
                }
            }
            if let Some((children, turn)) = children {
                children.queue(turn).moved(&mut self.established, at, place(CHILDREN));
            }
        }
        gone
    }

    fn remove_at(&mut self, at: usize) {
        let gone = self.detach(at);
        self.release(&gone.id, &gone.held);
    }

    /// A connection has left the port that it held with `claim`.
    fn release(&mut self, id: &ConnectionId, claim: &Claim) {
        self.ports.release(id.local_ip.into(), id.local_port, claim, Holder::Connection);
        self.note_size();
    }

    /// The connection at `at`, which its socket has left, enters TIME_WAIT: keep a
    /// record of it alone. False without memory for that: it stays, whole.
    fn keep_record(&mut self, at: usize) -> bool {
        if self.waiting.table.len() >= time_wait::most() {
            TIME_WAIT_OVERFLOWS.fetch_add(1, Ordering::Relaxed);
            self.remove_at(at);
            return true;
        }
        if self.waiting.try_reserve_one().is_err() {
            want_room();
            return false;
        }
        let conn = self.detach(at);
        note_timer_deadline(conn.timer_since_ms + TIME_WAIT_MS);
        self.waiting.push_reserved(Waiting {
            key: conn.key.clone(),
            ack: conn.segment(conn.ack_seq(), TcpFlags::ack()),
            window: conn.advertised_space() as u32,
            shift: conn.recv_shift(false),
            mss: conn.recv_mss,
            v6_socket: conn.v6_socket,
            claim: conn.held,
            number: conn.incarnation,
            since_ms: conn.timer_since_ms,
            answered_ms: conn.unwanted_ack_ms,
            place: 0,
        });
        self.note_size();
        true
    }

    /// Let go of the records whose time is up, at most AT_ONCE. Returns how many.
    fn end_waiting(&mut self, now: u64) -> usize {
        let mut ended = 0;
        while ended < AT_ONCE {
            let Some(gone) = self.waiting.take_ended(now) else { break };
            self.release(&gone.id(), &gone.claim);
            ended += 1;
        }
        ended
    }

    /// The record of `id`, unless its time is up.
    fn waiting_position(&mut self, id: &ConnectionId) -> Option<usize> {
        let at = self.waiting.position(id)?;
        if self.waiting.table.get(at).end_ms() > now_ms() {
            return Some(at);
        }
        self.end_wait_at(at);
        None
    }

    fn end_wait_at(&mut self, at: usize) {
        let gone = self.waiting.remove(at);
        self.release(&gone.id(), &gone.claim);
    }

    fn first_deadline(&self) -> Option<u64> {
        self.deadlines.first().map(|(deadline, _)| deadline).into_iter().chain(self.waiting.first_end()).min()
    }

    /// How many other connections keep data from beyond a gap, and the one that keeps
    /// the most. Each has a part of `receive::GAP_SPANS`, so there are few.
    fn other_gaps(&mut self, at: usize) -> (usize, Option<usize>) {
        let (mut count, mut largest) = (0, None);
        let mut next = self.gaps.first();
        while let Some(other) = next {
            let conn = self.established.get(other);
            next = conn.places[GAPS].next();
            if other != at {
                count += 1;
                let spans = conn.pending_rx.len();
                largest = largest.filter(|(_, most)| *most >= spans).or(Some((other, spans)));
            }
        }
        (count, largest.map(|(other, _)| other))
    }
}

/// The TCP connection, listener and bind indexes.
pub(crate) struct TcpTables {
    conns: ConnTable,
    listeners: Buckets<ListenSocket>,
}

impl TcpTables {
    const fn new() -> Self {
        Self {
            conns: ConnTable::new(),
            listeners: Buckets::new(),
        }
    }

    fn listener_position(&self, id: ListenerId) -> Option<usize> {
        self.listeners
            .position(&listener_key(id.at.addr, id.port), |listener| {
                listener.id == id
            })
    }

    fn listener(&mut self, id: ListenerId) -> Option<&mut ListenSocket> {
        let index = self.listener_position(id)?;
        Some(self.listeners.get_mut(index))
    }

    /// The listener an inbound segment to `local_ip`:`port` reaches: one bound
    /// to that address, else one bound to its version's wildcard, else for an
    /// IPv4 segment one bound to `::` without IPV6_V6ONLY. Of an SO_REUSEPORT
    /// group's listeners it is the one that ranks the flow highest.
    fn listener_for(&self, flow: &ConnectionId, link: Link) -> Option<usize> {
        let ConnectionId { local_ip, local_port: port, .. } = *flow;
        let rank = |index: usize| {
            flow::rank(&tuple_key(flow), self.listeners.get(index).id.generation)
        };
        let find = |addr| {
            let mut best = None;
            for (index, listener) in self.listeners.candidates(&listener_key(addr, port)) {
                #[cfg(test)]
                lookup_probe::visit(lookup_probe::Index::Listener);
                if (listener.id.at.addr, listener.id.port) != (addr, port)
                    || !listener.id.at.covers(local_ip)
                {
                    continue;
                }
                let taken = listener.claim.takes_from(link);
                if listener.claim.group.is_none() {
                    // One in no group is the only one at its address.
                    return taken.then_some(index);
                }
                if taken && best.is_none_or(|best| rank(index) > rank(best)) {
                    best = Some(index);
                }
            }
            best
        };
        find(local_ip)
            .or_else(|| local_ip.is_v4().then(|| find(Ip::ANY_V4)).flatten())
            .or_else(|| find(Ip::ANY_V6))
    }

    fn insert_listener(&mut self, listener: ListenSocket) -> Result<(), i32> {
        #[cfg(test)]
        lookup_probe::reserve(lookup_probe::Index::Listener)?;
        self.listeners.try_reserve_one()?;
        self.conns.ports.try_reserve(listener.id.at, &listener.claim)?;
        let (id, claim) = (listener.id, listener.claim);
        self.listeners
            .push_reserved(&listener_key(id.at.addr, id.port), listener);
        self.conns.ports.take(id.at, id.port, &claim, Holder::Listener);
        self.conns.ports.release(id.at, id.port, &claim, Holder::Bound);
        Ok(())
    }
}

/// Every TCP table, under one lock.
static TCP_CONNECTIONS: Mutex<TcpTables> = Mutex::new(TcpTables::new());

/// The RFC 6528 key for initial sequence numbers (`tcp_ident::IsnKey`).
static ISN_KEY: super::tcp_ident::IsnKey = super::tcp_ident::IsnKey::new();

/// The kernel's random pool, as `tcp_ident` draws from it.
struct KernelPool;

impl super::tcp_ident::Pool for KernelPool {
    fn fill(&self, out: &mut [u8]) -> bool {
        let ready = crate::random::is_ready();
        crate::random::fill(out);
        ready
    }
}

fn with_tcp<R>(f: impl FnOnce(&mut TcpTables) -> R) -> R {
    let guard = super::net_lock_guard();
    let mut tables = TCP_CONNECTIONS.lock();
    let result = f(&mut tables);
    let signs = signature::take_added();
    drop(tables);
    drop(guard);
    if signs {
        signature::send_waiting();
    }
    result
}

pub(crate) fn with_tcp_connections<R>(f: impl FnOnce(&mut ConnTable) -> R) -> R {
    with_tcp(|tables| f(&mut tables.conns))
}

/// Connections or listeners looked at per hold of the table. Nothing caps how many
/// there are, and the lock keeps interrupts out on ARM64.
const AT_ONCE: usize = 64;

/// The part of a table of `len` entries that a hold looks at, when the holds
/// before it have looked at the entries from `end` on.
fn swept(end: usize, len: usize) -> core::ops::Range<usize> {
    let end = end.min(len);
    end.saturating_sub(AT_ONCE)..end
}

/// `/proc/net/tcp_stats`: transmit-side counters since boot, one `name: value` line each.
/// `retransmit_timeouts` counts timer expiries, those of a peer that went away
/// included, as Linux's TCPTimeouts does. `syn_retransmits` are the ones of a
/// handshake, after a timeout or the end of an older connection (`begin_again`), and `timeout_aborts` the connections they ended (TCPSynRetrans and
/// TCPAbortOnTimeout there), and `time_wait_overflows` is TCPTimeWaitOverflow. `retransmitted_segments` counts the
/// segments actually sent again, with the share of fast retransmits, partial-ACK
/// repairs, holes SACK blocks show, tail probes, and resends after a timeout;
/// `fast_recoveries` counts recoveries begun.
/// The receive-path lines count data segments off the wire, the receive units
/// TCP processed, readable notices to sockets, reads that took data, and pure ACKs.
pub fn proc_net_tcp_stats() -> Result<alloc::string::String, i32> {
    use core::fmt::Write;
    let counters = [
        ("retransmit_timeouts", &TX_RETRANSMIT_TIMEOUTS),
        ("retransmitted_segments", &TX_RETRANSMITTED_SEGMENTS),
        ("fast_retransmits", &TX_FAST_RETRANSMITS),
        ("partial_ack_retransmits", &TX_PARTIAL_ACK_RETRANSMITS),
        ("sack_retransmits", &TX_SACK_RETRANSMITS),
        ("tail_probes", &TX_TAIL_PROBES),
        ("timeout_retransmits", &TX_TIMEOUT_RETRANSMITS),
        ("syn_retransmits", &TX_SYN_RETRANSMITS),
        ("window_probes", &TX_WINDOW_PROBES),
        ("timeout_aborts", &TIMEOUT_ABORTS),
        ("time_wait_overflows", &TIME_WAIT_OVERFLOWS),
        ("fast_recoveries", &TX_FAST_RECOVERIES),
        ("offload_batches", &TX_OFFLOAD_BATCHES),
        ("offload_segments", &TX_OFFLOAD_SEGMENTS),
        ("rx_admission_drops", &RX_ADMISSION_DROPS),
        ("rx_data_segments", &RX_DATA_SEGMENTS),
        ("rx_units", &RX_UNITS),
        ("rx_reader_notices", &RX_READER_NOTICES),
        ("recv_reads", &RX_RECV_READS),
        ("acks_sent", &TX_PURE_ACKS),
        ("signatures_refused", &signature::REFUSED),
    ];
    let mut text = alloc::string::String::new();
    // Each line is a key, ": ", up to 20 decimal digits, and a newline.
    let size = counters.iter().map(|(name, _)| name.len() + 23).sum();
    text.try_reserve_exact(size).map_err(|_| ENOMEM)?;
    for (name, counter) in counters {
        let _ = writeln!(text, "{name}: {}", counter.load(Ordering::Relaxed));
    }
    Ok(text)
}

/// A connection's sender as congestion control and loss recovery see it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SenderInfo {
    /// The sender's maximum segment size.
    pub smss: u32,
    /// The congestion window and slow-start threshold, in bytes.
    pub cwnd: u32,
    pub ssthresh: u32,
    /// In fast recovery.
    pub in_recovery: bool,
    /// RFC 6582's `recover`, while it guards recovery entry.
    pub recover: Option<u32>,
    /// Duplicate ACKs counted since the cumulative ACK last moved.
    pub dupacks: u32,
    pub send_unack: u32,
    pub send_next: u32,
    /// The highest sequence number sent, plus one.
    pub send_max: u32,
    /// The peer's window in bytes, scaled as negotiated.
    pub send_window: u32,
    /// The retransmission timeout, and when its timer fires (0 when stopped).
    pub rto_ms: u64,
    pub rtx_deadline_ms: u64,
}

/// The sender state of the connection `conn_id`, for diagnostics.
pub fn tcp_sender_info(conn_id: &ConnectionId) -> Option<SenderInfo> {
    with_tcp_connections(|connections| {
        connections.get(conn_id).map(|conn| SenderInfo {
            smss: u32::from(conn.mss),
            cwnd: conn.cc.cwnd(),
            ssthresh: conn.cc.ssthresh(),
            in_recovery: conn.recovery.active(),
            recover: conn.recovery.recover(),
            dupacks: conn.recovery.dupacks(),
            send_unack: conn.send_unack,
            send_next: conn.send_next,
            send_max: conn.send_max,
            send_window: conn.send_window,
            rto_ms: conn.rto_ms,
            rtx_deadline_ms: conn.rtx_deadline_ms,
        })
    })
}

/// A socket as a list has it: its row, itself, and what it tells of itself (`tcp/info.rs`)
/// if that is wanted, but for one in TIME_WAIT that its socket has left.
pub type Listed = (Inet, Option<Weak<Socket>>, Option<info::Info>);

/// The AF_INET sockets, or with `v6` the AF_INET6 ones, those that carry IPv4
/// included, each with its owner: the listeners, then the connections. A
/// listener has the connections that wait for accept as what it received, and its
/// backlog as what it is to send. Snapshot weak references under
/// TCP_CONNECTIONS, then upgrade outside it. Dropping the last socket can reenter
/// the TCP tables.
pub fn rows(v6: bool) -> Result<impl Iterator<Item = (Inet, Option<Weak<Socket>>)>, i32> {
    let list = List::new(v6, false);
    let (mut listeners, mut connections) = (Vec::new(), Vec::new());
    // A connection leaves the second of the tables for the third, never the
    // other way.
    for table in 0..3 {
        let found = if table == 0 { &mut listeners } else { &mut connections };
        let mut end = usize::MAX;
        while end != 0 {
            found.try_reserve(AT_ONCE).map_err(|_| ENOMEM)?;
            end = with_tcp(|tables| list.sweep(tables, table, end, |_, number, listed| found.push((number, listed))));
        }
    }
    for found in [&mut listeners, &mut connections] {
        found.sort_unstable_by_key(|(number, _)| *number);
        found.dedup_by_key(|(number, _)| *number);
    }
    Ok(listeners.into_iter().chain(connections).map(|(_, (row, owner, _))| (row, owner)))
}

/// What /proc/net/sockstat and sockstat6 say of TCP, by the rows of its tables.
#[derive(Default)]
pub struct Tallies {
    /// Those of IPv4, and of IPv6, that listen or have a peer.
    pub in_use: [usize; 2],
    /// Connections whose socket is closed already, and those in TIME_WAIT.
    pub orphans: usize,
    pub waiting: usize,
    /// Bytes that wait for the peer or for the reader.
    pub queued: usize,
}

pub fn tallies() -> Result<Tallies, i32> {
    const TIME_WAIT: u8 = 6;
    let mut tallies = Tallies::default();
    for v6 in [false, true] {
        for (row, _) in rows(v6)? {
            if row.state == TIME_WAIT {
                tallies.waiting += 1;
                continue;
            }
            tallies.in_use[usize::from(v6)] += 1;
            tallies.orphans += usize::from(row.orphaned);
            if row.state != LISTEN {
                tallies.queued += row.tx + row.rx;
            }
        }
    }
    Ok(tallies)
}

/// A list of the sockets of a family that is made in parts, in the order of `rows`'s
/// tables and each of them from its end. Of what does not change meanwhile nothing is
/// missed, and one that moved can be there twice. Each part ends nearer to the last
/// table's start, whatever changes, so there is a last one.
pub struct List {
    v6: bool,
    info: bool,
    /// What the next listener and the next connection will have for numbers when it
    /// begins. One made since is left out: it can have the addresses, or the socket, of
    /// one that was found before it ended.
    next_listener: u64,
    next_connection: u64,
}

impl List {
    /// Where it begins: a table, and the end of what is still to be looked at there.
    pub const START: (usize, usize) = (0, usize::MAX);

    /// With `info`, each tells of itself.
    pub fn new(v6: bool, info: bool) -> Self {
        // Both before the first hold: a listener that was found can be disconnected
        // and connect before the connections are read, and has one row all the same.
        let next_listener = NEXT_LISTENER_ID.load(Ordering::Acquire);
        let next_connection = NEXT_CONNECTION.load(Ordering::Acquire);
        Self { v6, info, next_listener, next_connection }
    }

    /// The sockets that one hold of the tables finds before `place`, the last one first
    /// and each with its own place, and where the next part begins.
    pub fn part(
        &self,
        (table, end): (usize, usize),
    ) -> Result<(Vec<((usize, usize), Listed)>, Option<(usize, usize)>), i32> {
        let mut found = Vec::new();
        found.try_reserve_exact(AT_ONCE).map_err(|_| ENOMEM)?;
        let start = with_tcp(|tables| self.sweep(tables, table, end, |at, _, listed| found.push(((table, at), listed))));
        found.reverse();
        let next = if start != 0 { Some((table, start)) } else { Some((table + 1, usize::MAX)).filter(|_| table < 2) };
        Ok((found, next))
    }

    /// Tell `found` what one hold finds in a part of a table (`swept`): the place, the
    /// number, and the socket of each. Returns where the part starts. A removal between
    /// two holds moves only the last entry of a table, and only down: none is missed,
    /// though one that moved, there or to the next table, is found again.
    fn sweep(
        &self,
        tables: &TcpTables,
        table: usize,
        end: usize,
        mut found: impl FnMut(usize, u64, Listed),
    ) -> usize {
        let now = now_ms();
        let conns = &tables.conns;
        let part = match table {
            0 => swept(end, tables.listeners.len()),
            1 => swept(end, conns.established.len()),
            _ => swept(end, conns.waiting.table.len()),
        };
        for at in part.clone() {
            let listed = match table {
                0 => {
                    let listener = tables.listeners.get(at);
                    let wanted = listener.v6_socket == self.v6 && listener.id.generation < self.next_listener;
                    let info = || self.info.then(|| info::of_listener(listener));
                    wanted.then(|| (listener.id.generation, (listener.row(), listener.owner.clone(), info())))
                }
                1 => {
                    let conn = conns.established.get(at);
                    let info = || self.info.then(|| conn.info());
                    conn.row(self.v6, now)
                        .filter(|(number, _)| *number < self.next_connection)
                        .map(|(number, (row, owner))| (number, (row, owner, info())))
                }
                _ => {
                    let waiting = conns.waiting.table.get(at);
                    let left = waiting.end_ms().saturating_sub(now);
                    let wanted = left != 0 && waiting.v6_socket == self.v6 && waiting.number < self.next_connection;
                    wanted.then(|| (waiting.number, (row(&waiting.id(), 6, 3, left), None, None)))
                }
            };
            if let Some((number, listed)) = listed {
                found(at, number, listed);
            }
        }
        part.start
    }
}

/// The listener or the connection of a socket of this family with these ends, in the
/// same words as a list's, and the number of this one, which no other has. A listener's
/// peer has port 0.
pub fn find(
    v6: bool,
    (local_ip, local_port): (Ip, u16),
    (remote_ip, remote_port): (Ip, u16),
) -> Option<(u64, Listed)> {
    with_tcp(|tables| {
        if remote_port == 0 {
            let mut listeners = tables.listeners.candidates(&listener_key(local_ip, local_port));
            let (_, listener) = listeners.find(|(_, one)| {
                one.v6_socket == v6 && (one.id.at.addr, one.id.port) == (local_ip, local_port)
            })?;
            let listed = (listener.row(), listener.owner.clone(), Some(info::of_listener(listener)));
            return Some((listener.id.generation, listed));
        }
        let (id, now) = (ConnectionId { local_ip, local_port, remote_ip, remote_port }, now_ms());
        if let Some(conn) = tables.conns.get(&id) {
            let (number, (row, owner)) = conn.row(v6, now)?;
            return Some((number, (row, owner, Some(conn.info()))));
        }
        let waiting = tables.conns.waiting_position(&id).map(|at| tables.conns.waiting.table.get(at))?;
        let left = waiting.end_ms().saturating_sub(now);
        (waiting.v6_socket == v6).then(|| (waiting.number, (row(&id, 6, 3, left), None, None)))
    })
}

/// End the connection with the number that `find` gave at once, as SOCK_DESTROY of
/// sock_diag(7) asks: the peer hears a reset, and its program here ECONNABORTED. False when
/// it is gone, also when another one has its ends now.
pub fn tcp_abort(id: &ConnectionId, number: u64) -> bool {
    let (ended, notice) = with_tcp_connections(|connections| {
        if let Some(mut conn) = connections.get_mut(id).filter(|conn| conn.incarnation == number) {
            if !matches!(conn.state, TcpState::SynSent | TcpState::TimeWait | TcpState::Closed) {
                conn.send_reset();
            }
            conn.error = Some(ECONNABORTED);
            conn.close_now();
            return (true, take_notice(&mut conn));
        }
        let at = connections.waiting_position(id).filter(|&at| connections.waiting.table.get(at).number == number);
        at.map_or((false, None), |at| {
            connections.end_wait_at(at);
            (true, None)
        })
    });
    if let Some(notice) = notice {
        notice.deliver();
    }
    super::drain_loopback_queue();
    ended
}

/// A connection's row without data, whose timer runs out in `left` milliseconds.
fn row(id: &ConnectionId, state: u8, timer: u8, left: u64) -> Inet {
    let peer = (id.remote_ip, id.remote_port);
    // In USER_HZ (100, as in procfs pid_stat).
    Inet { peer, timer, ticks: left / 10, ..Inet::new((id.local_ip, id.local_port), state) }
}

impl TcpConnection {
    /// Its number, and its row and owner in `rows`.
    fn row(&self, v6: bool, now: u64) -> Option<(u64, (Inet, Option<Weak<Socket>>))> {
        if self.v6_socket != v6 || self.expired(now) {
            return None;
        }
        if self.state == TcpState::Closed {
            return None;
        }
        let state = self.state.number();
        // kdoc networking/proc_net_tcp timer_active.
        let deadline = self.next_deadline();
        let timer = match deadline {
            _ if self.state == TcpState::TimeWait => 3,
            None => 0,
            Some(d) if d == self.rtx_deadline_ms => {
                if self.send_window == 0 && self.tx_buffer.len() > self.tx_sent { 4 } else { 1 }
            }
            Some(_) => 2,
        };
        let row = row(&self.id, state, timer, deadline.unwrap_or(0).saturating_sub(now));
        let shut = u8::from(self.recv_shutdown || self.peer_fin) | u8::from(self.send_shutdown) << 1;
        let row = Inet {
            tx: self.tx_buffer.len(), rx: self.rx_len(), retries: self.retries, probes: self.probes, shut,
            orphaned: self.orphaned, ..row
        };
        Some((self.incarnation, (row, self.owner.clone())))
    }

    /// The queues of the table that it belongs in.
    fn wants_places(&self) -> [bool; CHILDREN] {
        [self.output_due, self.signal_owed, self.pending_rx.len() != 0]
    }
}

/// The user, as a reader in `reader` reads it, and the inode of a row's socket.
/// Half-open children and orphaned TIME_WAIT records have none.
pub fn owned_by(owner: Option<Weak<Socket>>, reader: &crate::process::user_ns::UserNs) -> (u32, u64) {
    owner.and_then(|w| w.upgrade()).map_or((0, 0), |s| (reader.uid(s.common.uid), s.common.ino()))
}

/// proc_pid_net(5). A listener's backlog is not there, as on Linux.
pub fn proc_net_tcp(v6: bool) -> Result<alloc::string::String, i32> {
    use super::socket_rows::heading;
    let mut text = alloc::string::String::new();
    text.try_reserve(heading(v6).len()).map_err(|_| ENOMEM)?;
    text.push_str(heading(v6));
    let reader = crate::process::namespaces::user_ns();
    for (slot, (row, owner)) in rows(v6)?.enumerate() {
        let row = if row.state == LISTEN { Inet { tx: 0, ..row } } else { row };
        let (uid, ino) = owned_by(owner, &reader);
        row.append(&mut text, slot, uid, ino, v6)?;
    }
    Ok(text)
}

/// Take `addr`:`port` for a socket that binds it: EADDRINUSE when another
/// socket holds it (`Ports::conflict`), ENOMEM when there is no
/// memory to record it.
pub fn tcp_bind_port(at: impl Into<Bound>, port: u16, claim: impl Into<Claim>) -> Result<(), i32> {
    let claim = claim.into();
    bind_port(at.into(), port, claim, &claim)
}

/// `tcp_bind_port`, sharing the port as far as `sharing` allows.
fn bind_port(at: Bound, port: u16, claim: Claim, sharing: &Claim) -> Result<(), i32> {
    loop {
        let bound = with_tcp_connections(|connections| {
            // Those whose time is up have not kept the port, though their timer has yet
            // to run. If there are more than one hold ends, the next goes on.
            let more = connections.end_waiting(now_ms()) == AT_ONCE;
            if connections.ports.conflict(at, port, sharing) {
                return (!more).then_some(Err(EADDRINUSE));
            }
            Some(connections.ports.try_reserve(at, &claim).map(|()| {
                connections.ports.take(at, port, &claim, Holder::Bound);
            }))
        });
        if let Some(bound) = bound {
            return bound;
        }
    }
}

/// Give back a port `tcp_bind_port` or `tcp_bind_ephemeral` took at `at` with
/// `claim`: its socket closed without listening or connecting.
pub fn tcp_unbind_port(at: impl Into<Bound>, port: u16, claim: impl Into<Claim>) {
    let (at, claim) = (at.into(), claim.into());
    with_tcp_connections(|connections| {
        connections.ports.release(at, port, &claim, Holder::Bound);
        connections.note_size();
    });
}

/// Bind an unbound socket at `at` to a free port from the ephemeral range,
/// as connect and listen do for a socket that has not been bound. The search
/// starts at a random port (RFC 6056 Algorithm 1, `tcp_ident`). EADDRINUSE
/// when the search finds the range's 28,232 ports taken; connect reports that as Linux does,
/// with EADDRNOTAVAIL. The port is one no socket holds; `claim` decides who may
/// share it afterwards.
pub fn tcp_bind_ephemeral(at: impl Into<Bound>, claim: impl Into<Claim>) -> Result<u16, i32> {
    let (at, claim) = (at.into(), claim.into());
    let unused = |start| with_tcp_connections(|connections| connections.ports.unused(start));
    let bound = super::tcp_ident::bind_ephemeral(&KernelPool, unused, |candidate| {
        match bind_port(at, candidate, claim, &Claim::default()) {
            Ok(()) => Ok(true),
            Err(EADDRINUSE) => Ok(false),
            Err(error) => Err(error),
        }
    })?;
    bound.ok_or(EADDRINUSE)
}

/// What a socket's options mean for its connection.
#[derive(Clone, Copy)]
pub struct ConnOptions {
    /// SO_RCVBUF and SO_SNDBUF as they report, Linux's doubled values, of
    /// which half carries data.
    pub rcvbuf: usize,
    pub sndbuf: usize,
    pub keepalive: Option<Keepalive>,
    pub nodelay: bool,
    pub cork: bool,
    /// TCP_NODELAY was just turned on, which sends even what a cork holds
    /// (tcp(7)).
    pub push: bool,
    pub reuse: bool,
    pub device: Option<Link>,
    pub fields: IpFields,
    pub oobinline: bool,
    /// The socket has an owner that SIGURG goes to.
    pub signals_urgent: bool,
}

/// Apply the socket's options. True if enabling NODELAY or taking the cork out
/// (tcp(7): "queued partial frames are sent when the option is cleared again")
/// ran queued output, and the caller should drain any resulting loopback packets
/// after releasing its locks.
pub fn tcp_set_options(conn_id: &ConnectionId, options: impl FnOnce() -> ConnOptions) -> bool {
    with_tcp_connections(|connections| {
        let Some(mut conn) = connections.get_mut(conn_id) else {
            return false;
        };
        // Read under the table lock: an older setter must never apply a
        // snapshot after a newer setter has updated this connection.
        let options = options();
        conn.set_buffer_sizes(options.rcvbuf / 2, options.sndbuf / 2);
        update_window(&mut conn);
        conn.claim.reuse = options.reuse;
        conn.claim.device = options.device;
        let zone = wire::zone(conn.id.remote_ip, conn.marks.wish.by);
        let mut fields = options.fields;
        fields.wish.by = fields.wish.by.or(zone);
        conn.marks = fields.to(conn.id.local_ip, conn.id.remote_ip);
        // As with the interface's MTU, a larger one is for later connections.
        let most = options.fields.most_mss(conn.id.remote_ip);
        conn.mss = conn.mss.min(conn.beside_options(most));
        conn.signals_urgent = options.signals_urgent;
        if options.oobinline != conn.oobinline {
            conn.oobinline = options.oobinline;
            if !conn.rx_is_empty() {
                wake_connection_readers(&mut conn);
            }
        }
        if options.keepalive.is_some() && conn.keepalive.is_none() {
            // Linux starts the keepalive time when the option is turned on.
            conn.restart_keepalive();
        }
        conn.keepalive = options.keepalive;
        let flush = conn.has_output()
            && (options.nodelay && !conn.nodelay || conn.cork && (!options.cork || options.push));
        conn.nodelay = options.nodelay;
        conn.cork = options.cork;
        if !conn.cork {
            conn.cork_deadline_ms = None;
        }
        if flush {
            conn.push_held();
        }
        flush
    })
}

/// Options inherited when the listener's handshake created this connection.
pub fn tcp_inherited_options(conn_id: &ConnectionId) -> Option<(Marks, usize, Option<Arc<Key>>)> {
    with_tcp_connections(|connections| {
        connections.get(conn_id).map(|conn| (conn.marks, conn.rcv_cap * 2, conn.key.clone()))
    })
}

/// The owner has other `keys`. Those of the connection's segments that are under way have
/// the signature that they left with.
pub fn tcp_set_keys(conn_id: &ConnectionId, keys: Option<&Arc<Keys>>) {
    let key = Keys::find(keys, conn_id.remote_ip);
    let _old = with_tcp_connections(|connections| {
        let mut conn = connections.get_mut(conn_id)?;
        let old = core::mem::replace(&mut conn.key, key);
        // Before the peer's SYN, `take_peer_syn` still has to see to it.
        if old.is_none() && conn.key.is_some() && conn.state != TcpState::SynSent {
            let mss = conn.beside_options(conn.mss);
            conn.cut_to(mss);
        }
        old
    });
}

/// The keys of a listener for the peers to come.
pub fn tcp_set_listener_keys(id: ListenerId, keys: Option<Arc<Keys>>) {
    let _old = with_tcp(|tables| core::mem::replace(&mut tables.listener(id)?.keys, keys));
}

/// What poll reports for a connection, in the bits of `ipc::poll::events`:
/// POLLIN when a receive would return at once and POLLOUT when a send would,
/// with data, the end, or an error (poll(2)). None when the table no longer
/// holds the connection.
pub fn tcp_readiness(conn_id: &ConnectionId) -> Option<u16> {
    use crate::ipc::poll::events::*;
    with_tcp_connections(|connections| {
        let mut conn = connections.get_mut(conn_id)?;
        let closed = conn.state == TcpState::Closed;
        let receive_ended = conn.peer_fin || conn.recv_shutdown || closed;
        let send_ended = conn.send_shutdown || closed;
        let mut events = 0;
        if conn.rx_reader == 0 && (receive_ended || !conn.rx_is_empty()) {
            events |= POLLIN;
        }
        if conn.urgent.is_some_and(|urgent| !urgent.taken) {
            events |= POLLPRI;
        }
        if send_ended || conn.send_ready() {
            events |= POLLOUT;
        }
        if receive_ended {
            events |= POLLRDHUP;
            if send_ended {
                events |= POLLHUP;
            }
        }
        if conn.error.is_some() {
            events |= POLLERR;
        }
        Some(events as u16)
    })
}

/// True when a connection has finished its handshake and has not been reset:
/// it has a peer to name.
pub fn tcp_has_peer(conn_id: &ConnectionId) -> bool {
    with_tcp_connections(|connections| {
        connections.get(conn_id).is_some_and(|conn| {
            !matches!(
                conn.state,
                TcpState::SynSent | TcpState::SynReceived | TcpState::Closed | TcpState::Listen
            )
        })
    })
}

/// True when a socket without SO_REUSEADDR may not bind `port` on any address.
pub fn tcp_port_in_use(port: u16, claim: impl Into<Claim>) -> bool {
    let claim = claim.into();
    with_tcp_connections(|connections| connections.ports.conflict(Ip::ANY_V4.into(), port, &claim))
}

/// The initial sequence number for a connection on `id` (RFC 6528): the keyed
/// hash of its 4-tuple plus the 4-microsecond clock (`tcp_ident::IsnKey`).
pub fn generate_isn(id: &ConnectionId) -> u32 {
    let (secs, nanos) = crate::time::get_monotonic_time_ns();
    let now_us = secs.saturating_mul(1_000_000).saturating_add(nanos / 1_000);
    ISN_KEY.isn(&KernelPool, tuple_key(id).bytes(), now_us)
}

/// A socket to wake once the TCP tables are released. A reset's errno is
/// already its SO_ERROR: `take_notice` stores it under the table lock, so that
/// no one sees the connection closed before the error is there to read.
pub(crate) struct Notice {
    socket: Arc<Socket>,
    changed: u8,
}

impl Notice {
    /// Wake the socket's waiters, telling edge-triggered epoll which side
    /// changed. Thread or softirq context, with no TCP lock held: dropping the
    /// reference here may release the socket, whose release takes the TCP lock.
    fn deliver(self) {
        if self.changed & CHANGED_RX != 0 {
            RX_READER_NOTICES.fetch_add(1, Ordering::Relaxed);
        }
        match self.changed {
            CHANGED_RX => self.socket.common.notify_readable(),
            CHANGED_TX => self.socket.common.notify_writable(),
            _ => self.socket.common.notify(),
        }
    }
}

/// A connection change that can make its socket readable: data, a FIN, a
/// connection ready for accept.
const CHANGED_RX: u8 = 1;
/// A change that can make it writable: send space freed.
const CHANGED_TX: u8 = 2;
/// A change of state, which can do both.
const CHANGED_ANY: u8 = CHANGED_RX | CHANGED_TX;

/// The notice a connection owes its socket, if a change is pending: to its
/// owner, or, for a child accept has not taken, to the listener once accept
/// can take it. Called with the table lock held; the returned reference must
/// leave the lock before it is dropped.
fn take_notice(conn: &mut TcpConnection) -> Option<Notice> {
    let changed = conn.notify_pending;
    if changed == 0 {
        return None;
    }
    if let Some(owner) = conn.owner.as_ref() {
        conn.notify_pending = 0;
        let socket = owner.upgrade()?;
        if let Some(error) = conn.error.take() {
            socket.common.set_error(error);
        }
        return Some(Notice { socket, changed });
    }
    if conn.parent.is_some() && conn.acceptable() {
        conn.notify_pending = 0;
        let socket = conn.parent_owner.as_ref()?.upgrade()?;
        // A connection ready for accept is input to the listener.
        return Some(Notice {
            socket,
            changed: CHANGED_RX,
        });
    }
    None
}

/// Run `f` on a connection, then deliver the notice its socket is owed.
fn with_connection_notify<R>(
    conn_id: &ConnectionId,
    f: impl FnOnce(&mut TcpConnection) -> R,
) -> Option<R> {
    let (result, notice) = with_tcp_connections(|connections| {
        let mut conn = connections.get_mut(conn_id)?;
        let result = f(&mut conn);
        Some((result, take_notice(&mut conn)))
    })?;
    if let Some(notice) = notice {
        notice.deliver();
    }
    Some(result)
}

/// Tie a connection to the socket that carries it: from now on the socket's
/// wait queue hears of its changes and its SO_ERROR of its resets. A reset that
/// came before is handed over at once.
pub fn tcp_set_owner(conn_id: &ConnectionId, owner: Weak<Socket>) {
    let v6_socket = is_v6(&owner);
    with_connection_notify(conn_id, |conn| {
        conn.v6_socket = v6_socket;
        conn.owner = Some(owner);
        conn.notify_pending = CHANGED_ANY;
    });
}

/// Tie a listener to its socket, which hears when a connection is ready.
pub fn tcp_set_listener_owner(id: ListenerId, owner: Weak<Socket>) {
    with_tcp(|tables| {
        if let Some(listener) = tables.listener(id) {
            listener.owner = Some(owner);
        }
    });
}

/// An ICMP or ICMPv6 error came for a segment this host sent on `id` whose sequence
/// number was `seq`: `errno`. It ends an attempt to connect, so that a
/// program can go on to another address. An open connection goes on, as RFC
/// 9293 section 3.9.2.2 has it, and its timer decides.
pub(crate) fn handle_unreachable(id: &ConnectionId, seq: u32, errno: i32) {
    with_connection_notify(id, |conn| {
        if conn.state == TcpState::SynSent && seq == conn.send_initial {
            conn.error = Some(errno);
            conn.close_now();
        }
    });
}

/// Resegment outstanding data when an ICMP report confirms a smaller path MTU.
/// True when a connection accepted the reduction, so the caller records it as
/// the path's estimate.
pub(crate) fn handle_path_mtu(quote: TcpMtuQuote) -> bool {
    let id = ConnectionId {
        local_ip: quote.src,
        local_port: quote.src_port,
        remote_ip: quote.dst,
        remote_port: quote.dst_port,
    };
    with_tcp_connections(|connections| {
        let Some(mut conn) = connections.get_mut(&id) else {
            return false;
        };
        let sent = conn.send_max.wrapping_sub(conn.send_unack) as usize;
        let outstanding = conn.tx_buffer.len().min(sent);
        let Some(mss) = quote.smaller_mss(conn.options_beside_data(), conn.mss, conn.send_unack, outstanding) else {
            return false;
        };

        conn.resegment(mss);
        true
    })
}

/// Cut what connections send to fit `link`, whose MTU is now `mtu`.
pub(crate) fn limit_mss(link: Link, mtu: u16) {
    limit_connections(|id, wish| wire::mss_limit(link, mtu, id.local_ip, id.remote_ip, wish));
}

/// The same for the connections with other hosts, once a route or a rule changed.
pub(crate) fn limit_to_ways() {
    limit_connections(|id, wish| wire::way_mss_limit(id.local_ip, id.remote_ip, wish));
}

/// The same for the connections within this host, once `lo`'s MTU is `mtu`.
pub(crate) fn limit_loopback_mss(mtu: u32) {
    limit_connections(|id, wish| wire::loopback_mss_limit(mtu, id.local_ip, id.remote_ip, wish));
}

/// Go over all connections, a few per hold, for an administrator who changed the MTU.
fn limit_connections(limit: impl Fn(&ConnectionId, Wish) -> Option<u16>) {
    let mut end = usize::MAX;
    while end != 0 {
        end = with_tcp_connections(|connections| {
            let part = swept(end, connections.established.len());
            for at in part.clone().rev() {
                let mut conn = connections.hold(at);
                let limit = limit(&conn.id, conn.marks.wish).map(|limit| conn.beside_options(limit));
                if let Some(mss) = limit.filter(|limit| conn.mss > *limit) {
                    conn.cut_to(mss);
                }
            }
            part.start
        });
    }
    drain_deferred_tx();
}

/// The counters /proc/net/snmp takes from TCP's own state.
pub(crate) fn snmp_counters() -> counters::Tcp {
    counters::Tcp {
        rto_min_ms: RTO_MIN_MS,
        rto_max_ms: RTO_MAX_MS,
        established: with_tcp_connections(|connections| connections.open) as u64,
        retransmitted: TX_RETRANSMITTED_SEGMENTS.load(Ordering::Relaxed),
    }
}

/// A driver's borrowed byte slice must be copied before it can enter TCP's
/// stream queues. With an owned DMA frame, take subranges of its references.
enum Inbound<'a> {
    Borrowed(&'a [u8]),
    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
    Owned {
        data: &'a Fragments,
        offset: usize,
        len: usize,
        replenished: bool,
    },
}

impl Inbound<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Borrowed(bytes) => bytes.len(),
            #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
            Self::Owned { len, .. } => *len,
        }
    }

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Give `take` the bytes, in pieces.
    fn each(&self, mut take: impl FnMut(&[u8])) {
        match self {
            Self::Borrowed(bytes) => take(bytes),
            #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
            Self::Owned { data, offset, len, .. } => {
                data.ranges(*offset, *len).for_each(|(piece, range)| take(&piece.bytes()[range]));
            }
        }
    }

    /// How many fragments a connection whose budget is `most` may hold of
    /// what this segment is kept in.
    fn retention_limit(&self, most: usize) -> usize {
        match self {
            #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
            Self::Owned { replenished: true, .. } => most,
            _ => most.min(copy_rx_frames().capacity() / 2),
        }
    }

    fn retain(
        &self,
        offset: usize,
        len: usize,
        progress: Option<(u64, usize)>,
    ) -> Result<Fragments, ()> {
        match self {
            Self::Borrowed(bytes) => copy_rx_fragments(len, progress, |at, out| {
                out.copy_from_slice(&bytes[offset + at..offset + at + out.len()]);
            }),
            #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
            Self::Owned {
                data,
                offset: start,
                replenished,
                ..
            } => {
                let offset = start + offset;
                if *replenished {
                    data.try_slice(offset, len)
                } else {
                    // The driver still owns these frames. Keep TCP data in
                    // the copy pool while the driver reposts its own storage.
                    copy_rx_fragments(len, progress, |at, out| {
                        data.copy_range_to(offset + at, out);
                    })
                }
            }
        }
    }
}

fn copy_rx_fragments(
    len: usize,
    progress: Option<(u64, usize)>,
    mut copy: impl FnMut(usize, &mut [u8]),
) -> Result<Fragments, ()> {
    if len.div_ceil(FRAME_SIZE) > MAX_FRAGMENTS {
        return Err(());
    }
    let mut fragments = Fragments::new();
    for offset in (0..len).step_by(FRAME_SIZE) {
        let size = (len - offset).min(FRAME_SIZE);
        let mut frame = copy_rx_frames()
            .take()
            .or_else(|| progress.and_then(|(owner, limit)| copy_rx_frames().take_progress(owner, limit)))
            .ok_or(())?;
        copy(offset, &mut frame.writable()[..size]);
        fragments.try_push(frame.into_fragment(0..size))?;
    }
    Ok(fragments)
}

/// A TCP segment can arrive in a borrowed buffer or as a range of DMA-owned
/// fragments that the driver pins for the duration of this call.
pub enum TcpInput<'a> {
    Borrowed(&'a [u8]),
    #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
    Owned {
        data: &'a Fragments,
        offset: usize,
        len: usize,
        replenished: bool,
    },
}

impl<'a> From<&'a [u8]> for TcpInput<'a> {
    fn from(bytes: &'a [u8]) -> Self {
        Self::Borrowed(bytes)
    }
}

/// One segment from the wire, processed on its own: its readable notice goes
/// out at once. The virtio-net MMIO receive path joins segments first
/// (`RxBatch`).
pub fn handle_tcp<'a>(ip: impl Into<Arrived>, data: impl Into<TcpInput<'a>>) {
    let ip = ip.into();
    let Some((header, payload)) = parse_input(&ip, data.into()) else {
        return;
    };
    handle_segment(&ip, &header, &payload, 1, |_| false);
}

/// Check a segment's checksum (RFC 9293 3.1) and parse its header. A segment
/// carrying data counts as one off the wire.
fn parse_input<'a>(ip: &Arrived, data: TcpInput<'a>) -> Option<(TcpHeader, Inbound<'a>)> {
    counters::count(Mib::TcpInSegs);
    let parsed = check_input(ip, data);
    if parsed.is_none() {
        counters::count(Mib::TcpInErrs);
    }
    parsed
}

fn check_input<'a>(ip: &Arrived, data: TcpInput<'a>) -> Option<(TcpHeader, Inbound<'a>)> {
    let (header, payload) = match data {
        TcpInput::Borrowed(data) => {
            if tcp_checksum(ip.src, ip.dst, data) != 0 {
                RX_CHECKSUM_REJECTED.fetch_add(1, Ordering::Relaxed);
                counters::count(Mib::TcpInCsumErrors);
                return None;
            }
            let (header, payload) = TcpHeader::parse(data)?;
            (header, Inbound::Borrowed(payload))
        }
        #[cfg(any(target_arch = "aarch64", not(target_os = "none")))]
        TcpInput::Owned {
            data,
            offset,
            len,
            replenished,
        } => {
            let mut chunks = data
                .ranges(offset, len)
                .map(|(piece, range)| &piece.bytes()[range]);
            let first = chunks.next();
            let seed = pseudo_header_sum(ip.src, ip.dst, len);
            if checksum_fragments(seed, first.into_iter().chain(chunks)) != 0 {
                RX_CHECKSUM_REJECTED.fetch_add(1, Ordering::Relaxed);
                counters::count(Mib::TcpInCsumErrors);
                return None;
            }
            // The first buffer fits a TCP header of up to 60 bytes.
            let first = first?;
            let (header, tail) = TcpHeader::parse(first)?;
            let header_len = first.len() - tail.len();
            (
                header,
                Inbound::Owned {
                    data,
                    offset: offset + header_len,
                    len: len - header_len,
                    replenished,
                },
            )
        }
    };
    if !payload.is_empty() {
        RX_DATA_SEGMENTS.fetch_add(1, Ordering::Relaxed);
    }
    Some((header, payload))
}

/// Process a receive unit that came in as `ip` says: one checked segment, or
/// `segments` in-order segments joined into one (`RxBatch`). `defer` may take
/// the readable notice the connection then owes its socket, for delivery at
/// the end of the batch; when it declines, the notice goes out now.
fn handle_segment(
    ip: &Arrived,
    header: &TcpHeader,
    payload: &Inbound<'_>,
    segments: u32,
    defer: impl FnOnce(ConnectionId) -> bool,
) {
    let mut defer = Some(defer);
    if !payload.is_empty() {
        RX_UNITS.fetch_add(1, Ordering::Relaxed);
    }
    let Arrived { link, src: src_ip, dst } = *ip;
    let local_ip = wire::local_of(dst);
    let conn_id = ConnectionId {
        local_ip,
        local_port: header.dst_port,
        remote_ip: src_ip,
        remote_port: header.src_port,
    };

    // A connection takes the segment if one matches it, else a listener. An error is the key
    // that its signature has to be worked out with, if that is not the one `proven`.
    let mut take = |proven: Option<&Arc<Key>>| with_tcp(|tables| {
        let conns = &mut tables.conns;
        if let Some(index) = conns.position(&conn_id) {
            let conn = conns.established.get(index);
            if !conn.expired(now_ms()) {
                if !signature::check(conn.key.as_ref(), header, proven, || conn.is_far(header))? {
                    return Ok((None, true));
                }
                // While accept is behind, what would bring it one more is dropped,
                // as tcp(7) has it without tcp_abort_on_overflow: the peer sends its
                // data again, and its acknowledgment when our SYN+ACK comes again.
                if conn.accept_is_behind() && conn.would_be_acceptable(header, !payload.is_empty()) {
                    RX_ADMISSION_DROPS.fetch_add(1, Ordering::Relaxed);
                    return Ok((None, true));
                }
                if !conn.claim.takes_from(link) {
                    // Dropped without a reset, which would go to the real peer.
                    return Ok((None, true));
                }
                // Only a segment beyond a gap has a use for the others that have one.
                let (count, largest) = if payload.is_empty() || header.seq_num == conn.recv_next {
                    (0, None)
                } else {
                    conns.other_gaps(index)
                };
                let (conn, other) = conns.established.get_with_other_mut(index, largest);
                let others = receive::Others { count, largest: other.map(|other| &mut other.pending_rx) };
                handle_tcp_for_connection(conn, header, payload, segments, others);
                // A connection leaving the table owes its notice now.
                let expired = conn.expired(now_ms());
                let deferred = !expired && conn.notify_pending != 0 && defer.take().is_some_and(|defer| defer(conn_id));
                let notice = if deferred {
                    None
                } else {
                    take_notice(conn)
                };
                if let Some(largest) = largest {
                    conns.settle(largest);
                }
                conns.settle(index);
                return Ok((notice, true));
            }
            conns.remove_at(index);
        }
        let waiting = conns.waiting_position(&conn_id);
        let listener = tables.listener_for(&conn_id, link);
        let conns = &mut tables.conns;
        let mut after = None;
        if let Some(at) = waiting {
            let old = conns.waiting.table.get(at);
            if !old.claim.takes_from(link) {
                return Ok((None, true));
            }
            if listener.is_none() || !old.may_begin_again(header) {
                if !signature::check(old.key.as_ref(), header, proven, || old.is_far(header))? {
                    return Ok((None, true));
                }
                if let Some(gone) = conns.waiting.answer(at, header, payload.len(), now_ms()) {
                    conns.release(&gone.id(), &gone.claim);
                }
                return Ok((None, true));
            }
            after = Some(old.ack.seq);
        }
        let Some(index) = listener else {
            return Ok((None, false));
        };
        let key = Keys::find(tables.listeners.get(index).keys.as_ref(), src_ip);
        if signature::check(key.as_ref(), header, proven, || false)? {
            handle_listener_segment(tables, index, ip, header, after, key);
        }
        Ok((None, true))
    });
    // The key can change while nothing is held, so the second look is for the same one. If it
    // did, all of it is done over, once.
    let mut proven: Option<Arc<Key>> = None;
    let mut tries = 0..2;
    let (notice, listener_found) = loop {
        let key: Arc<Key> = match take(proven.as_ref()) {
            Ok(taken) => break taken,
            Err(key) => key,
        };
        if tries.next().is_none() || !signature::is_right(&key, ip, header, payload) {
            signature::REFUSED.fetch_add(1, Ordering::Relaxed);
            return;
        }
        proven = Some(key);
    };
    if let Some(notice) = notice {
        notice.deliver();
    }

    if listener_found {
        return;
    }

    // RFC 793 reset-generation rule: if an unmatched segment has RST set,
    // drop it silently; an RST must never be answered with another RST.
    if header.flags.rst {
        return;
    }

    // No connection and no listener - send RST
    send_rst(ip, header);
}

/// Handle a segment that arrived in SYN_SENT (RFC 9293 3.10.7.3).
fn handle_syn_sent(conn: &mut TcpConnection, header: &TcpHeader) {
    if header.flags.ack && header.ack_num != conn.send_next {
        // An acknowledgement of something never sent draws a reset, unless it
        // is one.
        if !header.flags.rst {
            conn.send_reset_at(header.ack_num);
            conn.begin_again();
        }
        return;
    }
    if header.flags.rst {
        // A reset counts only with an acceptable ACK.
        if header.flags.ack {
            conn.reset_by_peer();
        }
        return;
    }
    if !header.flags.syn {
        return;
    }
    conn.take_peer_syn(header);
    conn.last_recv_ms = now_ms();
    if !header.flags.ack {
        // Simultaneous open: the peer's SYN crossed ours. Acknowledge it with
        // our SYN again and wait in SYN_RECEIVED for its ACK.
        conn.state = TcpState::SynReceived;
        conn.send_syn_ack();
        return;
    }
    conn.send_unack = header.ack_num;
    conn.tally.bytes_acked = 1;
    conn.state = TcpState::Established;
    conn.handshake_done();
    conn.restart_retransmit();
    conn.send_ack();

    // Wake threads blocked in connect()
    wake_connection_waiters(conn);
}

/// Handle a segment for a connection in any state past SYN_SENT, in the order
/// of RFC 9293 3.10.7.4: sequence number, RST, SYN, ACK, URG, data, FIN.
fn handle_tcp_for_connection(
    conn: &mut TcpConnection,
    header: &TcpHeader,
    payload: &Inbound<'_>,
    segments: u32,
    others: receive::Others<'_>,
) {
    conn.tally.arrived(segments, payload.len());
    match conn.state {
        TcpState::SynSent => {
            handle_syn_sent(conn, header);
            return;
        }
        TcpState::Closed | TcpState::Listen => return,
        TcpState::SynReceived
            if header.flags.syn && header.seq_num.wrapping_add(1) == conn.recv_next =>
        {
            if !header.flags.ack {
                // The peer did not see our SYN+ACK: send it again.
                conn.send_syn_ack();
            } else if header.ack_num == conn.send_next {
                // Simultaneous open: the peer's SYN+ACK acknowledges our SYN,
                // and our SYN+ACK already acknowledged its SYN.
                conn.last_recv_ms = now_ms();
                conn.establish(header);
            }
            return;
        }
        _ => {}
    }

    let seg_len = payload.len() as u32 + header.flags.syn as u32 + header.flags.fin as u32;
    if !conn.segment_acceptable(header.seq_num, seg_len) {
        if !payload.is_empty() {
            RX_OUTSIDE_WINDOW.fetch_add(1, Ordering::Relaxed);
        }
        // Outside the window: acknowledge it, unless it is a reset, and
        // otherwise ignore it. The peer's FIN again in TIME_WAIT starts the
        // wait again.
        if header.flags.rst {
            return;
        }
        if conn.state == TcpState::TimeWait && is_fin_again(header, payload.len(), conn.recv_next) {
            conn.timer_since_ms = now_ms();
        }
        // The peer's last segment again, though, can be the only one that
        // acknowledges what this end sent since: a FIN that crossed ours and
        // comes again to acknowledge it. Linux takes that too.
        if seg_len != 0
            && header.seq_num.wrapping_add(seg_len) == conn.recv_next
            && header.flags.ack
            && !header.flags.syn
            && conn.state != TcpState::SynReceived
            && !seq_lt(conn.send_max, header.ack_num)
        {
            conn.process_ack(header, payload.len());
            if conn.state == TcpState::Closed {
                return;
            }
        }
        conn.answer_unwanted(seg_len != 0);
        return;
    }
    conn.restart_keepalive();

    if header.flags.rst {
        // Only a reset at exactly the next expected sequence number ends the
        // connection; another in the window draws a challenge ACK, so that a
        // blind one cannot (RFC 5961 3.2).
        if header.seq_num == conn.recv_next {
            conn.reset_by_peer();
        } else {
            conn.send_ack();
        }
        return;
    }
    if header.flags.syn {
        // A SYN on a synchronized connection gets a challenge ACK (RFC 5961 4.2);
        // it is also how a peer that never saw our final ACK completes its
        // handshake when it sends its SYN+ACK again.
        conn.send_ack();
        return;
    }
    if !header.flags.ack {
        return;
    }

    if conn.state == TcpState::SynReceived {
        if header.ack_num != conn.send_next {
            conn.send_reset_at(header.ack_num);
            return;
        }
        conn.establish(header);
        // The ACK that completes the handshake may carry data or a FIN.
    } else {
        let ack = header.ack_num;
        let oldest = conn.send_unack.wrapping_sub(conn.max_send_window);
        if seq_lt(conn.send_max, ack) || seq_lt(ack, oldest) {
            // It acknowledges something never sent, or is older than any window
            // the peer offered: answer with an ACK and drop it (RFC 9293
            // 3.10.7.4, RFC 5961 5.2).
            conn.answer_unwanted(seg_len != 0);
            return;
        }
        conn.process_ack(header, payload.len());
        if conn.state == TcpState::Closed {
            return;
        }
    }

    // The urgent pointer names the byte before it (BSD's reading, which Linux
    // keeps, and RFC 6093 found everywhere).
    if header.flags.urg && header.urgent_ptr != 0 && conn.may_receive_data() {
        let urgent = header
            .seq_num
            .wrapping_add(header.urgent_ptr as u32)
            .wrapping_sub(1);
        let newer = conn.rcv_up.map_or(true, |up| seq_lt(up, urgent));
        if !seq_lt(urgent, conn.recv_next) && newer {
            conn.announce_urgent(urgent);
            // A read that waits for more ends at the mark, wherever it is, and
            // the application may ask for the mark before its byte arrives.
            wake_connection_readers(conn);
        }
    }

    if payload.is_empty() && !header.flags.fin {
        return;
    }
    if !conn.may_receive_data() {
        conn.send_ack();
        return;
    }

    let start = conn.recv_next;
    let window = conn.advertised_space();
    let had_gap = !conn.pending_rx.is_empty();
    let fin = header.seq_num.wrapping_add(payload.len() as u32);
    // A FIN beyond the advertised window must be retransmitted with its byte
    // position in-window. An in-window FIN waits for any preceding hole.
    let pending_fin = conn.pending_rx.fin.or_else(|| {
        (header.flags.fin && (fin.wrapping_sub(start) as usize) < window).then_some(fin)
    });
    let trim = if seq_lt(header.seq_num, start) {
        (start.wrapping_sub(header.seq_num) as usize).min(payload.len())
    } else {
        0
    };
    let seq = header.seq_num.wrapping_add(trim as u32);
    let offset = seq.wrapping_sub(start) as usize;
    let right = pending_fin.map_or(window, |at| at.wrapping_sub(start) as usize);
    let len = (payload.len() - trim).min(right.saturating_sub(offset));
    if len != 0 && conn.recv_shutdown && matches!(conn.state, TcpState::FinWait1 | TcpState::FinWait2) {
        // Data for an end that will never read it.
        conn.send_reset();
        conn.close_now();
        return;
    }
    let was_held = conn.receive_held();
    let advanced = if len != 0 {
        conn.tally.data_ms = Some(conn.last_recv_ms);
        conn.rx_fragment_limit =
            payload.retention_limit(RX_FRAGMENTS_PER_CONNECTION << conn.rx_doublings);
        let progress = (seq == start && conn.rx_is_empty()).then(|| {
            (conn.incarnation, usize::from(conn.recv_mss).div_ceil(FRAME_SIZE))
        });
        match payload.retain(trim, len, progress).and_then(|pieces| {
            conn.receive_payload(seq, &pieces, pending_fin, others)
        }) {
            Ok(advanced) => advanced,
            Err(()) => {
                RX_ADMISSION_DROPS.fetch_add(1, Ordering::Relaxed);
                if !was_held && conn.receive_held() && !conn.rx_is_empty() {
                    wake_connection_readers(conn);
                }
                conn.send_ack();
                return;
            }
        }
    } else {
        0
    };
    conn.pending_rx.fin = pending_fin;
    let reached_fin = conn.pending_rx.fin == Some(conn.recv_next);
    if reached_fin {
        conn.pending_rx.clear();
        conn.recv_next = conn.recv_next.wrapping_add(1);
        conn.peer_fin = true;
        // No byte follows the FIN, urgent or not.
        conn.rcv_up = None;
        match conn.state {
            TcpState::Established => conn.state = TcpState::CloseWait,
            TcpState::FinWait1 if conn.fin_acked => conn.enter_time_wait(),
            TcpState::FinWait1 => conn.state = TcpState::Closing,
            TcpState::FinWait2 => conn.enter_time_wait(),
            _ => {}
        }
    }
    if advanced != 0 || reached_fin {
        conn.tally.bytes_received += u64::from(advanced) + u64::from(reached_fin);
        conn.grow_window();
        conn.end_deferral();
    }
    if advanced != 0 || reached_fin || (!was_held && conn.receive_held() && !conn.rx_is_empty()) {
        wake_connection_readers(conn);
    }

    // RFC 5681 §4.2: feedback for gaps, repairs and a FIN goes at once.
    // Uncomplicated in-order data is acknowledged per second segment: a unit
    // that joined two or more segments is acknowledged now, once, since ACKs
    // for its earlier segments would leave in the same instant as the last.
    // A lone segment shorter than the MSS skips the delay too: its sender
    // is usually waiting on it, either for a reply or with its next small
    // segment held by Nagle until this one is acknowledged, and the delay
    // timer would stall it for the whole delay (an SSH key exchange lost
    // ~9 ms per connection). Full-sized segments, a bulk stream, keep the
    // delay. This end negotiates no TCP timestamps, so a full-sized peer
    // segment carries exactly the MSS this end advertised (`recv_mss`); the
    // peer's own MSS (`mss`) bounds the other direction. x86-64 leads this
    // change (the server effort); the ARM64 catch-up drops the architecture
    // condition.
    let in_order = !had_gap && seq == start && advanced as usize == payload.len();
    // The short segment's ACK still waits for the end of this receive pass,
    // which the x86-64 drain closes with `drain_deferred_tx`: a segment behind
    // it in the same pass then shares the ACK (RFC 9293 3.10.7.4), and so does
    // data this end sends in that drain. The delay timer is its fallback.
    let full_sized =
        !cfg!(any(target_arch = "x86_64", test)) || payload.len() >= usize::from(conn.recv_mss);
    if in_order
        && segments < 2
        && !header.flags.fin
        && !header.flags.urg
        && conn.rcv_window(false) != 0
        && conn.ack_deadline_ms.is_none()
    {
        conn.schedule_ack();
        if !full_sized {
            conn.ack_after_rx = true;
            conn.output_due = true;
        }
    } else if len != 0 && seq != start {
        // RFC 5681 §4.2: each out-of-order segment draws an immediate duplicate
        // ACK, so a unit queued above RCV.NXT sends one per segment it joined;
        // the sender's fast retransmit counts them (RFC 5681 §3.2).
        for _ in 0..segments {
            if !conn.try_send_ack() {
                conn.schedule_ack();
                break;
            }
        }
    } else {
        conn.send_ack();
    }
}

/// A segment for a listener with no connection of its own (RFC 9293 3.10.7.2):
/// a reset is ignored, an acknowledgement draws a reset, and a SYN makes a
/// child in SYN_RECEIVED. `after` is the next sequence number of the connection in
/// TIME_WAIT that it replaces, and `key` the listener's for this peer.
fn handle_listener_segment(
    tables: &mut TcpTables,
    index: usize,
    ip: &Arrived,
    header: &TcpHeader,
    after: Option<u32>,
    key: Option<Arc<Key>>,
) {
    if header.flags.rst {
        return;
    }
    if header.flags.ack {
        send_signed_rst(ip, header, key.as_ref());
        return;
    }
    if header.flags.syn {
        handle_syn_for_listener(tables, index, ip, header, after, key);
    }
}

/// A SYN for a listener: make the child connection in SYN_RECEIVED and send
/// its SYN+ACK. A SYN there is no memory for is dropped, and so is one that comes
/// while accept is behind by more than the backlog, or too many handshakes are
/// under way: the peer sends it again, where a reset would end its connection.
fn handle_syn_for_listener(
    tables: &mut TcpTables,
    index: usize,
    ip: &Arrived,
    header: &TcpHeader,
    after: Option<u32>,
    key: Option<Arc<Key>>,
) {
    let (local_ip, src_ip) = (wire::local_of(ip.dst), ip.src);
    let listener = tables.listeners.get(index);
    let id = listener.id;
    let children = &listener.children;
    if children.accept_is_behind() || children.half_open.len() >= MAX_HALF_OPEN {
        RX_ADMISSION_DROPS.fetch_add(1, Ordering::Relaxed);
        return;
    }

    let conn_id = ConnectionId {
        local_ip,
        local_port: header.dst_port,
        remote_ip: src_ip,
        remote_port: header.src_port,
    };
    // Larger than any the old connection has used (RFC 9293 3.6.1).
    let isn = Some(generate_isn(&conn_id)).filter(|isn| after.is_none_or(|after| seq_lt(after, *isn)));
    let isn = isn.or(after.map(|after| after.wrapping_add(1))).unwrap();
    let mut fields = listener.fields;
    fields.wish.by = fields.wish.by.or(wire::zone(src_ip, Some(ip.link)));
    let child = TcpConnection::new(conn_id, TcpState::SynReceived, isn, listener.owner_pid, fields.wish);
    let child = Box::try_new(child);
    let Ok(mut child) = child else {
        RX_ADMISSION_DROPS.fetch_add(1, Ordering::Relaxed);
        return;
    };
    child.rcv_cap = listener.rcv_cap;
    child.defer_seconds = listener.defer_seconds;
    child.key = key;
    child.start_as(&fields);
    child.recv_shift = header.window_shift.map(|_| child.shift_to_offer());
    child.tally.segments_in = 1;
    child.take_peer_syn(header);
    child.parent = Some(id);
    child.parent_owner = listener.owner.clone();
    child.children = Some(children.clone());
    child.claim = listener.claim;
    child.v6_socket = listener.v6_socket;
    let seg = child.segment(isn, TcpFlags::syn_ack());
    let mut stack = [0; SYN_OPTION_CAPACITY];
    let options = syn_options(child.recv_mss, child.recv_shift, child.sack_permitted, &mut stack);
    let Some(syn_ack) = try_build_segment(&seg, options) else {
        RX_ADMISSION_DROPS.fetch_add(1, Ordering::Relaxed);
        return;
    };
    // The SYN+ACK is outstanding until the final ACK comes; the child's timer
    // sends it again and eventually gives up on the child.
    if tables.conns.reserve_connection(&conn_id, &child.claim).is_err() {
        want_room();
        RX_ADMISSION_DROPS.fetch_add(1, Ordering::Relaxed);
        return;
    }

    let sent = match &child.key {
        Some(key) => signature::queue(key, &seg, options, 0, |_| ()),
        None => wire::send_syn_ack(local_ip, src_ip, seg.marks, &syn_ack),
    };
    if !sent {
        RX_ADMISSION_DROPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    counters::count(Mib::TcpSegmentsSent);
    counters::count(Mib::TcpPassiveOpens);
    // The table lock also covers output. An ACK cannot see the indexes before
    // this reserved insertion, and allocation failure leaves no child behind.
    if let Some(old) = after.and_then(|_| tables.conns.waiting.position(&conn_id)) {
        tables.conns.end_wait_at(old);
    }
    tables.conns.insert_reserved(child);
}

/// Answer a segment no connection or listener takes with a reset
/// (RFC 9293 3.10.7.1).
fn send_rst(ip: &Arrived, header: &TcpHeader) {
    send_signed_rst(ip, header, None);
}

/// The same, signed when the peer shares a key with the listener.
fn send_signed_rst(ip: &Arrived, header: &TcpHeader, key: Option<&Arc<Key>>) {
    let (seq, ack, flags) = if header.flags.ack {
        (header.ack_num, 0, TcpFlags::rst())
    } else {
        let length =
            header.payload_len as u32 + header.flags.syn as u32 + header.flags.fin as u32;
        (0, header.seq_num.wrapping_add(length), TcpFlags::rst_ack())
    };
    // By the interface that it came by, if the peer's address is of that one alone.
    let by = wire::zone(ip.src, Some(ip.link));
    let seg = Segment {
        src_ip: wire::local_of(ip.dst),
        dst_ip: ip.src,
        src_port: header.dst_port,
        dst_port: header.src_port,
        seq,
        ack,
        flags,
        window: 0,
        urgent: 0,
        marks: Marks { wish: by.into(), ..super::ipv4::DEFAULT_TTL.into() },
    };
    // One that cannot be sent is asked for again by the peer's next segment.
    transmit(&seg, &[], key);
}

/// Open a connection for a fixture without socket stream preallocation.
#[cfg(any(test, feature = "boot_tests"))]
pub fn tcp_connect(
    from: impl Into<Ip>,
    local_port: u16,
    remote_ip: impl Into<Ip>,
    remote_port: u16,
    owner_pid: crate::process::process::ProcessId,
    fields: impl Into<IpFields>,
    rcvbuf: usize,
) -> Result<ConnectionId, i32> {
    let from = from.into();
    let ends = Ends { at: from.into(), port: local_port, from, remote: (remote_ip.into(), remote_port) };
    connect(ends, owner_pid, fields.into(), rcvbuf, Claim::default(), None, false)
}

/// The two ends of a connection to open.
#[derive(Clone, Copy)]
pub(crate) struct Ends {
    /// Where the socket is bound.
    pub at: Bound,
    pub port: u16,
    /// The address to connect from. IP chooses it when it is `0.0.0.0`.
    pub from: Ip,
    pub remote: (Ip, u16),
}

/// Open a socket connection, taking over on success the binding it made with
/// `claim`. `keys` are the socket's.
/// EADDRNOTAVAIL when the four-tuple is in use, ENOMEM without memory for it.
pub(crate) fn tcp_connect_socket(
    ends: Ends,
    owner_pid: crate::process::process::ProcessId,
    fields: impl Into<IpFields>,
    rcvbuf: usize,
    claim: Claim,
    keys: Option<&Arc<Keys>>,
) -> Result<ConnectionId, i32> {
    let key = Keys::find(keys, ends.remote.0);
    connect(ends, owner_pid, fields.into(), rcvbuf, claim, key, true)
}

fn connect(
    ends: Ends,
    owner_pid: crate::process::process::ProcessId,
    fields: IpFields,
    rcvbuf: usize,
    claim: Claim,
    key: Option<Arc<Key>>,
    prepare_stream: bool,
) -> Result<ConnectionId, i32> {
    ensure_timer_thread()?;
    let Ends { at, port: local_port, from, remote: (remote_ip, remote_port) } = ends;
    let local_ip = wire::source(from, remote_ip, fields.wish)?;
    let conn_id = ConnectionId {
        local_ip,
        local_port,
        remote_ip,
        remote_port,
    };

    let isn = generate_isn(&conn_id);
    let conn = Box::try_new(TcpConnection::new(conn_id, TcpState::SynSent, isn, owner_pid, fields.wish));
    let mut conn = conn.map_err(|_| ENOMEM)?;
    conn.start_as(&fields);
    let recv_mss = conn.recv_mss;
    conn.tally.segments_out = 1;
    conn.claim = claim;
    conn.key = key.clone();
    conn.rcv_cap = (rcvbuf / 2).max(1);
    let shift = conn.shift_to_offer();
    conn.recv_shift = Some(shift);
    let syn = conn.segment(isn, TcpFlags::syn());
    conn.recv_right = u32::from(syn.window);
    conn.recv_offered_right = conn.recv_right;
    // The same tuple can replace an expired instance, but not one in TIME_WAIT,
    // whose late segments this end could not tell from the new connection's: Linux
    // allows that (tcp_tw_reuse) by their timestamps, which TCP does not have here.
    with_tcp_connections(|connections| {
        if let Some(old) = connections.position(&conn_id) {
            if !connections.established.get(old).expired(now_ms()) {
                return Err(EADDRNOTAVAIL);
            }
            connections.remove_at(old);
        } else if connections.waiting_position(&conn_id).is_some() {
            return Err(EADDRNOTAVAIL);
        }
        if prepare_stream {
            conn.try_prepare_stream()?;
        }
        // The table may have changed since `new` numbered it.
        conn.incarnation = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
        connections.reserve_connection(&conn_id, &claim)?;
        connections.insert_reserved(conn);
        connections.ports.release(at, local_port, &claim, Holder::Bound);
        Ok(())
    })?;
    counters::count(Mib::TcpActiveOpens);

    // Send SYN. One lost here is sent again by the retransmission timer.
    let mut stack = [0; SYN_OPTION_CAPACITY];
    let options = syn_options(recv_mss, Some(shift), true, &mut stack);
    if key.is_some() {
        with_tcp(|_| transmit(&syn, options, key.as_ref()));
    } else {
        transmit(&syn, options, None);
    }

    Ok(conn_id)
}

/// Start listening on `at`:`port`, which the socket bound with `claim`, taking
/// over its binding. EADDRINUSE when a listener outside its SO_REUSEPORT group
/// holds an overlapping address on the port; ENOMEM without memory for the listener or its timer thread.
/// `defer_seconds` is TCP_DEFER_ACCEPT's: a connection can arrive at once.
/// `owner` is told when a connection is ready for accept.
#[cfg(any(test, feature = "boot_tests"))]
pub fn tcp_listen(
    at: impl Into<Bound>,
    port: u16,
    backlog: usize,
    owner_pid: crate::process::process::ProcessId,
    claim: impl Into<Claim>,
    fields: impl Into<IpFields>,
    rcvbuf: usize,
    defer_seconds: u16,
    owner: Option<Weak<Socket>>,
) -> Result<ListenerId, i32> {
    tcp_listen_signed(at, port, backlog, owner_pid, claim, fields, rcvbuf, defer_seconds, None, owner)
}

/// The same with the socket's `keys`.
pub fn tcp_listen_signed(
    at: impl Into<Bound>,
    port: u16,
    backlog: usize,
    owner_pid: crate::process::process::ProcessId,
    claim: impl Into<Claim>,
    fields: impl Into<IpFields>,
    rcvbuf: usize,
    defer_seconds: u16,
    keys: Option<Arc<Keys>>,
    owner: Option<Weak<Socket>>,
) -> Result<ListenerId, i32> {
    // Children retransmit their SYN+ACKs; the timer thread must be there for them.
    ensure_timer_thread()?;
    let at = at.into();
    let v6_socket = owner.as_ref().is_some_and(is_v6);
    let claim = claim.into();
    let children = Arc::try_new(Children::new(backlog.min(MAX_BACKLOG))).map_err(|_| ENOMEM)?;
    with_tcp(|tables| {
        if tables.conns.ports.listener_conflict(at, port, &claim) {
            return Err(EADDRINUSE);
        }
        let id = ListenerId { at, port, generation: NEXT_LISTENER_ID.fetch_add(1, Ordering::Relaxed) };
        tables.insert_listener(ListenSocket {
            id,
            children,
            owner_pid,
            claim,
            fields: fields.into(),
            v6_socket,
            rcv_cap: (rcvbuf / 2).max(1),
            defer_seconds,
            keys,
            owner,
        })?;
        Ok(id)
    })
}

/// Whether `socket`, which its caller keeps, is an IPv6 one.
fn is_v6(socket: &Weak<Socket>) -> bool {
    const AF_INET6: u16 = 10;
    socket.upgrade().is_some_and(|socket| socket.family == AF_INET6)
}

/// Options set on a listener apply to later SYN+ACKs and their children.
pub fn tcp_set_listener_options(
    id: ListenerId,
    options: impl FnOnce() -> (IpFields, usize, Option<Link>, u16),
) {
    with_tcp(|tables| {
        if let Some(listener) = tables.listener(id) {
            let (fields, rcvbuf, device, defer) = options();
            listener.defer_seconds = defer;
            listener.fields = fields;
            listener.claim.device = device;
            listener.rcv_cap = (rcvbuf / 2).max(1);
        }
    });
}

/// A second listen on a listening socket: Linux takes its new backlog.
pub fn tcp_set_backlog(id: ListenerId, backlog: usize) {
    with_tcp(|tables| {
        if let Some(listener) = tables.listener(id) {
            listener.children.backlog.store(backlog.min(MAX_BACKLOG), Ordering::Relaxed);
        }
    });
}

/// Stop listening: the listener goes, and so do the children accept has not
/// taken, each reset so that its peer learns of it rather than wait on a
/// connection nobody owns.
pub fn tcp_unlisten(id: ListenerId) {
    let children = with_tcp(|tables| {
        let index = tables.listener_position(id)?;
        let gone = tables.listeners.remove(index);
        if tables.listeners.wants_room().is_some() {
            want_room();
        }
        tables.conns.ports.release(id.at, id.port, &gone.claim, Holder::Listener);
        tables.conns.note_size();
        Some(gone.children)
    });
    // With the listener gone, no segment makes another child.
    let Some(children) = children else { return };
    let mut more = true;
    while more {
        with_tcp_connections(|connections| {
            for _ in 0..AT_ONCE {
                let Some(at) = children.half_open.first().or(children.waiting.first()) else {
                    more = false;
                    break;
                };
                let mut conn = connections.hold(at);
                if conn.state != TcpState::Closed {
                    conn.send_reset();
                }
                conn.close_now();
                conn.parent = None;
                conn.parent_owner = None;
                conn.orphaned = true;
            }
        });
    }
}

/// Take the child of listener `id` whose handshake finished first, if one is
/// ready. It belongs to no socket until the caller ties it to one.
#[cfg(any(test, feature = "boot_tests"))]
pub fn tcp_accept(id: ListenerId) -> Option<ConnectionId> {
    accept(id, false).and_then(Result::ok)
}

/// Prepare the oldest ready child before taking it out of the accept queue.
pub(crate) fn tcp_accept_socket(id: ListenerId) -> Option<Result<ConnectionId, i32>> {
    accept(id, true)
}

fn accept(id: ListenerId, prepare_stream: bool) -> Option<Result<ConnectionId, i32>> {
    with_tcp(|tables| {
        let first = tables.listener(id)?.children.waiting.first()?;
        let mut conn = tables.conns.hold(first);
        if !(conn.parent == Some(id) && conn.acceptable()) {
            return None;
        }
        if prepare_stream {
            if let Err(error) = conn.try_prepare_stream() {
                return Some(Err(error));
            }
        }
        conn.parent = None;
        conn.parent_owner = None;
        Some(Ok(conn.id))
    })
}

/// There was no memory for the socket of `child`, which `tcp_accept_socket` took
/// from listener `id`: it waits for accept again, first of all. False when the
/// listener or the child is gone.
pub(crate) fn tcp_unaccept(id: ListenerId, child: &ConnectionId) -> bool {
    let notice = with_tcp(|tables| {
        let listener = tables.listener(id)?;
        let (children, owner) = (listener.children.clone(), listener.owner.clone());
        let mut conn = tables.conns.get_mut(child)?;
        conn.children = Some(children);
        conn.ahead = true;
        conn.parent = Some(id);
        conn.parent_owner = owner;
        // Another accept can have gone to sleep since.
        wake_connection_waiters(&mut conn);
        Some(take_notice(&mut conn))
    });
    let back = notice.is_some();
    if let Some(notice) = notice.flatten() {
        notice.deliver();
    }
    back
}

pub fn tcp_sendmsg(conn_id: &ConnectionId, data: &[u8], oob: bool) -> Result<usize, i32> {
    let mut permit = tcp_send_permit(conn_id, data.len())?;
    let (fragments, failure) = permit.prepare(|offset, buffer| {
        buffer.copy_from_slice(&data[offset..offset + buffer.len()]);
        Ok(())
    });
    if let Some(error) = failure {
        return Err(error);
    }
    tcp_send_user_frames(conn_id, &permit, &fragments, 0, oob)
}

pub(crate) struct SendPermit {
    conn: ConnectionId,
    incarnation: u64,
    len: usize,
    first: Option<Frame>,
}

impl SendPermit {
    pub(crate) fn prepare(
        &mut self,
        mut fill: impl FnMut(usize, &mut [u8]) -> Result<(), i32>,
    ) -> (Fragments, Option<i32>) {
        let mut frames = Fragments::new();
        let mut next = self.first.take();
        while let Some(mut frame) = next {
            let offset = frames.len();
            let take = (self.len - offset).min(FRAME_SIZE);
            if let Err(error) = fill(offset, &mut frame.writable()[..take]) {
                return (frames, Some(error));
            }
            if frames.try_push(frame.into_fragment(0..take)).is_err() {
                return (Fragments::new(), Some(ENOBUFS));
            }
            if frames.len() == self.len {
                break;
            }
            next = send_frames().take();
        }
        (frames, None)
    }
}

impl Drop for SendPermit {
    fn drop(&mut self) {
        if self.len != 0 {
            with_connection_notify(&self.conn, |conn| {
                if conn.incarnation == self.incarnation && conn.tx_preparing.take() == Some(true) {
                    wake_connection_writers(conn);
                }
            });
        }
    }
}

pub(crate) fn tcp_send_permit(conn_id: &ConnectionId, len: usize) -> Result<SendPermit, i32> {
    with_connection_notify(conn_id, |conn| {
        if conn.send_shutdown || conn.state == TcpState::Closed {
            return Err(conn.error.take().unwrap_or(EPIPE));
        }
        if !conn.may_send_data() {
            return Err(ENOTCONN);
        }
        if len != 0 && send_frames().capacity() == 0 {
            return Err(ENOBUFS);
        }
        let take = len.min(conn.tx_space()).min(FRAME_SIZE * MAX_FRAGMENTS);
        if take == 0 && len != 0 {
            return Err(EAGAIN);
        }
        let first = if take != 0 {
            if let Some(waiting) = &mut conn.tx_preparing {
                *waiting = true;
                return Err(EAGAIN);
            }
            let frame = send_frames().take().or_else(|| {
                if conn.tx_buffer.is_empty() {
                    send_frames().take_progress(conn.incarnation, 1)
                } else {
                    None
                }
            });
            let Some(frame) = frame else {
                conn.wait_for_tx_pool();
                return Err(EAGAIN);
            };
            conn.tx_preparing = Some(false);
            Some(frame)
        } else {
            None
        };
        Ok(SendPermit { conn: *conn_id, incarnation: conn.incarnation, len: take, first })
    })
    .unwrap_or(Err(EPIPE))
}

#[cfg(all(test, not(target_os = "none")))]
pub(crate) fn tcp_send_frame() -> Result<Frame, i32> {
    send_frames().take_any().ok_or(ENOBUFS)
}

pub(crate) fn tcp_send_user_frames(
    conn_id: &ConnectionId,
    permit: &SendPermit,
    frames: &Fragments,
    skip: usize,
    oob: bool,
) -> Result<usize, i32> {
    let pieces = frames.try_slice(skip, frames.len() - skip).map_err(|_| ENOBUFS)?;
    with_connection_notify(conn_id, |conn| {
        if permit.incarnation != conn.incarnation {
            return Err(EPIPE);
        }
        if conn.send_shutdown || conn.state == TcpState::Closed {
            return Err(conn.error.take().unwrap_or(EPIPE));
        }
        if !conn.may_send_data() {
            return Err(ENOTCONN);
        }
        let queued = conn.queue_tx(&pieces)?;
        if queued == 0 && pieces.len() != 0 {
            return Err(EAGAIN);
        }
        if oob && queued > 0 {
            conn.snd_up = Some(conn.send_unack.wrapping_add(conn.tx_buffer.len() as u32));
        }
        conn.push_output();
        conn.grow_tx();
        Ok(queued)
    })
    .unwrap_or(Err(EPIPE))
}

/// Send data on a connection
pub fn tcp_send(conn_id: &ConnectionId, data: &[u8]) -> Result<usize, &'static str> {
    match with_tcp_connections(|connections| {
        connections.get(conn_id).map(|conn| conn.send_shutdown)
    }) {
        None => return Err("Connection not found"),
        Some(true) => return Err("Connection shutdown for writing"),
        Some(false) => {}
    }

    // Wait for the connection to reach Established state.
    // After accept(), the connection may still be in SynReceived if the
    // client's final ACK hasn't been processed yet. Block until the softirq
    // handler transitions the state and wakes us via wake_connection_waiters.
    {
        let thread_id = crate::task::scheduler::current_thread_id().ok_or("no current thread")?;
        tcp_register_recv_waiter(conn_id, thread_id);

        for _ in 0..20 {
            let state =
                with_tcp_connections(|connections| connections.get(conn_id).map(|c| c.state));
            let Some(state) = state else {
                tcp_unregister_recv_waiter(conn_id, thread_id);
                return Err("Connection not found");
            };

            if matches!(state, TcpState::Established | TcpState::CloseWait) {
                break;
            }
            if matches!(state, TcpState::Closed | TcpState::TimeWait) {
                tcp_unregister_recv_waiter(conn_id, thread_id);
                return Err("Connection closed");
            }
            if !matches!(state, TcpState::SynReceived | TcpState::SynSent) {
                tcp_unregister_recv_waiter(conn_id, thread_id);
                return Err("Connection not established");
            }

            // Block until the softirq handler wakes us on state change.
            crate::task::scheduler::with_current(|sched| {
                sched.block_current_for_io();
            });
            crate::task::scheduler::yield_current();
        }

        tcp_unregister_recv_waiter(conn_id, thread_id);
    }

    match tcp_sendmsg(conn_id, data, false) {
        Ok(n) => Ok(n),
        Err(EPIPE) => Err("Connection shutdown for writing"),
        Err(EAGAIN) => Err("Send buffer full"),
        Err(ENOBUFS) => Err("No buffer space available"),
        Err(_) => Err("Connection not established"),
    }
}

/// Where a receive puts the bytes it takes.
pub enum RecvInto<'a> {
    /// Copy them here.
    Copy(&'a mut [u8]),
    /// Take up to this many without copying them (TCP's MSG_TRUNC).
    Discard(usize),
}

impl RecvInto<'_> {
    fn len(&self) -> usize {
        match self {
            RecvInto::Copy(buf) => buf.len(),
            RecvInto::Discard(len) => *len,
        }
    }
}

/// What a receive found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecvResult {
    /// This many bytes.
    Data(usize),
    /// End of file: the peer's FIN, or SHUT_RD.
    Eof,
    /// The urgent mark, where a read that already has bytes ends.
    Mark,
    /// The connection is closed without a FIN: a reset or a timeout, whose
    /// errno, if still unread, is the socket's SO_ERROR.
    Closed,
    /// Nothing yet.
    Empty,
}

pub fn tcp_recvmsg(
    conn_id: &ConnectionId,
    into: RecvInto<'_>,
    peek: bool,
    min: usize,
    resumed: bool,
) -> Result<RecvResult, i32> {
    with_tcp_connections(|connections| {
        let Some(mut conn) = connections.get_mut(conn_id) else {
            return Ok(RecvResult::Closed);
        };
        let result = recv_status(&mut conn, into.len(), min, resumed)?;
        if let RecvResult::Data(len) = result {
            let skip = conn.skip();
            if let RecvInto::Copy(buf) = into {
                conn.rx_buffer.copy_to(skip, &mut buf[..len]);
            }
            if !peek {
                conn.consume_rx(skip, len);
                update_window(&mut conn);
            }
        }
        if result == RecvResult::Empty && !peek {
            conn.note_empty_read();
        }
        Ok(result)
    })
}

/// What a receive with room for `cap` bytes finds now; it takes nothing.
/// Fewer than `min` bytes are worth returning only when no more can join them.
/// `resumed` says the same call has already returned some.
fn recv_status(
    conn: &mut TcpConnection,
    cap: usize,
    min: usize,
    resumed: bool,
) -> Result<RecvResult, i32> {
    if conn.rx_reader != 0 {
        // The bytes belong to another reader, whose end wakes this one.
        return Ok(RecvResult::Empty);
    }
    if resumed && conn.mark() == Some(0) {
        return Ok(RecvResult::Mark);
    }
    let ended = conn.peer_fin || conn.recv_shutdown;
    let ready = conn.readable(conn.skip());
    if ready > 0 {
        // A read stops at the urgent mark (POSIX XSH 2.10.12), so no more
        // joins the bytes before one.
        let more = conn.may_receive_data()
            && !ended
            && conn.mark().is_none_or(|at| at == 0 || at > conn.rx_buffer.len())
            && !conn.receive_held();
        return Ok(if more && ready < min.min(cap) {
            RecvResult::Empty
        } else {
            RecvResult::Data(ready.min(cap))
        });
    }
    if ended {
        return Ok(RecvResult::Eof);
    }
    if conn.state != TcpState::Closed {
        return Ok(RecvResult::Empty);
    }
    if resumed {
        // The bytes come first; the next call reports the error.
        return Ok(RecvResult::Closed);
    }
    conn.error.take().map_or(Ok(RecvResult::Closed), Err)
}

pub(crate) enum ReceiveReady {
    Status(RecvResult),
    Read(ReadLease),
}

/// The unread prefix belongs to this reader until it finishes its copy.
/// Incoming segments can append while the read is in progress; the read
/// takes what they append too, up to `cap`.
pub(crate) struct ReadLease {
    conn: ConnectionId,
    token: u64,
    /// The caller's room.
    cap: usize,
    /// The bytes this read takes, at least those queued when it began.
    len: usize,
    copied: usize,
    peek: bool,
}

pub(crate) fn tcp_reserve_receive(
    id: &ConnectionId,
    cap: usize,
    peek: bool,
    min: usize,
    resumed: bool,
) -> Result<ReceiveReady, i32> {
    with_tcp_connections(|connections| {
        let Some(mut conn) = connections.get_mut(id) else {
            return Ok(ReceiveReady::Status(RecvResult::Closed));
        };
        let status = recv_status(&mut conn, cap, min, resumed)?;
        if let RecvResult::Data(len) = status {
            let token = NEXT_READER.fetch_add(1, Ordering::Relaxed);
            conn.rx_reader = token;
            conn.rx_skip = conn.skip();
            return Ok(ReceiveReady::Read(ReadLease {
                conn: *id,
                token,
                cap,
                len,
                copied: 0,
                peek,
            }));
        }
        if status == RecvResult::Empty && !peek {
            conn.note_empty_read();
        }
        Ok(ReceiveReady::Status(status))
    })
}

impl ReadLease {
    /// Called only after wait registration has ended. Snapshot references
    /// under the TCP lock and run the faultable copy with that lock dropped.
    pub(crate) fn deliver(
        mut self,
        mut write: impl FnMut(usize, &[u8]) -> Result<(), i32>,
    ) -> Result<usize, i32> {
        loop {
            let pieces = with_tcp_connections(|connections| {
                let conn = connections
                    .get(&self.conn)
                    .filter(|conn| conn.rx_reader == self.token)?;
                // Drain what arrived during the copy, up to the caller's room
                // or the urgent mark.
                self.len = self.len.max(conn.readable(conn.rx_skip).min(self.cap));
                Some(conn.rx_buffer.prefix(conn.rx_skip + self.copied, self.len - self.copied))
            });
            if pieces.as_ref().is_some_and(|pieces| pieces.count() == 0) {
                break;
            }
            let Some(pieces) = pieces else {
                return if self.copied != 0 {
                    Ok(self.copied)
                } else {
                    Err(ENOTCONN)
                };
            };
            debug_assert_ne!(pieces.count(), 0);
            for piece in pieces.iter() {
                if let Err(error) = write(self.copied, piece.bytes()) {
                    return if self.copied != 0 {
                        Ok(self.copied)
                    } else {
                        Err(error)
                    };
                }
                self.copied += piece.len();
            }
        }
        Ok(self.copied)
    }
}

impl Drop for ReadLease {
    fn drop(&mut self) {
        with_connection_notify(&self.conn, |conn| {
            if conn.rx_reader != self.token {
                return;
            }
            if !self.peek {
                conn.consume_rx(conn.rx_skip, self.copied);
                update_window(conn);
            }
            conn.rx_reader = 0;
            if !conn.rx_is_empty()
                || conn.peer_fin
                || conn.recv_shutdown
                || conn.state == TcpState::Closed
            {
                wake_connection_readers(conn);
            }
        });
    }
}

/// Whether the next byte to read is the urgent one (SIOCATMARK), also when the
/// peer has announced it and it has yet to arrive, and after recv(MSG_OOB) has
/// read it. A read that goes past it leaves the mark.
pub fn tcp_at_mark(conn_id: &ConnectionId) -> bool {
    with_tcp_connections(|connections| {
        connections.get(conn_id).is_some_and(|conn| conn.mark() == Some(0))
    })
}

/// Send the SIGURGs that connections owe, one for each time a peer announced a
/// new urgent byte (RFC 9293 3.8.5). Thread context, with no TCP lock and no
/// PROCESS_MANAGER held: a softirq that receives an urgent byte leaves the
/// signal to `ktcptimerd`.
pub(crate) fn send_owed_signals() {
    // Every send looks here, so look before writing.
    if !SIGNALS_OWED.load(Ordering::Acquire) || !SIGNALS_OWED.swap(false, Ordering::AcqRel) {
        return;
    }
    // One per hold, so that this needs no memory.
    let mut left = with_tcp_connections(|connections| connections.signals.len());
    while left != 0 {
        left -= 1;
        let owner = with_tcp_connections(|connections| {
            let mut conn = connections.hold(connections.signals.first()?);
            conn.signal_owed = false;
            conn.owner.as_ref().and_then(Weak::upgrade)
        });
        if let Some(socket) = owner {
            socket.common.signal_owner(crate::signal::constants::SIGURG);
        }
    }
}

/// recv(MSG_OOB): `deliver` copies the urgent byte to the caller, with no TCP
/// lock held. Only then is the byte taken, and a peek never takes it, so one that
/// could not be copied is still where it was, whatever came meanwhile. If the
/// copied byte is no longer the urgent one, because a newer one was announced or
/// another read has it, then it is not this call's, which looks again. False at
/// the end of the stream.
pub fn tcp_recv_urgent(
    conn_id: &ConnectionId,
    peek: bool,
    mut deliver: impl FnMut(u8) -> Result<(), i32>,
) -> Result<bool, i32> {
    while let Some((seq, byte)) = find_urgent(conn_id)? {
        deliver(byte)?;
        if peek || take_urgent(conn_id, seq) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// recv(MSG_OOB) has given its caller the urgent byte `seq`: no other read
/// returns it. False if it was not there to take.
fn take_urgent(conn_id: &ConnectionId, seq: u32) -> bool {
    with_tcp_connections(|connections| {
        // Nobody else can have it from a connection that is gone.
        let Some(mut conn) = connections.get_mut(conn_id) else {
            return true;
        };
        match conn.urgent_for_oob() {
            Some(urgent) if urgent.seq == seq => {
                urgent.taken = true;
                true
            }
            _ => false,
        }
    })
}

/// The urgent byte for recv(MSG_OOB), and its sequence number. None at the
/// end of the stream. EAGAIN while a byte the peer announced (RFC 9293 3.8.5)
/// is on its way, and EINVAL when there is none to wait for, or SO_OOBINLINE has
/// it read in its place in the stream (POSIX recv).
fn find_urgent(conn_id: &ConnectionId) -> Result<Option<(u32, u8)>, i32> {
    with_tcp_connections(|connections| {
        let Some(mut conn) = connections.get_mut(conn_id) else {
            return Ok(None);
        };
        if conn.oobinline {
            return Err(EINVAL);
        }
        if let Some(&mut Urgent { seq, at, .. }) = conn.urgent_for_oob() {
            let mut byte = [0];
            conn.rx_buffer.copy_to(at, &mut byte);
            return Ok(Some((seq, byte[0])));
        }
        match conn.state {
            _ if conn.peer_fin || conn.recv_shutdown => Ok(None),
            TcpState::Closed => conn.error.take().map_or(Ok(None), Err),
            TcpState::SynSent | TcpState::SynReceived => Err(ENOTCONN),
            _ if conn.rcv_up.is_some() => Err(EAGAIN),
            _ => Err(EINVAL),
        }
    })
}

/// After the reader freed receive space, tell the peer once the window has grown
/// by a full segment or by half the buffer (receiver-side silly-window avoidance,
/// RFC 9293 3.8.6.2.2).
fn update_window(conn: &mut TcpConnection) {
    if !conn.may_receive_data() {
        return;
    }
    let shift = conn.recv_shift(false);
    let offered = conn.offered_space();
    let window = (conn.rcv_window(false) as usize) << shift;
    // `rcv_window` grows the window only by a segment or half the buffer. A
    // pending delayed ACK carries that update while the peer still has half
    // the buffer or more to send into. Below that the peer can be held by the
    // window, so the update goes now, with any pending ACK, rather than at the
    // delayed-ACK timer: a peer that fills the window each round trip would
    // otherwise wait that timer out on each round. A closed window is below it.
    if window > offered && (conn.ack_deadline_ms.is_none() || offered < conn.rcv_limit() / 2) {
        conn.send_ack();
    }
}

/// Receive data from a connection
pub fn tcp_recv(conn_id: &ConnectionId, buf: &mut [u8]) -> Result<usize, &'static str> {
    let exists = with_tcp_connections(|connections| connections.contains_key(conn_id));
    if !exists {
        return Err("Connection not found");
    }
    match tcp_recvmsg(conn_id, RecvInto::Copy(buf), false, 0, false) {
        Ok(RecvResult::Data(n)) => Ok(n),
        Ok(RecvResult::Empty) => Err("No data available"),
        // End of file, and a reset, read as 0 on this path.
        Ok(RecvResult::Eof | RecvResult::Mark | RecvResult::Closed) | Err(_) => Ok(0),
    }
}

/// Check if a connection is established (or was established before remote close)
///
/// Returns true for:
/// - Established: Connection is fully open
/// - CloseWait: Remote closed, but handshake completed (read data, then close)
/// - FinWait1/FinWait2: We closed, but handshake completed
/// - Closing/LastAck/TimeWait: Connection closing but was established
///
/// Returns false for:
/// - SynSent: Still waiting for SYN-ACK
/// - SynReceived: Server still completing handshake
/// - Closed/Listen: Not connected
pub fn tcp_is_established(conn_id: &ConnectionId) -> bool {
    with_tcp_connections(|connections| {
        connections.get(conn_id).is_some_and(|conn| {
            // Connection is "established" for connect() purposes if handshake completed.
            // This includes states where one or both sides have initiated close.
            matches!(
                conn.state,
                TcpState::Established
                    | TcpState::CloseWait
                    | TcpState::FinWait1
                    | TcpState::FinWait2
                    | TcpState::Closing
                    | TcpState::LastAck
                    | TcpState::TimeWait
            )
        })
    })
}

/// Check if a connection failed (reset or closed during handshake)
pub fn tcp_is_failed(conn_id: &ConnectionId) -> bool {
    with_tcp_connections(|connections| {
        if let Some(conn) = connections.get(conn_id) {
            matches!(conn.state, TcpState::Closed | TcpState::TimeWait)
        } else {
            true // Connection not found = failed
        }
    })
}

/// The errno a reset left on a connection, cleared by reading it.
pub fn tcp_take_error(conn_id: &ConnectionId) -> Option<i32> {
    with_tcp_connections(|connections| connections.get_mut(conn_id)?.error.take())
}

/// Shutdown part of a full-duplex connection
/// shut_rd: stop receiving
/// shut_wr: stop sending (also sends FIN to remote)
pub fn tcp_shutdown(conn_id: &ConnectionId, shut_rd: bool, shut_wr: bool) {
    with_connection_notify(conn_id, |conn| {
        if shut_rd {
            conn.recv_shutdown = true;
        }
        if shut_wr && !conn.send_shutdown {
            // Send FIN, after the queued data, to signal we're done sending
            conn.queue_fin();
        }
        wake_connection_waiters(conn);
    });
}

/// Close a connection: its owner has let go of it. `reuse` is the owner's
/// SO_REUSEADDR, which a connection waiting in TIME_WAIT keeps.
pub fn tcp_close_connection(
    conn_id: &ConnectionId,
    abort: bool,
    reuse: bool,
) -> Result<(), &'static str> {
    with_tcp_connections(|connections| {
        let mut conn = connections.get_mut(conn_id).ok_or("Connection not found")?;
        conn.orphaned = true;
        conn.owner = None;
        conn.recv_shutdown = true;
        conn.claim.reuse = reuse;
        let reset = abort || !conn.rx_is_empty() || conn.pending_rx.next_seq().is_some();
        match conn.state {
            TcpState::Established
            | TcpState::CloseWait
            | TcpState::FinWait1
            | TcpState::FinWait2
            | TcpState::Closing
            | TcpState::LastAck
                if reset =>
            {
                conn.send_reset();
                conn.close_now();
            }
            TcpState::Established | TcpState::CloseWait => conn.queue_fin(),
            TcpState::FinWait2 => conn.timer_since_ms = now_ms(),
            TcpState::SynReceived => {
                conn.send_reset();
                conn.close_now();
            }
            TcpState::SynSent | TcpState::Listen => conn.close_now(),
            TcpState::FinWait1
            | TcpState::Closing
            | TcpState::TimeWait
            | TcpState::LastAck
            | TcpState::Closed => {}
        }
        conn.release_finished_stream();
        Ok(())
    })
}

/// Close a connection gracefully: `tcp_close_connection` without abort.
pub fn tcp_close(conn_id: &ConnectionId) -> Result<(), &'static str> {
    tcp_close_connection(conn_id, false, false)
}

/// Whether the FIN a close sent, or has still to send, awaits the peer's
/// acknowledgement (RFC 9293 3.3.2), which a lingering close waits for.
pub fn tcp_close_pending(conn_id: &ConnectionId) -> bool {
    with_tcp_connections(|connections| {
        connections.get(conn_id).is_some_and(|conn| {
            matches!(conn.state, TcpState::FinWait1 | TcpState::Closing | TcpState::LastAck)
        })
    })
}

/// Check if there's a connection ready to accept
pub fn tcp_has_pending(id: ListenerId) -> bool {
    tcp_pending_accept_depth(id) > 0
}

/// Return the number of connections ready for accept on a listener.
pub fn tcp_pending_accept_depth(id: ListenerId) -> usize {
    with_tcp(|tables| tables.listener(id).map_or(0, |listener| listener.children.waiting.len()))
}

/// Get connection state for debugging and introspection
pub fn tcp_get_state(conn_id: &ConnectionId) -> Option<TcpState> {
    with_tcp_connections(|connections| {
        let state = connections.get(conn_id).map(|conn| conn.state);
        state.or(connections.waiting_position(conn_id).map(|_| TcpState::TimeWait))
    })
}

// ============================================================================
// Blocking I/O support for the boot fixtures that drive a connection without a
// socket: waiter registration and wakeup by thread id.
// ============================================================================

/// Register a thread as waiting for data/state change on a connection
/// (recv/connect). False when there is no connection or no memory to record it.
pub fn tcp_register_recv_waiter(conn_id: &ConnectionId, thread_id: u64) -> bool {
    with_tcp_connections(|connections| {
        let Some(conn) = connections.get(conn_id) else {
            return false;
        };
        let mut waiting = conn.waiting_threads.lock();
        if waiting.contains(&thread_id) {
            return true;
        }
        if waiting.try_reserve(1).is_err() {
            return false;
        }
        waiting.push(thread_id);
        true
    })
}

/// Unregister a thread from waiting for data on a connection
pub fn tcp_unregister_recv_waiter(conn_id: &ConnectionId, thread_id: u64) {
    with_tcp_connections(|connections| {
        if let Some(conn) = connections.get(conn_id) {
            let mut waiting = conn.waiting_threads.lock();
            waiting.retain(|&id| id != thread_id);
        }
    });
}

/// Check if a connection has data available for recv
pub fn tcp_has_data(conn_id: &ConnectionId) -> bool {
    with_tcp_connections(|connections| {
        connections
            .get(conn_id)
            .map(|c| !c.rx_is_empty())
            .unwrap_or(false)
    })
}

/// Wake all threads waiting on a connection (called when its state changes),
/// and mark the change for the owning socket's next notice.
fn wake_connection_waiters(conn: &mut TcpConnection) {
    wake_connection(conn, CHANGED_ANY);
}

/// `wake_connection_waiters` for data or a FIN that arrived.
fn wake_connection_readers(conn: &mut TcpConnection) {
    wake_connection(conn, CHANGED_RX);
}

/// `wake_connection_waiters` for send space the peer's ACK freed.
fn wake_connection_writers(conn: &mut TcpConnection) {
    wake_connection(conn, CHANGED_TX);
}

fn wake_connection(conn: &mut TcpConnection, changed: u8) {
    conn.notify_pending |= changed;
    let mut waiting = conn.waiting_threads.lock();
    wake_waiting_threads(&mut waiting);
}

/// Hand each waiter to the scheduler. A retired waiter can be discarded.
fn wake_waiting_threads(waiting: &mut Vec<u64>) {
    for tid in waiting.drain(..) {
        if crate::task::scheduler::wake_thread_any_context(tid)
            == crate::task::scheduler::WakeOutcome::NoTarget
        {
            TCP_WAKE_REJECTED.fetch_add(1, Ordering::Relaxed);
        }
    }
}
