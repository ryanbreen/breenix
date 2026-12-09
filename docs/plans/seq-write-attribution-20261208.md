# BreenFS sequential-write attribution

DEV-309(8) targets a paired median of 1.2 or less. The ARM64 QEMU profile at `d0926f0a8` wrote 1 GiB in 1,024 application writes and took 378.16 ms, including the final 59.64 ms fsync. The three-pair main sitting measured 1.280 [1.047, 1.547]. In the round supplying that median, Linux took about 182 µs per 1 MiB write iteration after subtracting final fsync. That estimate includes one file create amortized over the stream.

| Foreground cost, in descending order | Time per GiB | Time per 1 MiB |
|---|---:|---:|
| Writer waits for checkpoints | 117.09 ms | 114.3 µs |
| Write syscall outside BreenFS | 91.67 ms | 89.5 µs |
| Final fsync | 59.64 ms | 58.2 µs |
| Copy into cache and publish pages | 56.23 ms | 54.9 µs |
| Prepare cache pages and allocate frames | 45.32 ms | 44.3 µs |
| Reserve filesystem space | 2.62 ms | 2.6 µs |

Dirty-budget waits accounted for 74.72 ms and space waits for 42.03 ms. Within the syscall cost, the profile sampled 60.26 ms in kernel virtual-address release and 9.11 ms copying from user. Cache insertion accounted for about 11.75 ms of sampled CPU. Frame allocation and its reclaim path accounted for 19.34 and 21.32 ms of sampled write-syscall CPU. Foreground mount-lock waits totalled 0.63 ms and overlap the writer wait span.

The worker's write phase took 167.07 ms. The instrument timed 1,115 block writes at 144.12 ms in total, and the 18 root checkpoint flushes at 16.62 ms. The worker used about 100.63 ms of CPU on CRC32C and 76.84 ms on copies. These worker costs overlap foreground waits. The final fsync's wait span was 59.60 ms. The journal has a 2 MiB out-of-line data limit, and the capture charged the stream's durability delay to publication waits. The nine completed fsync syscalls used about 0.24 ms of sampled CPU combined.

## Headline comparison

#3622's measured head and headline e used the same source tree, 1 GiB workload, and ARM64 VM shape. #3622 ran three pairs of eight samples across three cases. Headline e ran 21 pairs of 12 across the full case mix. In the rounds supplying their paired medians, Breenix took 368.16 and 494.53 ms, and Linux took 332.05 and 355.29 ms. Breenix had 1,747 and 1,202 MiB free before the writes. Both rounds recorded 16 median flushes. Headline e's matched dispatch gap was 127 seconds in its median-ratio round. Its slower later Breenix samples occurred in both lead orders. The receipts tie the point-estimate gap to the longer mixed sitting and its different guest state. They cannot isolate one workload or scheduling variable.

The intervals overlap, so the verdict for #3622's 1.109 [1.105, 1.274] versus headline e's 1.392 [1.255, 1.458] is **no change**. Headline f also overlapped headline e at 1.348 [1.137, 1.453] and reproduced the rise in later Breenix rounds.

## Paired trials

Each trial ran three pairs of eight with its own Linux guest. Both were compared with the three-pair `d0926f0a8` series from the attribution sitting. The 95% percentile bootstrap intervals on the paired medians overlap main for sequential write in both trials.

| Trial | Main | Candidate | Sequential-write verdict |
|---|---:|---:|---|
| Fill the device write window (`a8cb8f285`) | 1.280 [1.047, 1.547] | 1.075 [1.066, 1.259] | no change, reverted |
| Process pairs of CRC words (`0e8106619`) | 1.280 [1.047, 1.547] | 1.108 [1.038, 1.456] | no change, reverted |

The write-window trial reduced block-cache write requests from 1,096 to 222 in the rounds supplying the paired medians. Its regression test observed three separate 1 MiB requests on main and passed with two requests and byte-for-byte backing-disk readback. The CRC loop cut its branch count in half and emitted one aligned load-pair instruction per iteration. Its CRC-enabled host test covered aligned and unaligned input and an unpaired last word against the bitwise reference. Both trials preserved the final durability barriers and the independent staged-data checksum check.

The two guest series of each sitting were recorded in Vigil under `dev309-main-d0926f0a8-20261208`, `dev309-window-a8cb8f285-20261208`, and `dev309-crc-0e8106619-20261208`.

## Validation

Nine scoped extent tests passed for the write-window trial. The CRC-enabled host check passed for the checksum trial. The checksum revision also passed 515 BreenFS default tests and recovered 11,113 of 11,113 images in the simulator's full crash run. Both trial kernels built for ARM64 and x86-64 with zero new warnings.

## Staging

The lane rebuilt the kernels and reused headline f's unchanged, digest-verified runtime image and benchmark binaries with the pinned K5, K7 and E6 inputs. This kept the clean-room source boundary while holding guest payloads constant.
