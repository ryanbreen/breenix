//! Owned, bounded Unix messages. Rights remain counted open references while
//! queued and use the normal close hooks if the receiver discards them.

use super::addr::UnixName;
use super::object::UCred;
use crate::fs::attrs::Kuid;
use crate::ipc::fd::{FdKind, FileDescriptor};
use crate::ipc::user_ledger::{Refused, UserCharge, UserLedger};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::syscall::errno::{EAGAIN, EMSGSIZE, ENOMEM};
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

pub const MAX_RIGHTS: usize = 253;
pub const MAX_DATA: usize = 4 * 1024 * 1024;
const MAX_MESSAGES: usize = 1024;

// A bounded in-flight graph, including unnamed sockets. Checking all roots
// prevents a later send into a child from growing an existing chain past four.
const MAX_INFLIGHT: usize = 16384;
const ETOOMANYREFS: i32 = 109;
static INFLIGHT: AtomicUsize = AtomicUsize::new(0);
static NEXT_MESSAGE: AtomicUsize = AtomicUsize::new(1);

/// The descriptors that each user has in flight.
static USER_RIGHTS: UserLedger = UserLedger::new();
/// Those of each user's sends that wait for room in a queue. They are not in
/// flight yet, but they take from the same MAX_INFLIGHT, so they have a limit of
/// their own: MAX_WAITING, and one message past it.
static USER_WAITING: UserLedger = UserLedger::new();
const MAX_WAITING: u64 = 1024;

/// Who sends rights.
#[derive(Clone, Copy)]
pub struct RightsSender {
    /// The real user, whom they are charged to while they are in flight.
    pub uid: Kuid,
    /// The sending process's RLIMIT_NOFILE; None for a privileged one.
    pub limit: Option<u64>,
}

/// The place of a socket in the graph's nodes, or of an edge in its edges.
type Place = u16;
const NOWHERE: Place = Place::MAX;
const BUCKETS: usize = 4096;
const _: () = assert!(2 * MAX_INFLIGHT < NOWHERE as usize);

struct Edge {
    message: usize,
    from: Place,
    to: Place,
    weight: u8,
    /// The next edge that leads to the same node, as the last check linked them.
    next: Place,
}

/// A socket that an edge touches.
struct Node {
    socket: usize,
    /// How many ends of edges it is. A free place is none.
    ends: u32,
    /// The next node of its bucket, or the next free place.
    next: Place,
}

/// What a check finds of a node.
#[derive(Clone, Copy)]
struct Reach {
    /// How long a chain the node begins.
    depth: u8,
    /// Whether it is on the list of the nodes that rose.
    listed: bool,
    /// The next node on that list.
    next: Place,
    /// The first edge that leads to it.
    edges: Place,
}
const UNREACHED: Reach = Reach { depth: 0, listed: false, next: NOWHERE, edges: NOWHERE };
const MAX_DEPTH: u8 = 4;

/// Interrupts are masked while it is held, so a check costs a few looks at each
/// edge (see `measure`) and sorts or searches nothing: an edge names its sockets by
/// their places, and a socket's place is found through its bucket.
struct Graph {
    edges: Vec<Edge>,
    nodes: Vec<Node>,
    /// One for each node.
    reaches: Vec<Reach>,
    buckets: [Place; BUCKETS],
    free: Place,
    /// How often a check followed an edge.
    #[cfg(test)]
    followed: usize,
}

static RIGHTS_GRAPH: IrqSafeMutex<Graph> = IrqSafeMutex::new(Graph::new());

fn bucket(socket: usize) -> usize {
    (socket as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) as usize >> (usize::BITS - BUCKETS.ilog2())
}

impl Graph {
    const fn new() -> Self {
        Self {
            edges: Vec::new(),
            nodes: Vec::new(),
            reaches: Vec::new(),
            buckets: [NOWHERE; BUCKETS],
            free: NOWHERE,
            #[cfg(test)]
            followed: 0,
        }
    }

    /// Room for `count` more edges.
    fn try_reserve(&mut self, count: usize) -> Result<(), i32> {
        if self.edges.len() + count > MAX_INFLIGHT {
            return Err(ETOOMANYREFS);
        }
        self.edges.try_reserve(count).map_err(|_| ENOMEM)?;
        self.nodes.try_reserve(2 * count).map_err(|_| ENOMEM)?;
        self.reaches.try_reserve(2 * count).map_err(|_| ENOMEM)
    }

