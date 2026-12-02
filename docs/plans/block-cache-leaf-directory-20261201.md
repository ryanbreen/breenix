# Release the block cache leaf directory

DEV-164(3), issue #3450, lane S.

The directory starts as an empty `VecDeque`. In the L1 capture, ext2 reads grew
it from 49,152 to 196,608 bytes. Removing its leaves kept the allocation.
Where the larger block landed changed the span credit. The failing rustc
reading counted 57 pages against 48 (ledger line 608, section 3).

Choose shrink-on-release. At the end of the final `release_clean` batch,
replace an empty directory with a fresh empty deque. The startup deque has
no allocation, so releasing it needs only a deallocation. Keep the backing
allocation if a dirty, pinned, or in-flight entry remains. The release
already holds the cache state lock, and op 6 requires an empty cache before
it accepts a memory reading.

The host check grows the directory through the shared cache's read methods,
then checks the retained directory bytes after a release of 1,024 entries.
It failed before the fix with 3,072 bytes retained against a 0-byte baseline.
The ARM64 prediction is that each completed release returns the directory
allocation before the span reading, so the larger directory cannot
contribute to rustc's counted pages. Verify with one
`dynamic,rustc,cargo` boot and record the measured credits.
