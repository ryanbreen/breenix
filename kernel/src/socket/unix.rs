//! Unix stream, datagram and sequenced-packet sockets with inode and abstract names.
//! Queued rights retain their counted descriptions; weak peer links preserve EOF.
// The Unix protocol keeps all queues and state behind one masked mutex per
// socket. Peer links are weak; pending accepts retain the server endpoint.
// No wake, filesystem lookup, user copy or descriptor close runs under it.
use super::addr::{SockAddr, UnixName};
use super::object::{rights_sender, OptBuf, ProtoOps, RecvMsg, SendMsg, Socket, SocketProto, UCred};
use super::unix_msg::{PendingLink, UnixMsg, UnixQueue};
use super::unix_ns;
use super::wait::wait_until;
use crate::fs::attrs::Kuid;
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::net::diag::UnixRow;
use crate::syscall::errno::*;
use alloc::collections::VecDeque;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

const ESOCKTNOSUPPORT: i32 = 94;
const STREAM: u16 = 1;
const DGRAM: u16 = 2;
const SEQPACKET: u16 = 5;
const PEEK: u32 = 2;
const TRUNC: u32 = 0x20;
const WAITALL: u32 = 0x100;
const OOB: u32 = 1;
const MAX_BACKLOG: usize = 4096;
const MAX_QUEUE_BYTES: usize = super::unix_msg::MAX_DATA;
static CONNECT_LOCK: IrqSafeMutex<()> = IrqSafeMutex::new(());
static NEXT_AUTOBIND: AtomicU32 = AtomicU32::new(0);

/// Breenix SOL_SOCKET boolean: refuse non-root writers to this endpoint.
/// Credentials come from the current send, including an inherited descriptor.
const SO_BREENIX_ROOT_ONLY: i32 = 0x4252_0001;
fn authorize_sender(root_only: bool, sender: &UCred) -> Result<(), i32> {
    if root_only && sender.user.is_none_or(|(user, _)| user != Kuid::ROOT) { Err(EPERM) } else { Ok(()) }
}

struct Pending {
    socket: Arc<Socket>,
    _link: PendingLink,
}

/// What a datagram socket's senders learn of its changes by. connect(2) of such a
/// socket is one-way: its peer need not be connected back, and does not know it. So
/// each sender holds this beside its peer, and it outlives the peer.
struct Changes {
    /// Goes up by one after each change that can give a sender another answer (a
    /// datagram taken, a shutdown, the end), whether or not anybody asked.
    count: AtomicU64,
    /// The senders on which a wait begins. The next change wakes every wait on each
    /// of them, once: a wait asks again when it sleeps again.
    asking: IrqSafeMutex<Vec<Weak<Socket>>>,
}
impl Changes {
    /// Called with no protocol lock held, once the change is there for `poll` to see.
    /// A wait asks and then looks, so its look sees the count, or this finds it asking.
    fn one_more(&self) {
        self.count.fetch_add(1, Ordering::AcqRel);
        let asking = core::mem::take(&mut *self.asking.lock());
        for sender in asking.iter().filter_map(Weak::upgrade) {
            sender.common.notify_every_wait();
        }
    }
}

struct UnixState {
    name: UnixName,
    bound: bool,
    binding: bool,
    reset: bool,
    namespace_id: usize,
    /// The device and the inode of the path that it is bound to, or that it was
    /// accepted at.
    place: Option<(u64, u64)>,
    /// It waits for accept(2), and no program has it yet.
    waits: bool,
    listening: bool,
    backlog: usize,
    pending: VecDeque<Pending>,
    writers: Vec<Weak<Socket>>,
    peer: Option<Weak<Socket>>,
    peer_name: UnixName,
    peer_cred: UCred,
    listen_cred: UCred,
    connected: bool,
    peer_write_closed: bool,
    peer_read_closed: bool,
    released: bool,
    rx: UnixQueue,
    receiving: bool,
    /// A datagram socket's own changes, from the first connection to it on.
    changes: Option<Arc<Changes>>,
    /// Those of its peer, and what `peer_count` adds to their count.
    followed: Option<Arc<Changes>>,
    past: u64,
}
impl UnixState {
    fn new() -> Self {
        Self {
            name: UnixName::Unnamed,
            bound: false,
            binding: false,
            reset: false,
            namespace_id: 0,
            place: None,
            waits: false,
            listening: false,
            backlog: 1,
            pending: VecDeque::new(),
            writers: Vec::new(),
            peer: None,
            peer_name: UnixName::Unnamed,
            peer_cred: UCred::NONE,
            listen_cred: UCred::NONE,
            connected: false,
            peer_write_closed: false,
            peer_read_closed: false,
            released: false,
            rx: UnixQueue::new(),
            receiving: false,
            changes: None,
            followed: None,
            past: 0,
        }
    }

    fn changes(&mut self) -> Result<Arc<Changes>, i32> {
        if let Some(changes) = &self.changes {
            return Ok(changes.clone());
        }
        let changes = Changes { count: AtomicU64::new(0), asking: IrqSafeMutex::new(Vec::new()) };
        let changes = Arc::try_new(changes).map_err(|_| ENOMEM)?;
        self.changes = Some(changes.clone());
        Ok(changes)
    }

    /// Goes up with each change of the peer and with each change of who that is.
    fn peer_count(&self) -> u64 {
        self.past.wrapping_add(self.followed.as_ref().map_or(0, |peer| peer.count.load(Ordering::Acquire)))
    }

