# D10-M bounded BreenFS SPACE settlement

**Decision requested under DEV-240(3).** Give the SPACE tree a reserved
copy-on-write arena. Derive ownership inside that arena from the reachable
SPACE nodes of the last two cuts. Keep FS-node and data ownership in SPACE.
This requires a new **incompat feature and an offline conversion**. The
operator must approve the format, capacity cost and migration before any
implementation starts. The coordinator rules on this design before code.

## Why the v1 publication fails

A snapshot or writable clone adds a ROOT and takes one reference to its
FS tree. Descendants acquire additional references on later FS COW. The
delete path checks that the root is unmounted, holds a selection mark
across publication and queues ROOT deletion and the FS-root reference drop.
The last reference creates a DEAD node. Its edges remain counted until
reaped. The current VFS skips automatic reaping in the deletion generation.

In `txn.rs`, `settle_changes` drains promotion, ROOT changes, delayed REF
heads and staged quarantine runs until closure. `EditStore::prepare_node`
and `alloc` allocate another SPACE node from ordinary FREE, creating a FREE
claim and a new kind-2 REF. Retirement removes a kind-2 REF and stages
PENDING. `space.rs` places those edits in separate key ranges. One of those
keys can sit on an untouched leaf, so the first edit of that leaf adds
another set of allocation and retirement edits. A node is copied at most
once, which gives a finite loop and still allows a chain across the tree.
`btree.rs` can touch a sibling during rebalance. The chain survives with
sibling rebalancing disabled. `recover.rs` selects a checkpoint by the
rings and verified pointers and uses the same allocator and settlement
mechanism for its writes.