    /// The place of `socket`, which one more edge touches. There is room for it.
    fn enter(&mut self, socket: usize) -> Place {
        let head = &mut self.buckets[bucket(socket)];
        let mut at = *head;
        while at != NOWHERE {
            let node = &mut self.nodes[usize::from(at)];
            if node.socket == socket {
                node.ends += 1;
                return at;
            }
            at = node.next;
        }
        let node = Node { socket, ends: 1, next: *head };
        if self.free == NOWHERE {
            *head = self.nodes.len() as Place;
            self.nodes.push(node);
            self.reaches.push(UNREACHED);
        } else {
            *head = self.free;
            self.free = core::mem::replace(&mut self.nodes[usize::from(*head)], node).next;
        }
        *head
    }

    /// One edge fewer touches the node at `at`: its place is free after the last.
    fn leave(&mut self, at: Place) {
        let node = &mut self.nodes[usize::from(at)];
        node.ends -= 1;
        if node.ends != 0 {
            return;
        }
        let (socket, next) = (node.socket, core::mem::replace(&mut node.next, self.free));
        self.free = at;
        let mut link = &mut self.buckets[bucket(socket)];
        while *link != at {
            let before = usize::from(*link);
            link = &mut self.nodes[before].next;
        }
        *link = next;
    }

    /// Add an edge that there is room for.
    fn add(&mut self, message: usize, from: usize, to: usize, weight: u8) {
        let (from, to) = (self.enter(from), self.enter(to));
        self.edges.push(Edge { message, from, to, weight, next: NOWHERE });
    }

    fn remove(&mut self, message: usize) {
        let mut edges = core::mem::take(&mut self.edges);
        edges.retain(|edge| {
            if edge.message == message {
                self.leave(edge.from);
                self.leave(edge.to);
            }
            edge.message != message
        });
        self.edges = edges;
    }

    /// Whether no chain is too long, now that `message` has added its edges;
    /// else they are gone again.
    fn check(&mut self, message: usize) -> Result<(), i32> {
        let checked = self.measure();
        if checked.is_err() {
            self.remove(message);
        }
        checked
    }

    /// Find how long a chain each node begins, unless one is too long.
    ///
    /// Each edge is followed five times at most, however long a chain or a circle the
    /// edges of weight 0 make and in whatever order they stand: once at first, and then
    /// once each time that the node it leads to is taken from the list. A node is on
    /// that list only after its depth rose, and a depth never falls, so that is
    /// MAX_DEPTH times at most. Nothing is allocated: the links are in the edges and in
    /// `reaches`.
    fn measure(&mut self) -> Result<(), i32> {
        for edge in &self.edges {
            self.reaches[usize::from(edge.from)] = UNREACHED;
            self.reaches[usize::from(edge.to)] = UNREACHED;
        }
        for (at, edge) in self.edges.iter_mut().enumerate() {
            let first = &mut self.reaches[usize::from(edge.to)].edges;
            edge.next = core::mem::replace(first, at as Place);
        }
        let mut rose = NOWHERE;
        for at in 0..self.edges.len() {
            self.follow(at, &mut rose)?;
        }
        while rose != NOWHERE {
            let node = &mut self.reaches[usize::from(rose)];
            node.listed = false;
            rose = node.next;
            let mut at = node.edges;
            while at != NOWHERE {
                self.follow(usize::from(at), &mut rose)?;
                at = self.edges[usize::from(at)].next;
            }
        }
        Ok(())
    }

    /// The node that the edge at `at` leaves begins a chain over it. If that raises the
    /// node's depth, it goes on the list that begins with `rose`.
    fn follow(&mut self, at: usize, rose: &mut Place) -> Result<(), i32> {
        #[cfg(test)]
        {
            self.followed += 1;
        }
        let edge = &self.edges[at];
        let depth = self.reaches[usize::from(edge.to)].depth + edge.weight;
        if depth > MAX_DEPTH {
            return Err(ETOOMANYREFS);
        }
        let from = &mut self.reaches[usize::from(edge.from)];
        if depth > from.depth {
            from.depth = depth;
            if !from.listed {
                from.listed = true;
                from.next = core::mem::replace(rose, edge.from);
            }
        }
        Ok(())
    }
}

