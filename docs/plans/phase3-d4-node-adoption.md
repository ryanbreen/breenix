# Phase 3 D4 decoded node adoption

DEV-177 assigns D4 to lane S. DEV-179 and DEV-180 govern the second round. The source is [the phase 3 gap plan](phase3-gap-plan-20261201.md), sections 5 S3–S4, 6 and 7 row 8. Only BreenFS metadata and the existing decoded cache participate.

## Publication and identity

- Keep the pre-write retirement of every cached node whose four-block range is reused, including partial overlap with file data. It prevents reads from returning an older incarnation at a reused address.
- Carry the final block pointer beside each encoded node. The encoder has already resolved child checksums and ROOT items, and the pointer includes the checksum written to disk. Reuse the ordered map that resolves these dependencies in preparation.
- Once both ring writes and the second flush succeed, use the normal verified-node decoder on the exact immutable encoder output. The encoder computed the CRC, so adoption needs no second CRC sweep. Install the next view, settle dirty charges, and wake fsync receipts and throttled writers before decoding or admitting nodes. Adoption happens outside mount exclusion and after publication serialization ends. Allocation refusal leaves the device miss path available. A decode disagreement increments the mount’s count and logs the block address, generation, error, and running count.
- Private reads during preparation use the pending bytes. The installed view stops consulting the pending reference during install, even while the worker retains the existing prepared buffers for adoption. A miss in that interval takes the normal device read path. The exact pointer check and generation ceiling still apply, and a failed write or flush admits no nodes.
- Register each batch at pre-write retirement under the decoded-cache lock. While the batch is outstanding, a later writer stamps just the prepared nodes whose four-block ranges its writes overlap. Adoption checks the stamp with the same lock held before it inserts. Store the stamp with the encoding so retirement history is bounded by the preparations still alive, and unrelated nodes can still be admitted. A refused registration forgoes cache admission for that batch. A failed publication or completed adoption unregisters its batch.
- Apply adoption on the mounted writer's publication path. Formatter and mount recovery use the existing direct write path and construct their decoded view from the generation they recover.

## Cache budget and pressure

Allow the decoded cache 1/128 of usable physical RAM, using the existing metadata budget source and the existing shared charge across mounts. That yields 4 MiB at 512 MiB of usable RAM and 16 MiB at 2 GiB. Charge the slot arena and bucket heads as well as each retained node. Stable slot indices link the entries in recency order and into the address-and-generation hash buckets. The LRU head supplies the victim, and unlinking it from both lists and returning its slot to the free list examines no other candidates and moves no table entries. Evict the local least recently used entry to make room when the mount's limit or the shared retained-byte limit refuses a charge. Admission stays optional if the heap refuses the table or decoding, or if peers hold the available budget. A live reader's Arc continues to own its immutable node through eviction.

## Checks and measurements

Tests use the production mounted commit path and a fresh raw-cache keyspace over the same decoded cache. The flush failure preserves the first flush and rolls back the ring writes. The crash fixture recovers an image taken after node writes and before ring writes, and probes both the old generation ceiling and the shared decoded cache at a future ceiling. The old implementation already excludes failed and unpublished nodes. The failure and crash checks both include a successful publication control to distinguish it from an implementation that never adopts.

| Row | Plan before | Predicted after |
| --- | ---: | ---: |
| disk.fsync | 3.87 | 3.11 |
| disk.unlink | 8.27 | 8.09 |
| disk.create | 6.99 | 6.84 |
| compile.hello-object | 1.54 | 1.49 |

The acceptance boot exercises fsync and small-file metadata on the production ARM64 BreenFS root. The matched pair runs every row, with a separately interleaved Linux guest in each half. Its fsync receipts include per-sample block-cache reads, writes and flushes and the number of fsync calls. Use those deltas to read #3463. Compare against the paired Linux medians and the ten-sample T-G Linux reference.

### Round 2

The ordering check observes a real fsync receipt at the first adoption step and reads the installed root from the device. The reuse check drives the cache’s retirement and adoption paths in a fixed order, with a generation gap for the filesystem’s reuse quarantine. The fixture uses 16,384 blocks because the device-backed read path rejects shorter partitions. The decode check injects a checksum disagreement at adoption and checks the count, log, and subsequent device read. The eviction check fills 4,096 and 65,536 slots, touches the oldest entry, and counts the candidates inspected before evicting the next-oldest entry.

The targeted sitting requests ten observations per system and half, in the all-rows order of SCP upload, fsync, small-files, walk, and sequential. The local runner permits ten samples and selects SCP upload alone from the stock network case because the checked-in CLI caps the count at five and only exposes the composite network case. The stock recipes, VM shape, interleaving, and receipt checks remain in use. The readiness gate uses Breenix medians against origin/main: SCP upload at most +3%, unlink at most −8.75%, stat at most −22%, and create at most −1.7%. The sitting is kept outside Vigil.

Issue #3475 tracks shared-budget fairness and coverage of reuse after admission through a mounted commit sequence.