[Snapshot and deletion edits](../../kernel/src/fs/breenfs/ops.rs#L1440) ·
[VFS selection and publication](../../kernel/src/fs/breenfs/vfs.rs#L6936) ·
[SPACE closure](../../kernel/src/fs/breenfs/txn.rs#L1521) ·
[SPACE ownership edits](../../kernel/src/fs/breenfs/space.rs) ·
[COW and rebalance](../../kernel/src/fs/breenfs/btree.rs#L1351) ·
[Checkpoint selection and reclaim](../../kernel/src/fs/breenfs/recover.rs)

Line 832 records the following off-box results from checker-valid images.
The count of actions and fetches for the first reap excludes the allocator
census.

| Input | v1 result |
| --- | --- |
| 8 GiB, level 2, 2,100 SPACE leaves, 522,174 starting FREE units | ROOT/REF alone refuses at 336 units. An uncapped trial copies 2,106 units with 129,256 actions and 26,693 fetches, before any DEAD edge is reaped. |
| 64 MiB, same construction, 1,982 starting FREE units | ROOT/REF alone runs out of stock even with a 4,096-unit trial cap. |
| 64 MiB, 446 SPACE nodes, level 2 and a 441-edge DEAD parent after ROOT removal | First reap takes 67,157 actions and 10,559 fetches against budgets of 16,384 and 8,320. |
| 64 MiB, 1,584 SPACE nodes, level 7 and a 441-edge named parent | The maximum v1 levels and fan-out coexist on the scratch geometry. The old constant route price rules out snapshot admission there. |

The trials leave the selected generation intact. Read the saved
`reproduction.log` and checker receipts in
`~/Library/Caches/fastr-rollout/2026-12-03/d10pr3/dev239/`.
[Issue #3530 measurements](https://github.com/ryanbreen/breenix/issues/3530#issuecomment-7400522084)

DEV-236–239 price v1 stock conservatively by maximum geometry, bound
each service step, complete a route at durable removal with the remaining
floor funded, and require the existing 64 MiB snapshot and clone cases
to fit. The approved 8 GiB comparison point is 336 units per step,
10,080 units per named root, 10,416 units with one named root, a cap of
51 named roots (48 on pristine stock before creation cost), and
`f_bavail=1,902,440` blocks in the saved census. Line 832 disproves
both the 336-unit ceiling for the ROOT publication and the scratch
exception for exact pricing on the v1 engine. DEV-240 confines D10-1R
to one ROOT. DEV-241 governs the v1 boundary on removing the last
additional ROOT. Apply the new invariant only to images with the new
incompat feature.
[D10 recovery space contract](breenfs-recovery-space-contract.md) ·
[v1 ownership and durability rules](../fs/breenfs-format.md#3-invariants)

## Arena and admission invariant

Lay out the arena as a checked, four-block-aligned interval from block 20
at mkfs. Reserve its `4A` blocks, including currently reusable slots,
in the block partition. A SPACE node occupies one arena slot, has one
incoming SPACE edge and uses the existing UUID, generation and CRC
rules. There are no kind-2 REFs or arena FREE/PENDING entries. FS-node
and data REFs, general FREE, DEAD and PENDING partition the remainder.
No general allocator, PENDING insertion, scrub repair, or FS child
pointer may address the arena. An arena slot is eligible when neither
protected SPACE graph nor the private candidate owns it.

The SPACE editor uses one path, at most one same-level sibling per
level, and splits upward at most once per level. Pack at least 7,000 of
16,336 usable bytes in each nonroot leaf and at least 220 of 441 entries
in each nonroot internal node. An internal root has at least two
children. Use the same borrowing/merge direction as the editor in
`btree.rs`. When an underfull node and its valid sibling fit together,
the merge has at least the sibling's original occupancy. If they
overflow, a split closest to half has at least
`floor(16336/2)-1061=7107` bytes on either side. A single SPACE entry
costs at most 1,061 bytes including its slot. Internal splits use entry
counts. Repair a parent underflow on ascent and collapse a unary root.
The v1 quarter-full warning and shrinking FS editor remain separate
from this required SPACE occupancy.

The datum for the size bound is bytes of logical records. Charge at
most 41 bytes per general block for its ownership record, and 357 per
ROOT for its key, maximum name and two 64-bit marker counts. For
example a data REF for `n` blocks costs `37+4n <= 41n`. A DEAD
cursor fits in its four-block node's charge. An FS REF with an 8-byte
extent aggregate costs 45 bytes over four blocks. Route state fits in
the superblock. Allow at most 52 ROOTs, including the default ROOT, on
these formats. The bound deliberately counts the arena blocks as
general blocks to make layout calculation independent of its own size.

```text
h    = greatest path length allowed by V and occupancy (at most 8)
       for h >= 2, a tree of height h needs at least 2 * 220^(h-2) leaves
l    = max(1, floor((41 * (V - 24) + 357 * 52) / 7000))
L    = l + sum(floor(l / 220^i), i >= 1 with nonzero term) + [l > 1]
P(h) = 3h + 1                 # COW path + sibling + split, plus new root
A    = 3L + 25                # slots in the arena, 25 = P(8)
```

The internal count rounds up by allowing a root in addition to the
nonroot bounds. During editing, replace ownership in remove-before-add
order. For example, remove the containing FREE record before inserting
the remaining runs and the new REF, and remove a PENDING record and
adjacent FREE records before inserting the merged FREE run. Point
replacement of a REF preserves its physical extent. Thus the same byte
bound applies between edits even when some ownership records are
temporarily absent. A private tree returning from a single edit is
dense and at most `L` nodes.

Two independently bounded durable graphs occupy at most `2L` slots.
A single private graph uses at most `L` additional slots. One
point edit has up to `P(h)` temporary allocations while replacing
private nodes. Return unreachable private allocations after each point
edit once dependent buffers and I/O are retired. A slot from a durable
cut stays excluded until no protected graph reaches it. Therefore
`A` funds the next edit even when both cuts and the candidate have
disjoint occupancy at their maxima. No credit from a general release
or from an unpublished cut is needed. A split induced by an ordinary
write changes the graph within the same bound. No root-list or tree
walk enters the write's route pricing.

Keep the selected/previous union and candidate deltas in a fallible
ordered free-slot and membership index. Update it by changed parents
and retired addresses. Track one additional retire cohort for pins
that become older when the new cut installs. Before opening a new
arena owner, wait for such pins to drain outside mount exclusion, and
close the stale-generation pin race under the existing device selection
and publication ordering. If a pin survives more than two cuts, the
next preparation parks before it spends an arena slot. It must hold
neither a mount mutex nor a resource that the pin holder needs. Share
the custody index across mounts of a device. The N+1 front end can
retain logical mutations and dirty data while N owns arena addresses.
It assigns physical SPACE addresses after N installs. Aborting N
discards its arena delta. Index lookups and updates have
`O(log A)` comparisons each, independently of key placement.

| Geometry | Max SPACE height / nodes | Arena slots / 4 KiB blocks | Arena share | Pristine `f_bavail` |
| --- | ---: | ---: | ---: | ---: |
| 64 MiB | 2 / 99 | 322 / 1,288 | 7.86% | 10,972 blocks |
| 8 GiB | 3 / 12,341 | 37,048 / 148,192 | 7.07% | 1,938,447 blocks |

Pristine means just the default FS root on one general FREE run.
The forecast is `V-24-4A-4-G`, with v1's nominal `G` (4,096 and
10,485 blocks), using the D10-1R block/unit test. The v1 census above
has a different file and allocator history. Report same-image
`f_bavail` after conversion and distinguish live arena nodes from the
reserved empty slots. The arena is roughly 579 MiB on the rig. This
is a larger dedicated commitment than DEV-237's approved 1.99% base
hold and needs its own ruling. We keep the rig's named-root cap of 51
as a catalogue limit. Both capacities can fund the small existing
scratch snapshot and clone workload by the same rule. Snapshot
creation takes no general block for a shared root with no inherited
cleanup liabilities. Empty-root creation still needs its FS page.

## Settlement and work budgets

A publisher seals an ordered stream of external ownership edits and
ROOT updates. Delayed REF additions and releases still fold by
physical extent. Apply general allocation claims, REF changes, ROOT
changes, PENDING insertions and selected promotions to the private
SPACE graph. Coalesce general FREE as in v1 and let PENDING record
one disjoint release per extent in that generation. The adjacent
PENDING records can promote in separate batches. Each SPACE edit
returns a new pointer and arena address delta. SPACE COW cannot
insert a new logical edit into that stream. A settlement receipt
includes the base and resulting pointers, generation, action and
fetch counts, arena allocations/retirements and general block/unit
debit; retain it until the slot install. Fold or retire private nodes
before retaining output.

Price the dense SPACE editor conservatively per point primitive.
Give it one exact or adjacent-key lookup of height at most `h`,
one point edit with a held ancestor stack, and budget
`a(h) = 48h+32` logical actions and `f(h) = 4h+4` logical
node fetches, including hits and private fetches. A second lookup is
another primitive. One path descent and lookup use at most ten key
comparisons per level each (at most 777 slots per leaf). Use parent
fences for sibling selection, hold the affected nodes until ascent,
and search a leaf split by cumulative encoded bytes in at most 11
probes using prefix weights. Determine prefix weights from packed
offsets and the point edit or adjacent-node concatenation. Internal
splits use the median entry. Charge boundary probes and repeated
comparisons in the remaining action allowance. Buffer moves,
decode/encode/CRC and index operations have a separate bound in bytes
or comparisons per fetched, allocated or updated node. Reuse the
SPACE codec and test its accounting at each call site. This budget
depends on the specified editor, including its split policy.
Main's linear split and allocation feedback cannot use it.

The numbers below use `e` primitive allowances, including explicit
lookups. The bound is `e*a(h)+256` actions (use 1,024 in place of 256 for a reap),
`e*f(h)+4` fetches and `w*P(h)` arena allocation events for `w`
edits. The additive allowances cover the ROOT catalogue lookup (up to
52 entries), service cursor and DEAD-edge selection (up to 777 slots
in a leaf), and opening the DEAD parent. An arena slot is 16 KiB. These caps do not include the
cold mount census. Assert the shape bound before writing and receipt
the actual counts. Meter a refused attempt before discarding it.

| Publication | Primitive allowances | Arena allocations at 64 MiB / 8 GiB | Actions / fetches at height 8 |
| --- | --- | ---: | ---: |
| ROOT removal, including replacement or removal of the FS REF and optional DEAD insertion | `e=4, w=3` | 21 / 30 | 1,920 / 148 |
| Reap up to 16 edges of one DEAD parent, including cursor update or DEAD removal and parent PENDING insertion | `e=35, w=34` | 238 / 340 | 15,584 / 1,264 |
| Promote up to four selected general PENDING runs | `e=28, w=16` | 112 / 160 | 11,904 / 1,012 |
| Age advance with the same SPACE graph | `e=0, w=0` | 0 / 0 | slot-only |

A DEAD edge takes at most a REF update or a REF removal followed by
DEAD or PENDING insertion. Encode the next edge index in the DEAD
record; use one pointer check and one cursor lookup. The cursor and its
REF decrements land in the same cut. Checker and scrub treat the
unprocessed suffix as the only outgoing ownership of a DEAD node. A promotion uses at most three
lookups and four edits per run, including both FREE neighbours. The
smaller promotion batch provides headroom in the scratch meter.
DEV-39(2) design detail. The old indexed quarantine convention coalesces
new releases during settlement. The arena design inserts PENDING
without that extra search so a DEAD edge has a two-edit bound. General
FREE remains coalesced. DEV-237's 336 is the old combined general
stock price. The 340-event rig reap bound above is an arena reuse
budget over time, with no general allocation and at most the stated
action/fetch bound. It does not encumber the next route.

Ordinary batches use the same point bound with a separate credit for
inputs. Before visibility, each operation charges its contribution
to the open batch. Budget up to `2^21` primitive allowances per
ordinary publication, or a lower working limit for the common case.
Include each claim and delayed FS allocation or release plus the
ROOT updates, retry attempts and associated searches. Admission
uses the planned path, split, dirty-page and edge counts already
needed to reserve an operation, with arithmetic debits against one
batch counter. A namespace edit stays indivisible. Close a full
batch ahead of it, or shorten a write at the existing write-part
boundary before touching pages. A fresh batch must fit a single
legal atom, including a one-page write at any offset and an atomic
rename with a replacement.

The atom budget uses at most 32 FS point/range boundary packets for
one namespace operation, singleton data write or cleanup. The
existing FS range cut visits at most two boundaries per level and
may collapse a chain of at most `h_fs` nodes. Allow
`32*(3*8+1)=800` FS nodes over the atom. Per affected node allow
own allocation/release, at most 441 inherited edges and at most
441 further detach/drop events. Charge the inherited and dropped
edges at up to two primitives each and charge eight more primitives
for the node's own claims, lookup, REF, aggregate and release
records. Allow up to 441 more lookups per node when recomputing an
internal aggregate after structural edits. This counts 1,770,400 primitives; the remainder covers
the kept ends of a cut extent, a singleton allocation, touched ROOT records and
service markers. Operations that remove arbitrary ranges use
subtree detach or the bounded TRIM endpoint packet below.
Directory ancestry reads during rename have their own foreground
cost and produce no SPACE primitives. This upper bound is a
safety backstop for an unusually shared operation. It permits up
to 872,415,488 logical actions and 75,497,476 fetches at height
eight if a generation uses the entire allowance. It is a finite
bound with a potentially costly pathological case. Ordinary
admission uses the actual planned upper counts and preserves the
normal batch size where those counts fit. Charge accepted edits before visibility and verify the sealed budget at freeze. Validate the atom inventory and measure shared-case cost
before enabling the writer.

Arena allocations per ordinary publication are bounded by
`E*P(h)`, where `E` is the charged primitive count, and peak
physical occupancy by `A`. Retain a bounded cache of private
editor buffers, plus the admitted FS edits/heads. If the new
SPACE graph cannot stay in memory, encode private nodes into
unreachable arena slots through the one publication owner, with
fixed-size I/O buffers. A physical spill or reread is charged to
the publication before issue. Allow at most one write for each
dirty node saved by a point edit (at most `3h+2` per primitive)
and at most one final write per remaining dirty page. Keep the
private cache keyed to edit identity so that reusing an unreachable
private address cannot read a superseded buffer of the same
generation. The durable slot still follows completion of the
reachable writes and the first FLUSH. A poisoned attempt writes no
slot. This is a slow path, and it needs independent attribution
from the normal in-memory batched path. No filesystem log replay
and no extra durable checkpoint fund this work.

## Deletion, general cleanup and restart

Drain earlier accepted mutations before ROOT removal. With the
device publication token, perform ROOT deletion and FS REF drop
in one cut. The protected route allocates only in the arena.
When the pointer goes DEAD, install one in-flight-delete record
`(root id, DEAD address)` in the same superblock. Carry the
selection mark until the route completes. Run at most one such
route per device, giving it priority over the next protected
deletion. The dropped parent has at most 441 edges and reaches
completion in at most 28 reap publications. Each advances the
cursor or removes the parent, with the final reap clearing the
in-flight record. An empty parent also takes one reap. A
still-shared root leaves no route record and completes at ROOT/REF
install. Descendant DEADs are background work with the same edge
bound. Their height descends along FS edges and each successful
step removes a parent or advances its cursor. PENDING promotion
requires the existing T−2 and reader eligibility. A slot-only
advance when needed uses no general or arena node. General
free-space credit follows an installed promotion.

DEV-238's terminal floor is preserved without requiring a net
FREE gain. ROOT/REF, a DEAD step and promotion allocate only in
the arena, independent of general fragmentation. The remaining
roots can use the same arena on their turn. There is one arena floor per device. Route prices contribute a general
debit of `(0,0)` to the recursive sum. The protected root change holds its
device turn through the terminal cut. Busy roots are still EBUSY.
After the last additional ROOT, an arena-format volume continues
to use the same invariant and recovery. DEV-241 continues to
govern v1 cuts.

The separate general-floor cost is FS COW for mandatory ORPHAN
and TRIM work. Charge 64 end-carved units (256 blocks) per marker
under a writable durable ROOT. Store ORPHAN/TRIM marker counts with
each ROOT, updated atomically. A writable clone inherits and
funds the source counts before its ROOT appears. A read-only root
has no cleanup liability. Open orphan and mapping pins postpone
work and retain its stock. A dropped writable root's marker
liability ends when its protected route completes. A pending
route persists that hold in the superblock, even though its
catalogue item has been removed. The provider of the general
floor is the installed FREE index, with credit posted after
promotion installs.
Ordinary admission preserves `B >= 256M` and `U >= 64M` for
`M` outstanding marker liabilities in the candidate, in addition
to the ordinary policy hold
`(max(G,256M), max(floor(G/4),64M))`. Keep grants in custody until
install. For an operation that
creates a marker, check both the operation's peak and the new
hold before exposing it. A releasing operation may use general
stock above the marker liability when ordinary headroom is `(0,0)`.
A clone can retain the old FS nodes, so the price charges
replacement paths at their gross allocation. These are the
same two stock dimensions as D10. Snapshot and write admission
adjusts counts and balances; it does not reprice a different
root's route. Plain ENOSPC is possible for ordinary mutation
when its peak or its new marker does not fit.

Pay each marker in one bounded FS packet. Existing
`btree::cut_range` detaches interior subtrees without following
their edges, with shrinking edits at the two boundaries. ORPHAN
cuts the inode's whole key interval and removes ORPHAN and any
TRIM marker together. TRIM cuts the suffix beyond rounded EOF,
handles the one crossing extent in place, adjusts `nblocks` and
removes the marker. To obtain the exact logical block total
without traversing detached subtrees, store each FS node's
subtree extent-block sum in its FS REF. Compute it from retained
leaf items or the direct children's authenticated aggregates. On the
common update that preserves child membership, add the changed child's
delta to the parent's previous aggregate, using the same FS REF read
as COW. A split, merge or range detach can read a sibling or child
aggregate and charges that lookup to the packet.
Check that total in the full checker. This adds no child
pointers and preserves the 441-edge FS-node geometry. Add
aggregate lookups and REF updates on edited paths to the ordinary
packet budget. At most 24 FS COW addresses cover the range
boundaries and root collapse, and another 32 cover at most four
shrinking point edits. No data blocks are allocated during cleanup.
The packet can therefore spend 56 units from a marker's 64 and
remove the liability at install; the successor preserves both
bounds including the case where a snapshot retains the old addresses.
A shrink that initially clears a partial block's tail pays that
data allocation before it publishes the TRIM marker. Release
the FS range to DEAD/PENDING with the existing edge semantics.
The proposed range packet replaces D10's repeated 16-item
ORPHAN/TRIM slices on this format. It retains the bounded reboot
cleanup and its order ahead of writable handoff.

Before repair or service, recover the highest pointer-valid
checkpoint by ring/CRC rules. The new superblock includes the
previous SPACE pointer (null only at the explicitly marked genesis)
under the same CRC. Validate both graphs for arena range, topology, pointer
identity and occupancy, rebuilding the union and ordered FREE
and work cursors with streaming, fallible state. At most `2L`
arena nodes need to be walked and at most 52 ROOTs enumerated.
Compute `B,U` from the selected general FREE runs; its ROOT
marker counts plus any active route hold reconstruct `M`.
Verify the counter census against the selected FS marker ranges.
This adds a bounded cursor walk per root, independent of any
subtree reclamation. Charge lookup and buffer work to mount
startup. Live secondary mounts use the shared index and still
honour device pins. A cold restart has no pre-crash pins.

When the installed invariant validates, repair/fence slots
using the existing ring order, complete any in-flight route
and finish mandatory cleanup before writable handoff. No write
is needed to construct the funded state. Each successful marker
publication strictly reduces `M`; each route publication
advances the durable edge cursor. Finish general PENDING/DEAD
work by bounded service with funded starting stock. A volume
with a valid selected root and an unprovable predecessor or
hold stays readable on explicit read-only mount, and writable
recovery returns recovery-space EIO before writes. This is a
change from the v1 speculative suffix evaluator. The D10
32 MiB bound still applies to temporary certification state,
over baseline indices. The v1 exploratory replay limit is not
a forecast for v2: startup marks two graphs and synchronous
cleanup takes at most one funded publication per actual marker,
plus the route's remaining steps. `floor(U/64)` limits the
marker count (at most 58 scratch or 7,613 rig before existing
usage). The product of that count and the ordinary packet
bound is a conservative restart work bound. Report actual mount
time and cost under shared cleanup before activation; selecting
a lower limit requires a writer-side liability cap so restart
cannot discover a new refusal on a cut the writer admitted.

| Crash cut | Selected state and restart |
| --- | --- |
| Private edit, spill, or node/data write before first FLUSH | Last durable cut remains reachable. The arena allocation excludes the predecessor and the pinned graphs. Unreachable private arena bytes carry no ownership. |
| First FLUSH done, neither new slot durable | Same selected cut. A retry may reuse the abandoned arena addresses. |
| Only ring A or B has a valid higher slot, or final FLUSH was interrupted | Select one complete cut by pointers and CRC. If the higher slot wins, its predecessor pointer protects the old graph; repair the companion before reusing anything. Invalidate higher abandoned slots before the next publication. |
| ROOT/REF cut durable, DEAD parent partly reaped | The name is absent, processed edges no longer count, and the cursor, route priority and general hold come from that cut. Resume the remaining suffix exactly once. |
| Terminal route or cleanup durable, before a waiter or worker observes it | The relevant marker is gone and the reduced hold is reconstructed from disk. A retry starts from the stored cursor or the next marker. |
| Age advance or promotion | A fence moves the eligible generation under the reuse rule. The promotion's FREE credit exists only in the selected promotion cut. That step spends from the installed pre-image. |

FS and data keep the G+2 rule. The arena enforces the equivalent
last-two-cuts protection by graph membership. A published pointer
carries the same address, generation and CRC checks as v1. The existing
two FLUSH barriers still govern fsync acknowledgement and ring
recovery. Namespace packets remain atomic and ordinary writes keep
the existing partial-prefix error semantics.

## Cost forecasts and decision points

These forecast the change in work, using the [D7 reference and
D10 cost model](breenfs-recovery-space-contract.md#create-write-and-unlink-forecasts).
They are planning values. Compare at the same dirty batching, general
stock shape and snapshot state. Capture arena occupancy, node I/O,
logical edits/fetches, spills, work-limit closes, marker admission,
reaps and pin waits. The debt-free comparison assumes no batch close
or pin wait, and the 12 ns proxy applies only to a combined counter
guard. For elapsed forecasts use the D10 planning prices of 0.25 µs
per action and 0.50 µs per warm fetch (100 µs for a cold fetch).

| Operation | Debt-free forecast | Pressure and shared-path forecast |
| --- | --- | --- |
| Create and close | Three counter guards across create, write and close give +36 ns for the 25.688 µs small-file sequence, before settlement savings. Same namespace and data edits. No new foreground reads or barriers. | The same FS sharing costs apply. A batch that hits the input credit closes before the next atom. Price it as a full existing publication plus any pin wait. |
| Write | One 12 ns batch guard and one 12 ns placement guard for the 0.9791 µs reference admission give about 1.0031 µs. One extra counter check at close is included in the small-file figure. SPACE COW removes its own FREE, REF and PENDING actions. | One-page fallback preserves progress if an otherwise funded write part would exhaust the current batch. Charge actual runs, extra batch closes, cold read fan-out and pin delay. Large writes can use the existing dirty-data batching where primitive credit fits. |
| Closed last unlink | Budget +24 ns for the admission/funding guards, or 16.774 µs at the 16.750 µs reference. Fold the cleanup packet into the namespace cut when it fits; otherwise persist the funded marker. The old 6.421x vs 6.412x forecast is the comparison to check under DEV-82(2). | A pinned orphan retains 256 blocks and 64 units until its packet or ROOT removal. A large orphan costs one funded range packet plus detached-tree service, which can outlive the unlink. In the cold case, the time spent looking up aggregates and reaping needs attribution. |
| fsync | Existing generation and two barriers. At the measured D7 reference of 1,753.232 µs, the proposed arena adds no mandatory barrier, eliminates recursive SPACE edits and pays bounded arena bookkeeping. As an illustrative sensitivity, suppressing 16 actions and four warm fetches saves 6 µs of preparation before arena bookkeeping. | One extra publication per 100 files adds about 17.53 µs/file at D7's reference; one forced predecessor adds about 1.75 ms to that fsync before pin wait or I/O spill. Report the unconditional cut count and the cost per affected wait. Root deletion itself can require 29 publications with a 441-edge parent, roughly 51 ms of publication time at the same reference before CPU or waits. |

The final cost gates are the create/unlink allowance from DEV-236
and DEV-82(2), the 64 MiB gates in DEV-239, and a separately
reported fsync and sequential-write pair. The operator should
decide whether the up-front capacity reservation and worst-case
ordinary packet envelope are acceptable. The proofs price a
protected service step considerably below the line-832 action
and fetch ceilings. They place no elapsed ceiling on I/O, a
device pin, or a caller waiting for a previous fsync.

## Format and delivery

The incompat bit covers arena ownership, the predecessor pointer,
route record, mandatory SPACE density, extended FS REF and ROOT
records, and the DEAD cursor. Update mkfs, checker, extractor and
scrub together. Older readers must refuse the feature, including
read-only, since they would misclassify arena blocks. On-disk
FS trees, IDs, names, file contents and directory semantics retain
their current representation. Keep the v1 admission and format
paths during rollout. DEV-29's E11 decision aims at a single
migration after E5. Ask the operator whether to carry D10-M in
that revision.

A v1 compactor could try to move REF keys into a working set before
deletion. Its first useful publication would still need v1 SPACE COW
stock and a bounded closure, the two quantities the scratch feedback
cut denies. Capping reap edges or biasing addresses only changes the
inputs to that closure. The arena gives ROOT/REF a bound independent
of that placement and a restart state determined by authenticated
pointers.

Convert from an offline, read-only v1 source to a separate image.
Verify the selected cut, copy general live and retained
allocations with a physical-address map, preserve sharing and
ROOT IDs and reconstruct FS aggregates and the ordinary
quarantine under the new image's history. Treat pending releases
as released at the new genesis, so reuse still pays the age gate.
Emit a compact, dense SPACE tree in the new arena and initialize a
genesis slot pair at or above the source generation, with headroom
for subsequent commits and an explicit no-predecessor marker.
Validate ownership, file CRCs, marker funding and capacity before
switching to the destination. Preserve the source if the
destination cannot fit its live data plus the arena and
liabilities. There is no in-place v1 bootstrap, including on
a cut with `U=0`. A legacy writable refusal remains
a refusal and the source remains available read-only. The line
832 scratch cuts contain enough recyclable old SPACE space for
a same-size repack; verify that by the converter oracle. Relocate
payloads that overlapped the new arena. The suite's image size
stays 64 MiB.

After the ruling, use these PR boundaries. Put each check in its
own commit first and establish red before implementing the fix.

1. **Format, host allocator and converter.** Feed the exact line
   832 feedback images at both sizes to the v1 production
   transaction adapter, including the original cap and the
   expanded trial. The assertion requires a durable ROOT/REF
   cut within 21/30 arena allocations, 768/960 actions and
   52/68 logical node fetches at the scratch/rig geometries.
   The general block/unit debit must be zero, including at
   isolated general stock. Main is red from the logged
   refusal/overrun, with its ROOT still selected. The post-fix
   arm converts the identical semantic inputs, uses the
   production allocator, validates the selected images and
   checks all ROOTs and REF owners. Exercise dense leaf merge,
   split and root collapse using those cuts and deterministic
   keys. Verify the image and capacity after an interrupted
   conversion, with the source intact.
2. **Protected deletion, reaping and recoverable cleanup.** Use
   the 446-node scratch cut and the 1,584-node, level-7,
   441-edge cut. Count 441 outgoing changes, at most 16
   per publication, and drive failure before the first FLUSH,
   after it, and between ring slots for ROOT removal and a
   nonterminal edge batch. Restart from the device, with empty
   scratch memory and a fixed delayed pin case. Check exact
   cumulative REF counts, no double decrement, retained
   remaining-root floors, a general debit of `(0,0)` for the protected
   route and eventual general promotion. Main's whole-parent
   reap goes over the scratch work meters and cannot present a
   durable 16-edge cursor. Include the shared-root case that
   frees no payload and the existing 1,028-block deletion
   return against 1,024 required. For the general floor, use a
   1,800-extent orphan and a shared trim with a crossing
   extent, then recover at exact marker funding with old paths
   retained. Assert the new FREE/hold and exact `nblocks`.
3. **Writer admission, VFS and activation.** Land the following
   two 64 MiB host checks before enabling the new paths.

   - **Write and split.** Start the v1 check with a generation-2
     cut, an empty regular file `fill` (inode 18), and ROOTs 1–52
     sharing the level-0 FS node at block 20. Put the two node REFs,
     52 ROOT records and FREE starting at block 28 in the SPACE
     leaf at block 24, with 16,328 bytes occupied. Use `root` for
     ROOT 1 and `snap-NN-` padded with `x` to 231 bytes for IDs
     2–20 and 230 bytes for IDs 21–52. Write one 4 KiB page of `0x5a`
     at offset 0 to ROOT 1's file and publish. Require 0 gross
     general blocks allocated for SPACE, including private
     allocations retired in the same attempt. Keep FS-node and
     data allocations separate. On main,
     [`Transaction::settled_space_blocks`](../../kernel/src/fs/breenfs/txn.rs#L1002)
     measures 12 general blocks. The publication advances to
     generation 3 and raises SPACE from level 0 to level 1.
     Reopening selects the written page, and 51 of 51 snapshots
     still contain an empty file.

     On the arena format drive the same write through VFS at the
     root cap. Pack its data REF destination leaf so the new REF
     overflows it after the FREE claim, and assert an actual split.
     Require a SPACE debit of 0 general blocks and the same live
     and snapshot bytes on reopen. Exercise the ordinary batch
     boundary by setting the remaining credit one primitive below the next
     fixed write's charge. Check that the first batch closes
     before that write becomes visible and that the write fits
     a fresh batch without a route scan.

   - **Delete through VFS.** Use the line-832 scratch feedback
     image with ROOT 2 (`dense`) and installed stock
     `(B,U)=(7928,1982)` for the v1 control. Queue the same ROOT
     removal as VFS and prepare without automatic reaping. Main
     returns `ENOSPC` in
     [`Files::prepare_commit_trimming`](../../kernel/src/fs/breenfs/ops.rs#L3057).
     Reopening still selects generation 2 and ROOT 2. After
     conversion, remove that root through the mounted VFS and
     require a durable cut in which ROOT 2 is absent, ROOT 1
     remains readable, and the protected removal and any reap
     spend `(0,0)` from general stock. Check the gross debit before
     any promotion credit.

   DEV-39(2) test-shape deviation. The write check uses the
   measured SPACE debit because exact v1 admission can fund a
   split without route pricing, and the deletion baseline uses
   installed FREE because v1 has no persistent marker liabilities.
   Keep the split and batch checks on the production writer, and
   the durable deletion check on the mounted VFS. Compare create,
   write, unlink and fsync on matched ARM64 before/after inputs
   when the coordinator authorizes the pair. Run the targeted
   deterministic checks once at final code heads under DEV-30.
   Hardware and release work follow their own authorization.

The evidence for this design is the saved host work in ledger line
832, the named BreenFS paths, and the two PR 3 host controls on
`54b3595b8`. The forecasts await the matched ARM64 measurements.
