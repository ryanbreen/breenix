# BreenFS fsync device writes over a sitting (DEV-264(3))

On the ARM64 QEMU rig, Breenix's `disk.fsync` device writes per sample rose
within one sitting while flushes stayed at 64 (two per fsync): 502 to 899.5 and
502.5 to 1,080.5 per 12-sample round in the DEV-263 refinement sittings. Code
reading and host replays of bbench's sample through production BreenFS name two
parts.

## 1. A leak: a closed file's release lost to install's refresh (fixed here)

bbench's fsync sample closes its file and then removes it. The final release of
the file's last VNode is queued (`NodePin::drop`) without waking the commit
worker, because the pin is neither orphaned nor dirty after the last fsync. The
removal's first foreground lock runs `materialize` for the last fsync's install.
Its refresh calls `prune_node` on the file, which had no VNode, no dirty pages
and no pending touch, so the NodeState was dropped. The unlink then saw the
inode still in the open-inode set and recorded its orphan as open. When
`retain_open` took the queued release, it found no NodeState and skipped the
event, so the inode stayed open in the set. Its orphan did not gain `work`, and
neither `reclaim_orphans` nor the one-ROOT bounded service reclaimed it before
the next mount. Each sample left 32 one-block data extents, their REF items, the
inode and its ORPHAN item. Each commit's SPACE edits then landed in more REF
leaves.

`prune_node` now keeps a NodeState whose inode the open-inode set still holds
with no VNode left. `retain_open` takes the release, marks the inode closed and
prunes it. The check is `tools/breenfs-host-tests/src/fsync_growth.rs`.

Host replay figures (32 timed fsyncs per sample; requests and 4 KiB blocks),
taken at d49482910, before section 2's placement change, with 1,500-byte
receipts:

| Volume | Code | Sample 1 | Later sample | ORPHANs left |
| --- | --- | ---: | ---: | ---: |
| 256 MiB fresh | origin/main 46cd12aa7 | 158 / 352 | 463 / 1,564 at 64 | 64 of 64 |
| 256 MiB fresh | this branch | 158 / 352 | 171 / 484 at 64 | 0 |
| rig root image (8 GiB), 10,000-file small-files rounds between | origin/main | 196 / 736 | 373 / 1,292 at fsync sample 60 | 60 of 60 |
| same | this branch | 196 / 736 | 245-267 / 824 at fsync samples 49-60 | 0 |

The fresh volume's 484 at sample 64 is its FS tree one level taller, from the
receipts the sitting keeps: one more node per fsync. The rig-image rows come from
a diagnostic replay on an APFS clone of the stamped `root.raw`, which is not
committed. The earlier rig sittings on main grew without levelling off, as this
leak does: rigfinish-20261204-a went from 491 to 1,423 writes per sample over
252 samples.

## 2. Nodes scattered by best fit (fixed here, in review round 2)

The #3575 review found device writes per sample still rising in both patched
halves of the sitting at d49482910: 539 to 681.5 and 487 to 629 from the first
round's median to the last. Section 1's leak fix did not cover this rise, and the
first version of this section misread it. It called it a settle over the first
five samples, from a 60-sample replay. The rig's halves kept rising for 252
samples.

**Cause.** Design 2.5 placed each node in the smallest free range that fits,
lowest address first. File data follows its own goal, and the small-files rounds
create and remove 10,000 files at a time, so the churn leaves exact 4-block holes
in more and more parts of the volume. Best fit takes those holes wherever they
are. One commit's copied nodes then land in different regions, each copy and its
release edit the SPACE leaf covering that region, and each SPACE leaf copied is
one more node to place. A replay of the sitting's rounds on a clone of the rig's
root image (12 fsync samples, then 12 small-files samples of 10,000 files, 21
rounds; not committed) decoded one commit per 48 samples:

| Sample | Nodes | Requests | Where the nodes went |
| ---: | ---: | ---: | --- |
| 1 | 5 | 5 | two runs near block 153,000 |
| 241 | 7 | 8 | 3 regions: blocks 24, 153,000 and 997,000 |
| 481 | 8 | 11 | 4 regions: blocks 24, 153,000, 2,087,000 and 2,097,000 |

Requests per fsync sample in that replay rose from 196 at sample 1 to a median
of 332 in round 20, and blocks from 736 to 1,084, with both trees' heights
unchanged.

