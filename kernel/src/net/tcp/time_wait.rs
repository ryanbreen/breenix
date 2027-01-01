//! Connections in TIME_WAIT that no socket has any more (RFC 9293 3.6.1): small
//! records, found by their addresses and ports, of which the first to end is known,
//! in whatever order their sockets were closed.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use super::buckets::{Buckets, Room};
use super::queues::Deadlines;
use super::{
    is_far, is_fin_again, seq_lt, sequence_acceptable, transmit, tuple_key, Claim, ConnectionId, Key, Segment, TcpHeader,
    TIME_WAIT_MS, TX_PURE_ACKS, UNWANTED_ACK_MS,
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
    /// The scale of the windows it offered.
    pub shift: u8,
    pub v6_socket: bool,
    /// What signs the segments of both ends.
    pub key: Option<Arc<Key>>,
    /// What it holds its port with.
    pub claim: Claim,
    /// The connection's number (`snapshot`).
    pub number: u64,
    pub since_ms: u64,
    /// When a segment without data outside the window was last answered.
    pub answered_ms: Option<u64>,
    /// Its place among the ends.
    pub place: usize,
}

impl Waiting {
    pub fn id(&self) -> ConnectionId {
        let Segment { src_ip, src_port, dst_ip, dst_port, .. } = self.ack;
        ConnectionId { local_ip: src_ip, local_port: src_port, remote_ip: dst_ip, remote_port: dst_port }
    }

    pub fn end_ms(&self) -> u64 {
        self.since_ms + TIME_WAIT_MS
    }

    /// As `TcpConnection::is_far`.
    pub fn is_far(&self, header: &TcpHeader) -> bool {
        is_far(header, self.ack.ack, self.window, self.shift, self.mss)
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
        let next = self.ack.ack;
        let again = is_fin_again(header, len, next);
        let len = len as u32 + u32::from(flags.syn) + u32::from(flags.fin);
        let fits = sequence_acceptable(header.seq_num, len, next, self.window, self.mss);
        if flags.rst {
            return if fits && header.seq_num == next { After::Ends } else { After::Stays };
        }
        // The peer did not see the acknowledgment of its FIN, or sends what no one
        // will read. An acknowledgment alone says nothing new.
        if !fits || flags.syn || flags.ack && len != 0 {
            self.answer(len != 0, now);
        }
        if again { After::Again } else { After::Stays }
    }

    /// As `TcpConnection::answer_unwanted`.
    fn answer(&mut self, has_data: bool, now: u64) {
        if !has_data {
            if self.answered_ms.is_some_and(|last| now - last < UNWANTED_ACK_MS) {
                return;
            }
            self.answered_ms = Some(now);
        }
        if transmit(&self.ack, &[], self.key.as_ref()) {
            TX_PURE_ACKS.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub(super) struct TimeWait {
    pub table: Buckets<Waiting>,
    /// Their ends, the first of them first.
    ends: Deadlines,
}

impl TimeWait {
    pub const fn new() -> Self {
        Self { table: Buckets::new(), ends: Deadlines::new() }
    }

    pub fn position(&self, id: &ConnectionId) -> Option<usize> {
        self.table.position(tuple_key(id).bytes(), |waiting| waiting.id() == *id)
    }

    pub fn try_reserve_one(&mut self) -> Result<(), i32> {
        self.table.try_reserve_one()?;
        self.ends.try_reserve_one()
    }

    pub fn move_into(&mut self, room: &mut Room<Waiting>, ends: &mut Vec<(u64, usize)>) {
        self.table.move_into(room);
        self.ends.move_into(ends);
    }

    /// Add one there is room for.
    pub fn push_reserved(&mut self, waiting: Waiting) {
        let (at, end) = (self.table.len(), waiting.end_ms());
        self.table.push_reserved(tuple_key(&waiting.id()).bytes(), waiting);
        let table = &mut self.table;
        self.ends.push_reserved(at, |entry, place| table.get_mut(entry).place = place);
        self.set_end(at, end);
    }

    fn set_end(&mut self, at: usize, end: u64) {
        let table = &mut self.table;
        self.ends.set(table.get(at).place, end, |entry, place| table.get_mut(entry).place = place);
    }

    pub fn remove(&mut self, at: usize) -> Waiting {
        let table = &mut self.table;
        self.ends.remove(table.get(at).place, |entry, place| table.get_mut(entry).place = place);
        let gone = self.table.remove(at);
        if at < self.table.len() {
            self.ends.moved(self.table.get(at).place, at);
        }
        gone
    }

    /// When the first ends.
    pub fn first_end(&self) -> Option<u64> {
        self.ends.first().map(|(end, _)| end)
    }

    /// Take out the first if its time is up.
    pub fn take_ended(&mut self, now: u64) -> Option<Waiting> {
        let (end, first) = self.ends.first()?;
        (end <= now).then(|| self.remove(first))
    }

    /// Answer a segment for the record at `at`, which is returned if it ends that.
    pub fn answer(&mut self, at: usize, header: &TcpHeader, len: usize, now: u64) -> Option<Waiting> {
        match self.table.get_mut(at).take(header, len, now) {
            After::Stays => None,
            After::Ends => Some(self.remove(at)),
            After::Again => {
                let waiting = self.table.get_mut(at);
                waiting.since_ms = now;
                let end = waiting.end_ms();
                self.set_end(at, end);
                None
            }
        }
    }
}
