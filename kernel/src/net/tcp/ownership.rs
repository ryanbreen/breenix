//! TCP index membership and protocol-state ownership (DEV-83).

use super::buckets::Buckets;
use super::*;
use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicU64, AtomicU8};

const SHARDS: usize = 16;
const RX_BACKLOG: usize = 32;
const BACKLOG_PASS: usize = 16;
/// Output runs one thread makes before it lets this CPU's deferred
/// interrupts run and hands what remains to the worker.
const RELEASE_ROUNDS: usize = 8;
const LIVE: u8 = 1;
const PUBLISHING: u8 = 2;

pub(super) struct Connection {
    pub id: ConnectionId,
    pub incarnation: u64,
    lifetime: AtomicU8,
    retiring: AtomicBool,
    output_owner: AtomicBool,
    output_ready: AtomicBool,
    ack_ready: AtomicBool,
    reuse: AtomicBool,
    expires: AtomicU64,
    state: Mutex<TcpConnection>,
    rx_pending: AtomicBool,
    backlog: Mutex<Backlog>,
    /// When work was first handed to the worker since the last output claim.
    deferred_ns: AtomicU64,
}

impl Connection {
    pub fn try_new(conn: TcpConnection) -> Result<Arc<Self>, i32> {
        Arc::try_new(Self {
            id: conn.id,
            incarnation: conn.incarnation,
            lifetime: AtomicU8::new(LIVE),
            retiring: AtomicBool::new(false),
            output_owner: AtomicBool::new(false),
            output_ready: AtomicBool::new(conn.has_deferred_output()),
            ack_ready: AtomicBool::new(conn.controls.has_ack()),
            reuse: AtomicBool::new(conn.reuse),
            expires: AtomicU64::new(u64::MAX),
            backlog: Mutex::new(Backlog::new(&conn)),
            state: Mutex::new(conn),
            rx_pending: AtomicBool::new(false),
            deferred_ns: AtomicU64::new(0),
        })
        .map_err(|_| ENOMEM)
    }

    /// Stamp the first worker handoff since the last output claim.
    pub fn note_deferral(&self) {
        let _ =
            self.deferred_ns
                .compare_exchange(0, now_ns(), Ordering::Relaxed, Ordering::Relaxed);
    }

    pub fn live(&self) -> bool {
        self.lifetime.load(Ordering::Acquire) & LIVE != 0
    }

    fn bind_conflict(&self, now: u64, reuse: bool) -> bool {
        self.live()
            && self.expires.load(Ordering::Acquire) > now
            && !(reuse && self.reuse.load(Ordering::Acquire))
    }

    pub fn read<R>(self: &Arc<Self>, f: impl FnOnce(&TcpConnection) -> R) -> Option<R> {
        let result = locked(&self.state, "state", self.incarnation, |conn| {
            self.live().then(|| f(conn))
        });
        self.drive_ack();
        result
    }

    fn drive_ack(self: &Arc<Self>) {
        if self.ack_ready.load(Ordering::Acquire) {
            self.drive();
        }
    }

    pub fn read_before_copy<R>(
        self: &Arc<Self>,
        f: impl FnOnce(&TcpConnection) -> R,
    ) -> Option<R> {
        let result = self.read(f);
        // Help arrivals that queued under the snapshot lock before the
        // reader enters a faultable copy. A competing owner can still drain.
        if self.rx_pending.load(Ordering::Acquire) && self.update(false, |_| ()).is_some() {
            self.drive();
        }
        result
    }

    /// State ownership covers both the state operation and the backlog pass.
    /// A try caller does not wait for another CPU's state holder.
    pub fn update<R>(
        self: &Arc<Self>,
        wait: bool,
        f: impl FnOnce(&mut TcpConnection) -> R,
    ) -> Option<R> {
        let result = self.update_state(wait, f)?;
        self.drive_ack();
        Some(result)
    }