**Fix.** A node now aims at the end of the mount's last node allocation, as file
data aims at the end of its last allocation. The choice is, in order: the free
range starting at that goal; the nearest range of at least 64 blocks (16 nodes)
within 16 ranges after the goal, then before it; the smallest such range
anywhere; and, when no range of 64 blocks is left, the old best fit. Each of
these choices is the first node of a range. A FREE range of L blocks counts floor(L/4) node
units, so taking 4 blocks from its start uses exactly one unit and splits no
range, and the reservation arithmetic (`can_supply`) is unchanged. `SpaceState` carries
`node_goal` beside `data_goal`, through the journal, rollback and clone. A
transaction starts with it unset, and only the mounted writer sets it (section
"Recovery keeps best fit" below). The code is `FreeIndex::choose_node`
(space.rs), `Transaction::reserve_extent` and `place_nodes_together` (txn.rs).

**Host evidence.** The same rig-image replay with the fix:

| Rounds | Requests per sample (median) | Blocks per sample | Highest sample |
| --- | ---: | ---: | ---: |
| 0 to 10 | 128 to 129 | 608 to 612 | 160 (sample 1) |
| 11 to 20 | 160 | 740 | 160 |

Each commit's nodes go out as one or two runs. The step at round 11 is one more
node per commit, where the SPACE leaf holding the commit's edits split in two as
the kept receipts' items grew. It is flat for the 10 rounds after it.

The committed check, `a_sittings_commits_keep_their_nodes_together` in
`tools/breenfs-host-tests/src/fsync_growth.rs`, runs the same round shape on the
256 MiB RAM disk: 10 rounds of 12 fsync samples and 4 small-files samples of
3,000 files. Each sample may take 5 requests per fsync, for the data block, two
superblock copies and at most two node runs, plus one request per 64 blocks it
wrote, for a commit that moves from one free range to the next. On e0fa81f40, 54
of 120 samples were over, the worst at 254 against an allowance of 171, and round
medians climbed from 154 to 246. With the fix, 0 of 120 are over and round
medians are 128 to 128.5 for rounds 0 to 7, then 160 for rounds 8 and 9, where the SPACE
tree gained a level (blocks 484 to 740). The section 1 check, rerun with
4,800-byte receipts, gives 160/352 at sample 1 and 128/484 at sample 64.

**Sitting.** The DEV-264(3) sitting was rerun at 3e68c26fb (this fix, with the
harness and test changes below) against origin/main 46cd12aa7, with the same
shape: cases fsync and small-files, `--paired --count 21 --round-size 12`,
halves in the order main, branch, main, branch. 4 of 4 halves exited 0. Breenix
per sample, median of each half's first and last 12-sample round:

| Half | Tree | fsync writes | Highest fsync sample | fsync latency (ms) | small-files writes |
| --- | --- | ---: | ---: | ---: | ---: |
| a | main | 479 to 770 | 828 | 1.584 to 2.386 | 1,005 to 1,123 |
| b | branch | 160 to 161 | 166 | 0.706 to 0.891 | 856 to 956 |
| c | main | 471 to 784 | 837 | 1.217 to 2.377 | 999.5 to 1,200 |
| d | branch | 160 to 161 | 166 | 0.627 to 0.820 | 863 to 1,006 |

Flushes stayed at 64 per fsync sample in 4 of 4 halves. In both branch halves the
fsync round medians were 131 in round 1 and 160 to 161 in the other 20 rounds.
The paired `disk.fsync` median (Breenix over Linux) went from 6.6732 and 6.0279
on main to 2.7916 and 2.5228 on the branch, a pooled change of 6.4655 to 2.6049
(-59.71%); `disk.create` moved -1.05% and `disk.unlink` -0.50%.

Breenix's fsync latency still rose within both branch halves, by 26% and 31%
from the first round to the last (main: 51% and 95%), and the paired ratio rose
from 1.12 to 3.11 and from 1.01 to 2.61 between the first and last pair. Device
write requests and flushes per sample were flat over that rise, and device reads
per sample were flat at 31 through round 7 of half b and round 4 of half d while
latency was already rising (0.706 to 0.833 ms in half b), so the request counts
this section changes do not account for it. Reads then rose to 56 and 58 per
sample by the last round. Small-files writes per sample also still rise in the
branch halves (12% and 17%) as on main (12% and 20%), from a lower start.

### Deviation from the design (DEV-39(2))

