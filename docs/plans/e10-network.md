# E10 network stack

DEV-41(2) starts the network design under DEV-29 and covers audit R21, R22, R23
and R28. The implementation order starts with **NewReno, legacy and modern
virtio-net, and hashed TCP lookups**, independently of E1 and R240 delivery.
The shared packet data path follows E1's frame-backed allocations. Protocol behavior comes from
the RFCs, device behavior from the hardware specifications, and current behavior
from Breenix and saved benchmark receipts. Linux is a measured black-box peer.

## Starting point and target

| Finding | Breenix path | Consequence to measure |
| --- | --- | --- |
| R21 | [TCP output, ACK processing and retransmission](../../kernel/src/net/tcp.rs) limit new sends by the peer window and recover through the retransmission timer. The receiver emits SACK blocks. | Sender bursts and timeout recovery can cost throughput. Per-run timeout deltas help attribute the loss. |
| R22 | [Virtio-net MMIO](../../kernel/src/drivers/virtio/net_mmio.rs) posts four RX buffers and caps split queues at 16 entries. The feature request is MAC and STATUS. The [TX queue](../../kernel/src/drivers/virtio/net_tx_queue.rs) serializes publication and reclaims completions on submit. | RX refill, ring exhaustion and notification overhead can constrain both directions. |
| R23 | [TCP](../../kernel/src/net/tcp.rs) scans vectors for connections, listeners and binds under one lock. It scans connections for timers and TX retries. [IPv4](../../kernel/src/net/ipv4.rs) and [Ethernet](../../kernel/src/net/ethernet.rs) build fresh contiguous packets. | Per-flow work grows with table size. Serialization, allocation and copying limit throughput. |
| R28 | [Socket options](../../kernel/src/socket/opts.rs) feed fixed TCP buffer caps. ACKs wake writers as bytes are freed. [Loopback](../../kernel/src/net/mod.rs) uses shared queues and syscall-side drains. The [BCM5720 driver](../../kernel/src/drivers/bcm5720/mod.rs) uses one active send ring and one return ring, with 63 RX buffers and per-packet mailbox updates. | Write wakes, local queue contention, receive-window limits and device overruns are distinct mechanisms. BCM5720 overruns need its chip counters. |

The saved ARM64 QEMU series pair `qemu-20261127-28668b28-{breenix,linux}` gives
the brief's roughly **6× to 11× raw TCP** and **2× to 3× SCP** gaps. The medians
below are historical, with five completed samples of five in each guest and
row. The 10% parity target is measured against the stock Linux guest on the
same rig under DEV-27 and DEV-31.

| bbench row | Breenix | Linux | Breenix slowdown |
| --- | ---: | ---: | ---: |
| `network.tcp-guest-to-host` | 57.4 MB/s | 354.3 MB/s | 6.17× |
| `network.tcp-host-to-guest` | 76.9 MB/s | 857.9 MB/s | 11.15× |
| `network.scp-upload` | 0.182 s | 0.085 s | 2.15× |
| `network.scp-download` | 0.305 s | 0.106 s | 2.87× |
| `ssh.round-trip` | 0.040 s | 0.066 s | 0.62× |

The raw rows transfer 32 MB between host and guest without file or crypto work.
SCP transfers 8 MB and includes SSH and file work. Treat SCP changes as secondary
evidence and record the cipher and cache conditions. `network.bsync-upload`
includes inventory and publication and is deferred on the QEMU rig. Historical
receipts and provenance are under
`~/Library/Caches/breenix-devbox/bench-series/`. Row definitions and the rig are
in [tables.py](../../userland/bbench/tables.py) and
[rig.py](../../userland/bbench/rig.py).

The audited R240 baseline at `bbb69a99` has 2.628 s for 8 MB SCP download
and 8.947 s for bsync upload. The lane's concerns about RX starvation and
SSH crypto are hypotheses. Use saved BCM5720 drop counters and the raw TCP
directions to isolate the kernel contribution. The upload and download
times include different work. [R240 bbench baseline](../../userland/bbench/BASELINE.md).

## TCP transmission and recovery

The TCP core owns sequence numbers and wire validation, the peer window,
retransmission ranges, timers and output. A per-connection congestion policy
receives acknowledged bytes, flight size, MSS, clock/RTT samples, and
idle/recovery/timeout events. It supplies the congestion window, loss target
and, later, a pacing rate. Keep dispatch internal, with NewReno selected when a
connection is created. Recovery chooses **which range** to send and how much
repair traffic to admit. The congestion policy determines **the window and
loss response**. CUBIC will use the same interface as NewReno.