    /// The peer's changes are these from now on. Called under the lock that `peer`
    /// changes under. `peer_count` goes on from where it is, plus one.
    fn follow(&mut self, changes: Option<Arc<Changes>>) {
        let next = self.peer_count().wrapping_add(1);
        self.followed = changes;
        self.past = 0;
        self.past = next.wrapping_sub(self.peer_count());
    }
}

pub struct UnixSock {
    kind: u16,
    inner: IrqSafeMutex<UnixState>,
}
impl UnixSock {
    pub fn supports_kind(kind: u16) -> bool {
        matches!(kind, STREAM | DGRAM | SEQPACKET)
    }

    pub fn new(kind: u16) -> Self {
        Self {
            kind,
            inner: IrqSafeMutex::new(UnixState::new()),
        }
    }

    pub fn new_pair(kind: u16, cred: UCred) -> Result<(Arc<Socket>, Arc<Socket>), i32> {
        if !Self::supports_kind(kind) {
            return Err(ESOCKTNOSUPPORT);
        }
        let a = Socket::new(1, kind, 0, SocketProto::Unix(Self::new(kind)))?;
        let b = Socket::new(1, kind, 0, SocketProto::Unix(Self::new(kind)))?;
        Self::link(&a, &b, UnixName::Unnamed, UnixName::Unnamed, &cred, &cred);
        if kind == DGRAM {
            // Each may be connected to another later, and is then a one-way peer.
            for (sender, peer) in [(&a, &b), (&b, &a)] {
                let changes = Self::of(peer).inner.lock().changes()?;
                Self::of(sender).inner.lock().follow(Some(changes));
            }
        }
        Ok((a, b))
    }

    pub(crate) fn detach(&mut self) -> Self {
        let state = core::mem::replace(&mut *self.inner.lock(), UnixState::new());
        Self {
            kind: self.kind,
            inner: IrqSafeMutex::new(state),
        }
    }

    fn of(sk: &Socket) -> &Self {
        match &sk.proto {
            SocketProto::Unix(unix) => unix,
            _ => unreachable!(),
        }
    }
    fn link(
        a: &Arc<Socket>,
        b: &Arc<Socket>,
        aname: UnixName,
        bname: UnixName,
        ac: &UCred,
        bc: &UCred,
    ) {
        {
            let mut s = Self::of(a).inner.lock();
            s.peer = Some(Arc::downgrade(b));
            s.peer_name = bname;
            s.peer_cred = bc.clone();
            s.connected = true;
            s.peer_read_closed = false;
            s.peer_write_closed = false;
        }
        {
            let mut s = Self::of(b).inner.lock();
            s.peer = Some(Arc::downgrade(a));
            s.peer_name = aname;
            s.peer_cred = ac.clone();
            s.connected = true;
            s.peer_read_closed = false;
            s.peer_write_closed = false;
        }
    }
    fn peer(&self) -> Option<Arc<Socket>> {
        self.inner.lock().peer.as_ref().and_then(Weak::upgrade)
    }
    fn register_writer(writers: &mut Vec<Weak<Socket>>, sk: &Arc<Socket>) -> Result<(), i32> {
        writers.retain(|weak| weak.strong_count() != 0);
        if writers
            .iter()
            .any(|weak| weak.as_ptr() == Arc::as_ptr(sk))
        {
            return Ok(());
        }
        if writers.len() == MAX_BACKLOG {
            return Err(ENOBUFS);
        }
        writers.try_reserve(1).map_err(|_| ENOMEM)?;
        writers.push(Arc::downgrade(sk));
        Ok(())
    }
    /// Tell the calls that wait for room or for a place in the backlog, and a datagram
    /// socket's senders, of a change.
    fn notify_writers(&self) {
        let writers = core::mem::take(&mut self.inner.lock().writers);
        for weak in writers {
            if let Some(writer) = weak.upgrade() {
                writer.common.notify();
            }
        }
        if self.kind == DGRAM {
            let changes = self.inner.lock().changes.clone();
            if let Some(changes) = changes {
                changes.one_more();
            }
        }
    }
    #[cfg(feature = "boot_tests")]
    pub(crate) fn is_peer(&self, other: &Arc<Socket>) -> bool {
        self.inner
            .lock()
            .peer
            .as_ref()
            .is_some_and(|peer| peer.as_ptr() == Arc::as_ptr(other))
    }