Design 2.5 said nodes take "the smallest range that fits". This PR places nodes
after the mount's last node, in ranges of at least 64 blocks, and updates the
design text to match, because best fit scatters one commit's nodes across the
volume, while the new placement keeps what best fit protected: a node uses one
node unit and splits no free range. What it gives up: best fit kept large ranges
whole for file data, and the node cursor now takes nodes from the front of large
ranges, so a data run that would have fit one of them starts after the nodes or
in another range. No data structure, interface, on-disk format, lock
order or phase boundary changes: the FREE index, its by-start and by-length maps
and the node-unit count are as they were, and the placement is one more
optional `u64` goal in the mount's space state.

### Recovery's node goal (review rounds 3 and 4)

Round 3 found that below-R0 recovery carried the node cursor from one trial to
the next in memory, while a cold reopen starts it at 0, so a reopened
intermediate cut could price a different suffix than the one certified. The
check `below_r0_reopen_after_first_publication_keeps_the_certified_schedule`
(`tools/breenfs-host-tests/tests/recovery_space.rs`, fixture
`tests/fixtures/node_goal_restart.py`) is that cut: one ROOT, leaf/leaf, 6 node
units against R0's 7, three promotions (removed under DEV-272, below).
18008cdde seeded each trial's goal from
the end of the cut's SPACE root.

Round 4 found that the seed can make a cut fail its first writable mount: in
the reviewer's fragmented image the SPACE copies land at the start of the
67-block FREE run that the 9-block release at block 220 must join, the first
promotion loses a node unit, and the full checker reports RS1. Ruling DEV-271
answers both rounds: below-R0 certification, the recovery seed, mount-time
orphan handling and trial cuts place nodes by design 2.5's best fit with no
goal, as origin/main does, and contiguous placement applies only to
ordinary publications on a mounted, exposed volume.

**The change.** `node_goal` is an `Option<u64>`. A new transaction, including
`new_recovery`, a recovery trial's `recovery_seed`, and the `Files` view that
mount-time orphan reclaim opens (`recover::reclaim_orphans`), starts with it
unset and takes the best fit. The mount sets it with `Files::place_nodes_together` right
after recovery returns and the writer's view opens (`vfs.rs`), and continuation
carries it from one commit to the next. 18008cdde's SPACE-root seed is reverted.

**Deviation note (DEV-39(2)).** Recovery is excluded from the placement change,
because recovery's certification depends on placement being a function of the
durable free index alone. The writer's own cleanup publications after the mount
is exposed (pending trims, and orphans a one-ROOT recovery leaves to the writer)
place nodes together: they are ordinary publications under the per-step
admission rule, which parks a refused batch, and no certificate prices them.

**Checks.** The fixture `tests/fixtures/fragmented_seed.py` builds the
reviewer's image as described: one ROOT, a leaf FS tree, a height-one SPACE
tree rooted at block 204, FREE runs (24, 176) and (229, 67) for 60 node units
against an R0 of 61, the 9-block generation-1 release at block 220, 15 isolated
generation-1 releases at 298 to 326, and a generation-2 release from block 2250.
Its kind `fragmented-seed-mirror` swaps the two FREE runs' sizes, (24, 64) and
(229, 179). Evidence, each from `recover(device, true)` or the full checker:

| Fixture | origin/main 8a37ff223 | 18008cdde (seed) | This fix |
| --- | --- | --- | --- |
| reviewer's image (`fragmented-seed`) | EIO | RS1 | RS1 |
| mirror (`fragmented-seed-mirror`) | writable, generation 3 | RS1 | writable |
| `node_goal_restart.py` (round 3) | EIO | certifies, reopen keeps it | RS1 at the start cut |
| `best-fit-restart` (DEV-272) | certifies, reopen keeps it | not run | certifies, reopen keeps it |

The origin/main column comes from a probe in a detached origin/main worktree
that ran `recover(device, true)` on each image; it is not committed. The
`best-fit-restart` row is the committed test, run with the same test file on
that worktree.

### DEV-272: recovery parity with main is the bar

DEV-271(3) asked for the reviewer's image to recover writable and for the
round-3 cold-reopen check to stay green, with recovery placing nodes exactly as
main. Both images fail on origin/main itself: best fit takes the smallest range
that fits, which in both is the run the release must join, and the reviewer's
baseline was 44ae4b27b, which already placed recovery's nodes by goal. Ruling
DEV-272 takes option (a): #3575's recovery must match main's, recovering the
volumes main recovers, and need not recover more.