    fn update_state<R>(
        self: &Arc<Self>,
        wait: bool,
        f: impl FnOnce(&mut TcpConnection) -> R,
    ) -> Option<R> {
        let (result, effects) = crate::arch_without_interrupts(|| {
            #[cfg(test)]
            let held =
                concurrency_probe::acquire(concurrency_probe::Lock("state", self.incarnation));
            let mut conn = if wait {
                self.state.lock()
            } else {
                self.state.try_lock()?
            };
            if !self.live() {
                return None;
            }
            conn.pending_rx.trim_requested();
            let mut remaining = BACKLOG_PASS;
            self.drain_backlog(&mut conn, &mut remaining);
            let result = f(&mut conn);
            if conn.dispatch.is_none() {
                if let Some(quote) = conn.pending_mtu.take() {
                    apply_path_mtu(&mut conn, quote);
                }
            }
            self.drain_backlog(&mut conn, &mut remaining);
            #[cfg(test)]
            concurrency_probe::event(concurrency_probe::Event::LastDrain(self.id.local_port));

            // A producer which enqueues before the gate is acquired is
            // observed here. After the empty check it cannot enqueue until
            // the state lock has been released.
            loop {
                #[cfg(test)]
                let gate_held = concurrency_probe::acquire(concurrency_probe::Lock(
                    "backlog",
                    self.incarnation,
                ));
                let mut queue = self.backlog.lock();
                if remaining != 0
                    && conn.dispatch.is_none()
                    && !queue.packets.is_empty()
                    && !expiry_due(conn.bind_expiry())
                {
                    drop(queue);
                    #[cfg(test)]
                    drop(gate_held);
                    self.drain_backlog(&mut conn, &mut remaining);
                    continue;
                }
                conn.pending_rx.trim_requested();
                let mut effects = conn.take_effects();
                queue.publish(&conn);
                effects.remaining_rx = !queue.packets.is_empty()
                    && conn.dispatch.is_none()
                    && !self.output_owner.load(Ordering::Acquire);
                self.ack_ready.store(conn.controls.has_ack(), Ordering::Release);
                self.output_ready
                    .store(conn.has_deferred_output(), Ordering::Release);
                self.reuse.store(conn.reuse, Ordering::Release);
                let expiry = conn.bind_expiry();
                self.expires.store(expiry, Ordering::Release);
                if expiry_due(expiry) {
                    effects.retired = self.lifetime.fetch_and(!LIVE, Ordering::AcqRel) & LIVE != 0;
                    RX_BACKLOG_EXPIRED_DROPS
                        .fetch_add(queue.packets.len() as u64, Ordering::Relaxed);
                    queue.packets.clear();
                    self.rx_pending.store(false, Ordering::Release);
                }
                drop(conn);
                #[cfg(test)]
                drop(held);
                drop(queue);
                #[cfg(test)]
                drop(gate_held);
                return Some((result, effects));
            }
        })?;
        effects.deliver(self);
        Some(result)
    }

    /// True after a competing close expires this exact identity. Reap its
    /// membership only after a submission that already won admission returns.
    pub fn retire(self: &Arc<Self>) {
        if self.lifetime.load(Ordering::Acquire) != 0 || self.retiring.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let (control, parent) = locked(&self.state, "state", self.incarnation, |conn| {
            (conn.controls.final_reset(), conn.parent.take())
        });
        if let Some(control) = control {
            control.submit();
        }
        remove_connection(self);
        if let Some(id) = parent {
            cancel_child(id, self);
        }
    }

    pub fn drive(self: &Arc<Self>) {
        // The completion pass count read before the last refusal.
        let mut blocked = None;
        loop {
            if !self.live()
                || (!self.output_ready.load(Ordering::Acquire)
                    && !self.rx_pending.load(Ordering::Acquire))
            {
                return;
            }
            // Bottom halves stay disabled from before the claim until the
            // release has been acted on. Neither the owner nor a releasing
            // thread can then be preempted while an arrival that lost its
            // claim to it waits.
            let section = OutputSection::enter();
            let mut rounds = 0;
            let again = loop {
                if !self.live()
                    || (!self.output_ready.load(Ordering::Acquire)
                        && !self.rx_pending.load(Ordering::Acquire))
                {
                    break false;
                }
                if self.output_owner.swap(true, Ordering::AcqRel) {
                    OUTPUT_CLAIMS_LOST.fetch_add(1, Ordering::Relaxed);
                    if crate::per_cpu::in_interrupt() {
                        OUTPUT_IRQ_CLAIMS_LOST.fetch_add(1, Ordering::Relaxed);
                    }
                    break false;
                }
                let owned = now_ns();
                let deferred = self.deferred_ns.swap(0, Ordering::Relaxed);
                if deferred != 0 {
                    TX_DEFERRED_WAIT.add(deferred);
                }

                let busy = self.drive_owned(&mut blocked);
                #[cfg(test)]
                concurrency_probe::event(concurrency_probe::Event::Releasing(self.id.local_port));
                // Pair with a state holder's attempted claim after unlocking.
                // If it already tried, this RMW acquires its unlock. Otherwise
                // a holder that is still busy will run the ACK when it releases.
                self.output_owner.swap(false, Ordering::AcqRel);
                TX_OWNED.add(owned);
                if !self.after_release(busy, &mut blocked) {
                    break false;
                }
                rounds += 1;
                if rounds == RELEASE_ROUNDS {
                    // The worker covers the stretch where this thread is
                    // preemptible again.
                    self.note_deferral();
                    schedule_work();
                    break true;
                }
            };
            // Receive the ACKs that arrived during the runs in one pass.
            drop(section);
            if !again {
                return;
            }
        }
    }