- **NewReno first.** Track actual sent sequence space independently of the
  retransmit cursor. Admit new data only within the peer's advertised right edge
  and the congestion allowance. Use RFC 5681's MSS-dependent initial window,
  slow start, byte-counted additive growth, idle restart and flight-based
  reduction. Count qualifying duplicate ACKs only after sequence and ACK
  validation, excluding window updates. Use SMSS for the sender's maximum
  segment size. At the third qualifying duplicate, enter recovery only if the
  ACK covers a sequence beyond `recover` (compare `ACK - 1` with `recover`
  using wrap-safe sequence arithmetic). Initialize `recover` to the initial
  send sequence at connection setup. On entry, snapshot the highest sequence
  sent in `recover`, set `ssthresh = max(FlightSize / 2, 2 * SMSS)` using
  outstanding data excluding any Limited Transmit segments, retransmit the
  first unacknowledged segment, and set `cwnd = ssthresh + 3 * SMSS`. Each
  further qualifying duplicate in recovery adds one SMSS to cwnd and permits
  a new segment if the window allows.
  [RFC 5681 §§2, 3.1–3.2](https://www.rfc-editor.org/rfc/rfc5681.html),
  [RFC 6582 §3.2, steps 1–2](https://www.rfc-editor.org/rfc/rfc6582.html#section-3.2).

  On a partial ACK, retransmit the first unacknowledged segment, subtract
  newly cumulatively acknowledged bytes from cwnd and add back one SMSS if
  the ACK advances by at least one SMSS. Remain in recovery, send new data if
  permitted, and restart the retransmit timer on the first partial ACK.
  On a full ACK through `recover`, set
  `cwnd = min(ssthresh, max(remaining FlightSize, SMSS) + SMSS)` and exit
  recovery. [RFC 6582 §3.2, step 3](https://www.rfc-editor.org/rfc/rfc6582.html#section-3.2).

  On data RTO, set cwnd to one SMSS and update ssthresh by the flight-size
  rule on the first timer retransmission of that segment. Hold ssthresh
  constant on subsequent timeouts for that segment. Set `recover` to the
  highest sequence already sent, clear the duplicate-ACK count, exit fast
  recovery, retransmit just the oldest unacknowledged segment, and resume slow
  start. Three duplicate ACKs covering at most `recover` cannot trigger a
  second fast retransmit or ssthresh reduction. Keep SYN/FIN sequence
  accounting and zero-window persist separate. A failed local admission
  retains the range for retry and leaves flight accounting unchanged.
  [RFC 5681 §3.1](https://www.rfc-editor.org/rfc/rfc5681.html#section-3.1),
  [RFC 6582 §3.2 step 4 and §4](https://www.rfc-editor.org/rfc/rfc6582.html#section-4).
- **Retransmission clock.** Keep SRTT and RTTVAR, update variance with the old
  SRTT, apply Karn's rule, restart for newly cumulatively acknowledged data,
  and back off on timeout. Use RFC 6298's recommended one-second floor for
  computed RTO and its handshake exception. Local TX backpressure and persist
  have distinct retry events. Retain `/proc/net/tcp_stats` timeout attribution
  and count actual retransmitted segments by cause. A timeout count and a
  transmitted repair count answer different questions.
  [RFC 6298 §§2–5](https://www.rfc-editor.org/rfc/rfc6298.html).
- **SACK scoreboard.** Parse bounded SACK blocks after normal ACK validation
  if our SYN advertised SACK-Permitted. Send SACK blocks if the peer advertised
  permission. Validate ranges in wrap-safe
  outstanding sequence space. Merge overlap and count delivered bytes once.
  Track sent ranges, transmissions and selectively delivered/lost ranges
  separately from cumulative ACK. Retain payload until the cumulative ACK.
  Reset or revalidate selective state on RTO where reneging is possible. Use
  RFC 6675's pipe and loss accounting until RACK supplies the loss decision.
  Run NewReno's recovery path on connections without usable SACK feedback.
  [RFC 2018 §§2–5](https://www.rfc-editor.org/rfc/rfc2018.html),
  [RFC 6675 §§3–5](https://www.rfc-editor.org/rfc/rfc6675.html).
- **RACK-TLP and PRR.** Record monotonic transmit time and an end-sequence
  tie-breaker per transmitted range. RACK uses ACK/SACK delivery of a later
  transmission plus the reordering window and a reordering timer to declare
  older transmissions lost. Implement the RFC's RTT and reordering rules,
  including DSACK feedback. TLP schedules a probe before RTO when eligible,
  allowing one outstanding probe and preferring permitted new data to a tail
  retransmission.
  Preserve the RTO safety net. PRR meters recovery sends using newly delivered
  bytes, recovery flight size, bytes sent during recovery and the selected
  `ssthresh`. Keep one recovery episode across partial ACKs. Charge against
  peer-window and device admission limits as well as PRR allowance.
  [RFC 8985 §§5–7](https://www.rfc-editor.org/rfc/rfc8985.html),
  [RFC 6937](https://www.rfc-editor.org/rfc/rfc6937.html),
  [RFC 9937 §§3–5](https://www.rfc-editor.org/rfc/rfc9937.html).
- **Timestamps, CUBIC and pacing.** Negotiate timestamps and window scaling on
  SYN, budget TCP option space for timestamps and SACK, and apply TS.Recent and
  PAWS with wrap and idle expiry. Use valid echoes for RTT measurement under
  RFC 7323, keeping local transmit time for RACK. Negotiate a scale large enough
  for the maximum receive window at connection setup and account for option
  bytes in effective segment payload size. Add CUBIC with integer arithmetic,
  elapsed-time cubic growth, the Reno-friendly region, fast convergence and
  app-limited epoch handling. Keep NewReno selectable internally and make CUBIC
  the default after the controlled comparison. Pace new data and recovery
  output with per-flow send deadlines and a bounded byte burst, based on
  window, SRTT and the recovery allowance. ACK/control output still follows
  protocol deadlines. Cap an offload batch by the same burst budget.
  [RFC 7323 §§2–5](https://www.rfc-editor.org/rfc/rfc7323.html),
  [RFC 8312 §§4–5](https://www.rfc-editor.org/rfc/rfc8312.html),
  [RFC 9438 §§4–5](https://www.rfc-editor.org/rfc/rfc9438.html).

Nagle holds a short data segment when sent data remains unacknowledged. A full
effective MSS or an ACK draining the flight makes held data eligible, subject to
normal send limits. Default to Nagle on, carry the socket's `TCP_NODELAY` into
the connection, and schedule held bytes promptly when it is enabled on a live
socket. Retransmissions and required control traffic have their own admission
rules. Ensure orderly shutdown flushes queued data in sequence before the FIN.
[RFC 9293 §3.7.4](https://www.rfc-editor.org/rfc/rfc9293.html#section-3.7.4).

In PR 4, set `TCP_NODELAY` with an integer value of 1 on the connected
[bssh](../../userspace/programs/src/bssh.rs) fd and on each accepted
[bsshd](../../userland/bsshd/src/bsshd.rs) fd before the first SSH write.
Report option failures through the respective connection error path. The choice
applies for the transport's lifetime, covering handshake, short exec
exchanges and interactive channels on fresh and reused transports.
Check `ssh.round-trip` for a regression in the matched before/after run.

## Packet ownership and socket concurrency

### Packet buffers and DMA

Use a descriptor with a writable linear head, bounded reserved headroom for
headers, and reference-counted frame fragments described by offset and length.
Carry checksum state, segmentation parameters and receive device metadata
explicitly. A shared fragment is immutable. A writer gets private header
storage when it needs to change a shared header. The send queue keeps payload
fragments through cumulative ACK, while each device submission holds separate
DMA references until verified completion or quiesced reset. One validated
user-to-kernel copy fills the TX fragments. Add TCP, IP and link headers in
headroom and submit a scatter-gather chain within the device's limits.
Coalesce or segment in software when a device cannot accept the chain.
For an established connection with capacity in the pools and normal virtio
scatter-gather, take packet descriptors, heads and backing from the pools.
The send syscall fills final fragments directly. TCP, IPv4, Ethernet and
virtio hand off the references through submission without staging another
copy of the payload. This steady-state segment path requires no heap
allocation for packet storage.

RX transfers ownership of completed buffers into the stack. Replenish with
distinct frames before exposing a new descriptor to hardware. Hand fragment
references through in-order and out-of-order receive queues, then copy directly
to validated userspace destinations. Pool-backed RX and the receive syscall
must avoid intermediate payload staging and packet-storage heap allocation
when resources are available. Reuse the frame only after both device and
stack have released it. Bounded descriptor pools and fallible refill keep
failure local. A failed TX reservation leaves bytes with the caller or socket.
RX exhaustion accounts for each drop and leaves capacity for refill and control
progress. Keep device visibility and cache synchronization in the DMA
contract, including correct barriers before handing over descriptors and after
consuming completion indices.

**E1 dependency.** The common path needs the frame leases, direct map, per-CPU
page cache/zone allocation and checked DMA addresses in
[E1](e1-kernel-memory.md), notably the E1-8 allocation and DMA interface after
its prerequisites. Coordinate the fallible network allocation work with
E1-16. Device-local copy pools in the first virtio PR use existing DMA storage.
They do not introduce the shared frame-fragment lifetime ahead of E1.

### Hash tables, ownership and deadlines

Hash established sockets by local and remote address/port, listeners by local
address/port with exact-before-wildcard match, and bind owners by local port
with address and reuse checks within the bucket. Use keyed hashing, full key
comparisons, and fallible growth. Keep the current lock for the first
conversion so state and memberships publish together. Preserve active open,
listener children, reuse rules, simultaneous close and TIME_WAIT reservations,
and removal of closed orphan entries. Publish an index change only after all
associated space has been secured.

Then place protocol state under a per-socket lock. Table shards publish
reference-counted socket identities and membership records, with generations
to reject stale work after close or tuple reuse. Cross-index changes reserve
and publish under shard locks in a fixed table/shard order. An operation
releases those locks before taking a socket lock and revalidates the pinned
identity under that lock. Close marks the generation dead before unlinking
memberships. Per-listener SYN and ready-to-accept queues carry explicit bounds.
Connection admission and listener close must settle each child exactly once.

Softirq gets a socket reference from demux and enqueues to a bounded socket
backlog when task context owns state. The backlog gate protects both enqueue
and the owner's empty-check/release handoff. A producer drops the gate before
trying the state lock or scheduling a worker. Pending work remains published
when a budgeted drain yields. The socket owner prepares output under state
ownership, then releases it for routing, device queueing, doorbells and wait
notifications. Keep one ordered output owner per flow. Bounded egress
admission reserves the range once, a full device queue retains owned work for
retry, and dispatch stamps become visible before packets can produce ACKs.
A completion frees DMA references and wakes device-space waiters. A TCP ACK
retires stream bytes independently. Hard IRQs only publish bounded work.
Use the durable wake path for work and socket notifications.

Replace `ktcptimerd`'s table scan with a hierarchical timer wheel. Embed
entries for retransmit, persist, delayed ACK, keepalive, FIN_WAIT_2/TIME_WAIT,
and later RACK, TLP and pacing. Update an entry on deadline change and kick its
worker if an earlier deadline is published. Pop bounded due batches outside
the socket lock, drop the wheel lock, then check socket incarnation, timer
generation and absolute deadline under state ownership. Round coarse deadlines
up and keep a high-resolution next deadline for pacing. Use the monotonic
clock and the platform's deadline facility. Drive expiry and retirement from
due entries and deliver timer-generated notices from the affected sockets.
The worker must do no connection-table sweep for reaping, notice collection
or next-deadline selection. Use the wheel's populated buckets to find the next
deadline. Measure pacing resolution before making it the default.
[Varghese and Lauck, Hashed and Hierarchical Timing Wheels](https://www.cs.columbia.edu/~nahum/w6998/papers/sosp87-timing-wheels.pdf).

### Lock order (ruled by DEV-83)

DEV-83(3) approves this order for PRs 6, 7, 11 and 12.

- A socket owner may take its own backlog gate while holding socket state for
  the empty-check and release handoff. RX enqueues under the gate and drops it
  before trying state ownership or scheduling a drain.
- A socket owner may take the timer-wheel lock while holding socket state to
  update the entry and its generation. The wheel worker dequeues and drops
  the wheel lock before locking the socket. Take the gate and wheel in
  separate critical sections.
- TCP index writers take bind, listener, then established shards, in
  ascending shard number within each table, once per distinct shard. Separate
  index critical sections from socket and listener state. Pin the identity before
  dropping the lookup shard and revalidate its generation under state
  ownership.
- Acquire listener and child state in separate critical sections. The listener owns the queue
  reservation and decides whether to accept or cancel it. Child promotion
  publishes through the reservation after releasing child state and checks
  the listener generation. Close detaches pending children under listener
  state and then retires each detached child separately.
- Take the global memory-budget lock and UDP bucket writer locks in isolation.
  Reserve budget before locking state, revalidate the socket before attaching
  it, and return unused credit after dropping state. Release network locks
  before issuing budget-release wakes. Publish UDP bucket snapshots before
  taking any socket state lock. Receive readers pin a reference from a
  snapshot and revalidate before delivery.

- Mask interrupts when acquiring a lock the receive path may take in
  interrupt or completion context: the backlog gate, a timer-wheel lock
  used in those contexts, and UDP snapshot publication.

These are the approved nestings among E10 network locks. Release the
network locks before routing, device submission, wakes or notifications.

### Socket memory, readiness and local delivery

Charge actual frame-backed capacity and descriptor metadata to per-socket and
global network budgets, including retained out-of-order data and retransmit
storage. Shared references count the backing once, with separate accounting for
the descriptors. Bound growth by a RAM-relative budget and reserve progress
capacity for control traffic. Receive growth follows bytes drained by the
application per measured RTT with bounded headroom. Send growth follows
observed flight, including congestion window and application demand. Explicit
`SO_SNDBUF` and `SO_RCVBUF` choices cap autotuning under the same global
budget. Reduce unused capacity under pressure. Preserve the advertised right
edge, accounting for already promised space before granting new window
credit. Allocation denial yields backpressure, and release reopens growth.

Use one write-space readiness predicate for blocking sends and poll/epoll.
Start from the existing half-free policy, capped by the effective buffer and
raised enough for a segment when capacity allows. Wake writers on transition
to writable, and on shutdown/error. Reevaluate after ACK, buffer resize and
budget release. Readers have their own threshold and wake path. Retain the
existing publish/recheck wait contract and readiness generation so a waiter
registering on the threshold crossing sees it. Keep short writes, nonblocking
progress, and terminal events correct. Stream socket `write()` through
bounded copy-in and the send path so partial progress is returned on fault or
pressure, using the Phase 1.8 work if present.

Make loopback a device with a 64 KiB interface MTU and the same packet handoff.
Respect the IPv4 total-length limit when forming IP packets.
Deliver through per-CPU receive backlogs and preserve ordering within each
flow. Replace the global drain spin with targeted close/bind publication and
delivery ordering. A local close publishes its terminal state and port
ownership before returning, and a reused endpoint rejects stale queued work.
For UDP, publish a read-side-safe hashed port table with immutable bucket
snapshots and a read-side grace period. Preserve broadcast fan-out and local
address matching. Contention in bind/close is decoupled from receive lookup.

## Device paths

### Virtio-net

Use virtio 1.2 split queues on both MMIO transports in PR 2. Derive
ring offsets, alignment and allocation from the selected power-of-two depth.
Start at 256, support up to 1024 if advertised and within the DMA budget, and
honor smaller device maxima. Post RX capacity proportional to ring size.
Both transports negotiate advertised `MRG_RXBUF`, `EVENT_IDX`, `CSUM`,
`HOST_TSO4` with `CSUM`, and `CTRL_VQ` with `MQ` when supported. Both also
get the new TX completion path. A device offering only MAC/STATUS still gets
the larger queues when space and `QueueNumMax` permit.

On MMIO version 1, negotiate the supported legacy feature word during reset
and initialization without `VERSION_1` or `FEATURES_OK`. Set `GuestPageSize`
after reset and before queue setup. Each queue uses a zeroed, physically
contiguous split-ring allocation, with descriptors and the available ring
first and the used ring padded to `QueueAlign`. Configure `QueueNum` and
`QueueAlign`, then publish the base page through `QueuePFN`. Use guest-endian
ring and header fields and the legacy framing rules when selecting descriptor
chains. The legacy packet header is 10 bytes without `MRG_RXBUF` and 12 bytes
with it. On MMIO version 2, require `VERSION_1`, negotiate features and verify
`FEATURES_OK`, then publish the individual queue addresses and set
`QueueReady`. Both paths set `DRIVER_OK` after queues are configured.
[OASIS Virtio 1.2 §§2.7.2–2.7.4, 3.1, 4.2.3–4.2.4, 5.1.6.1](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html).

Size queue pairs from online CPUs, device maximum and memory budget. Negotiate
`CTRL_VQ` with `MQ`, confirm the control command setting the active queue-pair
count, and keep a one-pair configuration if the feature or activation is
unavailable. Use a stable flow-to-queue selection and a per-queue lock around
reservation, descriptor fill and avail-index publication.

With `MRG_RXBUF`, parse the header from the first buffer and consume the
specified number of used buffers as a single frame. Validate descriptor IDs,
lengths, the merge count and total frame size before passing it up. Handle
wrap and a drain budget that stops at a packet boundary. For `EVENT_IDX` use
16-bit wrap-safe event accounting, barriers before checking suppression, and
a recheck after rearming notifications. Reclaim on TX submit and from bounded
used-ring processing even without RX. MMIO shares an interrupt, so dispatch
work for the relevant RX and TX queues. A transition from full to available
retries deferred TX.

Implement negotiated `CSUM` and `HOST_TSO4` with valid offsets, header lengths,
MSS and pseudo-header checksum seed. Accept `GUEST_CSUM` only with a path that
completes or verifies the checksum before the stack uses the packet. Keep
`GUEST_TSO4` disabled until the receive path can safely consume or segment a
coalesced packet. The first PR can send a bounded eligible TCP batch through
the existing copy path, leaving ordinary frames and software checksums as
fallbacks. Debit flight for the payload and track logical on-wire segments,
even when the device gets one request. Flush promptly for control traffic,
changed options or a short tail. Adopt scatter-gather from the shared packet
descriptor after E1. Keep feature-specific transport work with the driver.
[OASIS Virtio 1.2 §§2.6–2.7, 3.1, 4.2, 5.1](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html).

### Broadcom BCM5720

Use 512-entry send, standard RX producer and RX return rings in standard-frame
mode. Reserve the empty slot on producer rings and size return capacity for
the enabled producer rings. Enforce the documented DMA address boundaries and
ring alignment. The return descriptor identifies a completed RX buffer. Consume
it before returning the index, and refill and publish in a batch. Batch TX
producer and RX producer/consumer mailbox writes with a bounded flush on
idle or backpressure. Use tagged status and host coalescing, with
`COAL_NOW` reserved for an explicit flush. Preserve the mask, drain, rearm and
recheck sequence. Separate TX from RX locking and give the shared RX producer
one refill owner.

Use the documented IP and TCP/UDP checksum descriptor flags on TX and qualify
RX checksum state from return flags and error evidence. Use LSO fields for
eligible IPv4 TCP batches (header length and MSS) and consecutive send BDs
ending in `PACKET_END`. Validate lengths, flags and supported headers before
handoff and use software fallback otherwise. Use RSS indirection for stable
IPv4 flow placement across up to four receive return rings in RSS mode.
Configure the control/status vector and per-return-ring MSI-X vectors,
status blocks and interrupt mailboxes as specified. Cap active data queues by
online CPUs and usable device vectors. Fall back to single-queue MSI with
the existing RX/TX contract. Keep the reset and bootcode handshake and leave
APE access outside the work. Compare existing `no_rx_bd`, `in_discards` and
`tx_ring_full` plus interrupts, batches and per-queue distribution at the
coordinator's R240 checkpoint.
[Broadcom BCM5718 Family Programmer's Reference Guide, 5718-PG107-R,
2013-07-17, pp. 70–106, 122–124, 228–259](https://docs.broadcom.com/doc/1211168564147).

## Implementation PRs, in landing order

Each row names the behavioral check to commit first and the expected movement
in the QEMU series. In the last column, **TX** is `network.tcp-guest-to-host`,
**RX** is `network.tcp-host-to-guest`, and **SCP up/down** are
`network.scp-upload` and `network.scp-download`. **SSH** is `ssh.round-trip`.
Record these five rows using the rig's `network,tcp-send,tcp-recv` subset.
Smaller gains on a single stream can coexist with larger benefits under the
concurrency, loss or RTT named in the prediction.

| PR | Scope and dependency | Deterministic check | Expected ARM64 QEMU rows |
| --- | --- | --- | --- |
| 1 | NewReno policy interface, send admission and RTO. **No E1.** | Drive the production send/ACK path with a fixed clock and an eight-SMSS flight after earlier data was acknowledged. Drop the first and fourth segments and queue no further application data. Check admission, the third duplicate ACK's first repair and `(cwnd, ssthresh) = (7, 4) SMSS`, another duplicate raising cwnd to 8 SMSS, a three-SMSS partial ACK lowering it to 6 SMSS and repairing the next hole while restarting the timer, and the full ACK lowering cwnd to 2 SMSS and exiting. In a separate 12-SMSS timeout trace check one oldest-segment repair, backoff, cwnd of one SMSS, ssthresh of 6 SMSS and the highest-sent recovery marker. Inject three qualifying duplicate ACKs within the marked flight and require no fast retransmit or threshold change. Expire the same segment again and require ssthresh to stay at 6 SMSS. Allow a fresh recovery after ACK progress beyond the marker. | TX and SCP down benefit when sender loss or queue bursts dominate. A clean path can show slower startup. RX and SCP up are controls. |
| 2 | Legacy and modern virtio-net rings, merged RX, checksum/TSO, EVENT_IDX, TX completion and multiqueue. **No E1.** | Run the production setup with fake version-1 MMIO advertising a 256-entry maximum and the PR's feature bits. Check 256 entries, more than four posted RX buffers, exact guest-page/PFN/used-ring offsets, the accepted low feature word and the 10-/12-byte legacy headers with merge disabled/enabled. Check modern VERSION_1 and FEATURES_OK separately. Drive merge and event-index wrap, malformed merges, offload header bytes, control-command rejection and TX full-to-available without RX traffic. | TX and RX are primary on the existing legacy rig. SCP up/down may improve if packet service limits either direction. Record which features were offered and enabled. |
| 3 | Hashed established, listener and bind indexes. **No E1.** | Collision fixture with unrelated connections drives production demux and bind. Check exact/wildcard selection, TIME_WAIT and reuse conflicts, and that a failed reservation preserves the established, listener and bind indexes. A fixed comparison counter shows lookup work stays within the affected bucket. | TX/RX and SCP up/down can gain with many active sockets. Little movement is expected on the standard single-flow rows. |
| 4 | Nagle default, live `TCP_NODELAY`, and SSH transport opt-outs. **No E1.** | With an outstanding small write, verify that the next small write waits, an ACK or full MSS permits output, and enabling NODELAY flushes eligible data. Drive both SSH transport setup paths with a fixture that records NODELAY on the connected or accepted fd before the first protocol write. Withhold the first ACK and verify two short writes leave on the opted-out TCP connection. | Use `ssh.round-trip` as an explicit regression guard against the matched pre-PR Breenix run. SCP up/down guard short control writes. TX/RX are bulk controls. |
| 5 | Frame-backed packet descriptors, receive ownership and virtio scatter-gather. **E1-8 and prerequisites**, with E1-16 coordination. | Drive one MSS of TCP payload each way through production send/receive and a fake virtio DMA ring, with offloads disabled and ample preallocated capacity. Count payload bytes copied and fresh heap allocations for packet storage from syscall to TX submit and from RX completion to userspace. Require one payload's worth of copied bytes in each direction and a fresh packet-storage heap allocation count of `0`, with exact delivered bytes. Independently force descriptor exhaustion and ACK before DMA completion, checking reference retirement, odd fragment boundaries, software checksum and copy fallback. | TX/RX gain from fewer copies and allocations. SCP up/down can follow. |
| 6 | Per-socket state, listener queues, backlog and ordered deferred output. Depends on 3 and 5 plus durable wakes. | Force RX between an owner's last drain and release, and close/reuse while queued RX and TX still hold the old reference. Verify one delivery, one retirement and progress on a different socket during the pause. Force listener close between child readiness and publication to the accept queue. Verify that the child is retired once and its slot is returned. Record held locks at production acquisitions in the affected fixtures for PRs 6, 7, 11 and 12 and compare the nested acquisitions with the coordinator-approved order. | TX/RX and SCP up/down can gain from less lock hold time. Largest movement is expected with concurrent flows. |
| 7 | Timer wheel. Depends on 6. | With fake time and one due timer, run the actual timer worker pass with 16 and then 4096 unrelated sockets, including sockets with later deadlines. Count connection visits across deadline selection, expiry/reaping and notification collection. In each run require one visit to the due socket, `0/16` or `0/4096` unrelated sockets visited, and one event. Also arm an earlier deadline during the worker's wait and cancel an entry after dequeue before tuple reuse. Check the wake and stale-event rejection. | TX and SCP down can gain when many deadlines compete with real work. SSH and the single-flow rows act as latency and throughput controls. |
| 8 | SACK scoreboard and range-based recovery. Depends on 1 and 5. | Drive a cumulative ACK plus overlapping SACK blocks across sequence wrap, then RTO and reneging. Check unique delivery credit, hole-only repair before timeout, and retention of selectively acknowledged bytes. | TX and SCP down gain if multiple losses share a flight. RX and SCP up are controls. |
| 9 | RFC 7323 timestamps, RACK-TLP and PRR. Depends on 7 and 8. | Replay reordering followed by real tail loss with fake time. Check the reordering window, probe before RTO, one repair of the lost range, bounded PRR sends and stale timestamp rejection across wrap. | TX and SCP down gain on loss or tail stalls. SSH may gain if its short exchange previously hit RTO. |
| 10 | CUBIC and pacing. Depends on 9. | Feed fixed ACK times, loss and an idle interval to both policies. Check CUBIC's window trajectory and restart, pacing deadlines, burst limit and recovery credit under delayed device service. | TX and SCP down should gain on long, fast paths or from fewer bursts. Record ordinary QEMU rows even when the short path shows little change. |
| 11 | Socket autotuning, the global budget and write-space wakes. Depends on 5, 6 and timestamp/scale handling in 9. | Feed fixed RTT and drain samples, then force global pressure and a writer registering across the free-space threshold. Check budget conservation, the advertised right edge and a single readiness transition. | TX/RX improve where small windows or wake frequency bind. SCP up/down are secondary. |
| 12 | Loopback device and UDP port publication. Depends on 5 and 6. | Fix the interleaving of local close/rebind and backlog delivery, then hold a UDP bucket writer while delivering to an existing binding. Check in-order local delivery, stale packet rejection and receive progress. | SSH and SCP up/down are regression controls on the external rig, as are TX/RX. The current rig has no guest-loopback throughput or UDP row. |
| 13 | BCM5720 512-entry rings, batch publication and coalescing. Depends on E1's DMA allocation for multi-page ring storage. | Fake status and MMIO drive wrap, batch flush and an update during rearm. Check exact indices, reserved slot and visible descriptors before mailbox write. | No QEMU network row exercises this device. TX/RX and SCP up/down are controls. Coordinator checks real-device RX/TX and drops at the R240 checkpoint. |
| 14 | BCM5720 scatter-gather offload and RSS/MSI-X. Depends on 5 and 13. | Use the manual's descriptor formats in a fixture with a wrapped multi-BD send, checksum result/error cases, and RSS-selected completions on distinct vectors. Check terminal BD and retirement, then exact return-ring/mailbox mapping. | No QEMU network row exercises this device. TX/RX and SCP up/down are controls. Coordinator checks both directions, interrupts and per-queue distribution on the R240. |

## Implementation evidence

- Start from the affected Breenix paths and the saved receipts. Commit the few
  deterministic checks separately and show red on the old behavior. Prefer
  host tests driving production code with fake time, DMA or a fixed interleaving.
  Run affected checks once at the final head. Builds on x86-64 and ARM64
  must introduce no warnings. DEV-30 reserves the full suite run for the end
  of the program.
- If the deterministic checks leave timing, hardware or publication ambiguity,
  state the prediction and evidence to collect in the PR. Use the standard
  ARM64 QEMU boot script once at the final head, covering only reachable cases.
  The implementation lane does no x86 QEMU, R240 access, metal-run or flash.
  BCM5720 live evidence belongs to the coordinator.
- Per DEV-31 and DEV-41, record a scoped before/after QEMU bbench series per
  implementation PR. Match QEMU binary, accelerator, VM shape, network
  backend, workload and peer for the stock Linux comparison. Alternate the
  samples and retain median, range, completed/attempt counts, configuration,
  kernel/userland revisions and receipts. Record negotiated features and TCP
  timeout/retransmit deltas. Record deferred/failed rows with reasons. If the
  host stays busy for 30 minutes, record measured load and proceed. Keep any
  controlled loss/RTT or concurrent attribution cases distinct from the
  baseline row IDs. The saved QEMU baseline presents legacy MMIO (device
  version 1 in the saved serial). PR 2 measures both guests on that same
  profile and records the transport version and enabled features. Any
  additional modern-MMIO attribution uses a separate matched profile, marking
  a base that cannot attach as failed with its reason. Report a flat or worse
  row alongside the observed counters. These series measure performance under
  DEV-41 and complement the deterministic behavior checks.
- DEV-39(2) gives builders ownership of fit details. Record a detail
  deviation and one sentence of reason in this plan in the same PR. Escalate
  changes to a data structure, subsystem interface, ABI/on-disk format, lock
  order or phase boundary for a coordinator ruling. Land through other-family
  review.

## Design details resolved against the current tree

- Snapshot the highest transmitted sequence independently of the resend cursor
  because today's RTO rewinds `send_next` to `send_unack`; the post-timeout
  duplicate-ACK guard needs the high-water mark in `send_max`.
- Keep the Phase 0 TX publication lock, TX-submit reap, ISN/port selection and
  existing timeout counter as the starting point because they have already
  landed since the audit.
- Apply the same ring and feature policy on legacy MMIO because the bbench rig
  and standard ARM64 QEMU launcher use the same device profile as the saved
  version-1 baseline.
- Require `VERSION_1` when using modern MMIO because the existing helper
  intersects the requested mask and net currently requests only MAC/STATUS.
- Use the RFC 6298 one-second computed RTO floor in PR 1 because the existing
  200 ms floor predates this standards-based recovery design.
- Opt out at SSH transport setup because both programs start the handshake on
  the connected fd before they know which channels the transport will carry.
- Count connection visits across the entire timer pass because today's `run_timers`
  scans live sockets and invokes forced reaping, even though
  `note_timer_deadline` already wakes the worker for an earlier arm.
- Count payload copies and fresh packet-storage allocations on the virtio
  scatter-gather path because today's TCP, IPv4 and Ethernet builders allocate
  contiguous packets and virtio makes a separate DMA-buffer copy that already
  survives an early ACK.
- Use RFC 9438 and RFC 9937 for implementation details where they supersede
  RFC 8312 and RFC 6937 because those newer texts specify the current CUBIC and
  PRR behavior.
- Describe `COAL_NOW` as a forced send-consumer update because the guide makes
  the resulting interrupt conditional on the interrupt-avoidance state.

### PR 1 details (DEV-39(2))

- The congestion policy's events carry acknowledged bytes, flight size and
  SMSS but no clock or RTT sample in PR 1, because NewReno reads neither; PR 10
  adds them for CUBIC behind the same internal dispatch.
- An ACK answering a zero-window probe is not counted as a duplicate, although
  RFC 5681's definition would count it, because the design keeps persist
  separate from loss recovery and a repair into a shut window cannot be taken.
- `recover` starts unset rather than at the initial send sequence, and is
  cleared once a cumulative ACK outside fast recovery passes it, because the
  ISN start makes `ACK - 1 > recover` false for a lost first data segment
  while no retransmission exists to guard against, and a marker kept through
  2^31 bytes of progress compares as ahead of the ACK (RFC 6582 section 6).
- Limited Transmit (RFC 3042) lets each of the first two duplicates send one
  new segment beyond cwnd, counted in bytes against `dupacks * SMSS` and
  excluding resends behind `send_max`, because RFC 3042 admits only new data and the
  sender's segments may be shorter than SMSS. Recovery entry leaves those
  bytes out of FlightSize.
- New data leaves only in whole segments of `min(SMSS, queued)` under the
  congestion window, and one segment may leave whenever the flight from
  `send_unack` is empty, because filling the window's remainder would send sub-MSS segments
  and a window below one segment must not stall the flow.
- When only the FIN is outstanding, a fast or partial-ACK repair resends the
  FIN, because that is the first unacknowledged sequence space.
- After a handshake timeout, data starts with an RTO of exactly three seconds,
  the value RFC 6298 5.7 names, rather than keeping the SYN's backed-off value.
- The first deterministic check delivers duplicates for segments 2, 3, 5 and 6
  and loses the ACKs of segments 7 and 8, because the row's 8 SMSS before the
  three-SMSS partial ACK and its 6 SMSS after it require exactly four
  duplicates. It also adds a window update before the third duplicate and
  refuses IP output for the first repair, covering the duplicate definition
  and the retained-repair rule the bullets above state.
- The checks compile the whole of `kernel/src/net/tcp.rs` in
  `tools/tcp-host-tests` with stand-ins for its kernel services. They drive
  `handle_tcp`, `drain_deferred_tx` and `run_timers`, the production receive,
  deferred-output and timer-pass entry points, because the sender's decisions
  span those three. `/proc/net/tcp_stats` names the new counters
  `retransmitted_segments`, `fast_retransmits`, `partial_ack_retransmits`,
  `timeout_retransmits` and `fast_recoveries` beside the existing
  `retransmit_timeouts`.

### PR 2 details (DEV-39(2))

- Queue pairs follow the CPUs firmware reports (PSCI on QEMU), capped at the
  kernel's eight, because `drivers::init` runs before the secondary CPUs are
  released and the online count is then one.
- A queue's depth is the device's QueueNumMax capped at 1024 and halved until
  the wanted pairs fit a 2048-page (8 MiB) budget of rings and copy buffers,
  because QueueNumMax is per queue and the design names the budget but no
  figure.
- The driver negotiates `VIRTIO_NET_F_MTU` when offered with an MTU of at
  least 1500 that the buffers or merging can hold, because without it a
  conforming device sends frames of at most 1514 bytes, which fit one 2 KiB
  receive buffer, and `MRG_RXBUF` would not merge (section 5.1.4.2 says SHOULD).
  A merged MTU frame must fit 16 receive buffers (an MTU of at most 32742),
  because features are fixed before the queues are sized (section 3.1.1),
  16 is the smallest receive queue the driver sets up, and section 5.1.6.3.1
  requires buffers for one MTU-sized packet.
- A legacy device without `VIRTIO_F_ANY_LAYOUT` gets the header in its own
  descriptor on both queues and no `MRG_RXBUF`, because section 5.1.6.6
  requires that framing and a merged buffer begins with the header.
- `GUEST_CSUM` stays off, because the stack verifies received checksums
  itself and has no path yet that uses a device's partial or validated checksum.
- A segmentation request's checksum field holds the pseudo-header sum over
  the whole batch's TCP length, because section 5.1.6.2 asks for the TCP
  pseudo-header there and states no exception for GSO.
- The TCP batch path sends only new data, in whole SMSS segments of at least
  two, to a next hop whose MAC is cached, and falls back to the segment path
  otherwise, because a batch cannot wait in the ARP queue and the loss,
  urgent and Limited Transmit rules count single segments.
- `/proc/net/tcp_stats` adds `offload_batches` and `offload_segments`, the
  logical on-wire segments those batches stand for.
- A read that reopens the receive window sends the update at once, with any
  pending delayed ACK, when the window offered before it was below half the
  buffer, because the 1024-entry receive ring lets a whole window arrive in
  one burst and the update then waited for the 10 ms delayed-ACK timer each
  round, holding the host-to-guest row at 10.04 MB/s on the first after
  series (e10-2-20261128-after).
- A transmit queue keeps completion interrupts suppressed while it has room
  and asks for one at the next completion when a submission finds it full,
  because the transmit path reclaims on submit and only a stalled queue needs
  the interrupt.
- The control queue is set up only when more than one pair is wanted, because
  VQ_PAIRS_SET is its only command here.
- The receive buffers are filled before `DRIVER_OK` and the device is notified
  after it (section 3.1.1 step 7), and a legacy device gets `GuestPageSize`
  after the reset; the old driver wrote it before.
- A received frame stays valid until the next `receive` from its queue or
  `recycle_rx_buffers`, because a merged frame is assembled in one staging
  area per queue.
- The checks compile `net_mmio.rs`, `mmio.rs` and `net_tx_queue.rs` in
  `tools/virtio-net-host-tests` against a fake virtio-mmio device written from
  the specification, one test binary per scenario because the driver keeps its
  device in statics. The TCP batch is checked in `tools/tcp-host-tests`.

### PR 3 details (DEV-39(2))

- The three indexes use dense storage with chained buckets and separate keys
  from the kernel random pool, because the timer worker and proc reporting
  still need to iterate the live connections until the timer-wheel PR.
- Move BreenFS's existing SipHash-2-4 primitive into the kernel random module
  because TCP can reuse the same implementation without depending on a filesystem.
- Store the endpoint with the existing listener generation in its opaque
  handle because option updates and unlisten used the generation alone to scan
  the whole listener list.
- Check expiry in the requested port's bucket, and retire the closed connection
  directly on close, because forcing the old sweep before each bind and connect
  would leave those lookups linear in the total connection count.
- Retire only the matching expired tuple on receive because the old once-a-second
  sweep made that packet visit unrelated connections; the timer still reaps globally.
- Read a connected bind owner's reuse and lifetime from its tuple entry because
  socket options and TCP transitions already update that state under the same lock.
- Reuse existing memberships for an eligible same-tuple active open because the
  tuple and owning port retain their keys when the connection is replaced.
- The deterministic receive fixture seeds an exact and a wildcard listener for
  the same port because the public listen path rejects overlapping listeners.
- The bind collision fixture matches nine hash bits because its 96 unrelated
  owners of each kind grow the combined bind index to 512 buckets.
- Run the default QEMU matrix for this A/B pair because DEV-45 and DEV-49
  require at least 31 measured Breenix rows per series.

### PR 4 details (DEV-39(2))

- Use `send_max` as the flight high-water mark and cap a replay there because
  timeout, persist, and PMTU handling can rewind `send_next` into sent data.
- Use the actual segment length after bounding it by the peer window because
  a full MSS in the queue may fit only as a short segment on the wire.
- Bypass Nagle for urgent data and the data ahead of a queued FIN because the
  existing urgent notification and orderly shutdown depend on sending those
  bytes under the ordinary window limits.
- Carry NODELAY in the existing option snapshot at connect, accept, and live
  update because the accepted socket already inherits listener options and
  application writes start after the snapshot.
- A live enable runs output under the TCP table lock and reports the attempt to
  the socket adapter because local packets must be drained after releasing the
  locks, and device refusals use the existing TX retry path.
- Set NODELAY in the daemon's connection child before session construction
  because the accepted fd has passed peer admission there and a setup failure
  can exit the child without affecting the listener.
- Exercise the production socket option dispatch with the scripted TCP peer
  and compile the two SSH setup paths with an ABI recorder because those
  fixtures can withhold ACKs and observe fd and write order deterministically.
- Drain each check's flight at teardown because the timer pass and its
  retransmission counters are shared by the TCP host fixtures.
- Select only `network,tcp-send,tcp-recv` because DEV-74 names the five rows
  emitted by those three cases.

### PR 5 details (DEV-39(2), DEV-76)

- The TCP syscall handoff fills the final frame ranges through the existing
  user-copy primitives. A send checks the connection incarnation again
  after copy-in because another thread can disconnect and reuse the tuple.
- IPv4 and TCP parse borrowed ranges of the received frame because making
  separate owning slices at each layer adds frame reference traffic before
  TCP can retain the payload. Publish the selected ranges directly to the
  stream so a temporary slice does not take a second set of references.
- A TCP read reserves the stream prefix during the socket wait's readiness
  check and copies after the wait ends because the second check runs with
  preemption disabled. A failed copy leaves its fragment and the remaining
  bytes queued. The descriptor's existing stash path still handles urgent
  receives and other stream protocols.
- Use separate boot-time pools for TCP send storage, borrowed-driver receive
  copies, and MMIO receive storage so that receive pressure leaves transmit
  backing available. The initial TCP queue reservations fit the default
  windows with ordinary Ethernet packets. Short or out-of-order traffic may
  grow metadata fallibly within the packet and stream capacity limits.
- Keep a 2 KiB offered buffer in each MMIO receive frame and budget 192 spare
  frames inside the existing 2048-page device budget because a replacement
  must be DMA-addressable and independent of the frame the stack retains.
  A jumbo receive carries the used buffers as fragments until the protocol
  consumes them. A protocol that still requires a contiguous jumbo frame
  coalesces it at that boundary.
- Under refill pressure, use the borrowed-driver copy pool for TCP payload
  because a slow receiver can pin enough MMIO frames to prevent replacement;
  synchronous handling still processes ACKs and releases the driver's originals
  before repost. Count a drop if neither pool can retain the payload.
- The MMIO driver borrows one copy-buffer slot for the writable head and pins
  each payload backing at its descriptor index because that index is already
  retired by the validated used-chain walk. Legacy devices without
  ANY_LAYOUT put the virtio header in its own descriptor. A chain longer
  than the ring is coalesced into existing DMA copy buffers, and a temporarily
  full ring preserves TCP's usual retry behavior. Non-gather devices, local
  delivery and unresolved routes keep the contiguous output interface.
  [Virtio 1.2 §§2.7.13–2.7.14, 5.1.6.6](https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html).
- Fold and byte-swap each checksum chunk that starts at an odd offset because
  an odd fragment boundary does not introduce padding on the wire.
  [RFC 1071 §2](https://www.rfc-editor.org/rfc/rfc1071).
- The host fixture runs the real TCP socket syscalls, TCP sender/receiver and
  MMIO queue code. Its user-access shim counts the copied bytes, the DMA
  descriptor and copy-out addresses check payload backing identity, and its
  scoped allocator counts allocations while the fake device's own capture is
  paused. It uses a 16-entry queue for the exhaustion and coalescing fixture
  because two odd-sized pieces fit individually and eighteen do not.
- Charge fragment entries as well as bytes because a short fragment still
  occupies a backing frame. Cap each receive stream and its gap queue at 96
  entries together, with at most 32 gap entries so filling a hole has room.
  Cap each send stream at 64 entries. For pools provisioned below their target,
  cap a connection's borrowed RX and queued TX at half the available capacity.
  A default 106,496-byte receive window spans 73 segments at a 1,460-byte MSS.
  The 192 MMIO spares cover two such windows and part of a third, with
  overflow competing for the copy pool.
  Bulk copy-in packs a default 64 KiB send window into 16 frames. Short
  writes, DMA pins and in-progress copies also count against backing.
- Hold one send preparation lease per connection because concurrent copy-in
  must count against the same fragment allowance as queued bytes. On shared
  pool pressure, use the existing TCP timer to notify blocked writers once a
  frame is free because the last reference may be retired by a different
  connection's ACK or the device and dropping it cannot acquire the TCP lock.
- Reserve 32 copy RX frames and 64 TX frames from the existing pools for
  connections with empty readable or send queues, with one live progress
  frame per connection, because several connections can exhaust bulk backing
  despite their individual caps. If a pool provisions fewer frames, its
  reserve takes at most half. RX progress frames accept in-order bytes.
  TX progress frames stay charged through the final DMA reference. At full
  provisioning the bulk pools contain 224 copy RX frames and 960 TX frames,
  enough for 60 full send windows when there are no other pins.
- Bound queued out-of-order spans across both RX sources to one quarter of
  the provisioned copy pool (64 at full capacity) because a small gap payload
  can hold a whole frame indefinitely. When that budget fills, decline new
  spans with the current ACK and SACK state intact. Gap recovery and
  connection teardown return the charge.

### PR 5 receive follow-up (DEV-83(2), DEV-39(2))

- Size the RX reserve charge from the locally advertised receive MSS, rounded
  up to whole frames, because the peer's MSS limits our sends and can be
  smaller than the segments we agreed to receive.
- Cap the wire window in bytes of full-sized traffic per remaining slot
  because TCP has no fragment-count field and short segments may consume a
  slot each. Keep the earlier window edge for in-flight segments while
  tracking the last offer for reopening. A peek waiting for more bytes
  returns the queued prefix at either receive limit because it cannot
  consume that prefix to free space. It also returns when the peer has
  reached the advertised right edge and the next window update would still
  offer 0 (receiver SWS avoidance after a short read of a byte-full buffer),
  because no byte can arrive before a consuming read.
- Divide the machine-wide gap budget among the connections holding spans
  and the arriving connection, with a minimum share of one and the
  existing per-connection ceiling. Reclaim only the excess after a
  successful admission because allocation failure must leave the
  previously retained spans intact. Take the farthest spans from the
  largest other holder so the spans nearest its hole can still extend the
  cumulative ACK. [RFC 2018 §8](https://datatracker.ietf.org/doc/html/rfc2018#section-8).
- Count in-order admission by the slots a segment actually adds, because the
  window promises one slot per segment. A queued span taken whole moves its
  own slot to the stream without adding one, a span left partly queued keeps one,
  and each incoming piece costs one. A segment that does not fit is trimmed to
  the prefix that does (RFC 9293 §3.10.7.4 lets a receiver keep the
  acceptable part of a segment), so whenever a slot is free the piece at
  RCV.NXT is accepted and a retransmission that fills a hole is not refused for
  slots while the window is open.
- A queued span that lies inside an in-order segment gives way to the
  incoming copy, because keeping the first copy splits the segment into
  extra stream entries and the slots the window offered cannot hold them. A
  span the segment reaches only in part still keeps the first copy. RFC
  9293 does not choose between overlapping copies; a conforming peer sends
  the same bytes.
- Out-of-order admission leaves one slot free for the segment at RCV.NXT,
  because a later span taking the last slot would block the repair until
  the reader drained the stream. RFC 9293 §3.10.7.4 lets the receiver drop
  the later segment (holding it is a SHOULD), and the peer sends it again.
- Receiver silly-window avoidance ([RFC 1122 §4.2.3.3](https://datatracker.ietf.org/doc/html/rfc1122#section-4.2.3.3))
  applies to a closed window again: it reopens only when the reader has freed
  `min(MSS, rcv_cap / 2)` bytes. The one exemption is a window held closed
  only by the fragment cap, where the free bytes already meet that threshold:
  it reopens by the whole slots free, at least one slot (`min(recv MSS, 4 KiB)`
  bytes). The exemption exists because a loopback slot (4 KiB) is smaller
  than the loopback MSS (16 KiB), so without it a closed loopback window
  would wait for four free slots while the byte limit was already met. It
  cannot invite segments below one slot, and a window the byte limit closed
  keeps the full threshold.
- A segment at RCV.NXT, including a gap repair, is admitted even when no
  slot is free (DEV-84(2)). Whenever the bytes at RCV.NXT do not fit the
  free slots, the highest queued out-of-order span is discarded and the fit
  is tried again, because in-order bytes advance the ACK and let the reader
  drain and spans do neither. The bytes at RCV.NXT are the segment's own, or
  a queued span that starts there; a span whose urgent byte splits it into
  two stream entries makes the farther spans give way, and if it is the
  last span left and cannot be taken, it gives way to the incoming bytes. A
  span inside the segment returns its slot only once the segment is taken
  past it. RFC 2018 §8 lets a receiver discard SACKed data it has not
  acknowledged cumulatively. The SACK option is built from the spans left,
  so later ACKs stop naming the discarded ranges. The discard runs after the
  stream's entries are reserved, so a reservation that fails for memory
  leaves the spans intact.
- Deviation (DEV-39(2), from the review of `ff27038a3`..`178e71b89`): the
  discard moved from one check before admission into the admission loop,
  where each shortfall is found. The check before admission skipped two
  cases: a span inside a repair's second fragment, which the first fragment
  cannot reach, and a span at RCV.NXT that needs two entries.
- The check for that rule (DEV-84(2) asks for the 96 slots held out of
  order past a gap) fills the slots the gap cap leaves with 64 unread
  in-order segments and the hole's first piece, beside 31 spans. Gap
  admission keeps one slot for RCV.NXT, holds at most 32 spans, and shares a
  quarter of the copy pool, so spans alone hold at most 32 of the 96 slots.

Known limits (Minors 3 and 4 of the #3364 Opus review, recorded and not fixed here):

- The copy RX progress reserve is 32 frames, and a loopback connection's
  grant is `16,384 / 4,096 = 4` frames. With the 224 shared frames full, at
  most 8 loopback receivers can each hold one unread reserve segment; a
  ninth gets no reserve frame until one of them reads. Before the per-MSS
  grant the bound was 32 connections. Ethernet paths still grant one frame.
- The window offers each free slot a full segment's worth of bytes
  (`min(recv MSS, 4 KiB)`), while admission counts slots. A sender of short
  segments near the cap is offered more bytes than the slots can hold. Under
  DEV-84(3) this is a known limit: short segments are not packed into
  shared frames, because packing adds a second payload copy against PR 5's
  one copy each way (DEV-82(2)). With the RCV.NXT rule above, the cost is
  drops and retransmissions only: an out-of-order segment past the
  last-but-one slot is dropped, a segment at RCV.NXT discards spans to get
  in, and the excess returns at retransmission pace, with no stall while the
  reader drains. Collapsing short segments under pressure is a later
  box-speed item, to be measured first. When the fragment limit binds, the
  advertised right edge can move left (the window shrinks), which RFC 9293
  §3.8.6 discourages. The byte-limited window moves left only by window-scale
  rounding, less than `2^shift` bytes per window update.


### PR 6 details (DEV-39(2), DEV-83, DEV-85)

- Bind and listener indexes select one of 16 shards by port so both exact
  and wildcard listeners on that port are available under one acquisition.
  Established shards mix the local and remote ports and remote address so
  children of one listener can occupy different shards. The existing
  keyed buckets still compare the complete key.
- Bind entries carry the incarnation reference and read its published reuse
  and expiry values because a bind conflict check cannot acquire protocol
  state from a shard. Unlink compares the pinned incarnation in both indexes.
- A listener reserves both its pending slot and room in the ready queue
  before publishing a child to the established index. Closing detaches both
  queues before taking any child lock. Pooling pending and ready capacity
  preserves the existing backlog limit when applications change it.
- The RX backlog keeps the 32-segment contention limit for segments that do
  not extend the contiguous prefix, because in-order data within the advertised
  window already has packet-pool backing and dropping it at that limit leaves
  a hole. Direct RX retains only the accepted range. A contended arrival
  retains the driver-owned fragments or copies borrowed data into the existing
  pool before its driver buffer expires. After submission the output owner
  drains pending arrivals in 16-segment state passes.
- A receive lease tries the existing bounded drain after releasing its frame
  snapshot lock if arrivals queued while it held the lock, because the
  following user copy can fault before the lease returns to TCP.
- The output owner stamps one packet or offload batch before submitting it.
  An ACK arriving during submission waits on that incarnation's RX backlog
  until the owner commits the flight or records the refusal, so a full ring
  leaves the unsent range out of the flight. Once a submission has claimed
  publication, close keeps the old tuple reserved until that submission
  returns. Prepared work that has yet to claim publication is cancelled by
  close. TCP and DMA continue to retire their references independently.
- Gap charges use the existing atomic global count. A bounded array of
  atomic holder hints carries the incarnation, span count and requested
  target. The holder sheds the highest spans on its own next pass and
  teardown returns any remaining charges. This replaces synchronous peer
  eviction under DEV-85(2). The in-order repair rule from DEV-84 still applies.
- Option snapshots carry their publication order because the fd's option lock
  and TCP state must be acquired separately. The descriptor reserves
  bind, connect, listen and disconnect transitions before releasing its own
  metadata lock for network work. For diagnostics the snapshot adapter pins
  through the index and copies the requested fields under just one state lock.
- PR 6 keeps the timer scan and pins entries before visiting their state.
  The timer wheel and its visit-count check are PR 7.
- The production lock probes verify ordering and interrupt masking in the
  scripted host peers. The rig's `network,tcp-send,tcp-recv` selection also
  measures the bundled SSH round-trip row. Its case list has no concurrent
  flows row.

### PR 6 regression diagnosis (DEV-86)

The first matched pair recorded 146 head RX admission drops and 0 on main.
Three slow TCP RX samples recorded 13 to 14 drops each, while the two faster
samples recorded 0. The diagnostic run predicts that if submission is
blocking receive progress, those drops will appear at the 32-segment backlog
limit while a dispatch is outstanding. If the copied RX path is starved
instead, the frame-pool counter will rise. Since DEV-87 the progress-take
counter counts each claim that is retried after another socket took its
slot. The ACK worker counter counts queued RX handed to the TCP worker by
`drive()` or by a state release. Ordinary delayed ACK deadlines retain their
existing timer.

The ARM64 QEMU diagnostic series at `cd219f4a4` passed quiet admission at
load 2.80. TCP RX recorded 41 dispatch backlog drops and 13 slot drops over
five verified samples. The drops occurred in the three slow samples. The one slow
SCP upload recorded 25 dispatch backlog drops and no other admission loss.
The two rows recorded 2,306 immediate ACK worker deferrals. Progress-take
races, gate overflow outside dispatch, gap-share refusals, frame-pool refusals
and metadata-allocation refusals each recorded 0. The slot counter covers
both the in-order stream and the per-socket out-of-order admission limit.

The fixed-peer check reproduces both counters when losing segment 33 creates
a hole and the next 33 segments hit the gap limit (check-first `c925bf637`).
The backlog now preserves
the contiguous prefix beyond its ordinary cap through the already advertised
right edge. The releasing owner drains it, and the check verifies the full
stream byte for byte. The existing short-segment limit still governs in-flight
data that genuinely exceeds the receive stream's fragment credit.

DEV-39(2) detail from the follow-up review: the existing backlog edge also
covers a larger window from an output that has claimed publication, because
the peer can act on that offer before submission returns and TCP commits
the window.

An immediate ACK follows the state release when another CPU holds state.
The output claim pairs with release and a state recheck, because the state
holder can finish before the old output owner relinquishes the claim. A
device refusal keeps the existing retry behavior. Progress frame claims
publish the owner before exposing the live reference and rescan after a
lost claim, because each socket serializes its own charge while sharing the
reserve with other sockets.

### PR 6 transmit attribution (DEV-87)

The saved head2 TCP TX receipts kept CPU0 busy for the whole sample, as main2
did, with about 5,050 virtio-net interrupts per 32 MB sample against about 520
on main. Main sent the whole window under the table guard, which masks IRQs on
ARM64 and disables bottom halves on x86, so ACKs waited in the RX ring for one
NetRx pass. The head submitted with both enabled. The instrumented series
`e10-6-txdiag-20261129` at `8c3b7ac74` recorded about 22,000 submissions per
sample. About 20,100 output claims were lost in interrupt context, and about
18,000 ACKs were queued behind an outstanding dispatch for a total of 159 ms.
Worker handoffs numbered 0 to 3 per sample and writer space waits 0 to 2.
The added cost was one interrupt and receive per few segments on top of the
owner, not a wait.

- Deviation (DEV-39(2)): output ownership runs with bottom halves disabled from
  before the claim until after the release, and the release runs the softirqs
  raised meanwhile where an interrupt return would. This restores the batching
  that the table guard gave, and the owner cannot be preempted while it holds
  the flag. No lock is added, and the DEV-83(3) order is unchanged.
- The state reads behind the DEV-85(3) snapshot adapter are not read-only: a
  read that observes a pending ACK sends it after unlocking, as DEV-86(2c)
  requires.

### PR 6 first and second matched pairs

The four matched pairs used ARM64 QEMU 11.0.3 with HVF, four vCPUs, 2048 MiB
and legacy VirtIO MMIO v1. Each series used the same Breenix root and workload
binary digests and alternated samples with its own stock Linux 6.8.0-147 guest.
Each pair has 100 verified receipts, five per row and guest in each series.
The tables show medians and min–max ranges. The Linux gap is greater than 1×
when Breenix is slower. DEV-82(2) compares the Breenix results and flags any
worse median with disjoint ranges or a worsening greater than 3%.

**Pair 1.** Main `cb4305f32` ran as `e10-6-main-20261129` at load 7.21.
Head `46d8fb034` ran as `e10-6-head-20261129` at load 5.93.

| Row | Main Breenix [range] | Main Linux [range] | Head Breenix [range] | Head Linux [range] | Breenix change | Gap to Linux, main → head | DEV-82(2) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| TCP TX (MB/s) | 271.88 [254.28–276.68] | 352.06 [320.24–359.15] | 122.78 [122.31–126.13] | 358.90 [326.17–362.57] | -54.84% | 1.295× → 2.923× | Regression |
| TCP RX (MB/s) | 414.54 [410.74–426.44] | 993.65 [851.06–1040.27] | 27.93 [23.16–328.11] | 825.43 [798.55–1013.49] | -93.26% | 2.397× → 29.553× | Regression |
| SCP up (s) | 0.1706 [0.1437–0.1744] | 0.0834 [0.0785–0.0975] | 4.1895 [0.1513–4.4362] | 0.0843 [0.0806–0.0978] | +2355.89% | 2.045× → 49.689× | Regression |
| SCP down (s) | 0.1683 [0.1647–0.1944] | 0.1075 [0.1024–0.1124] | 0.2233 [0.1735–0.2253] | 0.1113 [0.1048–0.1136] | +32.68% | 1.565× → 2.007× | Regression |
| SSH round trip (s) | 0.0197 [0.0184–0.0211] | 0.0625 [0.0594–0.0716] | 0.0203 [0.0184–0.0235] | 0.0618 [0.0575–0.0656] | +3.06% | 0.315× → 0.328× | Regression |

**Pair 2.** Main `cb4305f32` ran as `e10-6-main2-20261129` at load 7.29.
Head `94587ef7d` ran as `e10-6-head2-20261129` at load 5.50. The head
recorded 98 RX admission drops, 91 at dispatch backlog and seven at slot
admission.

| Row | Main Breenix [range] | Main Linux [range] | Head Breenix [range] | Head Linux [range] | Breenix change | Gap to Linux, main → head | DEV-82(2) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| TCP TX (MB/s) | 278.44 [274.89–353.55] | 355.62 [325.85–360.50] | 119.48 [117.94–120.42] | 362.61 [329.07–367.10] | -57.09% | 1.277× → 3.035× | Regression |
| TCP RX (MB/s) | 414.63 [388.76–426.81] | 845.11 [832.18–912.75] | 12.03 [11.22–354.05] | 862.11 [818.09–944.88] | -97.10% | 2.038× → 71.643× | Regression |
| SCP up (s) | 0.1480 [0.1444–0.1745] | 0.0985 [0.0873–0.1432] | 0.1500 [0.1482–0.1558] | 0.0873 [0.0811–0.0924] | +1.38% | 1.502× → 1.719× | Pass |
| SCP down (s) | 0.1991 [0.1646–0.1993] | 0.1055 [0.1025–0.1152] | 0.2224 [0.2192–0.2276] | 0.1037 [0.1024–0.1215] | +11.69% | 1.888× → 2.146× | Regression |
| SSH round trip (s) | 0.0199 [0.0196–0.0213] | 0.0589 [0.0556–0.0643] | 0.0207 [0.0186–0.0222] | 0.0631 [0.0614–0.0716] | +4.02% | 0.338× → 0.329× | Regression |

### PR 6 third matched pair (DEV-87(2d))

Detached main `cb4305f32` ran as `e10-6-main3-20261129`. Head `2fa0494db`
ran as `e10-6-head3-20261129`. The host boot slot recorded loads of 8.74
and 6.78 at acquisition.

| Row | Main Breenix [range] | Main Linux [range] | Head Breenix [range] | Head Linux [range] | Breenix change | Gap to Linux, main → head | DEV-82(2) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| TCP TX (MB/s) | 258.89 [253.11–266.57] | 367.08 [329.47–374.83] | 277.07 [272.04–282.27] | 358.46 [314.95–360.64] | +7.02% | 1.418× → 1.294× | Pass |
| TCP RX (MB/s) | 429.76 [414.09–436.53] | 985.96 [790.90–1043.63] | 302.77 [290.05–312.58] | 842.26 [775.91–1086.44] | -29.55% | 2.294× → 2.782× | Regression |
| SCP up (s) | 0.1578 [0.1458–0.1736] | 0.0858 [0.0810–0.0967] | 0.1799 [0.1705–0.1821] | 0.0901 [0.0820–0.1397] | +13.96% | 1.841× → 1.997× | Regression |
| SCP down (s) | 0.1677 [0.1627–0.1929] | 0.1059 [0.0986–0.1226] | 0.1966 [0.1652–0.2008] | 0.1071 [0.1057–0.1165] | +17.24% | 1.583× → 1.836× | Regression |
| SSH round trip (s) | 0.0184 [0.0178–0.0201] | 0.0638 [0.0557–0.0699] | 0.0181 [0.0179–0.0223] | 0.0625 [0.0601–0.0656] | -1.79% | 0.288× → 0.289× | Pass |

The head recorded 0 admission drops and 0 retransmissions over the series. At
the head, TX samples took 498 to 531 virtio-net interrupts each, against about
5,000 at `8c3b7ac74`. They lost 0 to 23 output claims each, and at most one ACK
per sample waited in the backlog. PR 6 stays draft (DEV-87(3)).

Open RX finding from the saved receipts: head TCP RX samples made 2,785 to
3,928 context switches and 859 to 1,333 reschedule IPIs on CPU1, against 460
to 605 and 269 to 350 on main. Each sample sent 9,447 to 10,024 ACK or
window-update outputs and lost 17,900 to 25,200 output claims, 5,900 to
8,600 of them in interrupt context. Interrupt-context receive accounted for
70 to 81 ms of each 102 to 110 ms sample. The reader and NetRx contend for
output ownership, and the reader is woken several times more often than on
main. The third review examined the receive wake and window-update path.

### PR 6 third review (DEV-87(3), DEV-39(2))

The third matched pair prompted the review's regression Major. The review
closed three code Majors with check-first fixes.

- A refused output's retry request was published after the release. The
  section's end runs a VirtIO completion's softirq, and a completion on another
  CPU can run while the owner holds the claim. Either one could return the room
  and find no request, which left the last drive before a writer slept waiting
  for the retransmission timer. Checks: `7a4cbe491`. Fixes: `748b8e566` and
  `61ef16c1f`.
- An arrival that lost its claim just before release waited on a releasing
  thread that could be preempted before it read the backlog. Check:
  `254575994`. Fix: `748b8e566`.
- A contended borrowed in-order segment was dropped under shared copy-pool
  pressure with its progress frame free. Check: `02f746ecc`. Fix:
  `c2c2dd317`.

Deviations (DEV-39(2)):

- The release decision runs inside the output section. Bottom halves are
  re-enabled only after it has acted, so it cannot be split by preemption. A
  thread makes at most eight output runs in one section, then schedules the
  worker before leaving it. This lets the CPU's deferred interrupts run while
  the worker covers the preemptible stretch. No lock is added, and the
  DEV-83(3) order is unchanged.
- `drain_deferred_tx` counts its passes. A refused owner compares the count it
  read before the refusal with the count after it publishes its request. This
  is the existing request flag with a sequence count beside it, not a new
  interface. A pass counted after the request is published swaps it, and an
  earlier pass makes the owner retry itself.
- The backlog publishes the uncontended path's progress allowance (the reader's
  queue empty, one MSS of frames) beside its edges. The contended path uses
  that allowance only after a frame-pool refusal, and only for a segment that
  extends the queue's in-order prefix inside the offered window. The pool's
  per-connection charge still caps it.

### PR 6 fourth matched pair (DEV-89)

Detached main `cb4305f32` ran first as `e10-6-main4-20261129`, followed in
the same sitting by head `b91fad7f4` as `e10-6-head4-20261129`. Both used
`--cases network,tcp-send,tcp-recv`. The quiet-host gate admitted main at
load 8.38 and the head at 6.38 against a threshold of 9.0.

| Row | Main Breenix [range] | Main Linux [range] | Head Breenix [range] | Head Linux [range] | Breenix change | Gap to Linux, main → head | DEV-82(2) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| TCP TX (MB/s) | 260.64 [251.76–275.50] | 354.34 [305.58–364.71] | 280.42 [272.85–282.57] | 355.30 [322.34–362.74] | +7.59% | 1.359× → 1.267× | Pass |
| TCP RX (MB/s) | 410.91 [397.11–439.73] | 835.24 [807.60–880.75] | 328.44 [323.89–352.03] | 858.69 [809.58–883.70] | -20.07% | 2.033× → 2.614× | Regression |
| SCP up (s) | 0.1604 [0.1457–0.1722] | 0.0862 [0.0788–0.0990] | 0.1668 [0.1561–0.1843] | 0.0870 [0.0856–0.0931] | +4.04% | 1.861× → 1.919× | Regression |
| SCP down (s) | 0.1959 [0.1630–0.2053] | 0.1101 [0.1035–0.1196] | 0.1677 [0.1618–0.1976] | 0.1076 [0.1069–0.1126] | -14.40% | 1.779× → 1.558× | Pass |
| SSH round trip (s) | 0.0182 [0.0181–0.0196] | 0.0655 [0.0614–0.0667] | 0.0185 [0.0174–0.0201] | 0.0648 [0.0603–0.0660] | +1.58% | 0.278× → 0.285× | Pass |

TCP RX throughput fell 20.07% with disjoint ranges. SCP upload took 4.04%
longer with overlapping ranges. TCP TX, SCP download and SSH round trip pass.
Both Breenix runs recorded 0 RX admission drops, 0 retransmission timeouts
and 0 retransmitted segments. Both Linux runs recorded 0 timeouts and
0 retransmitted segments. PR #3365 stays parked as a draft under DEV-89.

Receipts and serial logs are under `~/Library/Caches/breenix-bench/runs/`.
The matching Linux and Breenix series and provenance are under
`~/Library/Caches/breenix-devbox/bench-series/`, using the run IDs above.
