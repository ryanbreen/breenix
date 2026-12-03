# D10 · BreenFS recovery space contract

Proposed under DEV-223(2). The coordinator rules on the admission and
compatibility changes before implementation. This design uses the BreenFS
v1 layout, keys and reference counts. DEV-220 introduced one recovery
service, DEV-221 preserved exact admission and legacy mount outcomes, and
DEV-222 gave recovery precedence where those promises collide. DEV-223
withdrew D8 PR 4a and moved the recovery gate to D10. D8's deferred namespace
activation is a separate decision. [D8 plan](phase3-d8-deferred-edits.md#v1-durability-and-recovery-cuts)

**Answers to ledger line 764**

1. **Bound both kinds of cleanup and publish progress.** Use one service for
   writable ORPHAN and TRIM records. Each maintenance transaction edits at
   most 16 extent or xattr items from one inode, or finalizes one record.
   Certify SPACE settlement and the successor before writing. The live
   worker may combine certified work with a user checkpoint.
2. **Price retained copies and reprice on sharing.** The post-image must fund
   cleanup from its real FREE runs, including copies that a read-only
   snapshot, writable clone or DEAD node keeps live. A new ROOT can change
   the price without adding an ORPHAN. A writable clone can copy the debt as
   well. Fund both effects before exposing the new root.
3. **Allow a releasing checkpoint below the full hold.** Require a certified
   path from that checkpoint to completed cleanup and an allocatable node
   unit. Ordinary allocators still leave the full hold. A separate
   space-reclamation condition for low checkpoints is open after review.
   Both decisions affect the full-at-install reading of DEV-222(2).

Reject the exhausted line-762 post-unlink image and the fragmented #3511
image in the writable-space check. Keep explicit read-only access. The
operator needs to approve the tighter writable-v1 contract and the changed
error at its boundary. The proposal needs no format change. If older writers
must be prevented from reopening these volumes writable, or either zero-unit
image must be made writable in place, that is a separate operator decision.
See [Legacy images](#legacy-images).

## What main does and what the probes established

- `recover_detailed` repairs the selected superblock's companion before writing.
  It visits each writable ROOT, including detached writable roots, and calls
  `fsync_reclaiming` once for each that contains an ORPHAN. `Files::reclaim_orphans`
  walks the unpinned orphans and `delete_inode` walks the inode's entire key range
  before SPACE settlement. Recovery leaves TRIM to the mounted writer.
  `reclaim_orphans` also runs in ordinary publication. A grant for one unlink
  or one TRIM says little about the accumulated work in that transaction.
  [Recovery](../../kernel/src/fs/breenfs/recover.rs)
  [Files](../../kernel/src/fs/breenfs/ops.rs)
- A 16 KiB COW node takes four **contiguous** 4 KiB blocks. `reserve_extent`
  first tries FREE and can promote PENDING. SPACE work then applies promotion,
  ROOT updates, delayed REF heads and PENDING, including the work caused by
  writing SPACE itself. `PROMOTE_BATCH = 64` limits a scan buffer, while
  `Promotion::apply` can drain the eligible runs without a per-transaction cap. The
  live reaper can process 16 DEAD nodes per commit. A service step needs its
  own limits on both. [Allocation and settlement](../../kernel/src/fs/breenfs/txn.rs)
  [FREE and quarantine](../../kernel/src/fs/breenfs/space.rs)
- `snapshot_edits` increases the incoming refcount of the shared root.
  Descendant ownership changes lazily when `Transaction::prepare` copies a
  shared node and increments outgoing references. The child path may become
  shared during that same descent. A child's initial refcount of one alone
  cannot make its old address a future FREE credit.
  [Snapshot creation](../../kernel/src/fs/breenfs/ops.rs)
  [COW](../../kernel/src/fs/breenfs/txn.rs)

The Nov 27 audit identifies unbounded quarantine and cleanup work in its
BreenFS findings and groups its memory and synchronous I/O costs under
T3 and T5. D10 addresses recovery funding in that part of the audit.

The probes used main `57faeef55`. The design analysis also covers
`080f49e2d`, whose intervening changes leave the BreenFS paths above intact.
The artifacts are historical host evidence in
`~/Library/Caches/fastr-rollout/2026-12-03/d8pr4a/` and `../d8pr4/`.

| Cut | Existing evidence |
| --- | --- |
| Line 760 and #3511 | 4,096 FREE blocks in runs of length at most three, `U=0`, one ORPHAN, no PENDING or DEAD funding. Full checker exit 0. First cleanup COW returns ENOSPC and writable recovery maps it to EIO. See `fragmented-reserve-{check,recovery}.log`. |
| Line 762 | With both inodes pinned, exact unlink gets a 348-block estimate and spends seven units (28 blocks). FREE moves from (4,096 blocks, 7 units) to (4,068, 0). Both cuts pass the full checker. Writable recovery succeeds from the preimage and fails EIO from the post-image. At 128 initial units it leaves 121 and the following two-orphan preparation spends seven. See `exact-reserve-main.log`, `exact-reserve-positive.log` and `exact-reserve-prepare-cost.log`. |
| Large orphan, line 764 | One inode with 1,800 one-block extents and no PENDING or DEAD. The 1,024-unit image has 17 SPACE nodes at level 1. The checker reports only occupancy warnings. Main exhausts 1,024 units. With 2,304 units it uses 1,826 units or 7,304 blocks **before the first publication**. See `large-orphan-proof.log` and `large-orphan-check-*.log`. |
| Shared orphan, line 764 | A read-only snapshot keeps the original paths of an empty pinned orphan. Recovery changes live FS REF units from five to eight, with 12,204 data blocks in both images. Both full checks exit 0. The three extra live units (48 KiB) cannot return via PENDING while so referenced. See the reproduced before/after counts in `shared-orphan-proof.log`. |
| D8, line 765 and #3512 | Shared funding protects a charged grant against competing allocation. V1 records carry no grant identity. D8's singleton namespace certificate cannot fund a victim's recovery, and final-close wake is only a trigger. The activation dependency needs a separate cleanup grant and hold. |

## Cleanup transactions

Index work by durable ROOT ID and local inode number. Use the ORPHAN and TRIM
key ranges in each writable ROOT, including default, active, staged and
detached roots. Read-only roots contribute references and feature bits without producing
service work.
An ORPHAN takes precedence over a TRIM of the same inode. VFS pins suppress
live orphan cleanup until the last descriptor and mapping pin is gone.
Size/extent work on a linked inode stays serialized with write, truncate and
grow. In mount recovery the dead process's inode pins are gone. Device
generation pins still control physical reuse.

| Step | Edits to the FS tree | Durable progress |
| --- | --- | --- |
| ORPHAN slice | Remove up to 16 EXTENT or XATTR buckets at their existing keys, retaining the INODE and ORPHAN. Decrement `nblocks` by the logical block count removed. Retain size and file kind. | Remaining keys in the inode's range identify the next slice. Holes in the unlinked regular file satisfy F7. Its empty ORPHAN and zero-link INODE still satisfy F5. |
| ORPHAN final | After the extent and xattr ranges are empty, remove INODE, optional symlink INLINE, ORPHAN and optional TRIM together. | Neither a dangling marker nor a partially removed symlink can be selected at restart. A symlink retains INLINE until this step. |
| TRIM slice/final | Take up to 16 overlapping EXTENT items. Keep the head of a crossing extent with the same physical REF, release extents removed in their entirety, and update `nblocks`. Keep the same TRIM EOF until the last slice, then remove TRIM in that transaction. | Next work comes from extents still beyond the rounded EOF. The shrink publishes size and the cleared tail. A growing write waits for its trim. At most one crossing extent can qualify. |
| DEAD or PENDING | Reap one DEAD node with its outgoing refs, or promote a selected set of at most 16 eligible PENDING runs. The reaper can expose more DEAD work. A selected promotion earns credit at its own install. | Ref decrements and removing the DEAD entry are atomic. After a promotion, the next scan begins from the actual installed FREE/PENDING keys. |

An inode slice starts from its typed key interval with one lookahead item.
The crossing-extent search uses the existing 255-block lookback. Discard
repeated reads of ineligible work from the slice budget by indexing it at
mount and maintaining the index as markers change. A slice scans the bounded key interval and allocates metadata only. A pre-existing
ordinary shrink may still need one COW data block for its mapped partial
tail. A directory has no F5 orphan representation. An empty rmdir or
directory overwrite remains atomic, with the D8 inode range cut for large
xattr ranges and certified DEAD work when it detaches a subtree.
[V1 invariants F2, F5, F7, F8](../fs/breenfs-format.md#3-invariants)
[Current trim batch](../../kernel/src/fs/breenfs/ops.rs)
[Range cut](../../kernel/src/fs/breenfs/btree.rs)

Use a shrinking FS point edit for the slices. COW the path top-down and
fix the fences, drop empty nonroots, collapse a one-child root by
transferring its incoming edge, and leave other underfull nodes in place.
These edits remove keys or make same-size replacements. They need neither
sibling rebalancing nor splits. In a one-child root collapse, carry the
edge directly from the private parent and leave the child at its existing
address. Same-size replacements use the delayed REF ownership rules.
The current B-tree point editor can rebalance after deletion. This
specialization and small slice size are why the certificate below uses eight FS addresses per point edit. D8's 40-node
point allowance covers a general editor with siblings and splits. This is an
intentional DEV-39 decision about the recovery primitive.

### Publication and interruption

Prepare one candidate privately. Separate cleanup from
`prepare_commit_trimming`'s implicit all-orphan traversal. Stage only the
ROOTs changed by the candidate and the selected promotion, with automatic
allocation-time promotion disabled in the service. Settle SPACE through
the last generated head. Use the real allocator and production validation
for the selected candidate. An ordinary generation can fold in completed
cleanup if its combined private attempt fits the grants and certifies the
same post-image. A batch may pack independent work within a transaction's
aggregate limits. A batch cannot use its own uninstalled releases.

Publish data and metadata, flush, write both slots, flush, install and
retire grants together. Keep old roots and the old certificate until the
publication is installed. After a crash at a write cut, the slot protocol selects the preceding
or new generation. Its ORPHAN, TRIM, DEAD, ROOT, REF and PENDING items
describe one consistent state and the same recovery policy resumes there.
In particular, the TRIM ro-compat bit covers remaining TRIMs in any ROOT
including detached and read-only roots. A torn slot does not clear an
inode marker separately. Keep the main I/O-failure latch and unknown
outcome on a failed slot write or final flush. A private refusal changes
neither disk nor the visible operation. Retry transient ENOMEM through
the existing private retry path. [Publication code](../../kernel/src/fs/breenfs/commit.rs)
[V1 transaction rules](../fs/breenfs-format.md#25-transactions-commit-and-recovery)

For the next transaction of generation `T`, promote only releases with
`released_generation <= min(T-2, oldest_device_pin)`. A four-block node
released by `G` first becomes a candidate in `G+2`. If the only
needed ranges are one generation too young, a certified fence checkpoint
can publish the same roots at `G+1` with the ordinary flush/slot/flush
protocol, reusing the existing node addresses. The earliest promotion candidate
is then `G+2`. Same-root advancement changes no FREE or REF item. Use it
only to mature identified ranges. Under a live reader pin, wait for
eligibility without holding the mount/admission locks. Keep already
accepted work funded and keep ordinary grants above the hold. At writable
recovery, gate ordinary admission until the recovered state and its funded
service have been rebuilt. Device readers that predate that writer may
delay reuse. Start with the real pin bound and park the affected service
until the bound advances. This means eventual completion after blocking
pins drain. It adds neither an ENOSPC due to a pin nor a requirement for
existing read-only mounts to relinquish their references on demand.

## Certificate and reserve

### Per-publication cost

Use two quantities from installed FREE, `B = sum(length)` and
`U = sum(floor(length / 4))`. Count the change in both on allocations,
splits and coalesces. Allocate each service node from a run end so the
allocation costs exactly `(4, 1)`, including a node retired in the same
attempt. A data run may break a unit beyond the units occupied by its
payload. Check the two remainders at the proposed placement and prefer an
end or shorten the existing write part if necessary.
[FREE index and preserving allocator](../../kernel/src/fs/breenfs/space.rs)

The following bounds disk allocations and item edits in a certified
service transaction. It uses the v1 maximum of eight levels, internal fanout 441, and
at most 363 EXTENTs per leaf (16,336 usable bytes divided by 45 bytes per
extent with its slot).

- An ORPHAN or TRIM slice has at most 18 point edits, including INODE and
  TRIM. At eight COW addresses per shrinking edit this is at most 144 FS
  addresses, including discarded private addresses. ORPHAN final has four
  point edits and at most 32 addresses. A slice has at most 16 extent
  releases plus two crossing-extent reference adjustments. A retiring
  empty path can release at most eight node addresses per point edit.
- Each FS address copied may open up to 441 outgoing REF adjustments plus
  its own old and new address heads. Allow at most
  `443 * 144 + 8 * 18 + 18 = 63,954` such FS-side heads for a slice.
  (When a shared staged clone changes this count, it is ordinary ROOT
  creation, outside the service slice.) A DEAD step opens at most 441
  outgoing adjustments, plus its own retirement. A promotion has at most
  `16 * 4 = 64` external SPACE edits (one PENDING removal and up to three
  FREE edits per run). A ROOT replacement adds one external SPACE edit.
- A successful private preparation counts **actual** FS and SPACE addresses
  including splits, root changes and self-generated SPACE heads through
  closure. Let `K = floor(global_reserve / 4)`. Limit a service transaction
  to `K` total node allocations and `4K` blocks. The limit applies at allocation time. A maximum-height path still
  needs a successful preparation. Also
  meter logical SPACE edits before acting, including unsuccessful trials.
  Use the per-transaction limit `4 * (63,954 + 1 + 64) + 8K`. The first
  term allows four edits per external head, ROOT and promotion edit. With
  SPACE's single ownership, copying a SPACE node opens no child-increment
  heads. End allocations cause at most two FREE edits and a REF or
  PENDING edit. A rebalance can also retire a copied or private node.
  The second term budgets self-generated work. Enforce it directly at
  the edit hook, so successful preparation supplies the count even on a
  split/merge cascade where an a priori topology estimate is inapplicable.
  Use checked counters and charge reads and memory separately. Use
  cooperative preemption points between edits where the context permits
  them. Retire the attempt before a smaller retry. Bound the
  work array by 16 items and the per-attempt write set by the allocator
  limit. Reserve the actual peak workspace before issuing writes.
- If a 16-item attempt reaches either limit or the geometry cannot fit its
  addresses, halve the slice down to one item. Try an eligible certified
  promotion if that can make the next step fit. Final marker packets and
  a DEAD node's outgoing refs stay atomic. Charge attempts to the search,
  with at most five slice sizes in a choice. The same production
  prepare/settle path handles the one-leaf case and the split/merge case.
  Failed preparation supplies no certificate and cannot install.

The proposed certificate records pre-image identity (generation, ROOT
pointers and allocator version), ordered work and placement, start and
end `(B,U)`, peak actual debit, REF/DEAD/PENDING deltas, and the successor
identity. Check height, refcount and generation headroom through the last
SPACE edit. Retain the prepared first step or revalidate the identical
placement against the same pre-image. The theoretical per-step cap is
1,024 units (16 MiB of node writes) for the probes and 2,621 units
(40.953 MiB) on the bench. The respective SPACE edit ceilings from
the formula are 264,268 and 277,044. A step runs on its smaller
actual demand and must fit the fallible worker workspace. An implementation may use a
smaller workspace and stream its private certificate evaluation, subject
to the same recovery oracles.

D8 PR 4a's 96 FS-node/148,947 external-edit range-cut estimate and its
226-unit example use an illustrative `n=64, h=2` SPACE geometry. Main's
`certify_single_leaf_namespace` admits a private FS/SPACE leaf for namespace
edits. The recovery certificate measures settlement beyond that namespace case. Keep the legacy estimator as an optimization only where
the actual allocation stream has a certified bound. [D8 credit model](phase3-d8-deferred-edits.md#admission-credits)

### Completion and retained space

Use one deterministic certificate builder for the writer, writable
recovery and the full checker. Evaluate from a selected generation in a
private COW view. Reuse the production edit, reference, placement and
settlement code through a host adapter for the checker. A certificate
contains an allocation trace and a finite completion schedule, or the
equivalent checked bound for the same schedule. It is rebuilt from ROOT and
SPACE and uses no persisted cursor, hold ID or producer order.

Use a stable order by ROOT ID and local inode, picking ORPHAN before its
TRIM. Include DEAD work (including descendants exposed by reaping) and
allow an eligible promotion to supply runway. One reference walk counts
the unique reachable DEAD work. Progress on that work removes a DEAD
node or one of its reachable descendants, even when the number of DEAD
keys increases. When ordinary service and recovery differ because of a
live inode pin, certify recovery with that inode unpinned and separately
keep the live grant until it is eligible. While any mandatory work
remains, a promotion-only step must either raise FREE blocks with units
nondecreasing, or raise units with blocks nondecreasing. Select eligible
runs in installed key order and try a funded subset with that property.
Select a fence only after certifying that its immediate successor can
promote a specific immature set profitably.
Termination follows from two finite measures when the device has no
blocking pins or I/O failures. Each non-promotion step reduces the
remaining work (count inode keys, final markers and the reachable DEAD
subgraph), and between such steps the bounded pair `(B,U)` increases.
Try the first writable inode slice, then the first DEAD item, then
productive promotion of the first eligible prefix of up to 16 runs.
Halve the prefixes on refusal. Try a fence for the first immature
prefix using the same promotion rule. Refuse certification if this sequence exhausts its choices.
Recovery of a certified image reconstructs the same next action from
durable keys and generations and each simulated successor has a valid
suffix. The search is conservative. Its failure means the policy cannot
certify the image, which is different from structural corruption.

**Open after review (M3).** The allocation cap prices disk addresses,
including up to 40.953 MiB of node writes in one bench step. The heap
budget must also price decoded nodes, read cache, allocator indices,
reference heads and the private state that survives between simulated
steps. Main's transaction holds private nodes and can retain decoded
reads. Mount's `space_items` already collects the selected SPACE tree's
items into a vector. Releasing a step's buffers alone leaves the cost of
representing the simulated successor and its dirty paths unresolved.
[Transaction state](../../kernel/src/fs/breenfs/txn.rs#L276)
[Mount SPACE walk](../../kernel/src/fs/breenfs/recover.rs#L248)

DEV-39(2) heap correction. E1-9 replaced the fixed heap with slabs,
span arenas and vmap backed by buddy frames. Mount still needs a
bounded workspace that it can reserve alongside the baseline mount
state. [Kernel allocator](../../kernel/src/memory/heap.rs#L1)

For a cold cut with 4,096 distinct DEAD nodes still to reap, the proposed
one-node service needs 4,096 successful reap steps and reads 64 MiB of
DEAD-node contents before counting SPACE reads, promotions or retries.
This is a lower bound for exact pre-write simulation on that cut.
The per-step edit and allocation caps supply neither an upper bound on
mount work nor a time forecast. The required forecast counts the
initial census, distinct node reads, certificate attempts including failed
ones, SPACE edits, and any synchronous publications before writable
admission. Size the certificate workspace independently of backlog
length and account for its overlap with normal mount memory.

The coordinator must choose between preserving the pre-write gate
with a bounded certificate reconstructed from durable state, or changing
the recovery phase boundary to allow bounded durable progress before
certifying the full schedule. The former needs a checked summary or another
bounded representation of the simulated suffix. The latter needs a
certificate for each published successor and a ruling on what a legacy mount may
write before a later refusal. The documented no-write legacy
rejection remains the proposed contract pending that decision.

For each dimension `x in {B,U}`, let `p[i,x]` be a step's maximum debit
before publication, and `d[i,x]` its signed start-to-finish debit.
Include bridge and promotion steps. A promotion step must take its
own allocations from starting FREE. Even if a merged run includes
space already FREE, the allocator picks addresses from the
original FREE runs. Charge the allocations before calculating the
changed run shapes. Its FREE credit is the actual
coalesced increase after install. Set the terminal floor
`E = (4 blocks, 1 unit)`. The starting stock for the schedule is

```text
L[x] = max(0, E[x] + sum(d[j,x]),
           max_i(p[i,x] + sum_{j<i}(d[j,x])))
```

At step `i`, earlier steps have changed stock by the negative of their
cumulative debit. Subtracting that debit from the starting stock leaves
at least the prefix demand in the formula. The terminal term leaves a
node at completion. Induction on the steps establishes funding **for the
traced geometry and order**. Equal `(B,U)` counters
alone do not establish the same COW allocation and SPACE closure. Check
that placements are possible from the actual post-image, including any
two-generation constraints. A certificate with an empty schedule has
floor `E`.

For retained copies, classify each old address at the point COW releases
its edge. If its effective refcount remains positive, exclude it from
return credits. Follow incoming/outgoing edges through DEAD and
PENDING before crediting reuse. Track the new FS nodes and net live
SPACE growth that survive completion as permanent debit. Exclude data retained by another owner from release credit. Count a
shared live data REF once. Temporary allocations also appear in peak demand and in the
generation where they return. The shared-orphan probe has at least
three units of permanent FS-node debit. If the rest of its completion
were net neutral, that alone would raise the terminal floor from one to
four units. Add no separate surcharge for a retained allocation already
included in the trace.

A snapshot/clone barrier prices its exact candidate post-image before
incrementing the published root pointer or returning an ID. Compare
both unsatisfied work and the old/new completion demand. The read-only
snapshot can keep original paths and extents live. The writable clone
adds its own ORPHAN/TRIM keys to the work set, even if their first root
address is identical. Reprice both roots with lazy edge increments in
the evaluation. The same requirement covers writes, metadata edits,
root deletion and staging if they change sharing, the victim's work,
the shape of FREE, or a certified SPACE path. Dropping or renaming a
snapshot cannot spend a future reaper credit before its publication and
quarantine delay. With no ORPHAN, TRIM or DEAD work in the installed, open or frozen state,
the ordinary branch needs only the stock/geometry guard. With debt,
reuse a certificate only when its input dependencies and placements
are preserved, otherwise certify the ordered candidate privately. A
snapshot cannot reuse its source's old certificate on the strength of an
unchanged ROOT address.

**Open after review (M2).** An unrelated create or write can change FREE
while a single pinned orphan or a large DEAD backlog remains. Requiring
an exact replacement certificate for each such change can make foreground
work proportional to the backlog. A counter-based certificate would need a
prefix debit bound over its allowed placements and SPACE closure.
It can credit an eligible run with at least `floor(length / 4)` gross
units before charging promotion metadata. It cannot carry over the exact
trace's coalescence credit. For example, two FREE runs of lengths one
and three give `(B,U)=(4,0)` and the same item count whether adjacent
to opposite ends of an eligible four-block PENDING run or separated
from it. Promoting the run adds two gross units in the first layout and
one in the second. A margin must also bound ROOT/REF/DEAD and self-generated
SPACE edits, including cases where the same FREE item count occupies
different paths. Until that bound exists, keep exact revalidation as
the reference, with its foreground cost unresolved. Replacing it with
a maintained debt summary or moving it across the admission boundary
requires a coordinator ruling under DEV-39(2).
[FREE coalescence and promotion](../../kernel/src/fs/breenfs/space.rs)
[SPACE closure](../../kernel/src/fs/breenfs/txn.rs#L1390)

DEV-39(2) context correction. Current x86 main enables interrupts before
syscall dispatch, so the existing BreenFS cooperative point can yield
when rescheduling is requested and the caller is sleepable at its
single-brake baseline. This corrects the audit T1 assumption for this
path. It does not bound elapsed admission time or permit yielding in
IRQ-masked or nested-brake sections.
[x86 dispatch](../../kernel/src/syscall/handler.rs#L211)
[BreenFS cooperative point](../../kernel/src/fs/breenfs/preempt.rs#L8)
[Park contract](../../kernel/src/task/park.rs#L252)

### Ordinary hold, releases and D8 custody

Keep the existing superblock block hold `G = global_reserve` and hold
`K = floor(G/4)` actual units for ordinary allocation. The budget for
the recovery service is this pair. Admit debt only if its derived lower
floor fits within `(G,K)` and the candidate's FREE geometry can execute
the certified schedule under that budget. The planner charges
cross-generation runway and retained copies inside it. If actual
closure or total required debt exceeds the budget, use ordered exact
admission, then refuse if the candidate still cannot be funded. The
minimum hold for a particular image is its derived `L`. The fixed
ordinary hold covers the largest `L` the admission policy allows.
The stock cap of 2,621 units covers the peak cumulative debit. One
large orphan can demand more than many small ones. The 1,800-extent image is the
required recovery case at 1,024 units. The old 1,826-unit result cannot be
used as a substitute for running the new schedule.

On the live mount, account for open and frozen grants, queued exact
and deferred producers and the services together. Durable recovery
budget sits inside the block and unit hold. A live grant for the same
service work is a claim within that hold. Deduct separately only
ordinary or releasing mutation grants outside that claim. Allocate a pinned
victim's cleanup grant before making the last link disappear and
transfer it to the durable victim identity on install. Writes to
that open victim must update its debt. Final close wakes the funded
service. Counts and retirement change in one installation with the
FREE index. This retains one source of accounting across DEFAULT and
staging roots and keeps recovery funds unavailable to a competing
allocation. If the D8 fast path cannot certify the prospective debt
and fund its live charge, use ordered exact, draining earlier queued
work outside the exclusion. Exact can succeed by deleting a closed
victim or settling eligible predecessor work without leaving excess
debt. With pinned victims, exact has the same required post-image
certificate. Recovery takes funded work before competing ordinary
allocation. The same cap applies to exact and deferred producers, whose identities are
absent from the checkpoint.

Do the pressure retry and any re-certification before visible namespace,
size, page or overlay changes. This is an admission invariant, including
scratch replay over a frozen generation. Validate open/frozen generation
IDs and credits together. The exact path holds an ordered barrier
and prepares outside the lock when a speculative bound cannot protect
that prefix. In the sustained unconstrained path keep the guard on
counters and reuse valid proofs. Optional inode time touches follow the
same allocator; defer an unfunded touch rather than failing a read.
Multi-part writes grant each part before page publication. Mapped
writeback takes the same grant before copying data into the pending
generation.

A releasing operation may spend units below `K` and blocks below `G`
if the remaining **installed** FREE covers `L` and its certified trace.
This includes the internal cleanup publications. Test the candidate
post-image after complete settlement. A release into PENDING or an
unreaped subtree supplies future trace credit only. After a low
checkpoint, block ordinary allocation that cannot leave the full hold.
Use eligible, productive maintenance to replenish it when possible.
The certificate funds the service it names. Its empty-schedule floor
`E` gives no assurance that a new releasing operation can start.

**Open after review (M1).** The shared-orphan cut consumed three live FS
units without releasing data. Repeated shared unlinks can consume stock
even after their cleanup ends, at which point the empty schedule still
certifies `E`. At `B=4`, main's snapshot delete cannot even take its
standalone grant. The VFS requests a metadata estimate with a minimum of
24 FS units (96 blocks) before adding SPACE overhead, and the release
ledger sees at most four blocks. Even with a tighter exact grant, ROOT
removal and its REF drop must settle in SPACE before reaping can supply
credit. [VFS snapshot admission](../../kernel/src/fs/breenfs/vfs.rs#L6816)
[Grant calculation](../../kernel/src/fs/breenfs/vfs.rs#L8934)
[Release ledger](../../kernel/src/fs/breenfs/reserve.rs#L153)
[SPACE settlement](../../kernel/src/fs/breenfs/txn.rs#L1390)

The proposed conservative rule is to charge a release and its mandatory
cleanup against the ordinary hold if the sequence consumes stock and has
no funded continuation that replenishes the hold. Price the complete
sequence, including retained copies and promotions, so a positive
logical release count cannot authorize spending the hold. Permit a
temporary dip when a certified, pin-eligible service continuation
restores the hold after quarantine. Keep this rule provisional until the
actual ROOT deletion grant, SPACE settlement and first productive
promotion from the held stock are shown to fit. If they cannot fit,
the coordinator must decide whether to protect a separately priced
root-deletion route before snapshot creation and subsequent mutations.
The lower-floor policy and its legacy-image implications remain open
under DEV-223(2).

## Legacy images

Choose the full checker's rejection route. When the slot and tree
checks pass but the writable-space evaluator cannot establish a
schedule, return a specific failing recovery-space result from
`breenfs-check --full`. Include the chosen generation and failing work
or terminal floor, its `B,U`, and its first failed grant. In kernel
writable recovery return the existing EIO with a distinct
`recovery-space` failure stage before slot repair or cleanup writes to
that image. An explicit read-only mount can still select and expose it.
Recovery must not choose an older checkpoint solely to find more FREE.
For a legacy image that *can* certify a schedule, mount using that
schedule even if it initially lies below the ordinary hold.
The resource and phase-boundary decision in
[Completion and retained space](#completion-and-retained-space) gates
this writable-mount proposal.

Both legacy cuts start at `U=0`. #3511 has neither PENDING nor DEAD
and v1's ring blocks supply no spare COW node. For line 762's generation
3, the saved image contains four PENDING runs of 4, 12, 4 and 8 blocks,
each released at generation 3. A fence can age those seven units.
The proposed service funds promotion metadata from starting FREE, so
it rejects this cut. V1 permits taking eligible PENDING within a
transaction. A different design could try a fence followed by
same-transaction borrowing on the line-762 image, if private preparation could certify
the available units and SPACE settlement. That possibility does not
help #3511. Previously acknowledged data stays accessible via
read-only recovery. The read-only census is in
`~/Library/Caches/fastr-rollout/2026-12-03/d10/probe-space-shapes.txt`.
[Issue #3511](https://github.com/ryanbreen/breenix/issues/3511)
[V1 allocation invariant](../fs/breenfs-format.md#3-invariants)

This intentionally supersedes the checker/mount outcome pairing in
DEV-221(1): the two EIOs remain EIO for writers, the checker now exposes
the cause, and a legacy image that main happened to publish successfully
can fail the writable check if the bounded policy cannot certify it.
Coordinator approval is needed for this compatibility decision. Bytes,
features and constants on disk need no revision. Old binaries can
still write a v1 volume and violate the new invariant. Forbidding that
downgrade requires an explicit operator ruling on a feature/format
change. A persistent spare node in a new region or a different
in-place crash protocol also needs a ruling. A format/feature revision
requires operator authorization.

## Production changes against main

For a fixed state, subtract outstanding block grants and node-unit
grants once to obtain uncharged `b,u`. Use the main block allowance
`A_main = max(0,b-G)` and the new ordinary allowance

```text
A = min(A_main, 4 * max(0,u-K))
delta = A_main - A
```

Use `A` for `f_bavail` and the ordinary block grant. Check the actual
unit grant and data placement as well. Holding a count of blocks
cannot certify any particular file's path or run. `f_bfree` remains
the installed block count. Fixed-state examples below compare the
same uncharged stock, before any foreground-triggered service.

The [rig](../../userland/bbench/RIG.md) uses the whole 8 GiB raw disk.
The [formatter](../../tools/breenfs/src/bin/breenfs-mkfs.rs) gives
2,097,152 blocks and `G = 10,485` blocks (40.957 MiB), so `K = 2,621`.
The saved generation-1 rig input stamped `57faeef55` had one FREE
run, `B = 1,944,106` and `U = 486,026`, one writable FS root at level
1, 79 SPACE nodes at level 1, and no DEAD or PENDING items. The
read-only census and artifact path are in
`~/Library/Caches/fastr-rollout/2026-12-03/d10/bench-geometry.txt`.

- At that pristine cut with no grants, main reports 1,933,621 available
  blocks and this proposal reports 1,933,620. The added threshold is
  one 4 KiB block. The existing 40.957 MiB block hold is counted once.
  Within a single contiguous run with no other charges, the allowance
  can fall by 0, 1 or 2 blocks depending on the remainder mod 4.
- With fragmentation, the scalar difference is
  `min(A_main, max(0,(b-4u)-(G-4K)))`. At `u <= K` ordinary admission
  can stop with the whole remaining `A_main` visible to main, for
  example at `b=20,970, u=2,621` (an 81.914 MiB FREE fixture in this
  rig geometry), main advertises 10,485 blocks and the proposal
  advertises `A=0`. There is no 40.957 MiB bound on the fragmentation
  penalty. Remaining blocks in short holes do not supply the hold.
  This is a calculated pressure example, not an observed bench cut.
- On releasing operations, the ordinary cap is replaced by the
  successor's certificate. With compact FREE and unchanged gross grant,
  protecting the low-water funding can withhold up to 2,621 units
  (10,484 blocks) relative to spending the last FREE for those
  operations on the rig, and as few as one unit for an empty
  completion schedule. Fragmentation can make that threshold bind
  with much more raw FREE. A debt/certificate failure is a separate
  admission failure and has no fixed byte threshold. The line-762
  difference is a refusal before a 28-block actual debit, regardless
  of the 348-block estimate.

| Entry point | Change in results |
| --- | --- |
| Create/open-create, mknod, mkdir, symlink, link, chmod/chown/explicit times, setxattr including replacement, non-overwrite rename and named-root rename | Continue through their ordinary admission paths. ENOSPC can occur at the lower availability or when a would-be post-image cannot fund existing debt. Existing link, inode, cookie and collision limits retain their errors. Same-inode rename and other no-ops take no reserve. |
| Write, pwrite, append, synchronous write, truncate-extend, mapped file writeback | Same ordinary boundary. An unaffordable part of a large write preserves the existing short-write/error rule. A mapped writeback refusal can be observed by a sync that stages mapped dirty pages, including `msync(MS_SYNC)`, `fsync` and `syncfs` where they stage those pages. Dirty pages already accepted to a filesystem generation keep their grant. |
| Last-link unlink, non-last unlink, rmdir, overwrite rename, truncate-shrink (including an existing file opened with `O_TRUNC`), remove-xattr and delete-root/snapshot | May return ENOSPC before the visible edit if neither the candidate nor a drained/ordered exact attempt can leave the certified floor. This includes metadata-only and shared releases, not only pinned last links. Preserve main's gross block gate per caller, including `Operation::Allocate` for overwrite rename, so access to held units does not authorize an overwrite with a block grant main would have denied. Preserve the zeroed partial-block requirement on shrink. |
| Snapshot, writable clone, empty root creation and operations preparing or switching writable staging roots | Allocation uses the ordinary hold. Snapshot/clone can additionally return ENOSPC if the sharing change or inherited cleanup debt cannot be funded. Empty-root creation does not copy an existing root's debt. A switch or attach with no durable allocation or debt change needs no new grant. Apply the same post-image rule to any staging change that publishes ROOT or queued data. |
| Internal services, checkpoint, fsync of admitted state, mount and checker | No-space from an unfunded optional touch or housekeeping request defers that work. Normal publication, final-close service and recovery of a certified state have no space-error or space-latch path. Main's orphan/trim/settlement ENOSPC-to-EIO path moves to pre-visibility admission or legacy mount rejection. For legacy input, writable mount may newly return EIO for a failed certificate, or can now succeed if bounded cleanup works where main's monolithic transaction failed. Full checker now fails writable-space certification. Actual media/checksum EIO, existing I/O latch behavior, transient ENOMEM/retry and read-only enforcement keep their meanings. Certificate preparation adds fallible memory and metadata reads, which may report ENOMEM or the underlying read error before admitting the triggering operation. |

The error split is an explicit policy change. POSIX `unlink()` preserves
open-file contents and lists no ENOSPC for unlink. The general error
rules permit additional errors where the function does not disallow
them. `rename()` lists an ENOSPC case for the destination entry, and
`write()` specifies its partial-write rule. D10 preserves the old name,
link count and open contents on a refusal. A read's optional time
update does not turn into an allocation error. [POSIX unlink](https://pubs.opengroup.org/onlinepubs/9799919799/functions/unlink.html)
[POSIX rename](https://pubs.opengroup.org/onlinepubs/9799919799/functions/rename.html)
[POSIX write](https://pubs.opengroup.org/onlinepubs/9799919799/functions/write.html)
[POSIX general error rules](https://pubs.opengroup.org/onlinepubs/9799919799/functions/V2_chap02.html)
[Current VFS and reserve calls](../../kernel/src/fs/breenfs/vfs.rs)
[Current ledger](../../kernel/src/fs/breenfs/reserve.rs)

## Create, write and unlink forecasts

Use the existing D7 ARM64 pair as the scale, not a measurement of
D10. Its Breenix small-files reference is 25.688 µs for
create-open plus 128-byte write and close, 16.750 µs per unlink, and
1,753.232 µs per explicit fsync. Its foreground attribution reports
5.5913 µs for create-open admission and 0.9791 µs for write admission
in the instrumented run. [Paired reference](phase3-d7-create-unlink.md#rig-reference)
[Attribution](phase3-d7-create-unlink.md#foreground-time-per-operation)

| Operation | Disk and foreground cost forecast |
| --- | --- |
| Create | Same child/parent, dir entry and index edits as main. On the cached rig's level-1 private-to-one-root geometry, with no paid work or sharing, main's clean estimate is 11 FS nodes, 69 logical SPACE changes, and `min(69*2, 2*79+1) = 138` SPACE nodes, or 596 reserved blocks. These are grant inputs, not written blocks. The unconstrained guard adds one availability and unit comparison to admission and no extra node read, write or flush. At this fixed stock shape, the ordinary capacity loss for the same request is one block. |
| First 128-byte write | One new data block. The main empty-file path with those same geometry inputs and no prepaid SPACE allowance estimates `1 + 4*(6*1+9) + 4 + 4*(2*79+1) = 701` blocks. On a coalescing one-run workload the preserving placement should find the existing choice, adding a unit-loss calculation and comparison per allocation run, with no additional data block or flush. The pressure path can scan candidate runs and shorten a write part. The bound on a physical data REF is 256 blocks, so a contiguous 1 GiB write needs at least 1,024 data allocation runs before splits or rewriting; count placement checks by actual runs. |
| Last unlink | A closed one-page file needs the same namespace edits and release of one payload REF as main. For the level-1 scenario, if main counts two uncopied nodes per parent, victim and orphan path, its estimate is `4*(5*12+6+159) = 900` blocks. The line-762 estimate of 348 is for its different SPACE tree. One candidate can fold the slice and final packet into the current generation after testing the total cost. The same-checkpoint forecast is 0 additional publications per victim. This path adds a post-image check over a bounded prepared victim and SPACE settlement. A pin moves that cleanup out of the foreground generation. A large 1,800-extent victim needs 113 data slices at 16 items per service transaction, plus a final packet, before any smaller retries, promotions, fence checkpoints or batching with ordinary work. A slice allocates no data. |
| Pressure, sharing or a certificate miss | The conditional CPU cost is a private prepare plus the completion schedule work for the affected post-image. In the worst case this visits the outstanding debt, and the ordered prefix can wait for one or more checkpoint installs or a pin. This path has no D7 timing calibration. Preparation stays outside exclusion. Cache the exact witness only for dependencies that survive the candidate. There is no proposed scan per ordinary create/write when the prefix has no cleanup debt. |

Use one combined stock guard per grant and one placement guard for the
first write's single run. As a scale estimate, budget 12 ns per guard,
using DEV-220(1)'s measured S2 heap allocation cost as a proxy. The
guards do counter arithmetic. Their actual latency has no calibration.

| Operation | Increment for guards alone | D7 reference plus guard |
| --- | ---: | ---: |
| Create-open admission | 0.012 µs | 5.6033 µs admission |
| First 128-byte write | 0.024 µs | 1.0031 µs admission and added placement |
| Create-open, first write and close | 0.036 µs | 25.724 µs per file |
| Closed last unlink | 0.012 µs | 16.762 µs per file, before private preparation and settlement |

With one unrelated pinned orphan, these increments would apply only
if a bounded certificate keeps the same guard and permits the edit without
a new completion traversal. Under the current design, even that cut
requires pricing the orphan and its successor when FREE changes. The
estimate excludes that work, any exact-path retries, and time waiting
for pins or publications. One additional checkpoint per 100 files at
the D7 fsync cost adds about 17.53 µs per file. A numerical forecast for
exact unlink preparation and foreground recertification with debt
remains an open requirement. Record node reads, allocator requests,
SPACE edits, publications and waits for each of the debt-free and
pinned-orphan cuts before claiming a total.

## Check-first oracles and PR split

Author each named check in its own commit and record its red result on
main or on code with the relevant behavior still identical to main.
The red expectations below come from the stored probes or the stated
main branch. They are test designs. This document adds no test code.
Use the production allocator, B-tree, publication and recovery in the
host adapter. Use a recording device for write cuts and persist the
same outcome that the selected superblock sees.

| Slice | Red behavior in main | Required deterministic check |
| --- | --- | --- |
| 1. Bounded service and completion evaluator, exercised on host first | One 1,800-extent ORPHAN fails at 1,024 units before its first commit. Main mounts a TRIM-only cut with the marker still present. | Run a large ORPHAN and a linked TRIM through the new service at fixed geometry, including a detached writable root. Check key counts, `nblocks`, surviving contents, full checker invariants, shape-exact settlement receipts including self-generated SPACE work, and the reserve budget through each cut. Capture a split/retirement and a promotion whose grant must come from starting FREE. Inject cuts before metadata flush, during slot publication and before install, and reopen the selected state. Add a pinned-reader cut that prevents the chosen promotion until its bound advances. This case is red on main's first-write failure or undrained TRIM, not on the absence of instrumentation. |
| 2a. Durable repricing and admission, with slice 2b in the same production change | The shared-orphan probe creates a read-only snapshot and leaves three more live FS nodes after cleanup without funding them at creation. Writable clone creation can copy markers without admission for either copy. | Give the pinned victim exactly the certified unshared budget. Snapshot and clone attempts that raise the demand beyond stock fail before ROOT and refcount visibility. With funded slack they succeed. Check both the old retained paths and the clone's extra debt, then delete the sharing root and check credit only after DEAD and eligible PENDING. |
| 2b. Ordinary hold, release floor and legacy classification | Line 762 succeeds and installs `(4068,0)`; both zero-unit legacy cuts pass the full check. Main's ordinary scalar grant can still succeed at `u=K` if raw blocks exceed the byte hold. | Reject the unsafe pinned unlink before any changed name/FS state. A funded pinned release succeeds below full hold and crash-recovers. Include the 128-unit control or report the measured cost that makes that geometry fail the new policy. Check ordinary write and create against fixed short-run fragmentation at `u=K`, with positive main availability, and require D10 ENOSPC and `f_bavail=0`; use a sibling state with enough units for success. Require explicit writable-space checker rejection and no device writes on writable mount for both saved zero-unit cuts, with read-only namespace/data intact. |
| 3. D8 live custody and activation gate | The block-only main ledger admits the competing allocator in the fixed unit-pressure case. Main's mount cannot retire the mixed maximum debt cut that needs more than its one-transaction reclaim can fund. | Drive the real ordered exact/deferred paths with a mixed last-link/TRIM workload at the certified cap, both pinned and detached cases, plus a competing data run that would break the held units. Crash after an acknowledged checkpoint, reopen and retire the funded work. One more request must exercise ordered exact success (closed victim), deferred fallback, and exact ENOSPC (pinned victim) in separate fixed states. Assert the earlier promises survive and that final close transfers the runnable charge once. The mixed test must also run with exact producers against main to show the recovery failure independently of D8's feature flag. |

The review adds three host cases to those slices. Their red results
remain to be captured when the coordinator authorizes implementation.

- **2b, shared release under pressure.** Fill a checker-valid image to a
  fixed stock boundary with multiple one-extent files retained by one
  unmounted read-only snapshot. Publish one unlink per generation
  until refusal. Select each crash cut and check that writable recovery
  preserves the refused name. At the refusal cut, delete the sharing
  root through normal admission, service DEAD and eligible PENDING, then
  require an ordinary write beyond the earlier available allowance to
  succeed. Main's candidate red result is exhaustion before that delete
  can be admitted or settled. The saved shared-orphan and line-762 cuts
  establish the component mechanisms, but do not run this sequence.
- **2a/2b, foreground work with pending cleanup.** Run create, a one-block
  write and closed-file unlink against otherwise comparable cuts with no
  debt, one pinned orphan, and a small versus large DEAD backlog. Keep
  the edited paths and their grants comparable. Count foreground debt
  visits, SPACE edits and metadata reads, including retries. Exercise a
  funded success and a fragmented cut in which main's scalar grant allows
  admission at the held-unit boundary. Require bounded foreground work
  and writable recovery of the resulting cuts. The stock
  assertion provides the main red case. The work-count assertions guard
  against rebuilding the full certificate on each operation once D10 exists.
- **1, mount with pending snapshot reaping.** Crash after a published
  reaper step with a fixed large descendant backlog and no ORPHAN or
  TRIM. Record peak live certificate bytes, node reads and work through
  the point at which the mount may admit ordinary writes. Use two
  backlog sizes with the same per-step limit and verify that both cuts
  satisfy the approved resource bounds and reach the required durable
  cleanup or validated handoff. Main returns from DEAD-only recovery
  with the backlog still outstanding and without qualifying that
  handoff. Check the first write cut with the recording device and
  verify that read-only access still works.

Slice 1 can land reusable bounded preparation and host validation behind
the production gate. Slice 2 switches checker, mount, production
admission and the service together. Do not land a partial producer
conversion or cut over writable recovery before admission enforces the
same contract. Slice 3 applies the certificate to deferred custody
and makes `RECOVERY_SPACE_CONTRACT` eligible to turn true under the D8
gate. Turn on D8 deferred admission only after the separate coordinator
activation ruling. Keep #3511 open until the production checker and
mount verdicts land.

For later implementation, run the scoped deterministic checks according
to DEV-30, with no effort-suite run. The coordinator can authorize a targeted
ARM64 acceptance or matched pair for the publication and allocator
changes after the host results. Compare create, write and unlink with the same
before/after rig geometry, check pressure thresholds off-box, and record
the certificate's failure counters and on-box evidence. DEV-31, DEV-32 and
DEV-100 apply to any subsequent rig or deploy. This design pass read
saved evidence and a cached disk, without a new bench, boot or R240 action.