- The mirror check `below_r0_recovery_places_nodes_by_best_fit` stays: main
  mounts it writable, 18008cdde's seed refused it, and this head mounts it
  writable.
- `below_r0_best_fit_reopen_after_first_publication_keeps_the_certified_schedule`
  guards the cold-reopen concern at main's bar. Its cut is
  `node_goal_restart.py`'s kind `best-fit-restart`: FREE runs (21, 8) and
  (30, 16), so best fit puts the second promotion's SPACE copy in the exact
  4-block range the first left at block 25, block 47 joins the 7-block run,
  and best fit certifies three promotions. Reopened after the first
  publication, the cut certifies the same remaining receipts and mounts
  writable. The same test file passes at this head and on a detached
  origin/main 8a37ff223 worktree.
- `below_r0_recovery_keeps_the_free_run_its_promotion_joins` and
  `below_r0_reopen_after_first_publication_keeps_the_certified_schedule` are
  removed. Their cuts (the fixtures' default kinds) are issue #3576, the
  pre-existing limit, with option (b), a second placement attempt in the
  recovery evaluator, which needs a DEV-39(2) ruling.

### What the placement change did to other host tests

The full breenfs-host-tests and vfs-host-tests runs at aa765160a failed 3 cases
that depend on where nodes are placed (4 in vfs-host-tests, where the fourth,
`root_cost`, was the known stale `testdata/ext2-aarch64.img` from an earlier
acceptance boot, which ran out of space; moved aside, not deleted).

- `e1_15b_allocation_point_sweep` (harness defect, fixed). The sweep's host
  allocator also counted the test-only `btree::measurement::node` hook, which
  inserts each decoded address into a BTreeSet. With new addresses arriving,
  the Catalogue case's allocation 659 was that set's leaf, and the infallible
  insert aborted. The hook now marks itself, and the allocator leaves those
  requests out of its refusal decisions while still charging them.
- `metadata_cache_rejects_a_reclaimed_pointer` (test shape, DEV-39(2)). It
  expected best fit to reuse the released SPACE root's address exactly at G+2.
  It now syncs until the address holds a newer node (bounded at 4,096 syncs) and
  asserts the reuse came no earlier than G+2. Address 20 is reused at generation
  2,046 after 2,043 syncs, when the node cursor returns to the range the
  releases rebuilt. Reason: the cache property it checks does not depend on when
  an address comes back, and the reuse rule is now checked directly.
- `small_files_stat_work_does_not_exceed_main` (test shape, DEV-270(2)). It
  compared the replay's stat work with totals measured on main 0c371a51c,
  where the create phase published whenever admission pressure or a
  ten-shard worker pass came due. With the fix the stat phase took 294 node
  decodes and 588 decoded-node cache misses against main's 292 and 584 (292
  and 584 at b4aa5def1). The stat path did no new work: the create phase took
  one more reservation-pressure publication (137 of 147 generations, against
  136 of 146), because the new placement leaves different free-range shapes
  (it ends with 21,164 free blocks against 20,988), which moved a batch
  boundary so two FS leaves split at different items. Under DEV-270(2) the
  create phase now syncs once after each shard but the last, which stays
  live when the stats start, so the FS tree's packing no longer depends on
  when creates batch. That replay on detached origin/main 46cd12aa7, on
  origin/main 8a37ff223 (after #3572) and at this branch's head gives the
  same totals,
  `[296, 0, 2255, 592, 30418, 422, 92731]`; those main figures are the new
  frozen totals, and the bound stays at no more than main.

### Still open

The review's latency part: Breenix's fsync latency rises 26% and 31% across a
branch half with flat writes and flushes. Its cause is not found here. The
sitting rules out device write requests and flushes, and device reads for the
first rounds; what remains is time per fsync that the block counters do not
show, such as host write latency or guest CPU work per commit. The next step is
reading the commit path for work that grows with the volume's history, then one
instrumented sitting to settle what the reading leaves open.

DEV-270(3) moves that latency item to its own lane; it does not hold this PR.

Why the section 1 leak showed in the DEV-263 sittings and not in the d49482910
sitting on main is a timing question (which of the commit worker's refresh and
the file's close comes first) that the host replay cannot settle. It is recorded
open, not answered.
