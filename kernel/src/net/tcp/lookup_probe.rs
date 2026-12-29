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

/// Isolate the global table from tests in the harness that keep their flows.
pub(crate) struct Fixture(TcpTables);

impl Fixture {
    pub(crate) fn new() -> Self {
        Self(with_tcp(|tables| {
            core::mem::replace(tables, TcpTables::new())
        }))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        with_tcp(|tables| core::mem::swap(tables, &mut self.0));
        FAIL.set(None);
    }
}

pub(crate) fn seed_wildcard(
    port: u16,
    owner_pid: crate::process::process::ProcessId,
) -> ListenerId {
    with_tcp(|tables| {
        let id = ListenerId {
            at: Ip::ANY_V4.into(),
            port,
            generation: NEXT_LISTENER_ID.fetch_add(1, Ordering::Relaxed),
        };
        tables
            .insert_listener(ListenSocket {
                id,
                children: Arc::new(Children::new(4)),
                owner_pid,
                claim: Claim::default(),
                fields: 64.into(),
                v6_socket: false,
                rcv_cap: DEFAULT_RCVBUF / 2,
                defer_seconds: 0,
                owner: None,
            })
            .unwrap();
        id
    })
}

/// The connections and the bindings that the tables have memory for.
pub(crate) fn table_sizes() -> [usize; 2] {
    with_tcp_connections(|conns| [conns.established.capacity(), conns.binds.capacity()])
}

/// The listeners that their table has memory for.
pub(crate) fn listener_table_size() -> usize {
    with_tcp(|tables| tables.listeners.capacity())
}

/// The entries a connection's send and receive buffers hold memory for.
pub(crate) fn stream_capacity(id: &ConnectionId) -> Option<(usize, usize)> {
    with_tcp_connections(|conns| {
        conns
            .get(id)
            .map(|conn| (conn.tx_buffer.capacity(), conn.rx_buffer.capacity()))
    })
}

pub(crate) fn parent(id: &ConnectionId) -> Option<ListenerId> {
    with_tcp_connections(|conns| conns.get(id).and_then(|conn| conn.parent))
}

pub(crate) fn remove(id: &ConnectionId) {
    with_tcp_connections(|conns| conns.remove(id));
}

pub(crate) fn has_listener(id: ListenerId) -> bool {
    with_tcp(|tables| tables.listener(id).is_some())
}
