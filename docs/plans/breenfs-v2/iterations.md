# BreenFS v2 design iterations

One line per iteration: time (ET), change, key numbers, kept or reverted. `quick` rows are
reduced scale (A/B only); fsync is the simulator's value before the -25% bias correction
(design.md 9.1).

| # | Time ET | Change | Key numbers | Result |
|---|---|---|---|---|
| 1 | 14:16 | Baseline `quick` at c1d7cb3b8 | fsync 0.555 ms, 77.8 KiB, 5 writes, 2 flushes per call; create 12.57 us, unlink 11.04 us, stat 0.635 us; crash 370/0 | baseline |
| 2 | 14:19 | Aging probe: per-round fsync counters and kernel cost phases (6 reduced rounds) | device work flat (78 KiB, 403 us device per fsync); `commit/write-cached` CPU 50 -> 150 us per commit, +20 us per round; fsync 0.560 -> 0.659 ms | kept (probe in cli.rs, scripts/phase-delta.py) |
| 3 | 14:21 | Variant `cache-dirty-list`: the buffer cache's commit group submits its own staged blocks instead of scanning the device's whole cached buffer set | fsync over 6 rounds 0.558 -> 0.562 ms (+0.7%, was +18%); worker hold flat at about 458 us; fresh fsync unchanged | kept as variant patch, not in tree (cause for v2 design 8.4; a v1 main fix is a separate PR) |
| 4 | 14:31 | M1 first cut: journal region (REF kind 4, incompat bit 1), entries of `Change` records plus inline DATA pages, inline fsync = one entry + one flush, replay at recovery, checkpoint off fsync | fsync 1.021 ms: 16 write calls per fsync (one per 512-byte sector), 8 KiB, 1 flush, 0 commits; crash small 1,634/0 | reverted the per-sector write |
| 5 | 14:35 | Entry written as whole device requests (`commit::write_run`) | fsync 0.103 ms, 8 KiB, 1 write call, 1 flush, 0 commits per fsync; crash small 150/0 | kept |
| 6 | 14:37 | A/B same tree, feature off vs on, plus phase dump of sequential | off: fsync 0.556 ms (unchanged); on: sequential-write +10%, the growth sits in `commit/prepare-reap` (6.9 -> 13.7 ms): the first checkpoint after the journal-served fsync row reaps the earlier cases' orphans | kept; scheduler finding (design 6) |
| 7 | 14:40 | Replay counters in crash output; full crash set and negative control with the journal | full: 6,449 images, 0 failures, 4,102 replays of 4,892 entries, 1,816 fsync-bounded; self-test fails 12/135 | kept |
