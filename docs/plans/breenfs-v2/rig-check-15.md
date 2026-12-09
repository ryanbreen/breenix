# BreenFS v2 rig check 15 (DEV-329(3)): sequential-write

Headline h has `disk.sequential-write` at 1.347 [1.249, 1.455], the fourth OS row above 1.2.
An earlier lane (DEV-317(1b)) saw the writer spend about 150 ms per sample throttled at the
dirty limit. This round attributes a 1 GiB sample on origin/main with the profile kernel, fixes
the largest Breenix-only cost, and measures the fix with 6 pairs.

## Attribution on main: prediction (written before the sitting)

Profile kernel of origin/main 72a7e5d2a, case sequential, 13 samples in one hold (sample 1
cold, samples 2-13 attributed):

- write waits are at least 90% dirty-limit waits; space, front-full and release-busy waits 0;
- the writer's dirty wait is at least 40% of `write_ns`;
- the commit worker's publication time per GiB is at least 1.5 times the writer's own time;
- 7-8 generations per GiB, two flushes each, against Linux's 2 flushes per sample;
- memcpy and CRC32C are the two largest kernel functions, and the data check
  (`ck.data_check`) takes at least 30 ms per GiB;
- the final fsync waits 30-90 ms.

## Attribution on main: result

Run `seqw-attr-main-72a7e5d-20261209-a`, 13:18 ET, start load 8.44. Medians of the 12
attributed samples, ms per 1 GiB sample, with the range:

| part | median | range |
| --- | ---: | --- |
| `write_ns` (write and fsync) | 350.0 | 314.2-732.1 |
| final fsync (`sync_ns`) | 43.0 | 33.6-151.6 |
| writer: copy from user (`write-copy`) | 54.1 | 50.5-57.3 |
| writer: page-cache insertion (`write-pages`) | 46.8 | 44.8-99.2 |
| writer: reservation | 2.0 | 1.6-2.7 |
| writer: dirty-limit wait (5 waits) | 92.9 | 72.6-364.9 |
| writer: space, front-full and release-busy waits | 0 | 0 |
| worker: publication (7.5 generations) | 317.9 | 285.3-694.2 |
| worker: drain (copy into staging, CRC32C, placement, write submission) | 157.8 | 145.0-224.5 |
| worker: preparation (`prepare-files`) | 71.5 | 61.2-74.6 |
| of which the data check (`ck.data_check`) | 70.7 | 60.6-73.9 |
| worker: wait for the data writes (`ck.data_wait`) | 0.0 | 0.0 |
| worker: data FLUSH (`ck.data_flush`) | 64.4 | 40.6-384.0 |
| worker: superblock write and FLUSH | 1.4 | |
| worker: install | 8.3 | 6.8-10.4 |
| CRC32C calls (`ck.checksum`, 2,248 calls) | 114.9 | 105.3-121.6 |

CPU by function: `breenix_kmem_memcpy` 131.6 ms, `checksum_four` 112.1, `large::deallocate`
50.0, `allocate_claimed` 48.9. Block I/O: 3,139 writes of 1,026 MiB with 39.6 ms of wait;
22.5 flushes taking 66.5 ms. Freezes per sample: 7.5 (6 background, 1 requested by the fsync),
with 4 pressure asks from throttled writers. Linux, from headline h (252 samples): 0.360 s
median, 1,014 writes and 2 flushes per sample.

Against the prediction: dirty waits are 99% of the write waits (held); the dirty wait is 27% of
`write_ns` (93 of 350), not 40% (wrong); publication is 2.9 times the writer's own 111 ms
(held); 15 commit flushes (held); memcpy and CRC32C lead (held); the data check is 70.7 ms
(held); the fsync waits 43 ms (held).

**Why the writer waits.** A generation's dirty charge is released only at its install, and
the worker publishes generations of about 137 MiB (7.5 per GiB) serially at 318 ms per GiB. The writer fills
the limit in its own 111 ms per GiB, then waits for the next install. The row is bound by the
worker's publication time.

**Where the worker's time goes.** The data writes are already overlapped with the drain
(rig check 9): `ck.data_wait` is 0 and block write wait is 40 ms per GiB. What is left is CPU
on one thread: the drain (two copies of each byte, one CRC32C pass, the allocator) and
preparation, of whose 71.5 ms the data check takes 70.7: a second CRC32C pass over each data
byte the drain had just checksummed. Linux has no counterpart to it. The data FLUSH is the
device's; in 3 of the 13 samples it stalled at 364-384 ms, and those samples are the slow ones.

The largest Breenix-only cost that a single change removes is the data check, 70.7 ms of the
worker's 318 ms per GiB. Each of the drain's two copies is smaller (about 65 ms each by the
memcpy samples).

## Fix (65ffd3ca9)

The drain computes a run's CRCs from its staged bytes (`place_extent`) and starts the run's
write from those bytes in the same exclusive hold (`WriteStream::start_run`), with no code
between that writes them. The device's copy is the checksummed bytes, and the staged buffer is
not what the device writes. `FrozenCommit::prepare` now takes `submitted(start, bytes)`, the
stream's `was_started` (address, buffer address and length, the same match `write_streamed`
uses to skip the write), and skips the byte pass for those runs. It still checks each run's
REF kind, generation and length, and still checksums each run the stream did not start: short
runs, runs on a device without started writes, and runs whose buffer changed after the drain.
`a_staged_block_changed_after_checksumming_is_refused_before_any_write` still passes.