    #[cfg(feature = "boot_tests")]
    pub(crate) fn write_witness(&self, sk: &Socket, tid: u64) -> (u64, u64, u64) {
        let queued = sk.common.wq.contains_waiter(tid) as u64;
        let occupancy = if let Some(peer) = self.peer() {
            let state = Self::of(&peer).inner.lock();
            let bytes = state.rx.charged_bytes() as u64;
            drop(state);
            bytes
        } else {
            0
        };
        (
            queued,
            occupancy,
            sk.common.sndbuf().min(MAX_QUEUE_BYTES) as u64,
        )
    }
    /// unix(7): a socket with SO_PASSCRED that was not bound gets a name of its own when
    /// it connects or sends to one, so that who hears of it can answer.
    fn name_for_cred(&self, sk: &Arc<Socket>) -> Result<(), i32> {
        if !sk.common.passes_cred() || self.inner.lock().bound {
            return Ok(());
        }
        self.bind(sk, &SockAddr::Unix(UnixName::Unnamed))
    }
    fn autobind(&self, sk: &Arc<Socket>) -> Result<(UnixName, Option<(u64, u64)>), i32> {
        for _ in 0..(1 << 20) {
            let id = NEXT_AUTOBIND.fetch_add(1, Ordering::Relaxed) & 0xfffff;
            let mut name = Vec::new();
            name.try_reserve_exact(5).map_err(|_| ENOMEM)?;
            for shift in [16, 12, 8, 4, 0] {
                name.push(b"0123456789abcdef"[((id >> shift) & 15) as usize]);
            }
            let name = UnixName::Abstract(name);
            match unix_ns::bind_name(&name, Arc::downgrade(sk)) {
                Ok(place) => return Ok((name, place)),
                Err(EADDRINUSE) => {}
                Err(e) => return Err(e),
            }
        }
        Err(ENOSPC)
    }
}
impl UnixSock {
    /// Snapshot a receive while serializing readers, run the syscall's delivery
    /// with no protocol lock held, then commit consumption. A failed user copy
    /// leaves both bytes and original counted descriptors in the queue.
    pub(crate) fn receive_with(
        &self,
        sk: &Arc<Socket>,
        msg: &mut RecvMsg,
        mut deliver: impl FnMut(&mut RecvMsg) -> Result<(), i32>,
    ) -> Result<usize, i32> {
        if msg.flags & OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        if self.kind == STREAM && msg.cap == 0 {
            deliver(msg)?;
            return Ok(0);
        }
        let peek = msg.flags & PEEK != 0;
        let deadline = sk.common.rcv_deadline();
        let mut copied = 0;
        let mut other_sender = false;
        let tells_sender = sk.common.passes_cred();
        loop {
            let start = msg.data.len();
            let snapshot = wait_until(sk, msg.nonblock, deadline, || {
                let mut state = self.inner.lock();
                if state.receiving {
                    return None;
                }
                if state.rx.is_empty() {
                    if state.reset {
                        state.reset = false;
                        return Some(Err(ECONNRESET));
                    }
                    if sk.common.shut_rd() {
                        return Some(Ok((0, 0, true)));
                    }
                    if self.kind != DGRAM && !state.connected {
                        return Some(Err(ENOTCONN));
                    }
                    if self.kind != DGRAM
                        && (state.peer_write_closed
                            || state.peer.as_ref().is_some_and(|p| p.strong_count() == 0))
                    {
                        return Some(Ok((0, 0, true)));
                    }
                    return None;
                }
                let result = (|| {
                    let mut n = 0;
                    let mut length = 0;
                    for front in state.rx.iter() {
                        // unix(7): "bytes from different senders" are not one read
                        // where the reader asks who sent them.
                        if tells_sender {
                            if copied + n == 0 {
                                msg.cred = Some(front.cred.clone());
                            } else if msg.cred.as_ref() != Some(&front.cred) {
                                other_sender = true;
                                break;
                            }
                        }
                        length = front.bytes().len();
                        let take = length.min(msg.cap - copied - n);
                        msg.data.try_reserve(take).map_err(|_| ENOMEM)?;
                        if n == 0 {
                            msg.from = match copy_name(&front.from)? {
                                UnixName::Unnamed => None,
                                name => Some(SockAddr::Unix(name)),
                            };
                        }
                        if !front.rights.is_empty() {
                            msg.rights = crate::ipc::fd::FileDescriptor::try_counted_copies(
                                front.rights.iter().map(Ok),
                            )?;
                        }
                        msg.data.extend_from_slice(&front.bytes()[..take]);
                        n += take;
                        if self.kind != STREAM {
                            if take < length {
                                msg.out_flags |= TRUNC;
                            }
                            break;
                        }
                        if copied + n == msg.cap || !msg.rights.is_empty() {
                            break;
                        }
                    }
                    Ok((n, length, false))
                })();
                if result.is_ok() {
                    state.receiving = true;
                }
                Some(result)
            });
            let (n, length, eof) = match snapshot {
                Ok(snapshot) => snapshot,
                Err(e) => {
                    msg.data.truncate(start);
                    crate::task::process_task::close_extracted_fds(
                        core::mem::take(&mut msg.rights).into_iter().enumerate(),
                    );
                    return if copied > 0 { Ok(copied) } else { Err(e) };
                }
            };
            let had_rights = !msg.rights.is_empty();
            let delivered = deliver(msg);
            let mut originals = Vec::new();
            if !eof {
                let mut state = self.inner.lock();
                if delivered.is_ok() && !peek {
                    if self.kind != STREAM {
                        originals = state.rx.take_rights();
                        state.rx.discard();
                    } else {
                        let mut left = n;
                        while let Some(front) = state.rx.front() {
                            let take = front.bytes().len().min(left);
                            let has_rights = !front.rights.is_empty();
                            if has_rights {
                                originals = state.rx.take_rights();
                            }
                            state.rx.consume(take);
                            left -= take;
                            if state.rx.front().is_some_and(|m| m.bytes().is_empty()) {
                                state.rx.discard();
                            }
                            if left == 0 || has_rights {
                                break;
                            }
                        }
                    }
                }
                state.receiving = false;
            }
            // A close may release another socket; never run it with our mutex.
            crate::task::process_task::close_extracted_fds(originals.into_iter().enumerate());
            sk.common.notify();
            self.notify_writers();
            if let Some(peer) = self.peer() {
                peer.common.notify();
            }
            if let Err(e) = delivered {
                msg.data.truncate(start);
                crate::task::process_task::close_extracted_fds(
                    core::mem::take(&mut msg.rights).into_iter().enumerate(),
                );
                return if copied > 0 { Ok(copied) } else { Err(e) };
            }
            copied += if self.kind != STREAM && msg.flags & TRUNC != 0 {
                length
            } else {
                n
            };
            if eof
                || self.kind != STREAM
                || peek
                || msg.flags & WAITALL == 0
                || copied == msg.cap
                || had_rights
                || other_sender
            {
                return Ok(copied);
            }
        }
    }
}

