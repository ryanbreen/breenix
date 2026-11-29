//! Test-only candidate counts and reservation faults shared by TCP host fixtures.

use super::*;
use std::cell::Cell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Index {
    Established,
    Listener,
    Bind,
}

std::thread_local! {
    pub(crate) static VISITS: Cell<[usize; 3]> = const { Cell::new([0; 3]) };
    pub(crate) static FAIL: Cell<Option<Index>> = const { Cell::new(None) };
}

pub(super) fn visit(index: Index) {
    VISITS.with(|visits| {
        let mut counts = visits.get();
        counts[index as usize] += 1;
        visits.set(counts);
    });
}

pub(super) fn reserve(index: Index) -> Result<(), i32> {
    if FAIL.get() == Some(index) {
        FAIL.set(None);
        return Err(ENOMEM);
    }
    Ok(())
}

/// Isolate the test's index memberships from other scripted peers.
pub(crate) struct Fixture {
    _tables: ownership::fixtures::Tables,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self {
            _tables: ownership::fixtures::Tables::take(),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        FAIL.set(None);
    }
}

pub(crate) fn seed_wildcard(
    port: u16,
    owner_pid: crate::process::process::ProcessId,
) -> ListenerId {
    let id = ListenerId {
        addr: [0; 4],
        port,
        generation: 0,
    };
    let listener = Listener::try_new(ListenSocket {
        id,
        backlog: 4,
        owner_pid,
        reuse: false,
        ttl: 64,
        rcv_cap: DEFAULT_RCVBUF / 2,
        owner: None,
        closed: false,
        option_revision: 0,
        pending: Vec::new(),
        ready: VecDeque::new(),
    })
    .unwrap();
    ownership::insert_listener(listener, true).unwrap();
    id
}

pub(crate) fn tuple_shard(id: &ConnectionId) -> usize {
    ownership::connection_shard(id)
}

pub(crate) fn port_shard(port: u16) -> usize {
    ownership::port_shard(port)
}

pub(crate) fn parent(id: &ConnectionId) -> Option<ListenerId> {
    read_connection(id, |conn| conn.parent).flatten()
}

pub(crate) fn has_listener(id: ListenerId) -> bool {
    ownership::listener(id).is_some()
}
