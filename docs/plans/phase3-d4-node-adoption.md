# Phase 3 D4 decoded node adoption

DEV-177 assigns D4 to lane S. The source is [the phase 3 gap plan](phase3-gap-plan-20261201.md), sections 5 S3–S4, 6 and 7 row 8. Only BreenFS metadata and the existing decoded cache participate.

## Publication and identity

- Keep the pre-write retirement of every cached node whose four-block range is reused, including partial overlap with file data. It prevents reads from returning an older incarnation at a reused address.
- Carry the final block pointer beside each encoded node. The encoder has already resolved child checksums and ROOT items, and the pointer includes the checksum written to disk. Reuse the ordered map that resolves these dependencies in preparation.
- Once both ring writes and the second flush succeed, use the normal verified-node decoder on the exact immutable encoder output. The encoder computed the CRC, so adoption needs no second CRC sweep. Decode and cache admission happen outside mount exclusion, before installing the next view and waking receipts. They can be skipped on allocation refusal, which leaves the durable read path available.
- Discard the preparation's strong reference before installing the next view. Private reads during preparation still use the pending bytes. After installation the new view uses the decoded cache normally, with the existing exact pointer check and generation ceiling. Unrelated entries survive publication. A failed write or flush admits no entries. Before the second flush succeeds, recovery and live readers can still use their previous published generation.
- Apply adoption on the mounted writer's publication path. Formatter and mount recovery use the existing direct write path and construct their decoded view from the generation they recover.

## Cache budget and pressure

Allow the decoded cache 1/128 of usable physical RAM, using the existing metadata budget source and the existing shared charge across mounts. That yields 4 MiB at 512 MiB of usable RAM and 16 MiB at 2 GiB. Charge the table and node backing allocations as before. Evict the local least recently used entry to make room when the mount's limit or the shared retained-byte limit refuses a charge. Admission stays optional if the heap refuses the table or decoding, or if peers hold the available budget. A live reader's Arc continues to own its immutable node through eviction.

## Checks and measurements

Tests use the production mounted commit path and a fresh raw-cache keyspace over the same decoded cache. The flush failure preserves the first flush and rolls back the ring writes. The crash fixture recovers an image taken after node writes and before ring writes, and probes both the old generation ceiling and the shared decoded cache at a future ceiling. The old implementation already excludes failed and unpublished nodes. The failure and crash checks both include a successful publication control to distinguish it from an implementation that never adopts.

| Row | Plan before | Predicted after |
| --- | ---: | ---: |
| disk.fsync | 3.87 | 3.11 |
| disk.unlink | 8.27 | 8.09 |
| disk.create | 6.99 | 6.84 |
| compile.hello-object | 1.54 | 1.49 |

The acceptance boot exercises fsync and small-file metadata on the production ARM64 BreenFS root. The matched pair runs every row, with a separately interleaved Linux guest in each half. Its fsync receipts include per-sample block-cache reads, writes and flushes and the number of fsync calls. Use those deltas to read #3463. Compare against the paired Linux medians and the ten-sample T-G Linux reference.