impl ProtoOps for UnixSock {
    /// A Unix socket carries no urgent data, so it is never at a mark.
    fn at_mark(&self, _sk: &Socket) -> Result<bool, i32> {
        Ok(false)
    }

    fn bind(&self, sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32> {
        let SockAddr::Unix(name) = addr else {
            return Err(EINVAL);
        };
        // Claim this socket before dropping its mutex to create the node.
        {
            let mut s = self.inner.lock();
            if s.bound || s.binding || s.listening {
                return Err(EINVAL);
            }
            s.binding = true;
        }
        let result = if matches!(name, UnixName::Unnamed) {
            self.autobind(sk)
        } else {
            copy_name(name)
                .and_then(|owned| unix_ns::bind_name(name, Arc::downgrade(sk)).map(|place| (owned, place)))
        };
        let mut s = self.inner.lock();
        s.binding = false;
        match result {
            Ok((name, place)) => {
                s.bound = true;
                (s.name, s.place) = (name, place);
                s.namespace_id = Arc::as_ptr(sk) as usize;
                Ok(())
            }
            Err(e) => {
                s.bound = false;
                Err(e)
            }
        }
    }
    fn listen(&self, sk: &Arc<Socket>, backlog: i32) -> Result<(), i32> {
        if self.kind == DGRAM {
            return Err(EOPNOTSUPP);
        }
        let cred = super::object::caller_ucred();
        let _connections = CONNECT_LOCK.lock();
        let mut s = self.inner.lock();
        if !s.bound || s.binding {
            return Err(EINVAL);
        }
        if s.connected {
            return Err(EINVAL);
        }
        s.listening = true;
        s.peer_cred = cred.clone();
        s.listen_cred = cred;
        s.backlog = if backlog < 0 {
            MAX_BACKLOG
        } else {
            (backlog as usize).min(MAX_BACKLOG - 1) + 1
        };
        drop(s);
        drop(_connections);
        sk.common.notify();
        Ok(())
    }
    fn connect(&self, sk: &Arc<Socket>, addr: &SockAddr, nonblock: bool) -> Result<(), i32> {
        if matches!(addr, SockAddr::Unspec) && self.kind == DGRAM {
            let mut s = self.inner.lock();
            s.peer = None;
            s.follow(None);
            s.connected = false;
            s.peer_name = UnixName::Unnamed;
            drop(s);
            sk.common.notify_every_wait();
            return Ok(());
        }
        let SockAddr::Unix(name) = addr else {
            return Err(EINVAL);
        };
        self.name_for_cred(sk)?;
        let cred = super::object::caller_ucred();
        let listener = unix_ns::lookup(name)?;
        let proto = Self::of(&listener);
        if listener.kind != self.kind {
            return Err(EPROTOTYPE);
        }
        // Every operation that publishes connected/listening state takes this
        // gate before endpoint locks. No waiter sleeps while holding it.
        if Arc::ptr_eq(sk, &listener) && self.kind != DGRAM {
            return Err(EINVAL);
        }
        if self.kind == DGRAM {
            let _connections = CONNECT_LOCK.lock();
            let (remote_name, changes) = {
                let mut remote = proto.inner.lock();
                (copy_name(&remote.name)?, remote.changes()?)
            };
            if !Arc::ptr_eq(sk, &listener) {
                let remote = proto.inner.lock();
                if remote
                    .peer
                    .as_ref()
                    .is_some_and(|p| p.as_ptr() != Arc::as_ptr(sk))
                {
                    return Err(EPERM);
                }
            }
            let mut s = self.inner.lock();
            s.peer = Some(Arc::downgrade(&listener));
            s.follow(Some(changes));
            s.peer_name = remote_name;
            // Linux leaves datagram SO_PEERCRED unset; it is not the caller.
            s.peer_cred = UCred::NONE;
            s.connected = true;
            s.peer_read_closed = false;
            s.peer_write_closed = false;
            drop(s);
            drop(_connections);
            // The waits asked the former peer. Each has to ask the new one.
            sk.common.notify_every_wait();
            return Ok(());
        }
        let server = Socket::new(1, self.kind, 0, SocketProto::Unix(Self::new(self.kind)))?;
        let listener_ref = Arc::downgrade(&listener);
        drop(listener);
        wait_until(sk, nonblock, sk.common.snd_deadline(), || {
            let Some(listener) = listener_ref.upgrade() else {
                return Some(Err(ECONNREFUSED));
            };
            let result = (|| {
                let _connections = CONNECT_LOCK.lock();
                let mut endpoint = self.inner.lock();
                if endpoint.listening || endpoint.binding {
                    return Err(EINVAL);
                }
                if endpoint.connected {
                    return Err(EISCONN);
                }
                let proto = Self::of(&listener);
                let mut state = proto.inner.lock();
                if !state.listening || state.released || listener.common.shut_rd() {
                    return Err(ECONNREFUSED);
                }
                if state.pending.len() >= state.backlog {
                    Self::register_writer(&mut state.writers, sk)?;
                    return Ok(false);
                }
                state.pending.try_reserve(1).map_err(|_| ENOMEM)?;
                let server_name = copy_name(&state.name)?;
                let local_name = copy_name(&endpoint.name)?;
                let link = PendingLink::new(
                    Arc::as_ptr(&listener) as usize,
                    Arc::as_ptr(&server) as usize,
                )?;
                let mut accepted = Self::of(&server).inner.lock();
                accepted.name = copy_name(&server_name)?;
                accepted.bound = true;
                (accepted.place, accepted.waits) = (state.place, true);
                accepted.peer_name = local_name;
                accepted.peer = Some(Arc::downgrade(sk));
                accepted.peer_cred = cred.clone();
                accepted.connected = true;
                endpoint.peer_name = server_name;
                endpoint.peer = Some(Arc::downgrade(&server));
                endpoint.peer_cred = state.listen_cred.clone();
                endpoint.connected = true;
                endpoint.peer_read_closed = false;
                endpoint.peer_write_closed = false;
                state.pending.push_back(Pending {
                    socket: server.clone(),
                    _link: link,
                });
                Ok(true)
            })();
            match result {
                Ok(false) => None,
                Ok(true) => Some(Ok(())),
                Err(e) => Some(Err(e)),
            }
        })?;
        if let Some(listener) = listener_ref.upgrade() {
            listener.common.notify();
        }
        sk.common.notify();
        server.common.notify();
        Ok(())
    }
    fn accept(&self, sk: &Arc<Socket>, nonblock: bool) -> Result<(Arc<Socket>, SockAddr), i32> {
        if self.kind == DGRAM {
            return Err(EOPNOTSUPP);
        }
        let (accepted, name) = wait_until(sk, nonblock, sk.common.rcv_deadline(), || {
            let mut state = self.inner.lock();
            if !state.listening {
                return Some(Err(EINVAL));
            }
            let Some(accepted) = state.pending.front() else {
                // After a shutdown nobody comes any more (`shutdown`).
                return (sk.common.shut_rd() && !nonblock).then_some(Err(EINVAL));
            };
            let mut child = Self::of(&accepted.socket).inner.lock();
            let name = match copy_name(&child.peer_name) {
                Ok(name) => name,
                Err(e) => return Some(Err(e)),
            };
            child.waits = false;
            drop(child);
            Some(Ok((state.pending.pop_front().unwrap().socket, name)))
        })?;
        accepted.common.set_passes_cred(sk.common.passes_cred());
        sk.common.notify();
        self.notify_writers();
        Ok((accepted, SockAddr::Unix(name)))
    }
    fn sendmsg(&self, sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32> {
        if msg.flags & OOB != 0 {
            return Err(EOPNOTSUPP);
        }
        if sk.common.shut_wr() {
            return Err(EPIPE);
        }
        let peer = if let Some(addr) = &msg.dest {
            if self.kind != DGRAM {
                return Err(if self.inner.lock().connected {
                    EISCONN
                } else {
                    EOPNOTSUPP
                });
            }
            let SockAddr::Unix(name) = addr else {
                return Err(EINVAL);
            };
            self.name_for_cred(sk)?;
            unix_ns::lookup(name)?
        } else {
            let state = self.inner.lock();
            state
                .peer
                .as_ref()
                .and_then(Weak::upgrade)
                .ok_or(if self.kind == DGRAM {
                    if state.connected {
                        ECONNREFUSED
                    } else {
                        EDESTADDRREQ
                    }
                } else if state.connected {
                    EPIPE
                } else {
                    ENOTCONN
                })?
        };
        if peer.kind != self.kind {
            return Err(EPROTOTYPE);
        }
        authorize_sender(peer.common.root_only(), &msg.cred)?;
        if self.kind == STREAM && msg.data.is_empty() {
            return if peer.common.shut_rd() {
                Err(EPIPE)
            } else {
                Ok(0)
            };
        }
        let peer_ref = Arc::downgrade(&peer);
        drop(peer);
        let limit = sk.common.sndbuf().min(MAX_QUEUE_BYTES);
        if self.kind != STREAM && msg.data.len().max(1) > limit.saturating_sub(32) {
            return Err(EMSGSIZE);
        }
        let deadline = sk.common.snd_deadline();
        let mut sent = 0;
        loop {
            let from = match copy_name(&self.inner.lock().name) {
                Ok(from) => from,
                Err(_) if sent > 0 => return Ok(sent),
                Err(error) => return Err(buffer_errno(error)),
            };
            let remaining = &msg.data[sent..];
            let payload = if self.kind == STREAM {
                &remaining[..remaining.len().min(limit)]
            } else {
                remaining
            };
            let mut pending = match UnixMsg::new(
                payload,
                core::mem::take(&mut msg.rights),
                msg.cred.clone(),
                from,
            ) {
                Ok(message) => Some(message),
                Err(_) if sent > 0 => return Ok(sent),
                Err(error) => return Err(buffer_errno(error)),
            };
            let n = wait_until(sk, msg.nonblock, deadline, || {
                if sk.common.shut_wr() {
                    return Some(Err(EPIPE));
                }
                let message = pending.as_mut().unwrap();
                // Read at each try, because the limit may change while the send
                // waits, and here, because what follows holds a protocol lock.
                let sender = if message.rights.is_empty() {
                    None
                } else {
                    match rights_sender() {
                        Ok(sender) => Some(sender),
                        Err(error) => return Some(Err(error)),
                    }
                };
                let Some(peer) = peer_ref.upgrade() else {
                    return Some(Err(if self.kind == DGRAM {
                        ECONNREFUSED
                    } else {
                        EPIPE
                    }));
                };
                let mut state = Self::of(&peer).inner.lock();
                if peer.common.shut_rd() {
                    return Some(Err(EPIPE));
                }
                if state.released {
                    return Some(Err(if self.kind == DGRAM {
                        ECONNREFUSED
                    } else {
                        EPIPE
                    }));
                }
                if let Err(error) = authorize_sender(peer.common.root_only(), &msg.cred) {
                    return Some(Err(error));
                }
                if self.kind == DGRAM {
                    if let Some(connected) = &state.peer {
                        if connected.as_ptr() != Arc::as_ptr(sk) {
                            return Some(Err(EPERM));
                        }
                    }
                }
                let receiver = Arc::as_ptr(&peer) as usize;
                let room = if self.kind == STREAM && message.rights.is_empty() {
                    state.rx.stream_room(limit)
                } else {
                    state.rx.room(limit)
                };
                let rights_charge =
                    message.rights.len() * core::mem::size_of::<crate::ipc::fd::FileDescriptor>();
                // A stream takes what fits, at least a byte with all the rights, and a
                // record goes whole. No reader makes room for more than the limit. The
                // push below finds this room too, so rights in flight never wait again.
                let whole = if self.kind == STREAM { 0 } else { message.charge() };
                if limit <= rights_charge || limit < whole {
                    return Some(Err(EMSGSIZE));
                }
                if room <= rights_charge || room < whole {
                    if let Some(sender) = sender.filter(|_| !msg.nonblock) {
                        let sending = Arc::as_ptr(sk) as usize;
                        if let Err(e) = message.wait_for_room(sender, sending, receiver) {
                            return Some(Err(e));
                        }
                    }
                    if let Err(e) = Self::register_writer(&mut state.writers, sk) {
                        return Some(Err(e));
                    }
                    return None;
                }
                if let Some(sender) = sender {
                    if let Err(e) = message.enter_flight(sender, receiver) {
                        return Some(Err(e));
                    }
                }
                let mut message = pending.take().unwrap();
                let n = if self.kind == STREAM {
                    message.data.len().min(room - rights_charge)
                } else {
                    msg.data.len()
                };
                if self.kind == STREAM {
                    message.data.truncate(n);
                }
                let result = if self.kind == STREAM {
                    state.rx.push_stream(message, limit)
                } else {
                    state.rx.push(message, limit)
                };
                match result {
                    Ok(()) => Some(Ok(n)),
                    Err((EAGAIN, message)) => {
                        pending = Some(message);
                        if let Err(e) = Self::register_writer(&mut state.writers, sk) {
                            return Some(Err(e));
                        }
                        None
                    }
                    Err((e, message)) => {
                        pending = Some(message);
                        Some(Err(e))
                    }
                }
            });
            // A failed send's rights close outside both protocol locks.
            drop(pending);
            let n = match n {
                Ok(n) => n,
                Err(_) if sent > 0 => return Ok(sent),
                Err(error) => return Err(buffer_errno(error)),
            };
            if let Some(peer) = peer_ref.upgrade() {
                peer.common.notify();
            }
            sent += n;
            if self.kind != STREAM || msg.nonblock || sent == msg.data.len() {
                return Ok(sent);
            }
        }
    }
    fn recvmsg(&self, sk: &Arc<Socket>, msg: &mut RecvMsg) -> Result<usize, i32> {
        self.receive_with(sk, msg, |_| Ok(()))
    }
    fn recvmsg_with(
        &self,
        sk: &Arc<Socket>,
        msg: &mut RecvMsg,
        deliver: &mut dyn FnMut(&mut RecvMsg) -> Result<(), i32>,
    ) -> Result<usize, i32> {
        self.receive_with(sk, msg, deliver)
    }
    fn shutdown(&self, sk: &Arc<Socket>, how: u8) -> Result<(), i32> {
        if how > 2 {
            return Err(EINVAL);
        }
        // One that listens refuses connections from then on, and accept gives those that
        // wait and then no more.
        let (connected, listening) = {
            let state = self.inner.lock();
            (state.connected, state.listening)
        };
        if !connected && !listening {
            return Err(ENOTCONN);
        }
        sk.common.set_shut(how);
        self.notify_writers();
        if let Some(peer) = self.peer() {
            let mut state = Self::of(&peer).inner.lock();
            if how == 0 || how == 2 {
                state.peer_read_closed = true;
            }
            if how == 1 || how == 2 {
                state.peer_write_closed = true;
            }
            drop(state);
            peer.common.notify();
        }
        sk.common.notify();
        Ok(())
    }
    // getsockname(2) and getpeername(2) list ENOBUFS for a call the system
    // lacks the resources to finish, and no ENOMEM.
    fn try_local_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        Ok(SockAddr::Unix(copy_name(&self.inner.lock().name).map_err(buffer_errno)?))
    }
    fn peer_name(&self, _sk: &Socket) -> Result<SockAddr, i32> {
        let state = self.inner.lock();
        if !state.connected {
            return Err(ENOTCONN);
        }
        Ok(SockAddr::Unix(copy_name(&state.peer_name).map_err(buffer_errno)?))
    }
    fn poll(&self, sk: &Socket) -> u16 {
        let (listening, queued, connected, read_closed, write_closed, reset, peer) = {
            let s = self.inner.lock();
            (
                s.listening,
                if s.listening {
                    !s.pending.is_empty()
                } else {
                    !s.rx.is_empty()
                },
                s.connected,
                s.peer_write_closed,
                s.peer_read_closed,
                s.reset,
                s.peer.as_ref().and_then(Weak::upgrade),
            )
        };
        if listening {
            let (ended, closed) = (sk.common.shut_rd(), sk.common.shut_rd() && sk.common.shut_wr());
            return u16::from(queued || ended) | u16::from(ended) << 13 | u16::from(closed) << 4;
        }
        let peer_gone = connected && peer.is_none();
        let eof = self.kind != DGRAM && (read_closed || peer_gone || sk.common.shut_rd());
        let mut events = if queued || eof { 1 } else { 0 };
        if reset {
            events |= 8;
        }
        if eof {
            events |= 0x2000;
        }
        if self.kind != DGRAM
            && (peer_gone
                || ((read_closed || sk.common.shut_rd()) && (write_closed || sk.common.shut_wr())))
        {
            events |= 0x10;
        }
        if self.kind != DGRAM && !connected {
            events |= 4 | 0x10;
        } else if self.kind == DGRAM && peer_gone {
            events |= 4 | 8;
        } else if self.kind == DGRAM && !connected {
            events |= 4;
        } else if let Some(peer) = peer {
            let limit = sk.common.sndbuf().min(MAX_QUEUE_BYTES);
            let room = {
                let rx = &Self::of(&peer).inner.lock().rx;
                match self.kind {
                    // While no more than a quarter waits, as on Linux, so that a send
                    // that blocks does not stand where poll told of room.
                    STREAM => rx.stream_room(limit) != 0 && rx.charged_bytes() <= limit / 4,
                    DGRAM => rx.room(limit) != 0,
                    _ => rx.room(limit) != 0 && rx.charged_bytes() <= limit / 4,
                }
            };
            if room && !peer.common.shut_rd() && !sk.common.shut_wr() {
                events |= 4;
            }
        }
        events
    }
    /// A datagram socket's own counts, with its peer's changes in both.
    fn edges(&self, sk: &Socket) -> (u64, u64) {
        if self.kind != DGRAM {
            return sk.common.edges();
        }
        let s = self.inner.lock();
        let (rx, tx) = sk.common.edges();
        (rx.wrapping_add(s.peer_count()), tx.wrapping_add(s.peer_count()))
    }
    fn notifies(&self) -> bool {
        true
    }
    /// A datagram socket's peer wakes the waits of those who ask (`Changes`). Its
    /// last reference may be gone already, and its end not counted yet.
    fn expect_changes(&self, sk: &Arc<Socket>) -> Result<(), i32> {
        if self.kind != DGRAM {
            return Ok(());
        }
        let Some(changes) = self.inner.lock().followed.clone() else {
            return Ok(());
        };
        let mut asking = changes.asking.lock();
        Self::register_writer(&mut asking, sk)
    }
    fn is_listening(&self, _sk: &Socket) -> bool {
        self.inner.lock().listening
    }
    fn getsockopt(&self, sk: &Socket, level: i32, name: i32, out: &mut OptBuf) -> Result<(), i32> {
        if level == 1 && name == SO_BREENIX_ROOT_ONLY {
            out.put_int(i32::from(sk.common.root_only()));
            return Ok(());
        }
        if level == 1 && name == super::opts::SO_PASSCRED {
            out.put_int(i32::from(sk.common.passes_cred()));
            return Ok(());
        }
        if level != 1 || name != super::opts::SO_PEERCRED {
            return Err(ENOPROTOOPT);
        }
        let peer = self.inner.lock().peer_cred.clone();
        for (bytes, word) in out.bytes.chunks_exact_mut(4).zip(peer.shown()) {
            bytes.copy_from_slice(&word.to_ne_bytes());
        }
        out.len = 12;
        Ok(())
    }
    fn setsockopt(&self, sk: &Socket, level: i32, name: i32, val: &[u8]) -> Result<(), i32> {
        if level != 1 || !matches!(name, SO_BREENIX_ROOT_ONLY | super::opts::SO_PASSCRED) { return Err(ENOPROTOOPT); }
        if val.len() < 4 { return Err(EINVAL); }
        let bytes = [val[0], val[1], val[2], val[3]];
        if name == super::opts::SO_PASSCRED {
            sk.common.set_passes_cred(i32::from_ne_bytes(bytes) != 0);
            return Ok(());
        }
        if super::object::caller_ucred().user.map(|user| user.0) != Some(crate::fs::attrs::Kuid::ROOT) { return Err(EPERM); }
        let guard = self.inner.lock();
        sk.common.set_root_only(i32::from_ne_bytes(bytes) != 0);
        drop(guard);
        Ok(())
    }
    fn release(&self, _sk: &Socket) {
        let namespace_id = self.inner.lock().namespace_id;
        if namespace_id != 0 {
            unix_ns::unbind_id(namespace_id);
        }
        let old = {
            let mut s = self.inner.lock();
            let old = core::mem::replace(&mut *s, UnixState::new());
            s.released = true;
            old
        };
        if let Some(peer) = old.peer.as_ref().and_then(Weak::upgrade) {
            let mut state = Self::of(&peer).inner.lock();
            state.reset |= !old.rx.is_empty();
            state.peer_write_closed = true;
            state.peer_read_closed = true;
            drop(state);
            peer.common.notify();
        }
        for pending in &old.pending {
            if let Some(peer) = Self::of(&pending.socket).peer() {
                Self::of(&peer).inner.lock().reset = true;
                peer.common.notify();
            }
        }
        for weak in &old.writers {
            if let Some(writer) = weak.upgrade() {
                writer.common.notify();
            }
        }
        if let Some(changes) = &old.changes {
            changes.one_more();
        }
        drop(old);
    }
}

/// Send and the name queries report a refused allocation as ENOBUFS. A
/// name comes from a sockaddr of at most 108 bytes, but its owned copy can
/// still fail.
fn buffer_errno(error: i32) -> i32 {
    if error == ENOMEM {
        ENOBUFS
    } else {
        error
    }
}

fn copy_name(name: &UnixName) -> Result<UnixName, i32> {
    let (bytes, path) = match name {
        UnixName::Unnamed => return Ok(UnixName::Unnamed),
        UnixName::Path(bytes) => (bytes, true),
        UnixName::Abstract(bytes) => (bytes, false),
    };
    let mut owned = Vec::new();
    owned.try_reserve_exact(bytes.len()).map_err(|_| ENOMEM)?;
    owned.extend_from_slice(bytes);
    Ok(if path {
        UnixName::Path(owned)
    } else {
        UnixName::Abstract(owned)
    })
}

impl UnixSock {
    pub fn proc_state(&self) -> Result<(UnixName, bool, bool), i32> {
        let s = self.inner.lock();
        Ok((copy_name(&s.name)?, s.listening, s.connected))
    }