    /// Act on what arrived during an output run, before the releasing
    /// thread becomes preemptible. True when it runs output again.
    fn after_release(self: &Arc<Self>, busy: bool, blocked: &mut Option<u64>) -> bool {
        if !self.live() {
            return false;
        }
        let ack = self.ack_ready.load(Ordering::Acquire);
        let queued = self.rx_pending.load(Ordering::Acquire);
        if ack || queued {
            // A holder that raced our release either already tried to
            // claim output or will do so after this second try fails.
            if !busy || self.update_state(false, |_| ()).is_some() {
                return true;
            }
            if !ack {
                RX_ACK_WORKER_DEFERRALS.fetch_add(1, Ordering::Relaxed);
                self.note_deferral();
                schedule_work();
            }
        } else if self.output_ready.load(Ordering::Acquire) {
            if let Some(pass) = *blocked {
                // Publish the request, then look for a completion pass
                // since the refusal. A pass this read misses swaps the
                // request after it is published.
                TX_RETRY.store(true, Ordering::SeqCst);
                if TX_COMPLETION_PASSES.load(Ordering::SeqCst) != pass {
                    *blocked = None;
                    return true;
                }
                TX_WORKER_DEFERRALS.fetch_add(1, Ordering::Relaxed);
                self.note_deferral();
            } else {
                TX_WORKER_DEFERRALS.fetch_add(1, Ordering::Relaxed);
                self.note_deferral();
                schedule_work();
            }
        }
        false
    }

    /// Run without waiting for another CPU's state holder. Finishing a
    /// submission already owns the dispatch and clears its stamp under state.
    fn drive_owned(self: &Arc<Self>, blocked: &mut Option<u64>) -> bool {
        let mut limit = super::super::tcp_batch_limit(self.id.remote_ip);
        let mut passes = 0;
        while passes < 64 || self.ack_ready.load(Ordering::Acquire) {
            passes += 1;
            // Read before this pass can observe a refusal.
            let pass = TX_COMPLETION_PASSES.load(Ordering::SeqCst);
            #[cfg(test)]
            concurrency_probe::event(concurrency_probe::Event::BeforeOutput(self.id.local_port));
            let Some(work) = self.update_state(false, |conn| {
                if blocked.is_some() && conn.controls.first().is_none() {
                    return Ok(None);
                }
                let work = conn.prepare_output(limit);
                if matches!(work, Err(super::super::BatchError::Refused)) {
                    conn.tx_blocked = true;
                    conn.arm_retransmit();
                }
                work.map(|work| {
                    work.map(|output| {
                        let right = output.receive_window_extension(conn);
                        (output, right)
                    })
                })
            }) else {
                return true;
            };
            let (mut work, window_extension) = match work {
                Ok(Some(work)) => work,
                Ok(None) | Err(_) => {
                    if work.is_err() {
                        *blocked = Some(pass);
                    }
                    if self.rx_pending.load(Ordering::Acquire) {
                        continue;
                    }
                    break;
                }
            };

            #[cfg(test)]
            concurrency_probe::event(concurrency_probe::Event::Prepared(self.id.local_port));
            if self
                .lifetime
                .compare_exchange(LIVE, LIVE | PUBLISHING, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                break;
            }
            if let Some(right) = window_extension {
                locked(&self.backlog, "backlog", self.incarnation, |queue| {
                    queue.right = right;
                });
            }
            #[cfg(test)]
            concurrency_probe::event(concurrency_probe::Event::Submit(self.id.local_port));
            let submitted = now_ns();
            let result = work.submit();
            TX_SUBMIT.add(submitted);
            self.update_state(true, |conn| work.finish(conn, result));
            if self.lifetime.fetch_and(!PUBLISHING, Ordering::AcqRel) & LIVE == 0 {
                self.retire();
                break;
            }
            if result == Err(super::super::BatchError::Unavailable) {
                limit = None;
            } else if result.is_err() {
                *blocked = Some(pass);
            }
            if !self.rx_pending.load(Ordering::Acquire)
                && (!self.output_ready.load(Ordering::Acquire)
                    || (blocked.is_some() && !self.ack_ready.load(Ordering::Acquire)))
            {
                break;
            }
        }
        false
    }