Durability is unchanged: the commit order (data writes, data FLUSH, superblocks, FLUSH,
install) and what fsync and sync wait for are untouched.

Deterministic test: `a_checkpoint_checksums_each_started_data_block_once` (vfs-host-tests)
publishes a 4 MiB file on a device with started writes and counts the data bytes
`crc32c::for_each_block` checksums: 4,194,304 at the fix, 8,388,608 (fails) with the old
behaviour, run by making `submitted` answer false.

Simulator: crash full at 65ffd3ca9, 11,113 checks, 0 failures. Sequential profile (direct
staging, main's rig image), 3 alternating pairs: main 0.424, 0.430, 0.430 s per GiB; head
0.377, 0.365, 0.383.

## Attribution at the fix: prediction (written before the sitting)

- `ck.checksum` 45-60 ms and `ck.data_check` below 5 ms;
- publication 240-270 ms per GiB, dirty wait 30-70 ms, `write_ns` 280-320 ms;
- freezes and flushes unchanged.

## Attribution at the fix: result

Run `seqw-attr-head-65ffd3c-20261209-a`, 13:52 ET, start load 7.67, 12 attributed samples:

| part | main | fix |
| --- | ---: | ---: |
| `write_ns` | 350.0 | 322.1 |
| final fsync | 43.0 | 52.9 |
| writer: dirty-limit wait | 92.9 | 57.5 |
| writer: copy from user | 54.1 | 55.2 |
| writer: page-cache insertion | 46.8 | 46.7 |
| worker: publication | 317.9 | 261.9 |
| worker: drain | 157.8 | 155.1 |
| worker: preparation | 71.5 | 1.5 |
| of which the data check | 70.7 | 0.9 |
| worker: data FLUSH | 64.4 | 84.8 |
| CRC32C calls | 114.9 | 45.8 |
| flushes | 22.5 | 22.0 |
| generations | 7.5 | 7.0 |

Against the prediction: CRC32C, the data check, publication and the dirty wait held;
`write_ns` 322.1 is just above 280-320, with this sitting's data FLUSH median 20 ms higher than
the first's (26.1-128.0 against 40.6-384.0); freezes and flushes held.

## Paired sitting: prediction (written before the sitting)

- `disk.sequential-write` moves down, the after paired median about 10-15% below the before;
- `disk.sequential-read`, `disk.fsync` and `disk.small-files-sync`: no change. Reads take no
  checkpoint path; the fsync and small-files rows' runs are shorter than `RUN_BYTES`, so the
  stream does not start them and preparation checksums them as before.

## Paired sitting: result

One hold, 13:43-13:52 ET, start load 8.65. Before: origin/main 72a7e5d2a in a detached
worktree, run `seqw-before-72a7e5d-20261209-a`. After: 65ffd3ca9, run
`seqw-after-65ffd3c-20261209-a`. Each half is one paired run with its own Linux guest, 6 pairs,
round size 8, 48 matched samples per row; the four series are recorded with
`vigil-cli breenix bench record`. Rig paired medians (Breenix over Linux) with their 95%
bootstrap intervals:

| row | before | after | verdict |
| --- | --- | --- | --- |
| disk.sequential-write | 1.108 [0.995, 1.148] | 0.918 [0.799, 0.939] | moved down |
| disk.sequential-read | 0.978 [0.943, 1.052] | 1.008 [0.948, 1.069] | no change |
| disk.small-files-sync | 1.456 [1.378, 1.789] | 1.514 [1.455, 1.777] | no change |
| disk.fsync | 0.220 [0.122, 0.271] | 0.290 [0.228, 0.372] | no change |

Each half's distribution (median, minimum, maximum of 48 samples):

| row | before Linux | before Breenix | after Linux | after Breenix |
| --- | --- | --- | --- | --- |
| sequential-write (s) | 0.345 [0.310, 0.404] | 0.384 [0.325, 0.749] | 0.354 [0.338, 2.776] | 0.316 [0.268, 0.656] |
| sequential-read (s) | 0.0428 [0.0390, 0.0506] | 0.0423 [0.0387, 0.0490] | 0.0437 [0.0414, 0.0507] | 0.0452 [0.0396, 0.0556] |
| small-files-sync (s) | 0.0811 [0.0747, 0.0911] | 0.119 [0.0815, 0.188] | 0.0809 [0.0764, 0.0848] | 0.120 [0.0960, 0.213] |
| fsync (ms) | 0.445 [0.289, 2.55] | 0.0966 [0.0711, 0.156] | 0.310 [0.243, 0.696] | 0.0878 [0.0607, 0.447] |

Prediction against result: sequential-write moved down, the paired median 17% lower, and the
Breenix side's pooled median fell from 0.384 to 0.316 s while Linux's went from 0.345 to 0.354;
the other three rows held (no change). No row moved up.

## What is left

The worker's drain (155 ms per GiB) is now most of its publication: one copy of each byte from
the frozen frames into staging, one into the driver's DMA storage at submission, one CRC32C
pass, and the allocator (`large::deallocate` and `allocate_claimed`, about 49 ms each by
samples). The data FLUSH is the device's and stalls on some samples.
