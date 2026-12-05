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

Host replay figures (32 timed fsyncs per sample; requests and 4 KiB blocks):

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

## 2. A bounded settle: nodes placed in scattered holes (design cost, not fixed)

On the rig image with the fix, a commit writes the same five nodes at sample 1
and at sample 60: two SPACE leaves, the SPACE root, the FS root and the FS leaf.
At sample 1 they go out as two runs. By sample 60 each node sits in its own
4-block hole, so the commit issues 8 requests for the same 23 blocks, against 5.
Design 2.5 places nodes in "the smallest range that fits". Once released nodes
return to FREE at G+2, those ranges are exact 4-block holes spread across the
volume. The settle happens over the first five samples of the host replay and
then holds (245-267 requests per sample through fsync sample 60).

The DEV-264(3) sitting at d49482910 shows this settle on both trees. Device writes
per fsync sample, median of the first and last 12-sample round of each half:
main 547.5 to 694.5 and 520.5 to 664, this branch 539 to 681.5 and 487 to 629.
The highest single sample per half was 833 (main, half a, sample 142), 755 (this
branch, half b, sample 240), 714 (main, half c, sample 144) and 668 (this branch,
half d, sample 242), against 1,484 at sample 250 in rigfinish-20261204-a. No half
climbed as the leak does, so the leak did not show on main in that sitting. Why
it showed in the DEV-263 sittings and not in this one is a timing question the host replay
cannot settle (which of the commit worker's refresh and the file's close comes
first). It is recorded open, not answered.

Possible design change, for a ruling before code: allocate one commit's new
nodes as a single run when one free range is large enough, falling back to
per-node best fit otherwise. That would keep each commit's node writes in about
one request. It changes design 2.5's placement rule and the free-space shapes
it protects (node-sized pieces), so it is out of scope here.
