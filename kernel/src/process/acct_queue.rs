//! The order acct(2) writes its records in, apart from kernel state so host
//! tests can check it.
//!
//! Each exit that finds accounting on takes the next sequence number and
//! joins the end of a linked queue, both under the queue's lock, which the
//! exit takes under PROCESS_MANAGER: the queue is in termination order. A
//! node is storage the process already owns (its `CpuAccount`, in the
//! kernel), so joining allocates nothing and the queue has no length to run
//! out of. The writer takes nodes from the front. A file switch takes the
//! sequence number the next exit would get (`set_on`) and writes the nodes
//! numbered below it to the old file first (`pop` with that limit).
//! claim-lint:ok: tools/process-needs-host-tests/src/lib.rs
//! (k55_a_burst_past_the_queue_loses_no_record,
//! k55_a_switch_sends_earlier_records_to_the_old_file).

/// A queued exit: its sequence number and the link to the next one.
pub trait Node: Clone {
    fn seq(&self) -> u64;
    /// Unlink the node after this one and return it.
    fn take_next(&self) -> Option<Self>;
    fn set_next(&self, next: Self);
}

pub struct Queue<N> {
    head: Option<N>,
    tail: Option<N>,
    /// The sequence number the next exit takes.
    next: u64,
    on: bool,
}

impl<N: Node> Queue<N> {
    pub const fn new() -> Self {
        Self { head: None, tail: None, next: 0, on: false }
    }

    /// Turn admission on or off. Returns the switch point: the exits
    /// admitted before the change are numbered below it.
    pub fn set_on(&mut self, on: bool) -> u64 {
        self.on = on;
        self.next
    }

    /// Some admitted exit is not yet taken.
    pub fn waiting(&self) -> bool {
        self.head.is_some()
    }

    /// The nodes numbered below `limit` have been taken.
    pub fn reached(&self, limit: u64) -> bool {
        self.head.as_ref().map_or(true, |head| head.seq() >= limit)
    }

    /// An exit's sequence number while accounting is on. The caller stamps
    /// its node with it and `push`es the node before releasing the lock.
    pub fn admit(&mut self) -> Option<u64> {
        if !self.on {
            return None;
        }
        let seq = self.next;
        self.next += 1;
        Some(seq)
    }

    /// Put `node`, stamped with the number `admit` gave, at the end.
    pub fn push(&mut self, node: N) {
        match self.tail.replace(node.clone()) {
            Some(tail) => tail.set_next(node),
            None => self.head = Some(node),
        }
    }

    /// Take the front node if it is numbered below `limit`.
    pub fn pop(&mut self, limit: u64) -> Option<N> {
        if self.reached(limit) {
            return None;
        }
        let node = self.head.take()?;
        self.head = node.take_next();
        if self.head.is_none() {
            self.tail = None;
        }
        Some(node)
    }
}
