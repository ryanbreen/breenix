# Phase 3 D8 deferred namespace edits

Lane S, December 2, 2026. Design for DEV-205(3–4a). The syscall reserves
resources and publishes a logical edit. The commit worker turns a prefix
of those edits into a format-v1 checkpoint. The successful syscall is the
visibility boundary. The successful v1 commit remains the durability
boundary. D8 removes foreground tree edits and replay for the covered
operations. D9 owns path-walk optimization and D3 owns the intent log.
[Foreground and replay attribution](phase3-d2-foreground-edits.md)
[Per-operation attribution](phase3-d7-create-unlink.md)

The audit's R10 and T4 identify mount exclusion as a serialization point.
R13 and T3 motivate independent space and memory accounting. R20 describes
the two-flush checkpoint cost, which stays in v1. R31 explains the directory
cookie lookup and the separate back-reference proposal. This design uses the
current BreenFS format and the kernel's own VFS, COW and page-cache contracts.
[BreenFS format v1](../fs/breenfs-format.md)
[E3 page-cache locking](e3-page-cache.md#15-locks-and-lock-order)

## Admission credits

### Units and upper bounds

A block is 4 KiB. A node consumes four contiguous blocks. V1 admits eight
levels including the leaf, so use H = 8 even when the current tree is
shallower. A point edit has at most H targets and two possible planned
siblings at each of H − 1 edges. The edit pool allows 2H + 1 fresh split
or root addresses. Thus its address grant is at most 3H − 2 + 2H + 1 = 39.
Charge **40 FS nodes per point edit**. This includes addresses allocated and
retired within the same generation. The planner budgets at most 2(H − 1)
sibling releases plus H + 1 for empty or collapsed nodes. Charge **32
extra release heads per point edit** beyond the old address replaced by
each COW allocation. No credit depends on finding a private leaf.

Removing an inode's entire key range needs a second primitive. Current
`delete_inode` walks every item. An empty directory can still have arbitrarily
many XATTR buckets, and an orphan can have arbitrarily many extents. The
worker must cut the contiguous inode key range by two boundary descents.
At each level, COW at most two partially covered nodes, remove the fully
covered child edges, and repair the surviving key fences. A detached intact
subtree drops one incoming reference with `children = true`, leaving its
outgoing references to v1 DEAD reaping if the incoming count reaches zero.
A replaced boundary node transfers the surviving edges as the present COW
path does and drops the removed edges. A boundary leaf drops the removed
EXTENT references individually. Apply the cut without occupancy rebalancing.
V1 permits underfull nonempty nodes. Remove empty nonroots and collapse a
single-child root. An empty replacement leaf, if needed, takes the slot of
the replaced root. The resulting bound is **16 FS node addresses and
7,056 direct release heads per range cut** (2H nodes × 441 entries).
Shared outgoing increments from the copied boundary nodes are counted
separately. A cut changes the same v1 keys and ownership as whole-inode
deletion. It moves the recursive release of dead descendants to the existing
reaper. This primitive is a prerequisite for enabling deferred deletion.
[Point planner](../../kernel/src/fs/breenfs/btree.rs#L1596)
[COW and outgoing references](../../kernel/src/fs/breenfs/txn.rs#L900)
[Current deletion and orphan handling](../../kernel/src/fs/breenfs/ops.rs#L2048)
[V1 node and ownership invariants](../fs/breenfs-format.md#3-invariants)

Each new FS address can open one allocation head and one old-address head.
Copying a shared internal node can add 441 outgoing references. A leaf can add
at most floor((16,384 − 48) / (21 + 24)) = 363 EXTENT references. A delayed
head can make at most three SPACE item changes (two FREE remainders and
REF/DEAD/PENDING, or fewer when settling an existing address). Count one
ROOT update per touched root per generation. For P point edits and R range
cuts, let F = 40P + 16R and C = 3 × ((2 + 441)F + 32P + 7,056R + 1).
C is a worst-case count of external SPACE item changes including a ROOT
update. With a worker-issued certificate that no node can be shared during
the batch, replace 441 in the term multiplying F with 0. A snapshot, clone
or outstanding DEAD reference can invalidate that certificate. Keep the
full 7,056 range term in either case.

| Syscall shape | Worst-case FS item work | P | R | FS nodes F | Fixed FS blocks 4F | SPACE changes C, shared case | Inode IDs |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| create, including mknod and create-open | Child INODE, DIR_ENTRY, DIR_INDEX, parent INODE | 4 | 0 | 160 | 640 | 213,027 | 1 |
| unlink | Remove binding and update parent (3), victim INODE and ORPHAN (2), final ORPHAN and possible TRIM removal (2), victim range | 7 | 1 | 296 | 1,184 | 415,227 | 0 |
| mkdir | Child INODE, DIR_ENTRY, DIR_INDEX, parent INODE | 4 | 0 | 160 | 640 | 213,027 | 1 |
| rmdir | Remove binding and update parent (3), victim range including XATTR | 3 | 1 | 136 | 544 | 202,203 | 0 |
| rename | Source removal, destination removal and insertion (3 each), moved INODE (1), victim INODE and ORPHAN (2), final ORPHAN/TRIM (2), victim range | 14 | 1 | 576 | 2,304 | 788,019 | 0 |
| link | New DIR_ENTRY and DIR_INDEX, parent INODE, target INODE | 4 | 0 | 160 | 640 | 213,027 | 0 |
| symlink | Create plus one INLINE target (≤4,095 bytes) | 5 | 0 | 200 | 800 | 266,283 | 1 |
| setattr, including chmod | INODE replacement | 1 | 0 | 40 | 160 | 53,259 | 0 |

The block grant also includes four blocks per funded SPACE node. With v1's
SPACE closure bound in §2.8, use
`S(C; n, h) = min(C × (h + 1), 2n + h)`. The latter term covers the
self-generated SPACE changes as paths become private. Here `n` bounds the
SPACE topology used by the allocator's closure and `h` is the maximum
permitted root level for the segment (use 7 when uncertified). Use the
worker's geometry and closure certificate described below. An isolated
operation costs `F + S(C; n, h)` nodes and `4 × (F + S(C; n, h))` blocks.
Over an open batch with admitted charge A, the added charge is only
`S(A + C; n, h) − S(A; n, h)`. Budget `S` once for the aggregate. At a
batch boundary charge the successor independently while its predecessor is
outstanding. No namespace op allocates a data block. The two separate
write cases described below use the data grant in addition to any metadata
charge. [V1 reservation bound](../fs/breenfs-format.md#28-enospc-reservation)
[Estimate and grant accounting](../../kernel/src/fs/breenfs/reserve.rs)
[SPACE settlement and delayed heads](../../kernel/src/fs/breenfs/txn.rs#L1231)
[Namespace edit counts](../../kernel/src/fs/breenfs/ops.rs#L1812)

### Mount accounting and structural limits

- Under the overlay lock keep the installed allocatable FREE block count,
  the number of disjoint four-block units it contains, charged data blocks
  and node units, per-batch FS and SPACE debt, overlay/queue memory and
  workspace claims. Initialize and maintain the unit count as
  `sum(floor(FREE_run.length / 4))` by adjusting the affected run
  contributions on split, coalesce and install. Exclude rings, owned
  allocations and all PENDING from new D8 grants until eligible space has
  been promoted and installed. Keep the block and node counters together.
  An ordinary legacy data allocation must debit any four-block units it
  breaks before it can consume them. If its preferred placement would
  violate a grant, try a placement that preserves the grants or shorten
  the run under the existing partial-write contract. The D8 allocator
  takes each four-block node from an end of a supplied run so the node
  unit count falls by exactly one. Count a data block as costing up to
  one unit unless the allocator has segregated it into a remainder. The
  same ledger covers all tags on the writer and all allocation paths,
  including trim, roots and reaping. The mount lock still protects its
  private FREE index. Keep housekeeping/promotion separately funded and
  detached from the ordinary batch's guarantees.
  [FREE index and fit checks](../../kernel/src/fs/breenfs/space.rs#L282)
- Reserve against available blocks *and* units for the active batch and the
  outstanding frozen batch. Use checked arithmetic. Protect the v1
  `global_reserve` from allocating operations, including overwrite rename,
  as the present calls do. Unlink and rmdir may use the freeing reserve.
  A maintenance slice that depends on later PENDING reuse can run only
  when the actual promotion has made the space available. The worker
  provisions room to promote and certify further FREE before foreground
  reservations exhaust it. `statfs` publishes the installed total and
  availability with outstanding charges and the reserve deducted once.
  [Current namespace reservation policy](../../kernel/src/fs/breenfs/vfs.rs#L2609)
- A counter grant covers resource exhaustion. Admission also checks
  representability. Validate the v1 name, collision-bucket byte limit,
  cookie, link and inode counters, including scheduled changes to the same
  bucket or inode. The geometry certificate carries an upper bound on the
  successor SPACE topology including already funded growth. Refresh it on
  install or under a worker barrier. It also carries root split headroom
  at the maximum permitted height and refcount headroom against the shared
  copy budget. In a root of level below 7, charge every potentially growing
  point edit as one child addition once that root reaches level 7. A split
  starts a two-child root, so advance a conservative height/headroom cursor
  with `RootGrowth`'s rule. A point-level bound on logical allocations is
  insufficient when a height-7 root could split. For refcounts, certify an
  upper bound on the highest installed count plus every accepted but
  unsettled outgoing increment. The worker can maintain a conservative
  high-water bound and refresh it off the foreground path. Snapshot
  barriers share that bound. If the bounds cannot certify the next edit,
  close the admission prefix before the request, and let the worker
  validate the exact candidate against the prepared prefix in a private
  attempt. Admit the candidate only after the worker has secured its
  complete shape, SPACE closure and workspace grant. Otherwise report the
  existing limit/error before visibility. A fully funded request retains
  its certificate or exact prepared materialization through freeze.
  Do not make a speculative `2n + h` grant from a stale installed node
  count or rely on a tree walk after admission to find spare resources.
  PR 2 must verify that the v1 closure calculation covers the actual
  allocation stream, including growth, retired private nodes and PENDING
  merges, before enabling the counter-only path. The exact-preparation
  path is the safety fallback for an uncertified shape, with validation
  on the worker and the caller outside exclusion. If a sort schedule
  cannot keep a certificate, retain the verified edit order for that
  batch. Use the exact path when the installed topology and the current
  shape envelope yield no proven upper bound on the closure's node units. [Height and edit planning](../../kernel/src/fs/breenfs/btree.rs#L843)
- A create/mkdir/symlink consumes one ID from the applicable ROOT's
  monotonic `next_inode` high-water mark. The grant is one of that root's
  remaining representable IDs. Assign it with the enqueue, using the v1
  tag scheme and the current tagged upper limit. A failed provisional
  reserve returns the ticket. Once admitted, even create-then-remove
  advances the checkpoint's ROOT mark, and a deletion never returns that
  number to circulation. Return an unused inode ticket on prepublication
  rollback only. Open VNodes carry an incarnation identity and a separate
  pin. The worker fills the v1 birth generation from the assigned checkpoint
  and reconciles the same identity on install.
  [Current ID allocation](../../kernel/src/fs/breenfs/ops.rs#L1944)
- A refused conservative disk or unit grant takes the ordered exact path
  below. That path returns ENOSPC if the existing allocation policy still
  refuses the operation. A configured quota check charges its owner and
  decides EDQUOT at the same boundary, including any owner transfer,
  before changing the overlay. Return unused quota
  estimates at settlement. Actual charges follow the installed resource
  and open-orphan ownership until release. DEV-39(2) code-fit detail.
  BreenFS v1 has no quota ledger and uses EMLINK for representational
  inode/cookie/link exhaustion. Keep that errno and an inactive quota
  check on v1 rather than mapping those errors to EDQUOT or adding a
  quota format. Bucket overflow still returns ENOSPC.
  [Present syscall error mapping](../../kernel/src/fs/breenfs/vfs.rs#L8415)

### Near-full volumes (DEV-207)

At FS root level 3 (main's `fs_height`), a clean v1 create or mkdir with
no orphan-growth charge and a non-private root prices
`2 × 3 × 4 + 2 + 1 = 27` FS nodes.
For a one-node, level-0 SPACE tree, main adds two SPACE nodes, for
116 blocks total. D8 needs 640 blocks before SPACE, or 648 with the
same SPACE charge. With 128 contiguous blocks (512 KiB) above the global
reserve, no outstanding grants and no eligible promotion, main's grant
fits and D8's fails. This is a reservation calculation for those inputs.
D8's rename has a 2,304-block (9 MiB) FS charge before SPACE. A pressure
retry cannot reduce a singleton's charge on the same certified geometry.
[Current create and mkdir reservation](../../kernel/src/fs/breenfs/vfs.rs#L2610)
[SPACE estimate and global reserve](../../kernel/src/fs/breenfs/reserve.rs#L52)
[Current pressure retry](../../kernel/src/fs/breenfs/vfs.rs#L4608)

When blocks or complete node units cannot fund the conservative grant,
close admission and ask the worker to drain the preceding queue in order.
Wait with the mount and overlay locks released. Keep admission closed
until the exact caller has run the existing foreground reservation,
prepare, plan and apply under the mount lock. V1 has no quota ledger.
The exact path uses the same grant and error mapping as the current
foreground operation, including its existing pressure retry and reserve
policy. Its grant remains separate from the queue's worker workspace.

PR 2's fixed-state create oracle uses 128 blocks of available headroom for
the exact leg. On its empty image the certificate gives a level-0, one-node
SPACE tree. Create costs 160 FS nodes and
`min(213,027 × (0 + 1), 2 × 1 + 0) = 2` SPACE nodes. The threshold is
`4 × (160 + 2) = 648` blocks, so 649 takes the fast
path. A second create must drain that queued prefix before entering the
exact path. The existing near-full accounting fixture still checks v1's
116-block price.

### Custody and return

Provisional name, inode, pin, receipt, record and workspace capacity is
taken before publication. A refusal returns all of it without burning
an inode number or sequence. The queue owns the accepted grant. The
detached attempt can consume only its funded units. It owns tentative
addresses while readers continue to use the overlay. On a restart the
attempt returns those tentative addresses to its starting allocator and
the logical grant stays with the sealed batch. After successful prepare
and SPACE settlement, return the slack in a single ledger update,
retaining the actual allocation charge and the independent service debt.
Installation swaps the allocator counts and retires the matching
generation's charges together, with no interval that charges an installed
allocation twice. A retirement or crash leaves the normal v1 quarantine.
A logical deletion creates no immediately free blocks. An install records
the amount released to PENDING and the later eligible promotion earns
back units, subject to generation pins. A worker or syscall releasing
credit wakes pressure waiters after dropping its locks.
[Existing retire/release distinction](../../kernel/src/fs/breenfs/reserve.rs)
[Pin-aware reuse rule](../fs/breenfs-format.md#25-transactions-commit-and-recovery)

A surviving hard link needs no orphan debt. On the last link, split out the
range cut and ORPHAN/TRIM cleanup from that edit's credit. Transfer it to
the orphan identity until the last open/map pin drains and the cleanup
installs. When orphan cleanup moves to a later generation, keep its
maintenance credit intact and use the service envelope for any additional
SPACE topology charge before accepting other work. An empty directory is
removed whole in its namespace transaction, since v1 forbids a zero-link
directory orphan. No new OP/ORPHAN kind is written.

PR 4 stages the live final-close wake and keeps v1 mount recovery on
main's path. DEV-223 assigns the recovery design to D10. Live grants
are lost on a crash, and v1 records carry no producer identity. D10
must derive the hold from bounded ORPHAN and TRIM cleanup publications,
price retained copies as debt when a snapshot or clone changes the
cost, and determine the safe floor for checkpoints that release space.
It also owns the funded-first recovery order and the checker or
bootstrap decision for the exhausted and fragmented v1 images
(ledger line 762 and #3511).

## Live view and operation semantics

The writable mount publishes one versioned view. It holds a pinned immutable
installed checkpoint, the sealed prefix and the open suffix. A snapshot of
the view has a base generation, an installed sequence, a visible sequence
and immutable overlay roots for that interval. The slots in a published
snapshot are never rewritten in place. Retired snapshots keep their
checkpoint and page references until readers drop them. Hold the existing
device generation pin for each published base for the life of its view
and any detached reader. Acquire the next base's pin before publishing
that view. A read-only observer on a separate mount follows the device's
published checkpoint as it does today.

Use root identity including attachment incarnation, local inode and, where
applicable, inode incarnation in the keys. Maintain:

- A name index keyed by `(root, parent, name bytes)` with a binding
  (child, kind, cookie) or whiteout. Keep directory size, next cookie,
  link count, parent, change versions and provisional bucket deltas in the
  inode/directory overlay. Track bucket byte totals for v1 encoding.
- A cookie index keyed by `(root, parent, cookie)` with a binding or
  tombstone for each changed DIR_INDEX item. For a base name whose cookie
  is missing, the name whiteout also suppresses its old index entry.
  The worker resolves and checks its cookie with today’s v1 directory
  scan before emitting the delete. A base record is suppressed only
  if its exact name is superseded and its cookie comes from the older
  view. A reused name has a new binding and cookie.
- An inode index with metadata post-images, deletion tombstones,
  provisional identity for births, symlink payloads, and separate
  open-orphan state. For data, retain page versions and EOF/extent-mask
  boundaries in the existing cache's generation accounting. A directory
  name and the inode it names come from the same view. Published metadata
  may be shared by all hard-link names. Store the latest modification
  sequence per inode and an attachment/namespace version for name caches.

Stage fallible memory, names, vnode and fd preparation, policy inputs and
cold reads before the publish step. A cold lookup pins the view, fetches
outside overlay exclusion, then revalidates the versions it read, including
absence and cache misses. A waiter never holds provisional credits or the
overlay lock while it parks. In the publish step verify attachment, freeze
status and all expected names, credentials-derived checks and attributes
against that view, take credits, and link the complete overlay delta,
intent and pin changes at one sequence. Neither tree materialization nor
allocation occurs in this step. Retry when input versions turn stale. A
prepared fd is installed through pre-reserved capacity. If creation would
fail its open callback, publish neither the name nor the fd. Existing
read-only, covered-mount, sticky, ownership, type, and cross-root policies
apply to the same identities and versions. [Create-open and VFS checks](../../kernel/src/fs/breenfs/vfs.rs#L7139)
[Name walk](../../kernel/src/fs/namei.rs#L503)

| Reader | Lookup order and consistency |
| --- | --- |
| Path walk and permission checks | Consult the newest binding/whiteout, then the sealed prefix's overlay, then the pinned base. Dot is the same directory and dot-dot uses the effective parent. Follow symlinks through the effective INLINE target and the usual namei rules. The existing mount-cover checks still surround filesystem traversal. A warm positive or negative dentry can answer only if its parent incarnation and directory binding version match the pinned view. Results that straddle a rename revalidate their affected ancestor versions before reuse. |
| stat, lstat, fstat and permission attrs | Resolve the inode/incarnation in the same view, then prefer open overlay metadata, sealed overlay and base. Apply current touch and dirty-page accounting to that version, including EOF and `nblocks`. A resident attr snapshot needs the same inode and touch versions. Path stat honors name removal. Fstat through a retained pin can see link count zero and current orphan attributes. |
| readdir/getdents | Start with the effective directory and dot/dot-dot. Merge the base DIR_INDEX range with sealed and open cookie deltas in ascending cookie order. Skip masked entries and emit the winning binding once. Resume at the last accepted cookie + 1, preserve surviving cookies and allocate a fresh destination cookie on rename. Pin one view for a getdents call and use the next call's view with the saved cookie. No whole-directory copy is required. |
| open/lookup_open | Resolve from the same effective name and inode as path walk. An ordinary open or cache-only open rechecks the identity and reserves its pin before committing the result. A last unlink racing an open either sees the new pin or prevents the pathname open from taking it. A pinned vnode remains usable by its open description and mappings after name removal. Retain the current directory pin rules for rmdir. |
| readlink, xattr reads, data reads and mmap fills | First resolve the inode and its incarnation. Read symlink bytes or inode-associated overlay state before the base. Xattr reads take the effective inode and the view containing their write barrier. Data reads honor overlay EOF/extent masks and prefer the newest matching cache/dirty page version, then the older sealed pages, then verified extents of the pinned base. Zero fill requires a known hole or EOF. A fill returns a versioned result and rechecks it before publishing. |
| fsync, fdatasync, syncfs, sync and sync-class mapping/data operations | Capture the appropriate accepted-sequence and dirty-page fence. An inode or file-description clean shortcut requires installed coverage of its last relevant edit, pending touches and map changes, including a new inode or a zero-link open inode. A dirty sync uses the existing mapped-page writeback fence and waits for the v1 generation covering the target. A mount-wide barrier includes the complete accepted prefix at its cut. |

Changes bump only affected name/directory and inode versions. Use those
versions on all cache shortcuts, including directory-open, cached negative,
and cached inode attribute paths. A fast return compares its version
before completing. Cache fills and physical eviction can run later. A
stale fill loses to the new version even if it finished I/O before install.
Queue handoff and apply leave the logical view intact. After installation
publish the next base and visible suffix in one swap, then retire exactly
the entries covered by the installed sequence. An older retire event must
never erase a newer post-image for the same key. Underlying decoded
nodes keep their v1 location/generation identity. [Current lookup and inode paths](../../kernel/src/fs/breenfs/vfs.rs#L6880)

### Namespace mutations and data integration

- **Create, mkdir and symlink.** Publish the new binding, assigned cookie
  and inode, parent's times and size, and parent link count or symlink
  payload as appropriate. Preserve setgid/default attributes, file type,
  and create-open's failure-before-name contract. Bind the vnode's
  incarnation before returning. A directory has an effective parent and
  nlink 2 as soon as it can be looked up.
- **Link and unlink.** Link adds a distinct binding and increments one
  inode's nlink. Reject directory links and resurrection of a zero-link
  source. Unlink removes only the selected name. Surviving links observe
  the decremented count, ctime and identical identity. Last unlink hides
  the name immediately, makes the inode accessible only through its
  existing pins and records the v1 ORPHAN change. Last close or unmap
  queues cleanup without allocating a new grant. Use the orphan's
  prefunded request slot or an intrusive ready flag to deliver that event.
  Cache-owned pins are released outside exclusion. Reclaim tests actual
  open and mapping lifetime, including events accepted after the prefix
  boundary. A last-close event after the cut belongs to the next prefix.
- **Rmdir.** Check effective emptiness and the existing busy-directory
  rule, invalidate the name and update the parent and subdirectory link
  count as one change. A stale vnode cache entry cannot reopen the
  removed directory. Reclaim the victim key range in that same v1
  checkpoint. A child create and rmdir can each win only in an order
  consistent with the tested emptiness.
- **Rename.** Precheck source and destination, type and emptiness, mounted
  or held directory policies, permissions, cookie overflow and collision
  capacity. Resolve the ancestry check against effective parent pointers
  and revalidate every ancestor read, including dot-dot through a pending
  move. Source removal, destination removal when present, destination
  insertion, timestamps, moved directory parent, and parent counts become
  visible together. The destination victim uses the same orphan or empty
  directory policy as the corresponding removal. Preserve no-replace,
  same-inode no-op, cross-root and unsupported exchange behavior.
  Consecutive renames or link and unlink through a different name use the
  latest effective inode and binding.
- **Setattr.** Check expected mode, ownership and times against the effective
  inode, then publish one inode update and ctime under the same sequence as
  permission invalidation. Existing hard-link aliases and open descriptions
  see the new attrs. A setattr after a write preserves that write's size,
  allocation and relevant timestamps. This is the v1 `SetAttr` shape.
  Truncate/resize is a separate VFS operation with its existing revocation
  and trim path. A shrink masks the tail before it can be consulted by a
  subsequent reader or write. Pending attrs, touches, resize and writes
  share the sequence discipline so an older inode replacement cannot
  restore a stale EOF, mode or time. [SetAttr and TRIM](../../kernel/src/fs/breenfs/ops.rs#L2743)
- **Write bridge.** A new vnode can accept a first, single-page write into
  the existing dirty cache before its create is materialized. The page
  starts as a hole verified by the overlay birth. Charge one data block
  and up to one four-block unit for fragmentation, at most three point
  edits (INODE and EXTENT plus a drain INODE), and one extra allocation
  head. The conservative bound is F = 120, C = 159,774, and
  `1 + 4 × (120 + S)` blocks, with no extra inode ID. Give the record
  the page version, size and times at publication and drain it after the
  birth in the same prefix or a successor. The existing dirty budget,
  data custody and mapped-page fences still apply. For general writes
  and resize, use the existing data/trim grants and ordering. If an
  operation depends on queued metadata the existing path cannot consume,
  hand the affected prefix and operation to the worker in order and wait
  for private materialization before publishing the new data mutation.
  This bridge does not require an fsync. A direct mutator cannot change
  installed state behind the overlay. Treat writeback, atime, resize,
  xattrs, snapshots, root-freeze, attach/detach and clean unmount as
  ordered producers or barriers through this handoff. Take a barrier
  for both roots where the current root operation requires it. Root
  freeze closes its admission gate before sampling the sequence and
  keeps the existing writable mapping policy. An operation with an
  unimplemented overlay dependency remains on the ordered bridge.
  [V1 data admission](../../kernel/src/fs/breenfs/vfs.rs#L2480)
  [Page-cache data and generation fences](e3-page-cache.md)

### Exclusion

The foreground metadata publish step takes the overlay lock alone. A
contended or cold read fetches from the pinned base outside that lock.
Under overlay exclusion run only bounded counter and pointer operations.
No callbacks, device I/O, dynamic allocation, cache locks, waits, generation
pin acquisition or reference destructors run there. Prepare and release
such resources outside it. For data mutations the existing file-cache
`io` gate can precede overlay publication. Prepare page state and any
page-tree change outside overlay exclusion under `io`, and publish a
versioned page handle and EOF with the logical edit. Reads and fills check
that page version under the existing cache protocol. Neither overlay
holder nor worker takes `io` in reverse. No page-cache inner lock nests with
the overlay lock. Logical cache invalidation happens at the version bump,
so physical cache work can follow outside it.

The worker takes the device PublishToken and MountLock at their existing
points, applying private COW edits under MountLock. It may briefly take
overlay exclusion innermost to seal or install metadata and settle credit.
Worker ordering is `PublishToken (if held) → MountLock → overlay`.
On a D8-active writable mount, path walk, stat, ordinary open and
create-open's foreground reads take no MountLock or PublishToken, on
cache hits or on misses. Under overlay exclusion they clone the published
view reference. A cold fallback walks the immutable base through that
reference, outside overlay exclusion, with its own read state. It does
not enter the legacy `passes()` path or read the worker's private tree.
Revalidation returns to the overlay lock. Stage open bookkeeping and
vnode/map resources outside it, then revalidate the binding and inode
incarnation and publish the open's inode pin under overlay exclusion.
Apply that same check to the cached-open path so a losing open cannot
pin the removed binding.

Register a device `GenerationPin` once per published base. At mount setup
and install, the publisher acquires it while MountLock protects selection
of the durable generation, before swapping the view and outside overlay
exclusion. The worker funds room for the successor's registration before
v1 publication. The snapshot owns that pin through its base reference.
A reader clones the view rather than calling `DeviceMounts::pin()`; this
keeps the existing pin-registration precondition at vfs.rs:597 while
removing the lock from the reader. A retired view can drop its base pin
only after its last reference is dropped, outside both locks. Legacy
read-only mounts continue to use their device-published pin path. Wake
delivery and destruction of old views run after release. Existing
MountLock/page-cache lock edges remain in E3 order.
[Existing device and publication locks](../../kernel/src/fs/breenfs/vfs.rs#L516)
[Generation-pin precondition](../../kernel/src/fs/breenfs/vfs.rs#L597)
[E3 lock order](e3-page-cache.md#15-locks-and-lock-order)

## Queue, scheduling and worker memory

One mount-wide FIFO sequence orders all accepted logical edits and
barriers. Each immutable record carries its root identity, stable IDs
and cookies, operation timestamp, preconditions already checked, affected
key or key-range actions, optional pinned payload, and single-owner credit.
A last-link and its optional later cleanup are distinct ordered actions.
No worker callback rechecks access policy or consults current wall time.
Keep one sealed prefix and one open suffix, with both bounded. Seal
when the existing age, dirty or pressure policy fires, the next record
would exceed the work limit, or a barrier asks to drain. Put real pressure
on admission and wake a worker when a seal becomes possible, with one
epoch signal per transition. A sync fence has its own preallocated receipt
slot or generation wait fallback. It consumes no record credit and can
force a short batch.

1. Under the overlay lock, detach the largest allowed consecutive prefix
   through the requested cut, or the batch cap if it is earlier. A
   requested sync through a later sequence stays pending across successive
   prefixes. Capture the accepted intents, credits, parent view, open
   state and dirty-page frontier. New edits append behind the cut and
   continue to see its overlay. At most one prefix can own the next v1
   publication. Until the applied prefix is frozen, only the worker
   uses its private tree roots.
2. Lower records in sequence order against the base and the prefix's
   logical changes. Resolve base directory cookies, hash collisions,
   expected preimages and data/orphan dependencies here. Keep each
   syscall's complete effect in the same batch. Within a barrier-delimited
   interval, collect final point edits by `(root, Key)` and sort by root
   and increasing key. Keep operations in original order for overlapping
   ranges, EXTENT ownership deltas and any dependency whose net effect
   cannot be proven from the ordered logical plan. Fold repeated point
   keys only after deriving their final image and the equivalent reference
   changes from that plan. A canceled create still burns its ID and
   cookie. A range cut, snapshot, truncate/page fence or sync cut closes
   a sort interval where a later edit relies on its result. Rearrangement
   must fit the certified structural envelope. Use the verified
   sequence order if rearrangement could overflow or grow an extra level.
3. Plan and apply against the worker's private COW tree under MountLock.
   Descend sorted keys with the actual current fences. Keep the first
   private leaf and ancestor copies in the transaction and reuse them
   for subsequent edits to those paths. Changes to a split fence
   re-route the next key. Refcount heads aggregate by extent, the SPACE
   tree settles the funded work, and encoding uses the final reachable
   image once per node. Preserve v1 generation freeze after the queued
   prefix's FS-tree apply. The existing freeze captures the private
   roots and pages for v1 preparation/publication. Settle and encode out
   of foreground exclusion as in the current path. A contiguous key
   run may use bounded plan/apply shares under MountLock with the
   same private transaction. A plan that misses a decoded node stages
   the fetch with the base pinned and resumes under MountLock after I/O.
   Foreground readers never help replay it.
   [Fallible plan and apply boundary](../../kernel/src/fs/breenfs/ops.rs#L1103)
   [Current freeze](../../kernel/src/fs/breenfs/vfs.rs#L5290)
4. After durable install, publish the base pair, retire the installed
   grants and overlay prefix, wake completed receipts, and schedule
   any newer work. Keep old-view identities and pages alive through
   their existing reader pins. Both allocation and logical apply
   remain private until installation, even when the worker prepared
   only part of the read-visible prefix.

### DEV-203 reservation and restart

At writable mount, take protected backing for **one maximum sealed
batch's** retry, including its generation-freeze and publication headers,
tree apply, settlement and node encoding. Use a RAM-relative per-mount
cap with a floor for the maximum supported certified singleton and a
ceiling charged against the system-wide filesystem reservation pool.
Acquire actual allocator backing for the cap. An accounting promise
cannot make a refused heap request complete. If the mount cannot provision
its cap, it keeps the v1 writer with D8 inactive. Cap selection and exact
allocation sizes are part of PR 2's implementation and must be checked on
both architectures.

Price the batch at append. The bound sums retained intent and payload
metadata, sort actions and index, decoded nodes and encodings
(`16,384 × (F + S)` for encodings), planner copies, staged-write shells
(`(3 × 7 + 4) × P` for point planning), split/sibling spare vectors and
their slots, REF/count/allocated map entries, and FREE/DEAD/PENDING
restart deltas. Derive all remaining byte terms from checked allocator
layouts and bucket/page maxima, including allocator rounding and index
growth. Count worst-case range boundary entries, old/new PENDING coalesces,
and device/cache publication staging within the reservation. Charge page
frames separately against the existing dirty budget and retain immutable
handles through the cut. Use the same bounded index changes in the normal
attempt and protected retry. Keep separately budgeted promotion and reap
slices outside an ordinary namespace batch.
[Current restart copy](../../kernel/src/fs/breenfs/txn.rs#L520)
[V1 parked generation](../../kernel/src/fs/breenfs/vfs.rs#L5735)

### Persistent index credits (DEV-211)

The PR 2 worker moves the physical allocator indexes from the frozen
seed into its private attempt. DEV-39(2) implementation detail. It logs
sparse inverse changes in place because the foreground fork allocates
synthetic addresses and never reads those physical indexes. Both FREE
orderings use the same journal entry for each removal and replacement,
including split remainders. DEAD records inserted addresses. PENDING
coalesces only within the attempt's generation, whose entire record is
discarded on rollback. Promotion, reaping and trim service retain their
independent v1 admission. The worker defers those slices on the staged path.
An optimistic failure restores the indexes and their scalar cursors.
Install carries the same index storage forward and releases the journal
and unused index spares. No restart copies the installed allocator maps.

Admission allocates individual layout-class loans on the normal heap.
Index directory growth, touched chunks, continuing ROOT records and
shared freeze headers take those loans. Each slot remembers its original
layout, so freeing or resizing an installed allocation returns the
correct backing. Dropping a batch returns its unconsumed slots without
waiting for installed objects. A successor has separately funded custody.
The staged mode prices at most one certified create or one page-write
slice in an open generation. It reserves both FREE orderings for up to
two remainder inserts per address, including replacement directory room,
and reserves the PENDING and DEAD updates and single-ROOT continuation
separately. Directory growth is funded from the initial SPACE leaf's
maximum slot count plus both funded batches' possible additions. Production
activation stays disabled pending the activation preconditions below.

The protected workspace owns temporary buffers, including the journal,
planning, node encodings and write submission. The floor covers eight
node-sized buffers per address in the 162-node certified envelope. The
per-mount target is RAM/64 between that floor and 32 MiB, under a combined
RAM/8 workspace budget. Protected publication uses the existing ordered
uncached write path, so optional cache copies cannot keep the workspace
past install. Each funded attempt checks the arena's complete return
after its buffers and headers leave scope. The host fixture observes the
check after each of two installs with the normal heap refusing and reads
both writes back from the cold checkpoint.

A parked generation's legacy reclaim gate returns ENOMEM even before
allocation. Protected retry bypasses that wait. Its first storage calls
would otherwise allocate the device's admission queue (if absent), the
write group callback and hold group, then the prepared commit slot. The
device queue is retained and takes an admission loan. The group and
slot are temporary. Retained successor replay state takes the successor's
own credit before the next freeze.

Seal before exceeding the protected bound. If a singleton cannot be
certified from its worst-case shape, the private worker preflight may
certify a smaller exact bound before publication. If even that cannot
fit, fail at the syscall with ENOSPC under DEV-203's sizing rule. ENOMEM
while staging the foreground's own record or provisional resources
still fails before visibility. Keep backing for the sealed retry and
room to admit a bounded successor distinct from the protected pool.
Ordinary writers and admissions waiting on pressure never draw on the
protected backing.

On worker ENOMEM, retain the exact sealed sequence, visible overlay and
receipts. Discard or undo only the private attempt, restore its allocator
custody, and retry that same batch from the same base using the protected
pool. If the refusal occurs before the v1 generation freeze, the **logical
batch** is already frozen. If it occurs in v1 preparation, leave the
generation frozen with the same logical batch and receivers. No splitting,
reversing or paying a prefix on failure. A reserved workspace also includes
the finalization needed to return the pool, so there is no wait for memory
held by a blocked writer. New suffix edits can proceed within their own
caps. The next prefix cannot overtake this one. Protected retry may still
receive a genuine v1 I/O or corruption failure, reported by the existing
failed-mount and writeback-error paths. ENOSPC or an accounting-induced
ENOMEM on the protected apply is a defect. Fail closed, keep the accepted
state accounted for, report EIO through durability requests, and never
pretend that an edit rolled back successfully. [DEV-183 and D2 retry](phase3-d2-foreground-edits.md#d2-split-after-dev-183)
[DEV-202 and D3 workspace rationale](phase3-d3-intent-log.md#foreground-view-and-workers)

## V1 durability and recovery cuts

A sync target is satisfied by installing a v1 generation whose sequence
covers that target and whose data fence covers all pages it promised.
A clean descriptor can return once its own required sequence and change
stamps are covered. For dirty data, capture the sync target after the
mapped-page fence or extend it to cover the resulting writeback sequence.
Generation receipts keep the current v1 whole-prefix semantics. A later
prefix cannot publish ahead of an earlier one, including when the earlier
one was parked for memory. A mounted reader always sees the latest
admitted state. No successful admission is canceled during worker
failure or restart. An irrecoverable v1 device error goes through the
existing EIO and read-only failure semantics. Preserve the overlay for
coherent live reads where the underlying metadata remains readable, and
report read I/O errors explicitly where it does not.
[Current sync clean shortcut](../../kernel/src/fs/breenfs/vfs.rs#L6111)
[V1 commit and recovery contract](../fs/breenfs-format.md#25-transactions-commit-and-recovery)

| Cut | Live visibility and receipts | Recovery |
| --- | --- | --- |
| Before overlay publish | Old complete view. Failure can still be returned for this operation. | Last recoverable v1 checkpoint. |
| After accept, at seal, during sorted apply or ENOMEM retry | Complete new view with all earlier accepts. Receipts for this prefix remain pending. | Old checkpoint. Accepted asynchronous edits may be lost under the same v1 rule as foreground edits in an uncommitted transaction. |
| Irrecoverable read or checksum error during private apply, before v1 freeze | The originating syscall may already have returned success. Credits cannot prevent the error. Failure notification and treatment of the live overlay await the DEV-205 ruling below. | The failed prefix has written no new slot. Recovery can use the previous checkpoint if readable. |
| During COW/data writes or after the first flush before either slot write | Overlay still supplies the complete new view. No receipt succeeds. | Old checkpoint. The new nodes and pages are unreachable from a durable slot. The two-generation reuse and reader-pin rules protect previous roots. |
| Between A/B slot writes or before the final flush completes | Same live view and pending receipts. | Either checkpoint, depending on which valid slot reached stable storage. A valid new slot can only refer to nodes and data covered by the first flush. All edits in the prefix recover together or none do. |
| After final flush but before in-memory install and receipt wake | Overlay still covers the same prefix. Receipts may still wait. | The new checkpoint is durable. No part of its prefix can disappear on remount. |
| During and after install | Base and residual overlay switch together. Old readers finish with pins. Later edits and receipts stay pending until their covered generation installs. | Recover the new prefix or a subsequent valid prefix. Any inode left open-unlinked has an ORPHAN item and is reclaimed once the crashed processes' pins have disappeared. |

The proof hinges on two monotonic frontiers. A reader pins a view that
contains exactly one installed prefix plus its admitted suffix. At install,
the new base represents all effects of the retired sequence interval,
including high-water marks and any still-live orphan. Retiring that prefix
therefore cannot remove a result a live reader would otherwise see. A
successful sync receipt follows final flush and installation, so the
recoverable frontier is never behind an acknowledged sync. A namespace
change and its inode effects share one sequence and one checkpoint. A
later acknowledged write cannot outrun the birth or name operation it
depended on. The crash cut oracle should verify exact names, attrs, data,
cookies, inode IDs and reference ownership for both frontiers.
[Two device flushes and slot publication](../../kernel/src/fs/breenfs/commit.rs#L695)

### Post-visibility apply errors — coordinator decision pending

Main's uncached `directory_cookie()` reads DIR_INDEX before the first
namespace edit. If that read or its checksum fails, unlink returns EIO
through `finish_metadata()` and `edited()` also latches the mount
read-only. D8 can publish the unlink's whiteout before its worker reads
the same leaf. Its caller has already returned success when that read
fails. The existing failed-mount code can signal sync errors and keep
the failed checkpoint out of the rings. An async caller that issues no
durability request cannot receive EIO for its completed unlink through
that path.
[Cookie read and edit ordering](../../kernel/src/fs/breenfs/ops.rs#L1836)
[Unlink and error return](../../kernel/src/fs/breenfs/vfs.rs#L4377)
[Main's failed-mount latch](../../kernel/src/fs/breenfs/vfs.rs#L2295)
[Sync and per-description error reporting](../../kernel/src/fs/breenfs/vfs.rs#L6111)

DEV-205(4a) treats a failed apply after visibility as Critical. A ruling
must either keep the fallible work before visibility or explicitly
authorize a post-accept failure contract covering the latch, pending and
later receipts, affected descriptions, live reads and what recovery can
lose. Moving the materialization prerequisite changes a phase boundary
under DEV-39(2).

After that ruling, add a fixed DIR_INDEX miss with injected device EIO
and, separately, a bad checksum in the returned node buffer. Keep the
underlying image intact for recovery. Drive main's synchronous unlink
and the chosen D8 path with an older synced inode and a newer accepted
suffix. Assert the ruling's syscall and fence outcomes, the live name
and open-inode identities, and that the prior synced state survives
recovery. Record which sequence any reported error covers. This case
holds implementation enablement pending the ruling.

## D3 after D8

D3 can encode the accepted logical edit as its intent-log record. IDs,
cookies, times and the ordered semantic effects are already captured.
The future v2 append path will seal a consecutive prefix that fits the
ring and its protected workspace. It must make any prepared home extents
durable before the corresponding group, then append and flush the group
before acknowledging a v2 log receipt. Checkpointing uses D8's ordered
apply with durable groups as its input and carries the durable cursor in
the v2 roots/slots. Only checkpoint install retires the logical overlay.
Replay reconstructs it from durable groups and claims any prepared homes
before allocating COW blocks. v1 boot and recovery use the two-flush
checkpoint above, with no log or cursor fields. DEV-202 parks the D3
implementation. The faster log-only fsync forecast is outside the D8
prediction below. [D3 intents and recovery](phase3-d3-intent-log.md)

## Implementation split and check-first oracles

Implementation starts after the coordinator rules on this design. Put
each behavior check in its own first commit and drive the affected
production path with a fixed state or interleaving. Record the red result
on the old path and run the reached checks once on the final code state.
DEV-30 excludes effort suites.

For the reader oracle in PR 3, hold the worker's MountLock after a prefix
has been sealed and before its private apply finishes. Run pathname lookup,
stat and open both from warm metadata and with a forced base-node miss.
Require each read to finish with the expected inode incarnation, attributes
or open pin before releasing the worker. Force the miss with the named
checkpoint node evicted from the cache and let the fixture's device reads
complete independently. Assert that the reader's counts of MountLock
attempts and generation pin registrations equal `(0, 0)`. In a
separate ordering of the same fixture, pause a reader after acquiring its
view, install a replacement, and advance reuse eligibility. The old base
must remain pinned until that reader drops the view. An open racing the
replacement must revalidate the binding before taking its inode pin.
Current lookup and open enter `passes()`; a stat cache miss enters it
through `read_attr_snapshot()`. `passes()` first takes `foreground_lock()`,
so those old paths fail the lock-attempt assertion before reading the
tree. [Lookup, open and stat](../../kernel/src/fs/breenfs/vfs.rs#L6892)
[Read passes and pinning](../../kernel/src/fs/breenfs/vfs.rs#L3941)

| PR | Scope | First check and evidence |
| --- | --- | --- |
| 1 | This design and the D7 plan | Review the credit derivation, live-view/sync cuts and ratio arithmetic. Documentation only. |
| 2 | Grant ledger, structural certificates, range cut and protected bounded worker workspace. Host paths. | Drive a fixed fragmented FREE map with more blocks than the grant requires and too few complete units, then admit a competing allocator. The old block-only grant succeeds and cannot fund the edit. Assert refusal before publish and exact return on a prepared restart. Through the production tree store, cut a multi-leaf inode range containing xattrs and extents on a shared tree. Count addresses and heads against the tables and compare surviving keys and refs, including DEAD. Exercise the SPACE closure on a split/merge-heavy small tree and shared clone with retirements and PENDING coalesces. Force both the optimistic refusal and the normal allocator's refusal while protected retry completes the exact batch. |
| 3 | BreenFS backend readers, ordered queue and freeze/install handoff (DEV-216). Production admission stays disabled. | At the BreenFS boundary, exercise held-worker lookup/stat/open, open racing a replacement, prefix install with a retained old view and a saved directory cookie, create-open refusal, warm-create work counts, and DEV-207's worker checksum latch. Reject a duplicate against the queued name without draining its record or consuming an inode ID. |
| 3b | Shared VFS reader-view contract after S1, before activation | Cold namei obtains binding and attributes from one view and revalidates ancestors. Getdents reads dot, dot-dot and the entries from one directory view. Use the deferred syscall-level witness, and check unchanged per-call work for viewless stat, walk, open and getdents, with the all-rows pair. |
| 4 | BreenFS namespace mutators, final-close wake, ordered exact producers and shared live funding. Admission stays disabled under DEV-223. | Drive link, overwrite rename, last unlink, first-page write, setattr and rmdir racing child creation. Check attrs, inode identity, retained bytes, link counts, cookies and final-close settlement. Hold competing allocation pressure through checkpoint and reopen. |
| 5 | Leaf-run grouping and bounded worker tuning within the proven credit envelope | Drive grouped versus sequential production apply over the same fixed interleaved multi-directory edits, including a split, a same-key overwrite and a barrier. Verify identical observable checkpoint state and counts for full descents, copied paths, encodes and queue/credit settlements. The old per-operation planning does more full descents. Price admission stalls and deferred work with a matched pair only when authorized by that implementation brief. |

DEV-39(2) design details. V1 needs a name whiteout when the old directory
cookie is uncached because DIR_ENTRY does not store it. The worker can
recover that cookie from the original DIR_INDEX instead of introducing a
format field or requiring a foreground scan. The protected retry uses a
frozen logical prefix before the existing generation freeze because
DEV-205 places tree apply before that freeze. V1's absent quota ledger and
existing EMLINK behavior are accounted for in admission. The separate
write bridge is needed because D7's create row times a write and close,
while existing writes expect a materialized inode. Readers retain the
published view's generation pin because registering a fresh pin on a
writable mount requires MountLock and DEV-205 places foreground reads
outside that lock.

PR 3 implementation details (DEV-39(2), DEV-216). Each queue slot carries
one immutable edit with parent and inode post-images, so readers can
check at most two records for the name, inode or cookie before walking
the pinned base. The queue holds credits separately from the reader's
reference to the edit, so a long directory read cannot hold a settled
batch's funding. A non-last unlink uses the same four point-edit envelope
as link because it changes the binding, index, parent and surviving inode
and leaves no orphan. The existing one-leaf certificate must have room
for two envelopes to admit a suffix before the preceding install. The
staged exact path drains the queue before using the legacy transaction
for readers and writers, because PR 4 owns the ordered exact producer
bridge and coherence with live data and cache custody.
Tagged readers use the existing tree selection and tagged edits use ordered
exact admission because the staged funding certificate covers one untagged
root. Queued booted-root edits advance the epoch at append because that is
the visibility cut, with ROOT_FREEZE taking the existing MountLock-to-overlay
order so its flag transition cannot split final admission.
For the staged path, fsync waits for queued namespace work at the mount
barrier because per-inode admission fences depend on those producers.

Under DEV-217(1), the overlay's VNode table also interns locked opens
because a reader must keep the same VNode and cache across the ordered
exact transition without taking MountLock. On an overlay mount, the
transaction's per-inode state identifies an attached open by its touch
record. Only the VNode table holds the registry's weak pointer. Last
close removes that pointer immediately and the existing notification
path settles an attached open-inode entry. The retained cache index has
separate exclusion so a deferred reopen can reuse pages left by a
locked open of the same incarnation. E3 section 15 records the order.

DEV-217(2) ties deferred admission to a compile-time shared-space funding
flag. PR 4 shares reservation and retirement between the queue and exact
producers through install and protected retry. Its oracle accepts a create
under fixed competing allocation pressure and checks durable visibility
after reopen. `SHARED_SPACE_FUNDING` is true. `DEFERRED_ADMISSION` and
`RECOVERY_SPACE_CONTRACT` are false. A compile-time assertion requires
both funding and the recovery contract before deferred admission can
be enabled (DEV-223).

The one-leaf certificate covers a non-directory overwrite with both
binding post-images in one record. The worker applies it through the
existing v1 rename operation. Directory moves take ordered exact
admission so the existing ancestor walk and its error semantics remain
in one place.

On a create-open, a provisional slot owns the name and next inode
through descriptor preparation. A refusal leaves the visible sequence,
name and inode unchanged. A birth is assigned to the generation of its
queue slot, so admission rechecks whether a seal advanced that generation
even if the seal preserved the visible sequence. The next base's pin and
storage are reserved before the checkpoint publishes. Installation
replaces the base and retires the matching sealed sequence in one overlay
section, and old base references leave after exclusion.

The initial counter certificate covers a singleton create with exclusive
leaf roots and enough verified SPACE leaf room. The growing shared-tree
fixture uses exact preparation because its installed one-node SPACE
geometry prices two nodes while settlement allocates three.

### PR 4 implementation details

- The queue owns its block grant on the legacy reservation ledger. The
  worker borrows the edit and its memory backing, and installation releases
  the grant under mount and overlay exclusion. This makes an outstanding
  queued grant part of ordinary reservation and statfs accounting.
- An ordinary write on an overlay mount takes the ordered gate before
  entering the file cache's exclusive I/O section and attaches the
  canonical open to the materialized inode. The deferred birth bridge
  can instead reserve a single page in its birth generation, with both
  disk charges held through install. This uses the one-slot batch as a
  combined birth and first-page record so an old reader keeps its original
  immutable view during the update.
- Exact rename drains the preceding records before resolving its source.
  Exact resize uses the same ordered handoff as ordinary write so it
  attaches the materialized VNode before taking the file cache I/O lock.
  Xattr, snapshot and staging mutations and mapped writeback also take
  the ordered gate when the overlay is present.
- Mapping I/O for a deferred birth waits for that birth's checkpoint
  before attaching the canonical open entry. The existing mapped
  writeback and close paths use this entry.
- The error check consults the queued inode effects and the file's
  pending data and touch state. A durable file with no covered changes
  can complete fsync after the overlay latch.
- The early rmdir check reads the effective directory size before the
  exact path. A previously accepted child is visible at that check
  without having to install it.

### Activation preconditions (DEV-223)

| Owner | Required before activation |
| --- | --- |
| D8 PR 3b | Land the shared VFS reader-view contract after S1. Demonstrate the syscall-level namei and getdents witness and verify viewless operations retain their per-call work. |
| D10 | Land the recovery space contract, including the block and node-unit hold, funded-first recovery and cap-edge checks. The checks cover a crash cut at the cap with mixed exact and deferred debt and the next operation's success, ordered fallback or ENOSPC as the contract specifies. Resolve the legacy v1 cuts before setting `RECOVERY_SPACE_CONTRACT`. |

The coordinator rules on activation after both preconditions land. PR 5
follows activation.

### Open live orphan funding decision (PR #3512)

The staged deferred last unlink and overwrite rename use the link
credit, and the singleton namespace certificate can be issued with
orphans present. V1 commit preparation reclaims closed orphans before
SPACE settlement. The certificate covers namespace edits but carries
no allowance for reclaiming a fragmented victim's extents, including
cleanup deferred until the last pin drops. The exact path includes
orphan work in its metadata estimate. The shared ledger protects
credits already charged to a producer and cannot supply this missing
charge.

PR #3512 is held in draft pending the DEV-39(2) decision in #3514.
DEV-223 assigns bounded cleanup and its certificate to D10. The
coordinator needs to rule on when deferred admission takes the live
cleanup grant, who holds it through final close, and which checkpoint
can spend it, or on staging last unlink and overwrite through ordered
exact admission until that contract lands. The activation lock keeps
the staged path disabled in production.

## Batch capacity and checkpoint pressure

Let `k` be the number of identical workload units in one batch (one
operation, or one create followed by its first-page bridge). Let `f`,
`c`, `d` and `u` be its FS nodes, summed SPACE changes, data blocks
and data-induced unit breaks. Use the conservative sum of SPACE changes
from the operation table and the bridge. For the fixed certified geometry
`(n, h)`, choose the largest `k` satisfying these limits:

- Blocks: `k × (4f + d) + 4S(kc; n, h) ≤ B`.
- Four-block units: `k × (f + u) + S(kc; n, h) ≤ U`.
- Worker workspace: `16,384 × (kf + S(kc; n, h)) + M(k) ≤ W`.

`B` and `U` are the batch's available block and node-unit budgets after
the applicable reserve, service debt and outstanding predecessor grants,
as priced in [Mount accounting](#mount-accounting-and-structural-limits).
`W` is the protected per-batch byte cap. `M(k)` is the remaining
protected workspace from the layout terms above. Apply the separate dirty
page and queue caps and structural checks as well. Use the same inequalities
with summed per-operation costs for a mixed batch. Only SPACE closure is
shared at append, even if the worker later reuses FS paths.

For example, take a certified `n = 64`, `h = 2`. For the rows below, a
singleton already saturates SPACE at `2 × 64 + 2 = 130` nodes. Each
create or mkdir adds 160 FS nodes, 640 blocks and 2.5 MiB of encodings.
Each create and bridge pair adds 280 FS nodes, 1,121 blocks, up to 281
four-block units and 4.375 MiB of encodings, plus one dirty page.
Unlink adds 296 FS nodes, 1,184 blocks and 4.625 MiB of encodings,
including its funded cleanup. The SPACE closure adds 520 blocks, 130
units and 2.03125 MiB of encodings once per batch.

| Block budget | Unit budget | Workspace cap | Create or mkdir | Create and bridge pairs | Unlink |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 64 MiB | 4,096 | 16 MiB | 5 | 3 | 3 |
| 64 MiB | 4,096 | 32 MiB | 11 | 6 | 6 |
| 8 MiB | 4,096 | 32 MiB | 2 | 1 | 1 |
| 64 MiB | 450 | 32 MiB | 2 | 1 | 1 |

These are upper limits with `M(k) = 0`. The fixture budgets illustrate
the calculation. PR 2 must supply the actual certified geometry, workspace
cap and full workspace price before treating any limit as attainable.

At the 32 MiB fixture cap, a sealed batch can encode at most 1,918 FS
nodes after SPACE. Checkpointing all 10,000 creates needs at least
`ceil(10,000/11) = 910` prefixes if counting only the create record. With
the bridge, the encoding bound alone requires
`ceil(10,000 × 280/1,918) = 1,460` prefixes, even when a seal falls
between the two syscalls. At 16 MiB those counts rise to 2,000 and 3,132.
These counts include the tail and exclude any additional splitting from
other work. A single caller can overlap one sealed prefix with admissions
to the open suffix. Once both are full, the next append waits for credit
released by worker settlement or install, and may have to wait through
the two-flush checkpoint. The timed loop can finish with a tail still in
flight. Its actual pressure cost is the sum of its wait times divided by
10,000. Count the waits alongside batch sizes and publication cadence when
measuring the implementation.

### Capacity fixtures

The fixtures use a saturated SPACE closure of 130 nodes and report the
maximum admitted work when counting encodings alone. Given 64 MiB of
space above the reserve and enough four-block units, doubling the
encoding budget from 16 to 32 MiB raises the limits for create, paired
create and first-page write, and unlink from (5, 3, 3) to (11, 6, 6).
With only 8 MiB of space or 450 units, disk or fragmentation wins instead.
The paired fixture includes the data block and its possible unit break.

```py
>>> def batch_capacity(fs_nodes, data_blocks, data_units, space, blocks, units, workspace):
...     by_blocks = (blocks - 4 * space) // (4 * fs_nodes + data_blocks)
...     by_units = (units - space) // (fs_nodes + data_units)
...     by_encodings = (workspace // 16_384 - space) // fs_nodes
...     return max(0, min(by_blocks, by_units, by_encodings))

```

```py
>>> def caps(blocks, units, workspace_mib):
...     return tuple(batch_capacity(f, d, d, 130, blocks, units, workspace_mib * 2**20)
...                  for f, d in ((160, 0), (280, 1), (296, 0)))
>>> caps(16384, 4096, 16)
(5, 3, 3)
>>> caps(16384, 4096, 32)
(11, 6, 6)
>>> caps(2048, 4096, 32)
(2, 1, 1)
>>> caps(16384, 450, 32)
(2, 1, 1)
>>> batch_capacity(160, 0, 0, 130, 1160, 290, 32 * 2**20)
1
>>> batch_capacity(160, 0, 0, 130, 1159, 290, 32 * 2**20)
0

```

## Predictions from D7

Use the paired DEV-196 Breenix median `B` and Linux median `L`. Scale
D7 phase time by `B/W_d7`, where `W_d7` is the instrumented per-file
wall time. Let `D` be the sum of candidate phase deductions and `R`
the part of those phases that remains, expressed in D7 units. Let `O`
be new foreground time (view acquisition and revalidation, overlay
lookup and update, queue handling, and worker interference outside
pressure waits). Let `T` be blocked time per file from credit pressure,
including time waiting for publication. Count a cost once, in `R`,
`O` or `T`. Keep the measured path walk, fd and payload costs. The model
is `(B − (B / W_d7) × (D − R) + O + T) / L`.

D7's admission spans include the create lookup, parent read and
permission check, and unlink's parent and victim reads. Its prepare
spans also contain staging reads. D8 still needs validated preimages.
D7 did not split required reads and checks from the work that moves.
Use `R = 0` as an optimistic edge and retain the full admission and
prepare spans as a second scenario. The mount-acquisition deduction is
conditional on the reader and foreground admission work-count checks.
The spans include scheduling effects, so count any remaining equivalent
wait in the replacement cost. The old replacement allowances of 1.25,
1.60, 1.10 and 0.20 µs were guesses. The model leaves replacement and
pressure time as explicit inputs.
[D7 phase attribution](phase3-d7-create-unlink.md#foreground-time-per-operation)
[Create admission reads](../../kernel/src/fs/breenfs/vfs.rs#L7149)
[Unlink admission reads](../../kernel/src/fs/breenfs/vfs.rs#L4349)

```py
>>> def admission_ratio(base, linux, measured, moved, retained, overlay, pressure):
...     return (base - base / measured * (moved - retained) + overlay + pressure) / linux

```

Check the sensitivity of the create bridge to remaining admission and
preparation costs and blocked time. One 10,000 µs wait over 10,000 files
adds 1 µs to the per-file average.

```py
>>> round(admission_ratio(25.6878, 4.1636, 28.0794, 20.1279, 0, 0, 0), 3)
1.747
>>> round(admission_ratio(25.6878, 4.1636, 28.0794, 20.1279, 8.2415, 0, 0), 3)
3.558
>>> round(admission_ratio(25.6878, 4.1636, 28.0794, 20.1279, 8.2415, 0, 10_000 / 10_000), 3)
3.798

```

| Row | Breenix / Linux reference | D8 arithmetic | Conditional ratio |
| --- | ---: | --- | ---: |
| `disk.create`, open improvement only | 25.6878 / 4.1636 µs/file | `W_d7 = 28.0794`. `D = 5.5913 + 1.4951 + 2.8128 + 3.2022 + 2.9874 + 0.2679 = 16.3567`. Keep the write cost. Scenarios use `R = 0` and `R = 7.0864`. | 2.576× or 4.133×, plus `(O+T)/4.1636` |
| `disk.create`, with fresh-file write bridge | 25.6878 / 4.1636 µs/file | `W_d7 = 28.0794`. `D = 6.5704 + 1.6711 + 3.2480 + 3.9273 + 4.3454 + 0.3657 = 20.1279`. Scenarios use `R = 0` and `R = 8.2415`. | 1.747× or 3.558×, plus `(O+T)/4.1636` |
| `disk.unlink` | 16.7502 / 2.6501 µs/file | `W_d7 = 17.5535`. `D = 3.0910 + 1.7877 + 3.8928 + 3.7528 + 1.3421 + 0.0165 = 13.8829`. Scenarios use `R = 0` and `R = 4.8787`. | 1.322× or 3.078×, plus `(O+T)/2.6501` |
| `disk.stat` | 1.6254 / 0.5300 µs/file | `W_d7 = 2.0440`. Credit the 0.3300 µs mount acquisition span and retain all other D7 phases. `R = 0`, `T = 0`. | 2.572× plus `O/0.5300` |
| `disk.fsync` | 1,753.232 / 545.406 µs/call | The timed loop has 32 fsync calls, with the write before each timer starts. Leave v1 writeback and two flushes in place. If the initial create's entire open edit pipeline lands inside the first sync, budget `13.1014/32 = 0.4094 µs/call`. `(1,753.232 + 0.4094) / 545.406`. D7 gives no breakdown of the per-sync worker or I/O time. | 3.215× |
| `disk.walk` | 2.193708 / 1.267893 ms/walk | `(2.193708 − 0 + 0) / 1.267893`. The numerator uses the enumeration timer only. D7's create/share table does not price directory-open or getdents for this row. Budget no net savings from merging overlay cookies. A 0.1 ms extra merge cost gives `2.293708 / 1.267893 = 1.81×`. | 1.730× |
| `compile.hello-object` | 13.594041 / 8.747291 ms/build | `(13.594041 − 0) / 8.747291`. D7 gives no timed operation count or sync attribution for this build. Re-estimate after tracing its own timed path. | 1.554× |

The first four denominators are D7's paired reference. Walk and
hello-object use the five receipts per guest in that same
`d2lock-after-20261202` sitting. Walk takes `metrics.walk_ns` and
hello-object takes `wall_ns`. D3 independently reports the build median.
[D7 reference and phase table](phase3-d7-create-unlink.md#rig-reference)
[D3 hello-object baseline](phase3-d3-intent-log.md#predictions-against-current-main)
[Timed fsync workload](../../userland/bbench/src/io_work.rs#L119)
[Rig call count](../../userland/bbench/rig.py#L795)

Even the optimistic create bridge and unlink scenarios leave those rows
above 1.2×. For an implementation forecast, fill in the full workspace
price and credit limits, then measure the retained reads, lock and
overlay work, admission waits and checkpoint cadence. Attribute sync or
walk savings from their own timed paths.

## Coordinator rulings (DEV-207)

RULING DEV-207 (D8 design: the two open findings on #3489 ruled; the design merges; D8 code is authorized after D9). Coordinator, Dec 2, 9:25 PM ET.

1. NEAR-FULL ADMISSION (line 714, finding 1). Earlier ENOSPC is not permitted. The near-full accounting fixture on main admits a 116-block create or mkdir grant with 128 blocks of headroom, and it stays green unchanged. Ruled: a pressure fallback.
   a. The fast path takes D8's conservative credits only while the mount-wide free counters, minus the credits already held by queued edits, cover the conservative worst case. That is one counter comparison, so it costs nothing on the common path.
   b. When they do not cover it, whether from disk pressure or from unit or quota pressure, the operation takes the ordered exact path. It drains the queue to the commit worker, then runs today's exact foreground admission, prepare, plan and apply under the mount lock. ENOSPC and EDQUOT are then decided exactly as on main.
   c. Credits are never borrowed from the protected checkpoint reservation (DEV-203).
   PR 2 adds a check-first fixture: at 128 blocks of headroom a create succeeds through the exact path, and at the fast-path threshold plus one block it takes the fast path.
2. POST-ACCEPT MEDIA FAILURE (line 714, finding 2). Ruled: a writeback-error contract for integrity failures only.
   a. The foreground keeps every read it already needs to return a syscall error: ENOENT, EEXIST, ENOTEMPTY, ENOTDIR, EISDIR, EXDEV, and the permission and loop checks. A read or checksum failure on those reads still returns EIO at the syscall, as on main.
   b. A read or checksum failure that the commit worker finds after the operation was accepted (a DIR_INDEX leaf, an extent node, an allocator block) is a media integrity failure. The worker:
      - latches the mount read-only, as main does;
      - records the error in the mount's error sequence;
      - makes fsync, fdatasync, syncfs and sync return EIO to every caller whose generation it covers, and makes every later mutating call return EROFS.
      The overlay stays the visible state until unmount. Nothing that was accepted is shown undone, and no torn state is installed.
   c. This contract never covers ENOSPC, EDQUOT or ENOMEM. Credits and DEV-203's protected retry keep those from arising after acceptance, and a reviewer treats any such path as Critical.
   d. Rationale: POSIX reports durability failures at fsync. Main already latches read-only on the same corruption. The only change is that the unlink itself returns 0 before the corruption is found, the same window v1 already has for a crash before commit.
   PR 3 adds a fixed-state check that injects a checksum failure into the worker's DIR_INDEX read after an accepted unlink. Expected: read-only latch, fsync returns EIO, later creates return EROFS, and the overlay lookup still returns ENOENT for the name.
3. MERGE. Append this ruling verbatim to docs/plans/phase3-d8-deferred-edits.md as a section "Coordinator rulings (DEV-207)". Mark #3489 ready and merge it with --match-head-commit. The change is docs only and is the coordinator's own text, so there is no further review round. Open Minors from the review go to #3490.
4. D8 CODE. This ruling is the ruling on the merged design (DEV-205(4a)). D8 PRs 2 to 5 are authorized in the plan's order, each check-first, Opus builder (the work is fault, allocation and refusal paths), with a Sol review. Lane S runs D8 PR 2 next, after D9. Each PR gets an acceptance boot of the disk rows. After the last PR, the all-rows pair runs on frozen detached trees (DEV-199(2)).