    /// Its inode, unless no program has it yet.
    fn known_ino(sk: &Socket) -> Option<u64> {
        (!Self::of(sk).inner.lock().waits).then(|| sk.common.ino())
    }

    /// What sock_diag(7) tells of it, with the sockets that wait to be accepted if
    /// `waiting`. No lock is held for more than a few of them.
    pub fn row(&self, sk: &Socket, waiting: bool) -> Result<UnixRow, i32> {
        const AT_ONCE: usize = 64;
        let all = self.kind != DGRAM;
        let (mut row, peer) = {
            let s = self.inner.lock();
            let mut name = Vec::new();
            let (path, end) = match &s.name {
                UnixName::Unnamed => (&[][..], &[][..]),
                UnixName::Path(path) => (&path[..], &[0][..]),
                UnixName::Abstract(rest) => (&[0][..], &rest[..]),
            };
            name.try_reserve_exact(path.len() + end.len()).map_err(|_| ENOMEM)?;
            name.extend_from_slice(path);
            name.extend_from_slice(end);
            let shut = |own, other, bit| if own || other { bit } else { 0 };
            let row = UnixRow {
                kind: self.kind as u8,
                state: if s.listening { 10 } else if s.connected { 1 } else { 7 },
                ino: (!s.waits).then(|| sk.common.ino()),
                name,
                place: s.place,
                peer: s.peer.as_ref().map(|_| 0),
                waiting: None,
                queues: if s.listening {
                    // One more than were asked for may wait (`listen`).
                    (s.pending.len(), if s.backlog == MAX_BACKLOG { MAX_BACKLOG } else { s.backlog - 1 })
                } else {
                    (s.rx.unread(all), 0)
                },
                held: (s.rx.charged_bytes(), 0),
                buffers: (0, 0),
                shut: shut(sk.common.shut_rd(), s.peer_write_closed, 1) | shut(sk.common.shut_wr(), s.peer_read_closed, 2),
                uid: 0,
            };
            (row, s.peer.clone())
        };
        if let Some(peer) = peer.and_then(|peer| peer.upgrade()) {
            row.peer = Some(Self::known_ino(&peer).unwrap_or(0));
            // Others send to a datagram socket too, which does not count by sender.
            if all {
                row.held.1 = Self::of(&peer).inner.lock().rx.charged_bytes();
                row.queues.1 = row.held.1;
            }
        }
        if waiting && row.state == 10 {
            let mut inodes = Vec::new();
            loop {
                inodes.try_reserve(AT_ONCE).map_err(|_| ENOMEM)?;
                let mut some: [Option<Arc<Socket>>; AT_ONCE] = [const { None }; AT_ONCE];
                let from = inodes.len();
                {
                    let s = self.inner.lock();
                    let next = s.pending.iter().skip(from);
                    some.iter_mut().zip(next).for_each(|(place, pending)| *place = Some(pending.socket.clone()));
                }
                for child in some.iter().flatten() {
                    let ino = Self::of(child).peer().and_then(|client| Self::known_ino(&client));
                    inodes.push(ino.and_then(|ino| u32::try_from(ino).ok()).unwrap_or(0));
                }
                if inodes.len() < from + AT_ONCE {
                    break;
                }
            }
            row.waiting = Some(inodes);
        }
        Ok(row)
    }
}