/// A socket keeps another one that is no right in its queue: a listener the server
/// endpoint of a queued accept, and a receiver the sender that waits for its room.
/// That edge costs nothing, so it makes no chain longer, but rights that lead back
/// over it close a circle.
pub struct PendingLink(usize);
impl PendingLink {
    pub fn new(keeper: usize, kept: usize) -> Result<Self, i32> {
        let id = NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed);
        let mut graph = RIGHTS_GRAPH.lock();
        graph.try_reserve(1)?;
        graph.add(id, keeper, kept, 0);
        graph.check(id)?;
        Ok(Self(id))
    }
}
impl Drop for PendingLink {
    fn drop(&mut self) {
        RIGHTS_GRAPH.lock().remove(self.0);
    }
}

pub struct UnixMsg {
    pub data: Vec<u8>,
    pub rights: Vec<FileDescriptor>,
    pub cred: UCred,
    pub from: UnixName,
    offset: usize,
    flight_charge: usize,
    user_charge: Option<UserCharge>,
    graph_id: usize,
    /// While the send waits: the receiver keeps the sending socket.
    waits: Option<PendingLink>,
}

impl UnixMsg {
    pub fn new(
        data: &[u8],
        rights: Vec<FileDescriptor>,
        cred: UCred,
        from: UnixName,
    ) -> Result<Self, i32> {
        match Self::admit(data, rights.len()) {
            Ok(data) => Ok(Self {
                data,
                flight_charge: rights.len(),
                rights,
                cred,
                from,
                offset: 0,
                user_charge: None,
                graph_id: 0,
                waits: None,
            }),
            Err(errno) => {
                close_rights(rights);
                Err(errno)
            }
        }
    }

    /// A copy of `data`, with `rights` descriptors counted in flight.
    fn admit(data: &[u8], rights: usize) -> Result<Vec<u8>, i32> {
        if rights > MAX_RIGHTS || data.len() > MAX_DATA {
            return Err(EMSGSIZE);
        }
        let mut copy = Vec::new();
        copy.try_reserve_exact(data.len()).map_err(|_| ENOMEM)?;
        copy.extend_from_slice(data);
        INFLIGHT
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(rights).filter(|n| *n <= MAX_INFLIGHT)
            })
            .map_err(|_| ETOOMANYREFS)?;
        Ok(copy)
    }

    /// The rights go in flight: `receiver`'s queue has room for the message.
    /// unix(7) ETOOMANYREFS: "the number of "in-flight" file descriptors exceeds
    /// the RLIMIT_NOFILE resource limit and the caller has neither the
    /// CAP_SYS_RESOURCE nor the CAP_SYS_ADMIN capability". As on Linux, the number
    /// is the user's, over all processes, what counts is how many were in flight
    /// before this message, and a send that waits has none in flight.
    pub fn enter_flight(&mut self, sender: RightsSender, receiver: usize) -> Result<(), i32> {
        self.charge_sender(&USER_RIGHTS, sender.uid, sender.limit)?;
        self.waits = None;
        self.register_rights(receiver)
    }

    /// The send over `sending` waits for room in `receiver`'s queue, and holds the
    /// rights and `sending` itself meanwhile. So they count in the graph as if they
    /// were in that queue: if one of them is what keeps the receiver, and so nobody
    /// else may ever read from it, the send is refused, and so is a later one that
    /// would bring that about. Two sends may wait for each other's socket, though,
    /// as two that carry data alone may: other threads can read from both.
    pub fn wait_for_room(&mut self, sender: RightsSender, sending: usize, receiver: usize) -> Result<(), i32> {
        if self.user_charge.is_none() {
            self.charge_sender(&USER_WAITING, sender.uid, sender.limit.map(|_| MAX_WAITING))?;
        }
        if self.waits.is_none() {
            self.waits = Some(PendingLink::new(receiver, sending)?);
        }
        self.register_rights(receiver)
    }

    /// Charge the rights to `uid` in `ledger`, in place of what they were charged to.
    fn charge_sender(&mut self, ledger: &'static UserLedger, uid: Kuid, limit: Option<u64>) -> Result<(), i32> {
        let count = self.rights.len();
        let admit = |total: usize| limit.is_none_or(|limit| (total - count) as u64 <= limit);
        self.user_charge = Some(ledger.charge(uid, count, admit).map_err(|refused| match refused {
            Refused::Limit => ETOOMANYREFS,
            Refused::Memory => ENOMEM,
        })?);
        Ok(())
    }

    pub fn register_rights(&mut self, receiver: usize) -> Result<(), i32> {
        let sockets = || {
            self.rights.iter().filter_map(|right| match &right.kind {
                FdKind::Socket(socket) if socket.family == 1 => Some(alloc::sync::Arc::as_ptr(socket) as usize),
                _ => None,
            })
        };
        let count = sockets().count();
        if self.graph_id != 0 || count == 0 {
            return Ok(());
        }
        let id = NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed);
        let mut graph = RIGHTS_GRAPH.lock();
        graph.try_reserve(count)?;
        sockets().for_each(|socket| graph.add(id, receiver, socket, 1));
        graph.check(id)?;
        drop(graph);
        self.graph_id = id;
        Ok(())
    }
    fn leave_flight(&mut self) {
        self.waits = None;
        if self.graph_id != 0 {
            RIGHTS_GRAPH.lock().remove(self.graph_id);
            self.graph_id = 0;
        }
        INFLIGHT.fetch_sub(core::mem::take(&mut self.flight_charge), Ordering::AcqRel);
        self.user_charge = None;
    }
    pub fn bytes(&self) -> &[u8] {
        &self.data[self.offset..]
    }
    pub fn consume(&mut self, bytes: usize) {
        self.offset += bytes.min(self.bytes().len());
    }
    /// What the message takes of its queue's limit.
    pub fn charge(&self) -> usize {
        self.bytes().len().max(1) + self.rights.len() * core::mem::size_of::<FileDescriptor>()
    }
}

