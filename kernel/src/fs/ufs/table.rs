//! Pure per-mount request bookkeeping. The caller serializes access and wakes
//! waiters after releasing any locks that prohibit wakeups.

use alloc::collections::VecDeque;

pub const QUEUE_CAP: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Full,
    Eio,
    Enotconn,
}

struct Entry<Request, Waiter> {
    id: u64,
    request: Option<Request>,
    waiter: Waiter,
    deadline: u64,
}

/// Completion records carry the waiter and its result; producing one does not
/// wake the waiter. Deadlines and `expire` use the same caller-defined clock.
pub struct RequestTable<Request, Waiter, Reply> {
    entries: VecDeque<Entry<Request, Waiter>>,
    next_id: Option<u64>,
    /// How many requests were given back.
    returned: u64,
    is_dead: bool,
    reply: core::marker::PhantomData<Reply>,
}

impl<Request, Waiter, Reply> RequestTable<Request, Waiter, Reply> {
    pub fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            next_id: Some(0),
            returned: 0,
            is_dead: false,
            reply: core::marker::PhantomData,
        }
    }

    pub fn submit(
        &mut self,
        request: Request,
        waiter: Waiter,
        deadline: u64,
    ) -> Result<u64, Error> {
        if self.is_dead {
            return Err(Error::Enotconn);
        }
        if self.entries.len() == QUEUE_CAP {
            return Err(Error::Full);
        }
        // Exhaustion refuses new IDs; timeouts do not reset the counter.
        let id = self.next_id.ok_or(Error::Full)?;
        self.next_id = id.checked_add(1);
        self.entries.push_back(Entry {
            id,
            request: Some(request),
            waiter,
            deadline,
        });
        Ok(id)
    }

    /// How often a request came for the daemon to read: a new one, or one that
    /// was given back.
    pub fn arrivals(&self) -> u64 {
        self.next_id.unwrap_or(u64::MAX).wrapping_add(self.returned)
    }

    pub fn has_capacity(&self) -> bool {
        self.next_id.is_some() && self.entries.len() < QUEUE_CAP
    }

    pub fn take_next(&mut self) -> Option<(u64, Request)> {
        self.entries
            .iter_mut()
            .find_map(|entry| entry.request.take().map(|request| (entry.id, request)))
    }

    /// The record that `take_next` would give, so that a short read does not
    /// consume a daemon request.
    pub fn peek_next(&self) -> Option<(u64, &Request)> {
        self.entries.iter().find_map(|entry| entry.request.as_ref().map(|r| (entry.id, r)))
    }

    /// Undo `take_next` for a record that did not reach the daemon. It may have
    /// expired while user memory was faulted in.
    pub fn give_back(&mut self, id: u64, request: Request) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.id == id) {
            entry.request = Some(request);
            self.returned = self.returned.wrapping_add(1);
        }
    }

    /// Whether the daemon has, or had, the record of request `id`.
    pub fn is_taken(&self, id: u64) -> bool {
        !self.entries.iter().any(|entry| entry.id == id && entry.request.is_some())
    }

    /// Withdraw an interrupted caller's request without manufacturing a reply.
    pub fn cancel(&mut self, id: u64) {
        if let Some(index) = self.entries.iter().position(|entry| entry.id == id) {
            self.entries.remove(index);
        }
    }

    pub fn complete(&mut self, id: u64, reply: Reply) -> Option<(Waiter, Result<Reply, Error>)> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.id == id)?;
        let entry = self.entries.remove(index)?;
        Some((entry.waiter, Ok(reply)))
    }

    /// Take out the requests whose time is over, and give `failed` their
    /// waiters.
    pub fn expire(&mut self, now: u64, mut failed: impl FnMut(Waiter)) {
        let mut index = 0;
        while let Some(entry) = self.entries.get(index) {
            if entry.deadline > now {
                index += 1;
            } else if let Some(entry) = self.entries.remove(index) {
                failed(entry.waiter);
            }
        }
    }

    /// The daemon is gone: refuse requests from now on. Its last close comes
    /// here under the process manager's lock, where nothing may be allocated
    /// or freed, so the requests that wait stay for `take_ended`.
    pub fn end(&mut self) {
        self.is_dead = true;
    }

    /// The waiters of the requests that `end` left. The caller drops this
    /// after it releases the lock on the table.
    pub fn take_ended(&mut self) -> impl Iterator<Item = Waiter> + use<Request, Waiter, Reply> {
        let left = if self.is_dead { core::mem::take(&mut self.entries) } else { VecDeque::new() };
        left.into_iter().map(|entry| entry.waiter)
    }
}