    fn drain_backlog(&self, conn: &mut TcpConnection, remaining: &mut usize) {
        while *remaining != 0
            && conn.dispatch.is_none()
            && self.rx_pending.load(Ordering::Acquire)
            && !expiry_due(conn.bind_expiry())
        {
            let packet = locked(&self.backlog, "backlog", self.incarnation, |queue| {
                queue.publish(conn);
                let packet = queue.packets.pop_front();
                if let Some(packet) = &packet {
                    queue.next = packet.contiguous_end(queue.next, queue.right);
                }
                self.rx_pending
                    .store(!queue.packets.is_empty(), Ordering::Release);
                packet
            });
            let Some(packet) = packet else {
                return;
            };
            RX_BACKLOG_WAIT.add(packet.queued_ns);
            *remaining -= 1;
            handle_tcp_for_connection(
                conn,
                &packet.header,
                &Inbound::Queued {
                    data: &packet.payload,
                    retention_limit: packet.retention_limit,
                },
            );
        }
    }

    pub fn receive_or_retire(self: &Arc<Self>, header: &TcpHeader, payload: &Inbound<'_>) -> bool {
        if expiry_due(self.expires.load(Ordering::Acquire)) {
            self.update(false, |_| ());
            return self.lifetime.load(Ordering::Acquire) != 0;
        }
        self.receive(*header, payload);
        true
    }

    fn receive(self: &Arc<Self>, header: TcpHeader, payload: &Inbound<'_>) {
        let start = crate::per_cpu::in_interrupt().then(now_ns);
        self.receive_segment(header, payload);
        if let Some(start) = start {
            RX_IRQ_RECEIVE.add(start);
        }
    }