impl Drop for UnixMsg {
    fn drop(&mut self) {
        self.leave_flight();
        close_rights(core::mem::take(&mut self.rights));
    }
}

fn close_rights(rights: Vec<FileDescriptor>) {
    if !rights.is_empty() {
        crate::task::process_task::close_extracted_fds(rights.into_iter().enumerate());
    }
}

pub struct UnixQueue {
    messages: VecDeque<UnixMsg>,
    bytes: usize,
}

impl UnixQueue {
    pub const fn new() -> Self {
        Self {
            messages: VecDeque::new(),
            bytes: 0,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.messages.is_empty()
    }
    pub fn room(&self, limit: usize) -> usize {
        if self.messages.len() >= MAX_MESSAGES {
            0
        } else {
            limit.saturating_sub(self.bytes)
        }
    }
    pub fn charged_bytes(&self) -> usize {
        self.bytes
    }
    /// What FIONREAD counts: the next record, or with `all` whatever there is.
    pub fn unread(&self, all: bool) -> usize {
        if all { self.bytes } else { self.front().map_or(0, |message| message.bytes().len()) }
    }
    pub fn stream_room(&self, limit: usize) -> usize {
        if self.messages.back().is_some_and(|m| m.rights.is_empty()) {
            limit.saturating_sub(self.bytes)
        } else {
            self.room(limit)
        }
    }
    /// Adjacent plain stream writes share storage; record sockets always use
    /// push instead. Ancillary data and credential boundaries are retained.
    pub fn push_stream(&mut self, msg: UnixMsg, limit: usize) -> Result<(), (i32, UnixMsg)> {
        if msg.rights.is_empty() {
            if let Some(last) = self.messages.back_mut() {
                if last.rights.is_empty()
                    && last.from == msg.from
                    && last.cred == msg.cred
                {
                    let before = last.charge();
                    let additional = msg.bytes().len();
                    if additional > limit.saturating_sub(self.bytes) {
                        return Err((EAGAIN, msg));
                    }
                    // Consumed prefixes cannot make physical storage grow
                    // beyond the byte budget as readers and writers alternate.
                    if last.offset != 0 {
                        let remaining = last.bytes().len();
                        last.data.copy_within(last.offset.., 0);
                        last.data.truncate(remaining);
                        last.offset = 0;
                    }
                    if last.data.try_reserve(additional).is_err() {
                        return Err((ENOMEM, msg));
                    }
                    last.data.extend_from_slice(msg.bytes());
                    self.bytes += last.charge() - before;
                    return Ok(());
                }
            }
        }
        self.push(msg, limit)
    }
    pub fn push(&mut self, msg: UnixMsg, limit: usize) -> Result<(), (i32, UnixMsg)> {
        let charge = msg.charge();
        if charge > limit {
            return Err((EMSGSIZE, msg));
        }
        if charge > self.room(limit) {
            return Err((EAGAIN, msg));
        }
        if self.messages.try_reserve(1).is_err() {
            return Err((ENOMEM, msg));
        }
        self.bytes += charge;
        self.messages.push_back(msg);
        Ok(())
    }
    pub fn front(&self) -> Option<&UnixMsg> {
        self.messages.front()
    }
    pub fn iter(&self) -> impl Iterator<Item = &UnixMsg> {
        self.messages.iter()
    }
    pub fn front_mut(&mut self) -> Option<&mut UnixMsg> {
        self.messages.front_mut()
    }
    #[cfg(test)]
    pub fn pop(&mut self) -> Option<UnixMsg> {
        let msg = self.messages.pop_front()?;
        self.bytes -= msg.charge();
        Some(msg)
    }
    /// Drop the first message, where it stands: taking it out would copy its 21 words.
    pub fn discard(&mut self) {
        if let Some(msg) = self.messages.front() {
            self.bytes -= msg.charge();
            self.messages.drain(..1);
        }
    }
    pub fn consume(&mut self, n: usize) {
        if let Some(msg) = self.messages.front_mut() {
            let before = msg.charge();
            msg.consume(n);
            self.bytes -= before - msg.charge();
        }
    }
    pub fn take_rights(&mut self) -> Vec<FileDescriptor> {
        let Some(msg) = self.messages.front_mut() else {
            return Vec::new();
        };
        let before = msg.charge();
        msg.leave_flight();
        let rights = core::mem::take(&mut msg.rights);
        self.bytes -= before - msg.charge();
        rights
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A graph with an edge of each `(from, to, weight)`, in that order.
    fn graph(edges: impl ExactSizeIterator<Item = (usize, usize, u8)>) -> Graph {
        let mut graph = Graph::new();
        graph.try_reserve(edges.len()).unwrap();
        edges.enumerate().for_each(|(message, (from, to, weight))| graph.add(message, from, to, weight));
        graph
    }

    #[test]
    fn a_circle_that_costs_nothing_is_measured_and_allowed() {
        for count in [1, 2, 20] {
            let mut graph = graph((0..count).map(|at| (at, (at + 1) % count, 0)));
            assert_eq!(graph.measure(), Ok(()));
            assert!(graph.followed <= 5 * count);
            graph.try_reserve(1).unwrap();
            graph.add(count, 0, count, 1);
            assert_eq!(graph.measure(), Ok(()), "a right that the circle holds");
            assert!(graph.reaches[..count].iter().all(|reach| reach.depth == 1));
        }
    }

    /// As many edges as there may be, but one: a chain of sends that wait, whose free
    /// end holds chains of one, two, and four rights. Each edge is followed five times
    /// at most, in whatever order they stand, and a chain of five is still found.
    #[test]
    fn a_check_of_the_longest_chain_follows_each_edge_five_times_at_most() {
        const RIGHTS: [(usize, usize, u8); 7] = [
            (0, MAX_INFLIGHT, 1),
            (0, MAX_INFLIGHT + 1, 1),
            (MAX_INFLIGHT + 1, MAX_INFLIGHT + 2, 1),
            (0, MAX_INFLIGHT + 3, 1),
            (MAX_INFLIGHT + 3, MAX_INFLIGHT + 4, 1),
            (MAX_INFLIGHT + 4, MAX_INFLIGHT + 5, 1),
            (MAX_INFLIGHT + 5, MAX_INFLIGHT + 6, 1),
        ];
        const COUNT: usize = MAX_INFLIGHT - 1;
        const LINKS: usize = COUNT - RIGHTS.len();
        let edge = |at: usize| if at < LINKS { (at + 1, at, 0) } else { RIGHTS[at - LINKS] };
        let orders: [fn(usize) -> usize; 3] = [|at| at, |at| COUNT - 1 - at, |at| at * 7919 % COUNT];
        for order in orders {
            let mut graph = graph((0..COUNT).map(|at| edge(order(at))));
            assert_eq!(graph.measure(), Ok(()));
            assert!(graph.followed <= 5 * COUNT, "{} for {COUNT} edges", graph.followed);
            let end = graph.enter(LINKS);
            assert_eq!(graph.reaches[usize::from(end)].depth, MAX_DEPTH);
            graph.leave(end);
            graph.followed = 0;
            graph.try_reserve(1).unwrap();
            graph.add(COUNT, 2 * MAX_INFLIGHT, LINKS, 1);
            assert_eq!(graph.check(COUNT), Err(ETOOMANYREFS), "a chain of five");
            assert!(graph.followed <= 5 * MAX_INFLIGHT);
            assert_eq!(graph.edges.len(), COUNT);
        }
    }
}
