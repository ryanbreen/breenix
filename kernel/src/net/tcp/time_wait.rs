//! Connections in TIME_WAIT that no socket has any more (RFC 9293 3.6.1): small
//! records, found by their addresses and ports, that end in the order in which
//! they began.

use core::sync::atomic::{AtomicUsize, Ordering};

use super::buckets::Buckets;
use super::queues::{Link, Queue};
use super::{
    seq_lt, sequence_acceptable, transmit, tuple_key, Claim, ConnectionId, Segment, TcpHeader, TIME_WAIT_MS,
    TX_PURE_ACKS, UNWANTED_ACK_MS,
};

/// net.ipv4.tcp_max_tw_buckets: how many records there are at most. As on Linux,
/// a connection that would be one more is gone at once.
static MOST: AtomicUsize = AtomicUsize::new(32_768);

pub fn most() -> usize {
    MOST.load(Ordering::Relaxed)
}

pub fn set_most(most: u32) {
    MOST.store(most as usize, Ordering::Relaxed);
}

pub(super) struct Waiting {
    /// The acknowledgment that it answers with, which names both ends and the
    /// next sequence number of each.
    pub ack: Segment,
    /// The receive window, and the most data of a segment from the peer.
    pub window: u32,
    pub mss: u16,
    pub v6_socket: bool,
    /// What it holds its port with.
    pub claim: Claim,
    /// The connection's number (`snapshot`).
    pub number: u64,
    pub since_ms: u64,
    /// When a segment without data outside the window was last answered.
    pub answered_ms: Option<u64>,
    pub link: Link,
}

impl Waiting {
    pub fn id(&self) -> ConnectionId {
        let Segment { src_ip, src_port, dst_ip, dst_port, .. } = self.ack;
        ConnectionId { local_ip: src_ip, local_port: src_port, remote_ip: dst_ip, remote_port: dst_port }
    }

    pub fn end_ms(&self) -> u64 {
        self.since_ms + TIME_WAIT_MS
    }

    /// Whether `header` is a SYN that may begin another connection: one beyond all
    /// that the peer has sent, so no segment of the old connection (RFC 9293
    /// 3.6.1, and RFC 6191 section 2 for a connection without timestamps).
    pub fn may_begin_again(&self, header: &TcpHeader) -> bool {
        let flags = &header.flags;
        flags.syn && !flags.ack && !flags.rst && seq_lt(self.ack.ack, header.seq_num)
    }
}

/// What a segment does to a record.
#[derive(PartialEq, Eq)]
enum After {
    Stays,
    /// The two maximum segment lifetimes begin again.
    Again,
    Ends,
}

impl Waiting {
    /// Take a segment with `len` bytes of data (RFC 9293 3.10.7.4).
    fn take(&mut self, header: &TcpHeader, len: usize, now: u64) -> After {
        let flags = &header.flags;
        let len = len as u32 + u32::from(flags.syn) + u32::from(flags.fin);
        let next = self.ack.ack;
        let fits = sequence_acceptable(header.seq_num, len, next, self.window, self.mss);
        if flags.rst {
            return if fits && header.seq_num == next { After::Ends } else { After::Stays };
        }
        // The peer did not see the acknowledgment of its FIN, or sends what no one
        // will read. An acknowledgment alone says nothing new.
        if !fits || flags.syn || flags.ack && len != 0 {
            self.answer(len != 0, now);
        }
        if flags.fin && !fits { After::Again } else { After::Stays }
    }

    /// As `TcpConnection::answer_unwanted`.
    fn answer(&mut self, has_data: bool, now: u64) {
        if !has_data {
            if self.answered_ms.is_some_and(|last| now - last < UNWANTED_ACK_MS) {
                return;
            }
            self.answered_ms = Some(now);
        }
        if transmit(&self.ack, &[], [&[], &[]]) {
            TX_PURE_ACKS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) struct TimeWait {
    pub table: Buckets<Waiting>,
    /// From the first to end to the last.
    order: Queue,
}

fn link(waiting: &mut Waiting) -> &mut Link {
    &mut waiting.link
}

impl TimeWait {
    pub const fn new() -> Self {
        Self { table: Buckets::new(), order: Queue::new() }
    }

    pub fn position(&self, id: &ConnectionId) -> Option<usize> {
        self.table.position(tuple_key(id).bytes(), |waiting| waiting.id() == *id)
    }

    /// Add one there is room for.
    pub fn push_reserved(&mut self, waiting: Waiting) {
        let at = self.table.len();
        self.table.push_reserved(tuple_key(&waiting.id()).bytes(), waiting);
        self.order.push(&mut self.table, at, link, false);
    }

    pub fn remove(&mut self, at: usize) -> Waiting {
        self.order.remove(&mut self.table, at, link);
        let gone = self.table.remove(at);
        if at < self.table.len() {
            self.order.moved(&mut self.table, at, link);
        }
        gone
    }

    /// The first to end.
    pub fn first(&self) -> Option<&Waiting> {
        self.order.first().map(|at| self.table.get(at))
    }

    /// Take out the first if its time is up.
    pub fn take_ended(&mut self, now: u64) -> Option<Waiting> {
        let first = self.order.first()?;
        (self.table.get(first).end_ms() <= now).then(|| self.remove(first))
    }

    /// Answer a segment for the record at `at`, which is returned if it ends that.
    pub fn answer(&mut self, at: usize, header: &TcpHeader, len: usize, now: u64) -> Option<Waiting> {
        match self.table.get_mut(at).take(header, len, now) {
            After::Stays => None,
            After::Ends => Some(self.remove(at)),
            After::Again => {
                self.table.get_mut(at).since_ms = now;
                self.order.remove(&mut self.table, at, link);
                self.order.push(&mut self.table, at, link, false);
                None
            }
        }
    }
}