    fn receive_segment(self: &Arc<Self>, header: TcpHeader, payload: &Inbound<'_>) {
        // When state is available, retain only the range that TCP accepts.
        // Contended arrivals retain the segment itself to outlive the driver.
        let mut input = Some(header);
        self.update(false, |conn| {
            if conn.dispatch.is_some() || self.rx_pending.load(Ordering::Acquire) {
                return;
            }
            if let Some(header) = input.take() {
                handle_tcp_for_connection(conn, &header, payload);
            }
        });
        let Some(header) = input else {
            self.drive();
            return;
        };
        let retention_limit = payload.retention_limit();
        let retained = match payload.retain(0, payload.len(), None) {
            Err(RxRefusal::FramePool) => match self.contended_progress(&header, payload.len()) {
                Some(progress) => payload.retain(0, payload.len(), Some(progress)),
                None => Err(RxRefusal::FramePool),
            },
            retained => retained,
        };
        let payload = match retained {
            Ok(payload) => payload,
            Err(refusal) => {
                refusal.record();
                return;
            }
        };
        #[cfg(test)]
        concurrency_probe::event(concurrency_probe::Event::Contended(self.id.local_port));
        let queued = locked(&self.backlog, "backlog", self.incarnation, |queue| {
            if !self.live() {
                RX_BACKLOG_RETIRED_DROPS.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            let packet = QueuedRx {
                header,
                payload,
                retention_limit,
                queued_ns: now_ns(),
            };
            if queue.packets.len() >= RX_BACKLOG && !queue.extends_window(&packet) {
                let counter = if queue.dispatch {
                    &RX_BACKLOG_DISPATCH_DROPS
                } else {
                    &RX_BACKLOG_GATE_DROPS
                };
                counter.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            if queue.packets.try_reserve(1).is_err() {
                RX_METADATA_DROPS.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            queue.packets.push_back(packet);
            self.rx_pending.store(true, Ordering::Release);
            true
        });
        if queued {
            // The claim follows queue publication. Either this caller owns
            // the drain or its attempted claim publishes the queue to the
            // releasing output owner.
            self.drive();
        } else {
            RX_ADMISSION_DROPS.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The progress allowance an uncontended arrival would get: a segment
    /// that extends the in-order data inside the window already offered,
    /// while the reader's queue was empty at the last publication. The
    /// pool caps what one connection holds under it.
    fn contended_progress(&self, header: &TcpHeader, len: usize) -> Option<(u64, usize)> {
        locked(&self.backlog, "backlog", self.incarnation, |queue| {
            let frames = queue.progress?;
            queue
                .extends(header, len)
                .then_some((self.incarnation, frames))
        })
    }
}

/// Output ownership runs with bottom halves disabled. A device interrupt
/// during submission then only raises its softirq, which runs once the
/// owner releases. Its receive pass takes the ACKs of the run together,
/// instead of one interrupt and receive per few segments on top of the
/// owner.
struct OutputSection;

impl OutputSection {
    fn enter() -> Self {
        crate::per_cpu::bh_disable();
        Self
    }
}

impl Drop for OutputSection {
    fn drop(&mut self) {
        crate::per_cpu::bh_enable();
        // Run them where an interrupt return would. A caller that masked
        // interrupts leaves them to the next interrupt exit. x86 also leaves
        // a PREEMPT section's softirqs to its outermost preempt_enable.
        if !crate::arch_interrupts_enabled() {
            return;
        }
        #[cfg(target_arch = "x86_64")]
        if crate::per_cpu::preempt_count() != 0 {
            return;
        }
        crate::arch_without_interrupts(|| {
            if crate::per_cpu::softirq_pending() != 0 && crate::task::softirqd::is_initialized() {
                crate::task::softirqd::do_softirq();
            }
        });
    }
}

fn expiry_due(deadline: u64) -> bool {
    deadline != u64::MAX && deadline <= now_ms()
}

struct Backlog {
    packets: VecDeque<QueuedRx>,
    next: u32,
    right: u32,
    dispatch: bool,
    /// Progress frames an in-order arrival may take while the reader's
    /// queue is empty, as the uncontended receive path allows.
    progress: Option<usize>,
}

fn progress_frames(conn: &TcpConnection) -> Option<usize> {
    conn.rx_is_empty()
        .then(|| usize::from(conn.recv_mss).div_ceil(FRAME_SIZE))
}

impl Backlog {
    fn new(conn: &TcpConnection) -> Self {
        Self {
            packets: VecDeque::new(),
            next: conn.recv_next,
            right: conn.recv_right,
            dispatch: conn.dispatch.is_some(),
            progress: progress_frames(conn),
        }
    }

    fn publish(&mut self, conn: &TcpConnection) {
        self.next = conn.recv_next;
        self.progress = progress_frames(conn);
        let dispatch = conn.dispatch.is_some();
        // Submission may already have put a larger offer on the wire.
        // Keep its queue-only edge until finish commits or refuses it.
        if !self.dispatch || !dispatch {
            self.right = conn.recv_right;
        }
        self.dispatch = dispatch;
    }

    /// Above the normal contention limit, retain only data that extends
    /// the contiguous prefix within an already advertised receive window.
    /// The packet's backing remains charged to the existing packet pools.
    fn extends_window(&self, packet: &QueuedRx) -> bool {
        self.extends(&packet.header, packet.payload.len())
    }

    /// Whether a segment of `len` payload bytes moves the contiguous prefix
    /// of the queue within the window already offered.
    fn extends(&self, header: &TcpHeader, len: usize) -> bool {
        let mut next = self.next;
        loop {
            let previous = next;
            for queued in &self.packets {
                next = queued.contiguous_end(next, self.right);
            }
            if contiguous_end(header, len, next, self.right) != next {
                return true;
            }
            if next == previous || next == self.right {
                return false;
            }
        }
    }
}

struct QueuedRx {
    header: TcpHeader,
    payload: Fragments,
    retention_limit: usize,
    queued_ns: u64,
}

impl QueuedRx {
    fn contiguous_end(&self, next: u32, right: u32) -> u32 {
        contiguous_end(&self.header, self.payload.len(), next, right)
    }
}

/// Where in-order data ending at `next` ends once this segment is added,
/// clipped to `right`.
fn contiguous_end(header: &TcpHeader, payload: usize, next: u32, right: u32) -> u32 {
    let flags = header.flags;
    let seq = header.seq_num;
    let len = payload as u32 + u32::from(flags.fin);
    let end = seq.wrapping_add(len);
    if len == 0
        || !flags.ack
        || flags.syn
        || flags.rst
        || seq_lt(next, seq)
        || !seq_lt(next, end)
        || !seq_lt(next, right)
    {
        return next;
    }
    if seq_lt(right, end) {
        right
    } else {
        end
    }
}

pub(super) fn locked<T, R>(
    mutex: &Mutex<T>,
    _class: &'static str,
    _identity: u64,
    f: impl FnOnce(&mut T) -> R,
) -> R {
    crate::arch_without_interrupts(|| {
        #[cfg(test)]
        let _held = concurrency_probe::acquire(concurrency_probe::Lock(_class, _identity));
        f(&mut mutex.lock())
    })
}

pub(super) struct Listener {
    pub id: ListenerId,
    state: Mutex<ListenSocket>,
}

impl Listener {
    pub fn try_new(state: ListenSocket) -> Result<Arc<Self>, i32> {
        Arc::try_new(Self {
            id: state.id,
            state: Mutex::new(state),
        })
        .map_err(|_| ENOMEM)
    }

    pub fn update<R>(&self, f: impl FnOnce(&mut ListenSocket) -> R) -> Option<R> {
        locked(&self.state, "listener-state", self.id.generation, |state| {
            (!state.closed).then(|| f(state))
        })
    }

    pub fn close(&self) -> (Vec<Arc<Connection>>, VecDeque<Arc<Connection>>) {
        locked(&self.state, "listener-state", self.id.generation, |state| {
            state.closed = true;
            (
                core::mem::take(&mut state.pending),
                core::mem::take(&mut state.ready),
            )
        })
    }
}

pub(super) enum BindOwner {
    Bound { addr: [u8; 4], reuse: bool },
    Listener(ListenerId),
    Connection(Arc<Connection>),
}

pub(super) struct Binding {
    port: u16,
    owner: BindOwner,
}

static BINDS: [Mutex<Buckets<Binding>>; SHARDS] = [const { Mutex::new(Buckets::new()) }; SHARDS];
static LISTENERS: [Mutex<Buckets<Arc<Listener>>>; SHARDS] =
    [const { Mutex::new(Buckets::new()) }; SHARDS];
static ESTABLISHED: [Mutex<Buckets<Arc<Connection>>>; SHARDS] =
    [const { Mutex::new(Buckets::new()) }; SHARDS];

pub(super) fn port_shard(port: u16) -> usize {
    (usize::from(port) ^ usize::from(port >> 8)) & (SHARDS - 1)
}

pub(super) fn connection_shard(id: &ConnectionId) -> usize {
    port_shard(
        id.local_port ^ id.remote_port ^ u16::from_be_bytes([id.remote_ip[2], id.remote_ip[3]]),
    )
}

pub(super) fn with_bind<R>(port: u16, f: impl FnOnce(&mut Buckets<Binding>) -> R) -> R {
    let shard = port_shard(port);
    locked(&BINDS[shard], "bind", shard as u64, f)
}

fn with_listener<R>(port: u16, f: impl FnOnce(&mut Buckets<Arc<Listener>>) -> R) -> R {
    let shard = port_shard(port);
    locked(&LISTENERS[shard], "listener", shard as u64, f)
}

fn with_established<R>(id: &ConnectionId, f: impl FnOnce(&mut Buckets<Arc<Connection>>) -> R) -> R {
    let shard = connection_shard(id);
    locked(&ESTABLISHED[shard], "established", shard as u64, f)
}

fn lookup(table: &Buckets<Arc<Connection>>, id: &ConnectionId) -> Option<usize> {
    table.position(&tuple_key(id), |conn| {
        #[cfg(test)]
        lookup_probe::visit(lookup_probe::Index::Established);
        conn.id == *id
    })
}

pub(super) fn find(id: &ConnectionId) -> Option<Arc<Connection>> {
    with_established(id, |table| {
        lookup(table, id).map(|index| table.get(index).clone())
    })
}

pub(super) fn listener(id: ListenerId) -> Option<Arc<Listener>> {
    with_listener(id.port, |table| {
        table
            .position(&listener_key(id.addr, id.port), |listener| {
                listener.id == id
            })
            .map(|index| table.get(index).clone())
    })
}

pub(super) fn listener_for(addr: [u8; 4], port: u16) -> Option<Arc<Listener>> {
    with_listener(port, |table| {
        let find = |addr| {
            table.position(&listener_key(addr, port), |listener| {
                #[cfg(test)]
                lookup_probe::visit(lookup_probe::Index::Listener);
                listener.id.addr == addr && listener.id.port == port
            })
        };
        find(addr)
            .or_else(|| if addr != [0; 4] { find([0; 4]) } else { None })
            .map(|index| table.get(index).clone())
    })
}

pub(super) fn bind_owners(table: &Buckets<Binding>, port: u16) -> impl Iterator<Item = &BindOwner> {
    table
        .candidates(&port.to_be_bytes())
        .filter_map(move |(_, binding)| {
            #[cfg(test)]
            lookup_probe::visit(lookup_probe::Index::Bind);
            (binding.port == port).then_some(&binding.owner)
        })
}

pub(super) fn bind_conflict(
    table: &Buckets<Binding>,
    addr: [u8; 4],
    port: u16,
    reuse: bool,
) -> bool {
    let now = now_ms();
    bind_owners(table, port).any(|owner| match owner {
        BindOwner::Bound {
            addr: other,
            reuse: other_reuse,
        } => overlaps(*other, addr) && !(reuse && *other_reuse),
        BindOwner::Listener(id) => overlaps(id.addr, addr),
        BindOwner::Connection(conn) => {
            overlaps(conn.id.local_ip, addr) && conn.bind_conflict(now, reuse)
        }
    })
}

pub(super) fn reserve_binding(table: &mut Buckets<Binding>) -> Result<(), i32> {
    #[cfg(test)]
    lookup_probe::reserve(lookup_probe::Index::Bind)?;
    table.try_reserve_one()
}

pub(super) fn push_binding(table: &mut Buckets<Binding>, port: u16, owner: BindOwner) {
    table.push_reserved(&port.to_be_bytes(), Binding { port, owner });
}

fn remove_binding(table: &mut Buckets<Binding>, port: u16, matches: impl Fn(&BindOwner) -> bool) {
    if let Some(index) = table.position(&port.to_be_bytes(), |entry| {
        entry.port == port && matches(&entry.owner)
    }) {
        table.remove(index);
    }
}

pub(super) fn unbind(table: &mut Buckets<Binding>, addr: [u8; 4], port: u16) {
    remove_binding(
        table,
        port,
        |owner| matches!(owner, BindOwner::Bound { addr: a, .. } if *a == addr),
    );
}

pub(super) fn insert_connection(conn: &Arc<Connection>, bound: Option<[u8; 4]>) -> Result<(), i32> {
    let id = conn.id;
    with_bind(id.local_port, |binds| {
        with_established(&id, |established| {
            if !conn.live() || lookup(established, &id).is_some() {
                return Err(EADDRNOTAVAIL);
            }
            #[cfg(test)]
            lookup_probe::reserve(lookup_probe::Index::Established)?;
            established.try_reserve_one()?;
            reserve_binding(binds)?;
            established.push_reserved(&tuple_key(&id), conn.clone());
            push_binding(binds, id.local_port, BindOwner::Connection(conn.clone()));
            if let Some(addr) = bound {
                unbind(binds, addr, id.local_port);
            }
            Ok(())
        })
    })
}

pub(super) fn remove_connection(conn: &Arc<Connection>) {
    let id = conn.id;
    let removed = with_bind(id.local_port, |binds| {
        with_established(&id, |established| {
            let Some(index) =
                established.position(&tuple_key(&id), |entry| Arc::ptr_eq(entry, conn))
            else {
                return false;
            };
            established.remove(index);
            remove_binding(
                binds,
                id.local_port,
                |owner| matches!(owner, BindOwner::Connection(other) if Arc::ptr_eq(other, conn)),
            );
            true
        })
    });
    #[cfg(test)]
    if removed {
        concurrency_probe::event(concurrency_probe::Event::Retired(id.local_port));
    }
    let _ = removed;
}

pub(super) fn insert_listener(listener: Arc<Listener>, allow_overlap: bool) -> Result<(), i32> {
    let id = listener.id;
    with_bind(id.port, |binds| {
        if !allow_overlap && bind_owners(binds, id.port).any(|owner| {
            matches!(owner, BindOwner::Listener(other) if overlaps(other.addr, id.addr))
        }) {
            return Err(EADDRINUSE);
        }
        with_listener(id.port, |listeners| {
            #[cfg(test)]
            lookup_probe::reserve(lookup_probe::Index::Listener)?;
            listeners.try_reserve_one()?;
            reserve_binding(binds)?;
            listeners.push_reserved(&listener_key(id.addr, id.port), listener);
            push_binding(binds, id.port, BindOwner::Listener(id));
            unbind(binds, id.addr, id.port);
            Ok(())
        })
    })
}

pub(super) fn remove_listener(listener: &Arc<Listener>) {
    let id = listener.id;
    with_bind(id.port, |binds| {
        with_listener(id.port, |listeners| {
            if let Some(index) = listeners.position(&listener_key(id.addr, id.port), |entry| {
                Arc::ptr_eq(entry, listener)
            }) {
                listeners.remove(index);
                remove_binding(
                    binds,
                    id.port,
                    |owner| matches!(owner, BindOwner::Listener(other) if *other == id),
                );
            }
        })
    });
}

fn pins<T>(shards: &[Mutex<Buckets<Arc<T>>>], class: &'static str) -> Result<Vec<Arc<T>>, i32> {
    let mut pinned = Vec::new();
    for (index, table) in shards.iter().enumerate() {
        locked(table, class, index as u64, |bucket| {
            pinned.try_reserve(bucket.len()).map_err(|_| ENOMEM)?;
            pinned.extend(bucket.values().cloned());
            Ok::<_, i32>(())
        })?;
    }
    Ok(pinned)
}

pub(super) fn connections() -> Result<Vec<Arc<Connection>>, i32> {
    pins(&ESTABLISHED, "established")
}

pub(super) fn listeners() -> Result<Vec<Arc<Listener>>, i32> {
    pins(&LISTENERS, "listener")
}

#[cfg(test)]
pub(super) mod fixtures {
    use super::*;

    pub struct Tables {
        binds: [Buckets<Binding>; SHARDS],
        listeners: [Buckets<Arc<Listener>>; SHARDS],
        connections: [Buckets<Arc<Connection>>; SHARDS],
    }

    impl Tables {
        pub fn take() -> Self {
            fn take<T>(shards: &[Mutex<Buckets<T>>; SHARDS]) -> [Buckets<T>; SHARDS] {
                core::array::from_fn(|index| {
                    core::mem::replace(&mut *shards[index].lock(), Buckets::new())
                })
            }
            Self {
                binds: take(&BINDS),
                listeners: take(&LISTENERS),
                connections: take(&ESTABLISHED),
            }
        }
    }

    impl Drop for Tables {
        fn drop(&mut self) {
            for index in 0..SHARDS {
                core::mem::swap(&mut self.binds[index], &mut BINDS[index].lock());
                core::mem::swap(&mut self.listeners[index], &mut LISTENERS[index].lock());
                core::mem::swap(&mut self.connections[index], &mut ESTABLISHED[index].lock());
            }
        }
    }
}

#[cfg(test)]
mod dev86_checks {
    use super::*;
    use crate::harness::{self, Flow};
    use std::sync::mpsc;

    #[test]
    fn dev86_state_reader_releases_pending_ack_without_a_worker() {
        const PORT: u16 = 43652;
        let _clock = harness::lock(6_500_000);
        let mut flow = Flow::connect(PORT);
        // The next in-order segment makes the ACK immediately due.
        flow.send(4);
        let pin = find(&flow.id).unwrap();
        let before = harness::stat("rx_ack_worker_deferrals");
        let (start, wait_start) = mpsc::channel();
        let (owned, wait_owned) = mpsc::channel();
        let (release, wait_release) = mpsc::channel();
        std::thread::scope(|scope| {
            let reader = scope.spawn(move || {
                wait_start.recv().unwrap();
                pin.read(|_| {
                    owned.send(()).unwrap();
                    wait_release.recv().unwrap();
                });
            });
            let armed = core::cell::Cell::new(true);
            concurrency_probe::with_hook(
                move |event| {
                    if event == concurrency_probe::Event::BeforeOutput(PORT) && armed.replace(false)
                    {
                        start.send(()).unwrap();
                        wait_owned.recv().unwrap();
                    }
                },
                || flow.send(4),
            );
            release.send(()).unwrap();
            reader.join().unwrap();
        });
        let expected = flow.peer_next();
        let ack = flow.sent().last().map(|ack| ack.ack);
        let deferrals = harness::stat("rx_ack_worker_deferrals") - before;
        tcp_close_connection(&flow.id, true, false).unwrap();
        assert_eq!((ack, deferrals), (Some(expected), 0));
    }

    #[test]
    #[should_panic(expected = "acquiring Lock(\"backlog\"")]
    fn dev86_listener_identity_does_not_authorize_connection_backlog() {
        let _clock = harness::lock(6_600_000);
        let id = tcp_listen(
            crate::net::LOCAL_IP,
            43653,
            1,
            crate::process::process::ProcessId(1),
            false,
            64,
            DEFAULT_RCVBUF,
            None,
        )
        .unwrap();
        let pin = listener(id).unwrap();
        let backlog = Mutex::new(());
        pin.update(|_| locked(&backlog, "backlog", id.generation, |_| ()));
    }
}
