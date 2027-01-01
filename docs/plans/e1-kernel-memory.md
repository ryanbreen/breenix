# E1: kernel memory foundation (design and PR plan)

Status: E1 design and PR sequence. Each landed PR records its implementation decisions in its section below.

Rulings: DEV-37(2) orders this design before any E1 code. DEV-29 adopted the toy-OS audit
(`~/Downloads/breenix-toy-os-audit-2026-11-27.html`, findings R3 and R14, themes T3, T8 and T9) and decided Q4
(no swap now; reclaim must leave room for it) and Q5 (no fixed CPU or RAM ceiling). DEV-30 sets the testing
rule, and DEV-31 makes ARM64 QEMU the performance rig. The memory lane's full findings (F5, F6, F8, F11 and
the keep list) are the evidence base for section 1.

Amendment (2026-11-27, after E1-1's builder stopped at design fit, ledger line 124). The first version of
this plan had the kernel consume each conventional range of the final UEFI map (40 on the reference fixture), but the ARM64 handoff
carries at most 32 of them (section 1.5). Sections 1.5, 4.5 and 4.6 now specify how the complete map
reaches the kernel, and sections 2.2, 3, 4.1, 9, 10, 11 (E1-1 and E1-2), 12 and 14 follow from them.

Clean room. The designs below come from textbooks, published papers and hardware manuals, listed in
section 10. The only code read for this document is Breenix's own. No other operating system's or C
library's source was read, fetched or quoted.

## Contents

1. Where we are
2. Goals, non-goals and invariants kept
3. Layering
4. Physical memory: memory map, direct map, frame metadata
5. The buddy allocator, zones and per-CPU page caches
6. The kernel heap: slab caches, magazines, span arenas and large mappings
7. Allocation failure, reclaim hooks and the conversion of panicking callers
8. What E3 and E10 build on
9. No fixed ceilings
10. Sources
11. PR sequence
12. Tests
13. bbench rows (DEV-31)
14. Risks and questions for the coordinator

## 1. Where we are

The line numbers are from main at f52fd83c, read for this document. Phase 0 and Phase 1 changed several
of these files after the audit's 1bcb09f4: the R1 population pins, the failed-translation error, ARM64
ASIDs (4b2177f7), the heap placed from the memory map (e052deef) and multi-page population (332db244).
Where the audit's line numbers moved, the ones below are the current ones.

### 1.1 Physical frames

- `kernel/src/memory/frame_allocator.rs` hands out frames from two sources.
  - First a LIFO free list, `FREE_FRAMES: Mutex<Vec<PhysFrame>>` (line 289), taken with interrupts masked
    through `with_free_frames` (line 306).
  - When the list is empty, a bump frontier `NEXT_FREE_FRAME` walks the usable regions in order
    (`get_usable_frame`, line 373, O(regions)).
- Regions past `MAX_REGIONS = 128` (line 20) are dropped at init (lines 807-833).
- The generation ledger (`FrameLedger`, lines 127-189) is the part the audit calls production-grade.
  - Each frame has a 12-byte slot: `allocation` (2 state bits and a 30-bit generation), `leaf_refs` and
    `site` (lines 90-96).
  - A `FrameLease` (lines 241-252) is the only authority to return a generation.
  - `return_lease` (lines 1089-1152) refuses double, stale, unallocated, untracked and live-leaf returns.
- The ledger is built from heap `Vec`s:
  - a chunk directory, plus 64 Ki-frame chunks created on demand from inside the allocation path
    (`ensure_chunk`, line 146; `prepare_frame_for_allocation`, line 710);
  - a free-list capacity reservation of 8 bytes per frame up to the frontier (`ensure_free_frame_capacity`,
    line 693).
- A return that finds the list at capacity is dropped and counted as `LostContended` (lines 1143-1145).
- `frame_ordinal` (line 412) is a linear scan over the regions. It runs on each claim, return, leaf
  acquire, leaf decref and refcount query.
- `acquire_leaf_mapping` (line 494) and `leaf_mapping_refcount` (line 574) take the global
  `EXTERNAL_LEAF_SPANS` spin mutex (lines 281, 425-431). They do it for each user leaf mapping, so on each
  anonymous fault and each page fork shares. No code in the tree writes that table: `rg EXTERNAL_LEAF_SPANS`
  finds only its declaration and the one reader. Each call takes a global lock to scan an empty array.
- Contiguous runs exist only at the frontier (`allocate_contiguous_frames`, lines 985-1034, and
  `contiguous.rs`). Once the frontier reaches the end of RAM, no run of more than one frame can be allocated
  again.
- There are no zones. x86 heap init logs "DMA will fail" for frames above 4 GiB (`heap.rs:243-248`).

Arithmetic for the R240's 8 GiB (about 2.0 M frames) at full frontier: ledger about 24 MiB plus free-list
capacity at least 16 MiB, 40-48 MiB of a 64 MiB heap (memory lane F6). On 16 GiB they would not fit.

### 1.2 The kernel heap

- `kernel/src/memory/heap.rs` is one region behind one spin mutex, `IrqSafeLockedHeap` (line 101). Each
  operation masks local interrupts.
  - x86-64: a fixed 64 MiB window at `0x4444_4444_0000` (lines 40-44), mapped page by page from frames at
    boot (lines 228-262).
  - ARM64: one physically contiguous block in the direct map, sized one eighth of the frame pool within
    64-128 MiB (`libs/arm64-boot-contract/src/phys_memory.rs:262-284`, placed by `place_kernel_pools`,
    line 309). On the QEMU rig's 512 MiB VM that is 64 MiB, one eighth of RAM, held for the whole boot.
- The algorithm, `heap_index.rs`, is size classes over address radix trees with boundary tags. Allocation
  looks at no more than two class heads, and a free coalesces in O(1). Offsets are u32, so one region is
  below 4 GiB (line 35). The audit keeps it.
- `realloc` allocates, copies and frees on each call (lines 193-204).
- `alloc_error_handler` panics (line 368). The OOM record that names the size and callers is x86-only
  (`report_oom`, line 298).
- Fixed budgets elsewhere are derived from "the smallest kernel heap":
  - the block cache's `MAX_BYTES = 64 MiB / 8` (`block/cache.rs:135`);
  - BreenFS `DIRTY_BUDGET = 8 MiB` (`fs/breenfs/commit_policy.rs:8`).
- `memory/slab.rs` has two fixed bitmap caches (fd tables and signal tables, 64 slots each) carved from the
  heap. They fall back to `Box` when full.

### 1.3 The direct map and other ceilings

- ARM64's direct map covers RAM only below `DIRECT_MAP_RAM_END = 0x1_0000_0000`
  (`platform_config.rs:164`), and the frame pool is clipped to that window (`direct_map_ram_window`,
  line 199). ARM64 does not use RAM above 4 GiB.
- x86-64's bootloader is configured to map the complete physical memory at a dynamic offset
  (`main.rs:47`, `Mapping::Dynamic`).
- Kernel stacks have fixed windows:
  - x86 production uses 128 KiB stacks mapped eagerly in a fixed VA window (`kernel_stack.rs:376`);
  - ARM64 uses a fixed 32 MiB physical pool with 64 KiB stacks (`kernel_stack.rs:788-810`).
  - The memory lane's arithmetic: about 990 and about 480 kernel threads system-wide.

### 1.4 Failure today

- When a page fault cannot get a frame, the faulting process gets SIGKILL (`memory/anon_map.rs:166-168`).
- A heap allocation that cannot be met panics. #3226 and DEV-23 are that panic; #3228's fallible buffers are
  point repairs around it.
- There is no reclaim path: no shrinkers, no watermarks and no OOM policy (memory lane F8).

### 1.5 The ARM64 loader handoff carries at most 32 ranges

Line numbers in this section, and in sections 4.5 and 4.6, are from main at 82b312d6.

- `parallels-loader` boots Parallels and VMware. ARM64 QEMU does not use it: the kernel is booted directly
  with a device tree, and `kernel_main` receives `hw_config_ptr == 0` (`main_aarch64.rs:728`).
- At exit from boot services the loader calls the `uefi` crate's `exit_boot_services(LOADER_DATA)`
  (`parallels-loader/src/main.rs:376`). It runs the final descriptors through
  `final_uefi_conventional_ranges` into the contract's fixed `RangeSet` of `MAX_RANGES = 32`
  (`phys_memory.rs:16-35`), then copies the survivors into `HardwareConfig.ram_regions`
  (`main.rs:376-387`).
- That array is a second cap of 32: `MAX_RAM_REGIONS = 32` in the loader (`hw_config.rs:7-8, 93-98`), and
  `ram_regions: [RamRegion; 32]` in the kernel's copy of the layout (`platform_config.rs:799-801`).
- The kernel builds its frame pool only from that array (`platform_config.rs:894-912`). The full
  descriptor list itself does not cross the boundary.
- The drop is silent. The `RangeSet`'s `truncated` flag has no field in `HardwareConfig`, so the kernel's
  "firmware map truncated" note (`main_aarch64.rs:893-899`) cannot fire for ranges the loader dropped.
- `HardwareConfig` is defined twice, once on each side, with a comment that the two must match
  (`platform_config.rs:773-774`).
- The kernel accepts exactly `HARDWARE_CONFIG_VERSION = 7` (`arm64-boot-contract/src/lib.rs:28`). Any
  other version fails an `assert!` (`main_aarch64.rs:729-733`) before the kernel has configured its UART
  from the config, so a mismatched loader stops the boot with no readable message.
- The loader keeps the map buffer and itself in `LOADER_DATA`, which the kernel does not free.

## 2. Goals, non-goals and invariants kept

### 2.1 Goals (the six items DEV-37(2) and the brief name)

1. Frame metadata is one array per memory section, allocated from frames at boot, sized from the memory map,
   outside any heap. It keeps the ledger's lease semantics exactly (section 4.3).
2. The kernel heap is frame-backed and grows and shrinks:
   - size-class slab caches with per-CPU magazines in front;
   - `heap_index.rs`'s algorithm behind them for mid-size requests, over frame-backed spans;
   - large requests as mappings of discontiguous frames (section 6).
3. Allocation failure is an error. It first runs reclaim hooks; it does not panic by itself. Each panicking
   caller is converted (section 7).
4. A buddy allocator with zones (DMA32 and NORMAL on both architectures) and per-CPU page caches replaces
   the frontier and the global LIFO list. Large contiguous runs are available after boot (section 5).
5. E1 exposes what E3 (page cache, dirty data, staging copies, reclaim) and E10 (socket and packet buffers)
   need to move off the fixed heap (section 8).
6. No fixed RAM ceiling anywhere in this design (section 9).

### 2.2 Non-goals (and who owns them)

- Page cache, lazy mmap, readahead, writeback, the page daemon and OOM victim selection: E3.
- Sleepable allocation contexts and direct reclaim that sleeps: E2. Until E2, E1's paths do not sleep.
- Page migration and compaction: E3 for page-cache pages, E12 with superpages.
- Transparent superpages and large file-cache pages: E12.
- Libc malloc: E7. The `memory.malloc-*` bbench rows measure libc, not E1.
- PCID and IPI shootdowns: E9. ARM64 ASIDs landed in Phase 1.6 (4b2177f7).
- Swap: not now (DEV-29 Q4). Section 5.7 keeps room for it.
- NUMA placement. The section layout of section 4.2 leaves room for per-node arrays, but E1 does not
  implement nodes.
- Reclaiming ARM64 boot-services and loader memory (UEFI types 1 to 4) after devices are reset. These stay
  reserved, because firmware DMA can still be in flight after ExitBootServices
  (`phys_memory.rs:11-15`). The complete map of section 4.5 makes a later reclaim possible, but E1 keeps
  today's policy, and no effort owns that reclaim yet (14.10).

### 2.3 Invariants kept (the audit's keep list)

- Frame generation leases: double, stale and unallocated returns are refused, and a refusal leaks rather
  than reuses (section 4.3).
- Flush before free: a frame's last reference is dropped only after its translation is invalidated
  (`ReleasedLeaf`, `FlushedLeaf`, `LeafBatch` in `process_memory.rs`). The new kernel mappings of
  section 6.5 follow the same rule.
- Leaf custody records and `leaf_refs` semantics, including `LEAF_EXTERNAL`.
- The fallible-allocation discipline: hooks that run after the disk has changed use only capacity reserved
  before it (`file_map.rs:16-20`).
- `heap_index.rs`'s algorithm: two class heads per allocation and O(1) coalescing.
- The `/proc/breenix/frames` census and its owner rows. The suites' memory record reads them
  (`docs/suites/README.md`, "Memory record"), so the owner set does not change; new detail goes in a new
  file.

## 3. Layering

From the bottom up:

```
memory map (x86 bootloader regions; ARM64 UEFI map or DT)    -- 4.1, 4.5, 4.6
  -> boot carve (metadata arrays, direct-map tables)           -- 4.1, 4.2
  -> frame metadata sections (FrameMeta per 4 KiB frame)        -- 4.2, 4.3
  -> buddy allocator per zone, mobility-grouped pageblocks     -- 5
       -> per-CPU page caches (order 0)                         -- 5.4
  -> kernel VA windows: span window, vmap window, stack window  -- 6.5
  -> slab caches (16 B .. 4 KiB) + per-CPU magazines           -- 6.2, 6.3
  -> span arenas running heap_index (4 KiB .. 512 KiB)          -- 6.4
  -> vmap allocations (> 512 KiB, discontiguous frames)         -- 6.5
  -> GlobalAlloc + explicit fallible APIs + DMA API             -- 6.6, 5.6, 7
  -> reclaim registry (shrinkers), watermarks, OOM record       -- 7
```

Each algorithm is a pure module with no kernel dependencies. Each takes its frames, CPU id and clock as
parameters, as `heap_index.rs` and `contiguous.rs` already do. That lets host test crates include it with
`#[path]`, as `tools/heap-host-tests` and `tests/frame_allocator_contiguous.rs` do today. The kernel side is
glue: locks, interrupt masking, the direct map and page tables.

## 4. Physical memory: memory map, direct map, frame metadata

### 4.1 One range set and a boot carve

- Both architectures normalise their memory description into one sorted, disjoint, page-aligned set of
  usable RAM ranges.
  - x86: the bootloader's `MemoryRegions`, less the 1 MiB floor and the AP trampoline run.
  - ARM64: the same firmware descriptions the kernel reads today, with the clip to 4 GiB removed
    (section 4.4). Removing the kernel's clip is not enough on its own, because three limits upstream of
    it also drop RAM:
    - `arm64-boot-contract`'s `RangeSet` holds at most `MAX_RANGES = 32` ranges
      (`libs/arm64-boot-contract/src/phys_memory.rs:35`) and sets `truncated` when it drops one
      (lines 122-127, 168-171). On the device tree path, E1-1 feeds the kernel's growable range set
      straight from the contract's existing visitor (`fdt::walk`, line 488), so the fixed set is no longer
      on the frame-pool path.
    - On the UEFI path, the loader filters the final map into that fixed set and copies the result into
      `HardwareConfig`'s 32-entry `ram_regions` array, and the kernel sees only the array (section 1.5).
      Splitting the filter in the kernel cannot recover ranges the loader did not pass. E1-1 changes the
      handoff instead: the loader passes the final map itself, and the kernel filters it (section 4.5).
    - Once neither path uses the fixed set for the frame pool, no RAM depends on it. It stays only where
      a loader-side caller still needs a bounded set, and there its `truncated` flag becomes a boot error
      rather than a silent drop.
    - The output address width is fixed at 40 bits (`TCR_IPS_40BIT`, `arch_impl/aarch64/boot.S:82`, and
      the same constant in `parallels-loader/src/page_tables.rs:112`), so RAM at or above 1 TiB cannot be
      mapped. E1-2 sets TCR_EL1.IPS from ID_AA64MMFR0_EL1.PARange (Arm ARM, the ID_AA64MMFR0_EL1 and TCR_EL1
      register descriptions) at both sites. RAM above the width the CPU reports is excluded from the range
      set and counted in `/proc/breenix/kmem`, so it is reported rather than silently missing.
- There is no `MAX_REGIONS`. The range set's storage grows by a page at a time if the firmware describes
  more ranges.
- The kernel writes the set's own pages as it builds them, so they must be RAM that the live tables
  already map writable. The set can describe RAM that is not mapped yet, but its storage cannot be in it.
  - On ARM64, each storage page, the first and each growth page alike, comes from usable RAM inside the
    boot window, `direct_map_ram_window` (below `DIRECT_MAP_RAM_END`). Each page must also pass a write
    probe, `AT S1E1W` at its `HHDM_BASE + pa` with the `PAR_EL1` checks of 4.5.4. Pages are written
    through that address.
  - The largest usable range may lie above 4 GiB, outside the map, on any machine with more RAM above
    4 GiB than below it. A rule of "a page from the largest range" would then put writable bookkeeping
    in an unmapped slot, and the first write would fault before the boot can print.
  - On x86 the bootloader's physical-memory mapping covers the described RAM (4.6), so any usable page
    qualifies.
- Building the set takes two passes over the firmware description, after the in-place sort (4.5.5) on
  the UEFI path. The first pass streams the same filtered usable intervals the second pass inserts. It
  picks the largest one inside the window, so the storage page is a page the set would hold anyway. The
  second pass fills the set. A growth page is carved from the set with `below` set to the window's end,
  and is probed the same way.
- If the window holds no usable page that passes the probe, the build stops, with that reason named, as
  `FramePoolSource::Unavailable`.
- A boot carve takes `(bytes, align, below)` and removes the highest fitting run from the range set. It
  feeds the metadata pages, section descriptors and directory (4.2), and ARM64's extra direct-map tables (4.4). It returns
  an error instead of panicking. A boot that cannot carve its metadata still stops, at an explicit
  `expect` naming the shortfall.
- After the buddy allocator is seeded (5.1), the carve is closed. The range set is not allocated from again.

### 4.2 Frame metadata sections

- Each piece of the metadata fits in one contiguous 4 KiB page, and address-space holes cost
  0 bytes below the top level. A sparse map can have ample RAM in total and still no 1 MiB run to spare, so
  a design that needs a contiguous array per section can fail to place it. A flat table indexed by
  section also grows with the highest address, holes included.
- Metadata pages: one 4 KiB page holds 4096 / `size_of::<FrameMeta>()` entries (128 at 32 bytes), so it
  describes 512 KiB of physical address space. A metadata page exists only where that 512 KiB holds
  usable RAM. Each page is carved separately and can come from any range the direct map covers (4.4).
- Sections of 2^15 frames (128 MiB, aligned): a section that holds any usable RAM has one 2 KiB descriptor,
  an array of 256 pointers to its metadata pages. A null pointer means "no RAM here".
- The directory is two-level and sparse:
  - a root with one 8-byte entry per 64 GiB of physical address space, up to the highest usable frame;
  - leaf pages of 512 section-descriptor pointers, present only for a 64 GiB span that holds RAM.
- Lookup: `root[pfn >> 24]`, then `leaf[(pfn >> 15) & 511]`, then `section[(pfn >> 7) & 255]`, then
  `page[pfn & 127]`. That is four dependent loads, O(1), each in a structure that is at most one page. A
  null at any level is `RefusedUntracked`. `frame_ordinal`'s O(regions) scan goes.
- Sizes:
  - an entry is 32 bytes, so metadata is 0.78% of the RAM it describes, rounded up to 512 KiB per range edge;
  - a section with RAM adds a 2 KiB descriptor (0.0016% of 128 MiB);
  - a 64 GiB span with RAM adds one 4 KiB leaf page;
  - holes cost 8 bytes of root per 64 GiB of address space and 0 bytes below it. A machine whose highest
    frame is at 256 TiB has a 32 KiB root.
- Worked numbers:
  - the 512 MiB QEMU rig: 4 sections, 4 MiB of metadata pages, 8 KiB of descriptors and one leaf page.
    Today's ledger and free-list capacity for those 131,072 frames take up to about 2.5 MiB of the heap;
  - the R240's 8 GiB: about 64 MiB of metadata pages and about 128 KiB of descriptors, outside the heap.
    Today it is up to 40-48 MiB inside it.
  - 32 bytes is more than today's 12-byte slot plus 8 bytes of list capacity. It buys O(1) buddy links and
    a slab back-pointer, and it scales with RAM instead of with a fixed heap.

### 4.3 FrameMeta and the lease semantics

The entry layout, 32 bytes:

| Field | Bytes | Meaning |
|---|---|---|
| `state_gen: AtomicU32` | 4 | Today's encoding unchanged: 2 state bits (`ST_NEVER`, `ST_ALLOCATED`, `ST_FREE`) and a 30-bit generation that only increases. |
| `leaf_refs: AtomicU32` | 4 | Today's mapping count, including `LEAF_EXTERNAL`. |
| `site: AtomicU16` | 2 | Today's allocation-site index for the census. |
| `owner: AtomicU8` | 1 | The `FrameOwner` tag `allocate_frame_for` sets, kept per frame instead of per site. |
| `flags: AtomicU8` | 1 | `BUDDY_HEAD`, `PCP_CACHED` (in a per-CPU cache), `TAIL` (inside an allocated block), and the mobility class (5.5). |
| `order: u8`, `zone: u8`, pad | 4 | Buddy order of a free head or allocated block, and the zone index. |
| `use: [u64; 2]` | 16 | A union. Free: the buddy list's previous and next pfn. Slab: the slab descriptor's address and the cache id. Span: the span's address. Otherwise 0. |

The lease rules carry over word for word:

- A claim moves `ST_NEVER` or `ST_FREE` to `ST_ALLOCATED` and increments the generation in one CAS, then issues
  `FrameLease { pfn, generation }`. The index becomes the pfn (u64) instead of the ordinal (u32).
- A return with a lease whose generation does not match is `RefusedStale`. A return on `ST_FREE` is
  `RefusedDoubleRelease`. On `ST_NEVER` it is `RefusedNeverAllocated`. A frame with no metadata page is
  `RefusedUntracked`. A frame with live leaf references is `RefusedLiveLeaf`. Each refusal leaks the frame
  and counts it, as now.
- A frame in a per-CPU cache or on a buddy list is `ST_FREE` in `state_gen`; `flags` says where.
  `LostContended` disappears: a free list threaded through the metadata needs no capacity, so each return can
  be recorded.
- A block of order n is claimed frame by frame: each frame's generation advances. The block lease records
  the head pfn, the order and the head's generation.
- `BlockLease` is neither `Copy` nor `Clone`, unlike today's `FrameLease` (`frame_allocator.rs:241`). A
  return or a split takes it by value, so one block lease authorises exactly one of them.
- A block return runs in two passes. Both apply to each of the block's 2^n frames, the head included:
  1. Check, with no writes: the head's generation matches; each tail is `ST_ALLOCATED`, flagged `TAIL`,
     with the lease's order; and each frame's `leaf_refs` is 0. A failure refuses the return
     (`RefusedLiveLeaf` for a mapped frame) and leaks the block, as a refusal does today.
  2. Transition each frame by today's per-frame rule (`return_lease`, `frame_allocator.rs:1119-1132`):
     re-read `leaf_refs`, then compare-exchange `ST_ALLOCATED` to `ST_FREE`.
     `acquire_leaf_mapping` raises `leaf_refs` before it re-checks the state (lines 524-533), so a mapping
     that races the return either sees `ST_FREE` and backs out, or is seen by the return's re-read.
     If any frame is refused in this pass, the block is leaked whole. Frames already moved stay `ST_FREE`
     with no list flag, are counted as leaked, and are not put on a list. So a later return of one of
     them is refused as a double release, and 0 of them are reused.
  The block is inserted into the buddy only when 2^n of its 2^n frames have moved.
- `split_lease(BlockLease) -> per-frame leases` consumes the block lease. Under the zone lock it clears
  `TAIL` and sets order 0 on each frame, and it advances the head's generation. The per-frame leases it
  issues carry each frame's current generation. A forged or retained copy of the block lease then fails
  the head-generation and `TAIL` checks. `split_lease` is for callers that free pages one at a time; the
  existing `allocate_contiguous_frames` keeps its per-frame contract by calling it.
- `EXTERNAL_LEAF_SPANS` is deleted (section 1.1: no code writes it). `register_external_leaf_frame`, which
  marks RAM frames, is unchanged.

The census walks the directory instead of the chunks. `/proc/breenix/frames` keeps its lines and owner set.
Zone, order and per-CPU cache counts go in a new `/proc/breenix/kmem`.

### 4.4 The direct map covers the described RAM

- Before the buddy is seeded, ARM64 builds direct-map entries for each usable range above the boot
  window, at `HHDM_BASE + pa`.
  - It uses 1 GiB block descriptors where a range covers an aligned GiB, 2 MiB blocks elsewhere, and 4 KiB
    pages only at unaligned edges. Table pages come from the boot carve with `below` set to the end of
    the boot window (`DIRECT_MAP_RAM_END`), because the kernel writes them through the existing direct
    map before the new entries exist. The carve's default, the highest fitting run, would otherwise pick
    pages in the RAM those tables are about to map: on E1-2's 6 GiB fixture that is near 7 GiB, above the
    window. If the boot window cannot spare the table pages, the extension stops with that shortfall named
    and the range set keeps only the RAM below the window, as today.
  - The carve's users are ordered by what they can reach: E1-2's table pages from the boot window first,
    then the metadata of 4.2 from anywhere the extended direct map covers.
  - The attributes are those of the existing normal-memory entries.
  - Entries are written only where the descriptor was invalid, so no break-before-make sequence is needed
    (Arm ARM, translation table updates). Then `dsb ishst; isb`.
- `direct_map_ram_window`'s clip goes, and the frame pool covers the described RAM.
- On x86-64, the bootloader's dynamic physical-memory mapping covers RAM. E1-2x's move to per-slot
  PDPTs leaves the boot translations unchanged (the #3264 fixture checks two slots), so E1-3's
  carved metadata can keep using those addresses across the boot, master and process roots.
- `PhysAddrWrapper::from_kernel_virt` already uses the CPU's own translation (`AT S1E1R` on ARM64, a table
  walk on x86), so it needs no change.

### 4.5 The complete UEFI memory map reaches the kernel (ARM64)

The loader stops filtering. It passes the final map itself, as the firmware returned it, and the kernel
filters it in one place. No fixed array sits between the two.

#### 4.5.1 What the UEFI specification defines (UEFI 2.10)

- `GetMemoryMap()` (§7.2.3) fills a caller's buffer with `EFI_MEMORY_DESCRIPTOR`s and returns the map's
  size, a `MapKey`, a `DescriptorSize` and a `DescriptorVersion`.
  - The stride is `DescriptorSize`: "OS software must use the DescriptorSize to find the start of each
    EFI_MEMORY_DESCRIPTOR in the MemoryMap array". A firmware may report more than the structure's size.
  - `EFI_MEMORY_DESCRIPTOR_VERSION` is 1. Its fields are `Type` (u32 at offset 0), `PhysicalStart` (u64
    at 8), `VirtualStart` (u64 at 16), `NumberOfPages` (u64 at 24) and `Attribute` (u64 at 32), so 40
    bytes. Bytes past 40 in a longer stride are not interpreted.
  - `PhysicalStart` is aligned to 4 KiB and is not above `0xffff_ffff_ffff_f000`. `NumberOfPages` is not
    0 and describes no page that starts above that address.
  - A buffer that is too small gets `EFI_BUFFER_TOO_SMALL`. The buffer for the next call "should be bigger
    than the value returned in MemoryMapSize, since allocation of the new buffer may potentially increase
    memory map size".
  - Attribute bits used here: `EFI_MEMORY_RUNTIME` (bit 63), and `EFI_MEMORY_SP` (bit 18), which marks
    specific-purpose memory set aside for particular drivers.
- `ExitBootServices()` (§7.4.6) takes the `MapKey` of the latest `GetMemoryMap()`. A stale key returns
  `EFI_INVALID_PARAMETER`, and the loader must call `GetMemoryMap()` and `ExitBootServices()` again. The
  firmware may shut boot services down in part on the first call. After that first call, the loader may
  call only the Memory Allocation Services.
- `AllocatePages()` and `AllocatePool()` (§7.2.1, §7.2.4) take a memory type. The values
  `0x8000_0000..=0xFFFF_FFFF` are reserved for OS loaders. Pool allocations are 8-byte aligned.
- On AArch64, boot services run with an identity mapping (§2.3.6), so an address the loader holds before
  exit is a physical address.

#### 4.5.2 The loader: a buffer allocated before the final `GetMemoryMap()`

- The loader keeps using the `uefi` crate's `exit_boot_services`, with a Breenix memory type instead of
  `LOADER_DATA`: `MemoryType::custom(BOOT_MAP_MEMORY_TYPE)`, where `BOOT_MAP_MEMORY_TYPE = 0x8000_4252` is
  in the OS-loader range and no other allocation uses it. The constant lives in `arm64-boot-contract`.
- The crate's documented contract (version 0.33, the `exit_boot_services` and `MemoryMapMeta`
  documentation) is:
  - the returned map is backed by a pool allocation of the given type;
  - exiting is retried at most once;
  - the buffer is not freed, because boot services are gone.
  The crate also shuts down its own logger and allocator, which the loader relies on today.
- The ordering then follows from the specification, not from the crate's internals. Any allocation after
  a `GetMemoryMap()` changes the map, and with it the key, so `ExitBootServices()` with that key fails.
  So when the exit succeeds, the map whose key it used already contains each allocation made before it,
  the buffer included. No allocation is possible after a successful exit.
- The kernel does not trust that ordering blindly. The final map must describe its own buffer with a
  `BOOT_MAP_MEMORY_TYPE` descriptor, or the kernel refuses the map (rule 6 of 4.5.5). A map taken before
  the buffer existed cannot pass that check.
- Rejected alternative: the loader's own `GetMemoryMap`/`AllocatePages`/`ExitBootServices` sequence on the
  raw boot-services table. It would let the loader place the buffer below 4 GiB, but it duplicates the
  crate's retry, and it would have to disable the crate's logger and allocator by hand. Because a pool
  buffer can land anywhere, the loader maps it instead (4.5.4).
- Rejected alternative: a fixed array in the loader's image. That needs no allocation, but it is a fixed
  ceiling on the descriptor count, which section 9 rules out.
- Then, in place of today's code:
  - The loader's early map read, `populate_ram_regions` (`main.rs:127, 465`), keeps its own job. It finds
    the RAM base that sets `ram_base_offset` for VMware's relocation (`main.rs:124-157`), and it feeds the
    `[ram]` log lines (`main.rs:129-140, 198-203`). But it now keeps its result in a loader-local value
    instead of `HardwareConfig.ram_regions`, which the final map overwrote anyway.
    - The base it uses becomes the lowest one it found. Today the code takes the first entry
      (`main.rs:148-149`). The two differ only if the firmware lists RAM out of address order.
    - The filter loop (`main.rs:376-387`) goes, and `ram_region_count` is written as 0.
  - The loader checks the map's metadata before it reads a single descriptor. Today's runtime-region
    loop (`main.rs:388-399`) iterates `final_map.entries()`, and the crate's `MemoryMap` API hands out a
    `&MemoryDescriptor` at each multiple of `desc_size`. At a 44-byte stride the second of those
    references is misaligned, so the loader would act on a malformed map before the kernel's checks run.
    `arm64_boot_contract::uefi_map::check_meta(meta, buffer_len)` comes first, with the kernel's
    structural rules 2 to 4 (4.5.5), plus two more:
    - `meta().map_size` is at most `buffer().len()`. The wire length is `meta().map_size`, the bytes the
      firmware wrote. `buffer().len()` also counts the pool's spare capacity.
    - `meta().desc_size` converts to `u32` without loss, checked with `u32::try_from`.
  - When the check passes, the runtime-region loop reads the final map through the contract's
    stride-aware reader, which reads each field by byte offset from the slice
    `buffer()[..meta().map_size]`. It forms no `&MemoryDescriptor`, and `final_map.entries()` is not
    used.
  - When the check fails, the loader cannot go back to the firmware, because boot services have exited.
    It skips the runtime-region loop, writes `rtc_get_time = 0`, and records the failed rule in
    `UefiMapHandoff.loader_check`. The kernel then refuses the map with that rule named (4.5.5).
  - The loader records `map_phys` (`buffer().as_ptr()`), `map_size` (`meta().map_size`),
    `descriptor_size`, `descriptor_version` and `loader_check` in `HardwareConfig` (4.5.3), and leaks the
    owner with `core::mem::forget`.
  - The code between the exit and the jump does not allocate, as today.
  - The exit and these steps are one function, `handoff::exit_and_encode(config)`, which `main.rs`
    calls. E1-1's host test runs that same function over a fake firmware table.
- Before exiting, while it can still print, the loader checks that the kernel accepts v8 (4.5.3).

#### 4.5.3 `HardwareConfig` v8, and compatibility in both directions

- One definition. `HardwareConfig` moves into `arm64-boot-contract`, and both copies go
  (`hw_config.rs:49-148`, `platform_config.rs:777-823`). It is two `repr(C)` parts:
  - `HardwareConfigV7`, today's fields exactly. Its layout does not change, so `magic`, `version` and
    `uart_base_phys` stay at offsets 0, 4 and 8. The loader's handoff stub already reads
    `uart_base_phys` at `[x3, #8]` (`kernel_entry.rs:74`).
  - `UefiMapHandoff`, appended after `boot_seed`: `map_phys: u64`, `map_size: u64`,
    `descriptor_size: u32`, `descriptor_version: u32`, `loader_check: u32` (0, or the number of the rule
    the loader's check refused, 4.5.2) and `_reserved: u32`.
- `HARDWARE_CONFIG_VERSION` becomes 8. A v8 loader writes both parts, with `ram_region_count = 0`. The
  `ram_regions` array keeps its place in the layout, but v8 does not use it.
- The kernel accepts versions 7 and 8 with the magic.
  - It reads `HardwareConfigV7` by reference, and reads `UefiMapHandoff` only when the version is at
    least 8. A v7 loader's static ends at `boot_seed`, so a reference to the v8 type over it would claim
    bytes that loader did not write.
  - Version 8: the pool comes from the map (4.5.5), source `UefiMemoryMap`.
  - Version 7, from an older loader: today's path through `ram_regions`, at most 32 ranges, under a new
    source, `UefiRegionListV7`. The boot line says so. When `ram_region_count` is 32 it also says RAM may
    be missing, because a v7 loader drops ranges without saying (1.5). The older loader still boots the
    newer kernel.
- Newer loader, older kernel. Each kernel before E1-1 accepts only version 7, and fails the boot
  unreadably on anything else (1.5). So the loader decides before it exits boot services.
  - A kernel from E1-1 on exports `#[used] #[no_mangle] #[link_section = ".rodata.breenix_handoff"]
    static BREENIX_HANDOFF_VERSIONS: [u32; 2] = [7, 8]` (lowest and highest accepted).
  - The static must survive the link. The kernel's own code does not read it, and the Rust Reference says
    `#[used]` keeps an item in the object file but leaves the linker free to remove it. The ARM64 linker
    script's `.rodata` rule (`linker.ld:84-91`) has no `KEEP`. So E1-1 adds
    `KEEP(*(.rodata.breenix_handoff))` as the first line of that output section. If a future link drops
    the static anyway, the loader finds no symbol and refuses loudly rather than guess a version.
  - The existing `find_symbol` (`kernel_load.rs:329-443`) cannot find it. It skips a symbol whose type
    is not `STT_FUNC` (line 426) and returns only `st_value`, and a static is `STT_OBJECT` (gABI,
    symbol table, symbol type). `kernel_main`'s lookup keeps that function unchanged. The version gets a
    new, bounded `find_object_symbol`, which returns the 8 bytes or a named reason:
    - the symbol's type is `STT_OBJECT` and its `st_size` is 8;
    - `st_shndx` names a real section (not `SHN_UNDEF`, `SHN_ABS` or `SHN_COMMON`, and less than
      `e_shnum`), and that section is `SHT_PROGBITS`, so the bytes are in the file;
    - `[st_value, st_value + 8)` lies inside `[sh_addr, sh_addr + sh_size)`, with no overflow;
    - the bytes are read at `sh_offset + (st_value - sh_addr)`, and that range lies inside the ELF image.
    No load-address translation is involved: `vaddr_to_paddr_offset` (`kernel_load.rs:251-254`) is the
    last segment's offset, not each segment's.
  - If the symbol is missing or 8 is outside the range, the loader prints "kernel accepts HardwareConfig v7
    only; this loader writes v8" (or the range it found) on the UEFI console and the UART. Then it returns
    `EFI_INCOMPATIBLE_VERSION` from its entry point without exiting boot services. The firmware's boot
    manager has control again, and a kernel that cannot read the config has not run.
  - A stripped kernel is refused the same way, loudly. The loader already needs the symbol table to find
    `kernel_main`.
- The kernel's own backstop. A version it does not accept (9 from a future loader, for example) no
  longer fails an `assert!`. The kernel configures its UART from `uart_base_phys` and `uart_type`, which
  stay at offsets 8 and 20 in each version. It prints "HardwareConfig v9 refused: this kernel accepts
  v7..v8" and halts in a `wfe` loop.
- v7 acceptance stays until the coordinator retires it. Retiring it raises the kernel's lowest accepted
  version in its own PR.

#### 4.5.4 Where the map is mapped, and when its memory is released

- The kernel sorts the map in place (4.5.5), so each page of the buffer must be mapped writable, as
  normal write-back memory, at its own physical address. Mapped and readable is not enough:
  - The loader reserves kernel segments in 4 KiB pages (`kernel_load.rs:224-231`), but it gives each
    2 MiB block a segment touches that segment's permissions (`kernel_block_attr`,
    `page_tables.rs:245-284`). Firmware can place the pool in free pages at the end of a text or rodata
    block, which then translate read-only.
  - On VMware the low window `0x4000_0000..0x6000_0000` translates to the IPA plus `ram_base_offset`
    (`page_tables.rs:457-504`), so an address in that window that translates may still not be the buffer.
- The loader maps the buffer when it builds its tables. `build_page_tables` runs inside
  `jump_to_kernel` (`kernel_entry.rs:28`), after `ExitBootServices` has returned, so the buffer's
  address is known by then. It takes `[map_phys, map_phys + map_size)` from `UefiMapHandoff`, rounded
  out to pages, and maps it in TTBR0 only, the identity map the kernel reads it through:
  - Inside `[0, 4 GiB)`, which the loader's tables already map on both loader platforms
    (`page_tables.rs:387-574`): a 2 MiB block the buffer touches keeps its entry when the loader chose
    `RAM_DATA_BLOCK` or `NORMAL_BLOCK` for it (normal memory, writable at EL1). Any other block (kernel
    text or rodata, device, the NC DMA block, or an alias to a different physical address) is split into an L3 table in TTBR0. The buffer's pages
    get page descriptors with `RAM_DATA_BLOCK`'s attributes: writable, with PXN and UXN set. The block's
    other pages keep its own attributes, so the kernel image's W^X bits do not change.
  - Above 4 GiB: in a 1 GiB slot the loader has already mapped for its own image or table storage
    (`page_tables.rs:576-613`), the buffer is covered by that `NORMAL_BLOCK`. In any other slot the loader
    installs L1 (outside L0[0], 512 GiB and up), L2 and L3 tables that map exactly the buffer's pages,
    using 2 MiB blocks only for blocks the buffer fills. Pages beside the buffer stay unmapped.
  - The tables come from the loader's static `PageTableStorage`. No allocation is needed after the
    exit. If it runs out, `alloc_table`'s existing "out of page tables" assertion prints on the UART.
  - TTBR1 gets no entry for the buffer. A 1 GiB block there would cover holes, and E1-2 writes TTBR1
    entries only where the descriptor is invalid (4.4), so it could not later install the finer entries
    it plans. The kernel does not read the buffer at `HHDM_BASE + pa`.
  - Per DEV-39, an existing writable identity block shared with the loader retains its execute
    permissions. Where a buffer page can be mapped separately, set PXN and UXN and leave adjacent
    translations intact.
  - Secondary CPUs load CPU 0's TTBR values (`boot.S:1042-1065`), so the loader's tables stay in use
    until the kernel replaces TTBR0 for the first user address space. The buffer entries are gone then.
    By that point the kernel has finished with the buffer.
- The kernel reads the map once, in `init_from_parallels`, where it reads the array today
  (`main_aarch64.rs:728-733`). That is before another CPU starts and before TTBR0 is replaced.
  - First it probes each page of the buffer with `AT S1E1W` (Arm ARM, address translation
    instructions), and reads `PAR_EL1`. The page passes only when `F` is 0, `PA` equals the page's own
    physical address, and `ATTR` is the normal write-back encoding the loader programs into MAIR
    (index 1, `0xFF`). If a page does not pass, the kernel refuses the map with the page and the reason
    (no translation, read-only, another PA, or not normal memory). A fault this early would end the boot
    with no message.
  - The sort, and each other access to the buffer, uses the identity address the probe checked.
- Release.
  - The buffer's type is not conventional memory, so it is outside the usable set while the kernel reads
    it. The kernel treats it as reserved until it has consumed it.
  - What is released is only the buffer's proven backing: the pages of the one `BOOT_MAP_MEMORY_TYPE`
    descriptor that rule 6 of 4.5.5 found covering `[map_phys, map_phys + map_size)`. Any other
    descriptor of that type is not released. It stays reserved and is counted, because the map does not show
    what it holds. Within that one pool allocation, no other live data is in those pages. The firmware's pool
    bookkeeping in them died at exit.
  - Those pages pass through the same filters as a conventional descriptor before they enter the set.
    Being the buffer's own does not make a page usable:
    - the descriptor's attributes: `EFI_MEMORY_RUNTIME` or `EFI_MEMORY_SP` set means no page is released;
    - the overlap sweep: a page that another descriptor also describes stays out, for example one that
      overlaps `EfiACPIMemoryNVS`;
    - the kernel's fixed ranges (`kernel_fixed_ranges`, `platform_config.rs:116-119, 217-221`), relocated
      by `ram_base_offset`. They include the per-CPU stacks at `0x4300_0000..0x4400_0000`, which the
      loader does not reserve from firmware. Only the loader stack below them is reserved
      (`main.rs:449-457`), so a pool allocation can land in the per-CPU stacks. Reading the map there is
      safe, because no secondary CPU has started. Releasing those pages would let the carve or the
      buddy hand out a page that a CPU later uses as its stack;
    - the address-width window (4.1), and E1-1's 4 GiB clip until E1-2 removes it.
  - The release is an insert into the range set of what survives, in its own step after the second pass
    (4.1) and before the first carve. It comes after the last access to the buffer, the sort included. Its
    count is the released bytes, and the bytes the filters held back are counted by reason.
  - No code reads the buffer after that. The runtime ranges the kernel keeps are in `HardwareConfig`'s
    own array (`firmware_rtc::configure`), and the kernel takes each count it reports during the passes.
  - `HardwareConfig` itself stays in loader data and is not released, as today.
- When the kernel has the map, the range set no longer needs `HardwareConfig.runtime_regions` for RAM
  safety: runtime descriptors are excluded by attribute (4.5.5). The 64-entry runtime array stays for
  `GetTime`, and on overflow it still turns `GetTime` off (`main.rs:390-393`).

#### 4.5.5 Validation

There are two classes of check. A structural failure refuses the whole map: the pool becomes
`FramePoolSource::Unavailable(reason)`, and the boot stops with that reason at the existing panic
(`main_aarch64.rs:886`). A per-descriptor failure does not add RAM. It can only remove RAM, and each removal
is counted.

Structural, in order:

0. `loader_check` is 0. Otherwise the kernel refuses with the loader's rule. It then reads no descriptor,
   and it still runs its own rules below on the metadata, so the boot line names both.
1. `map_phys` is not 0 and is 8-byte aligned (the pool's alignment), and `map_phys + map_size` does not
   overflow.
2. `descriptor_version` is 1.
3. `descriptor_size` is at least 40 and a multiple of 8.
4. `map_size` is at least one `descriptor_size` and a whole multiple of it. The count is the quotient,
   and there is no upper limit.
5. Each page of `[map_phys, map_phys + map_size)` translates for a write, to its own physical address,
   as normal write-back memory (4.5.4).
6. A descriptor of type `BOOT_MAP_MEMORY_TYPE` covers `[map_phys, map_phys + map_size)`. It shows
   that the map was taken after its buffer was allocated.

Per descriptor:

- The kernel reads `Type`, `PhysicalStart`, `NumberOfPages` and `Attribute` at offsets 0, 8, 24 and 32 of
  each stride. It ignores `VirtualStart`, because the loader does not call `SetVirtualAddressMap`, and it ignores
  any bytes past 40.
- A descriptor is usable only when `Type` is 7 (`EfiConventionalMemory`) and neither `EFI_MEMORY_RUNTIME`
  nor `EFI_MEMORY_SP` is set. The first two conditions are today's rule (`phys_memory.rs:16-27`). The SP
  exclusion is new: the specification earmarks that memory for particular drivers.
- Malformed: `PhysicalStart` not aligned to 4 KiB, `NumberOfPages` of 0, or a range reaching past
  `0xffff_ffff_ffff_f000`. A malformed usable descriptor adds no RAM. A malformed other descriptor
  still reserves its bytes, rounded outward to pages with saturation.
- Overlap. The kernel sorts the descriptors in place by `PhysicalStart` with a heapsort over the stride
  (Williams 1964; Knuth vol. 3 §5.2.3). That uses no allocation and is O(n log n), and it does not depend
  on the firmware's order. The buffer is the kernel's to write until it is released. Then one sweep finds
  overlaps: a byte that more than one descriptor describes is unusable, whatever the types.
- RAM above the CPU's physical address width is excluded and counted (E1-2, 4.1).

The counts are the descriptors and the stride, the usable ranges and bytes, the malformed descriptors,
the overlapping bytes and the released bytes. They go on the boot line that already names the pool's
source (`main_aarch64.rs:878-899`), and into `/proc/breenix/kmem` once it exists.

### 4.6 x86-64: the bootloader already passes the whole map

- The bootloader and `bootloader_api` are pinned to one revision, 707db112 (`Cargo.toml:105`,
  `kernel/Cargo.toml:214, 226`), and are built into the same image as the kernel.
- `BootInfo.memory_regions` is a `MemoryRegions`, which `bootloader_api` documents as an FFI slice
  "semantically equivalent to `&'static mut [MemoryRegion]`". It is a pointer and a length, with no count
  limit in the handoff.
- Per the same documentation, the bootloader builds it from the firmware's map and marks the memory it
  uses itself, and regions marked `Usable` may be used freely. The kernel takes `Usable` only
  (`frame_allocator.rs:782-833`).
- So x86 already delivers a full map. Its one cap is the kernel's: `MAX_REGIONS = 128`
  (`frame_allocator.rs:20`, applied at lines 807-833). E1-1 removes it.
- The slice lives in memory the bootloader reports as its own, so the frame allocator does not hand it out, and the range
  set's carve cannot overlap it while the kernel is still reading it. E1 does not release it.
- No versioning question arises on x86. E1 does not change the x86 handoff, and the bootloader ships with
  the kernel from the same pinned revision. Which firmware types the bootloader reports as `Usable` is its
  documented contract, and E1 leaves it alone.

## 5. The buddy allocator, zones and per-CPU page caches

### 5.1 The buddy allocator

- A binary buddy system (Knowlton 1965; Knuth, TAOCP vol. 1 §2.5) per zone, with orders 0..=18 (4 KiB to
  1 GiB). The allocator itself puts no limit below a 1 GiB block, which E12's superpages need.
- Free lists are doubly linked through `FrameMeta.use`, not through the free pages. A free page is not
  written, so frames need not be mapped to be freed.
- Seeding: each usable range left after the boot carve is cut into the largest naturally aligned blocks
  that fit, inserted as free heads. Frames the kernel image, boot stacks and loader own are not seeded, so
  they stay `ST_NEVER`.
- Allocation of order n takes the smallest non-empty order k >= n from a per-zone non-empty bitmap (one
  `trailing_zeros`, as `heap_index.rs` finds its class), then splits down, pushing the upper halves.
- Free of order n finds the buddy at `pfn ^ (1 << n)`. If it is a free head of the same order, in the same
  zone and not `PCP_CACHED`, it is unlinked, merged, and the step repeats. Cost: O(max order) per free.
- One lock per zone, taken with interrupts masked. It is held only for list edits, not across zeroing,
  mapping or shrinkers.
- The frontier, `NEXT_FREE_FRAME`, `get_usable_frame`, `FREE_FRAMES`, `BOOTSTRAP_FREE_FRAMES` and the
  ledger chunks are deleted. `init_frame_ledger` goes because the metadata exists before the heap.

### 5.2 Zones

- Zones are defined by device addressing, not by platform. Both architectures have:
  - `DMA32`: frames whose device-visible address is below 4 GiB. On ARM64 VMware the device-visible
    address is the IPA (`platform_config::kernel_va_to_ipa`), so the boundary is computed in that space.
  - `NORMAL`: the rest.
- When RAM ends below 4 GiB (the 512 MiB rig), only `DMA32` exists. `NORMAL` requests are served from it.
- No 16 MiB ISA zone: no supported device declares an address limit below 32 bits. A driver whose limit is
  narrower fails its own init with an error instead of getting a special case (DEV-27(2)).
- Fallback order: `NORMAL` falls back to `DMA32`, which keeps a fallback reserve against those fallback
  requests only. `DMA32`'s own requests see only its watermarks (5.3). `DMA32` requests do not fall forward.
  - The reserve is min(`NORMAL` frames / 256, `DMA32` frames / 4). Without the second term, a small
    `DMA32` zone under a large `NORMAL` one has a reserve larger than itself. For example, 64 MiB below
    4 GiB and 64 GiB above gives 256 MiB, and `NORMAL` could never fall back. With it, the reserve is
    16 MiB, and 32-bit devices keep 3/4 of the zone (less its `min`) against `NORMAL` demand.
- ARM64's fixed 2 MiB non-cacheable block (`KERNEL_FIXED_RANGES[1]`) is a memory-attribute requirement for
  xHCI, not an address limit. It stays outside the buddy as it is.

### 5.3 Watermarks

- Each zone has `min`, `low` and `high`:
  - `min` = min(max(128 frames, zone frames / 1024), zone frames / 16);
  - `low` = `min` plus one step, and `high` = `min` plus two; a step is max(`min` / 4, zone frames / 512).
  They are computed from the zone's size at boot, with no upper constant. The zone / 16 term keeps a small
  zone usable: without it, a 1 MiB `DMA32` zone (256 frames) would hold half of itself as `min`. With it,
  `min` is 16 frames, and `high` stays under 1/10 of the zone for each zone size.
- An ordinary allocation that would take the zone below `min` enters the slow path (section 7.2).
- Allocations from interrupt context, and from inside reclaim, may use half of `min` (the emergency
  reserve) before failing.
- A thread that moves pages between memory and swap, or commits a BreenFS mount, may use all of `min`, once,
  after its ordinary attempt was refused (`Ctx::Paging`, docs/devices/swap.md).
- Crossing `low` sets the zone's pressure flag, which E3's page daemon waits on, and reaching `high` clears
  it. Both count the free frames without `DMA32`'s fallback reserve (5.2): a request that falls back is
  refused at `min` plus the reserve, so the daemon has to be called above that.

### 5.4 Per-CPU page caches

- Each CPU keeps, per zone and per mobility class (5.5), a list of order-0 frames. This is the magazine
  idea of Bonwick and Adams 2001 applied to frames.
  - The lists are per class so that a frame refilled from a `MOVABLE` pageblock cannot be handed to an
    `UNMOVABLE` request. One mixed list per zone would let a single cache scatter slabs and page tables
    across movable pageblocks, which undoes 5.5's grouping.
  - `batch` = clamp(zone frames / (1024 × CPUs), 8, 64), shared by the zone's three lists.
  - `high` = 4 × `batch` per list.
  - Allocation pops from its own class's list; an empty list refills `batch` frames of that class from the
    buddy under one zone-lock hold.
  - A free goes to the list of the class recorded in the frame's `FrameMeta.flags`, which is the class
    of the pageblock it was allocated from, not the class the freeing caller names. Above `high`,
    `batch` frames go back to the buddy.
- Each per-CPU list has its own spin lock, taken with interrupts masked.
  - On the owner it is uncontended, one atomic.
  - It lets any CPU drain another CPU's cache without an IPI.
  - Drains happen on watermark `min`, on a failed contiguous allocation (5.6), on CPU offline, and from the
    reclaim slow path.
- Cached frames carry `PCP_CACHED`, so the buddy does not merge them and the census counts them separately.

### 5.4a Bootstrap and CPU registration (page caches and magazines)

The per-CPU layers of 5.4 and 6.3 cannot assume per-CPU state exists when the first allocation runs:

- ARM64 builds its heap and frame pool (`main_aarch64.rs:903-908`) long before `per_cpu_aarch64::init`
  sets TPIDR_EL1 (line 1258). x86 runs `per_cpu::init` (`main.rs:202`) before `memory::init` (line 228),
  so the boot CPU's id is readable there, but no AP is registered.
- The scheduler's, the tracing layer's and ARM64's per-CPU arrays are fixed at 8 CPUs
  (`task/scheduler.rs:1961`, `arch_impl/aarch64/constants.rs:514`), and x86's stack layout at 256
  (`memory/layout.rs:213`). E1 must not add another such cap.

So:

- A global `KMEM_PERCPU` slot table is sized at boot from the CPU count firmware describes (the device
  tree's `cpus` node or MADT entries on ARM64; MADT on x86), and carved from the range set like the
  metadata. It holds one pointer per described CPU to that CPU's page caches and magazines. It is not
  sized from a `MAX_CPUS` constant.
- A slot starts null. While a CPU's slot is null, or while that CPU cannot yet name itself (ARM64 before
  TPIDR_EL1 is set), its allocations take the shared path: the zone lock for frames, and the slab cache's
  depot and slabs under the cache lock for objects. That path is correct, only slower, so allocation works
  from the first heap use with no per-CPU state.
- Registration: a CPU's caches are built from the shared path and published into its slot with a release
  store, by that CPU, after its per-CPU id is readable and before it enables interrupts. For the boot CPU
  that is right after `per_cpu_aarch64::init` or `per_cpu::init` and the heap; for an AP it is in its
  bring-up, before it joins the scheduler.
- The fast path reads its own slot with an acquire load. A remote drain reads a slot only after the
  owner has published it.
- CPU offline (when it exists) drains both layers into the shared ones and clears the slot.
- The 8-CPU caps above are E9's ("CPU identity beyond 8"). Until E9 a CPU past them is not brought up, so
  the memory layer has a slot for it that stays null.
- Cost on the anonymous fault: an allocation is one per-CPU pop and the lease CAS. Today it is a global
  IRQ-masked lock, an O(regions) ordinal scan, and the empty-span mutex.

### 5.5 Mobility grouping

Fragmentation comes from unmovable allocations spread across large regions (Wilson et al. 1995 survey
the general problem). So the buddy keeps 2 MiB pageblocks tagged with one of three classes:

- `UNMOVABLE`: slabs, page tables, kernel stacks, DMA.
- `RECLAIMABLE`: clean cache memory a shrinker can drop.
- `MOVABLE`: user anonymous pages, and page-cache pages once E3 can migrate them. Until then they behave as
  pinned, but they are still grouped.

An allocation takes from a pageblock of its own class. It takes a whole free pageblock before splitting
someone else's, and when it must take from another class it takes the largest free block there and
re-tags the pageblock when more than half of it is now its own. So unmovable kernel memory stays in few
pageblocks. That is what leaves contiguous runs available long after boot.

Deviation (DEV-282, Dec 5 2026): the block taken from another class goes whole onto the taker's lists, and
only a block of half a pageblock counts the pageblock's frames to decide the re-tag. Counting for each
frame taken read the pageblock's 512 entries per frame, and once the page cache's unmovable frames had
re-tagged most pageblocks, anonymous faults that took frames from them paid it (run
hl-allfix-20261205-a: memory.anonymous-touch went from about 15 ms in pairs 1 to 4 to about 170 ms from
pair 10). A smaller block leaves the pageblock's tag as it is; its frames return to their pageblock's
class when freed, and a pageblock changes class whole when it is free whole.

### 5.6 Contiguous runs after boot, and the DMA API

- `allocate_contiguous_frames(count, out)` keeps its per-frame result and gains an address limit:
  `allocate_contiguous_frames(count, limit, out)`. Today it has no limit, and its 7 callers (AHCI,
  RTL8139, xHCI, virtio `block_mmio` and `queue`, `gpu/dma.rs` and `memory/stack.rs`) take whatever run
  comes back. Drivers then test the address themselves and give up when it is above 4 GiB (see the driver list below).
  Each caller passes its limit, and drivers move to `dma::alloc`.
- The run is exact, not rounded to a power of two. RTL8139's receive buffer is exactly 3 frames
  (`RX_BUFFER_FRAMES`, `drivers/rtl8139.rs:68`). An allocator that only takes an order-2 block would refuse
  a free 3-frame run that is not inside one aligned 4-frame block, and that disables the device. So:
  1. it first takes a free block of order at least ceil(log2(count)) in the zone, `split_lease`s it, and
     returns the excess frames to the buddy at once;
  2. if the zone has no free block of that order or above, it looks for `count` frames made of adjacent free
     blocks of lower orders. For each free head below that order, it follows the frames after the block
     through `FrameMeta` while they are free heads, until `count` frames are covered, under the zone
     lock. This is the slow path, bounded by the zone's free heads times `count`. It claims the run's
     blocks in one zone-lock hold, or claims 0 of them;
  3. before failing it drains each CPU's page cache once and runs the reclaimable shrinkers (7.3), then
     repeats steps 1 and 2 once.
  - With no migration in E1, a request that still cannot be met fails, as today, but long after the
    frontier is gone.
- A new `memory::dma` API replaces the drivers' private `virt_to_phys` helpers (AHCI and most virtio
  drivers carry their own; `rg 'fn virt_to_phys'` lists them):
  - `dma::alloc(bytes, limit) -> DmaBuffer { virt, bus, len }` gives physically contiguous, zeroed frames,
    within the address limit (`limit` is `Dma32` or `Any`), with the CPU address and the device address;
    it does the IPA translation on VMware;
  - `dma::bus_address(virt, len) -> Result<u64, DmaError>` accepts only direct-map or static-image addresses
    whose whole range is physically contiguous. It refuses heap span or vmap addresses (6.5), which are not.
- Today ARM64's heap is one physically contiguous direct-map block, so a heap buffer handed to a device
  happens to work. After E1-9 it would not. The checked `bus_address` turns that into an error at the call,
  and E1-9 converts each caller it finds, using `dma::alloc`, which E1-8 has by then (section 11).

### 5.7 Room for E3 and for swap

- `FrameMeta` grows to 64 bytes when E3 adds the page cache's owner object, index, LRU links, flags and
  reference count. The entries per metadata page and the section descriptor length follow from `size_of::<FrameMeta>()`, so that is one constant (64 entries per page and 512 pointers per descriptor at 64 bytes). The cost is
  1.56% of RAM.
- The reclaim registry (7.3) has a context argument that E2 extends with "may sleep" and "may do I/O", and
  E3 with "may write back". Swap would be one more shrinker over anonymous pages, plus its own on-disk
  format (DEV-29 Q4). No part of E1 assumes anonymous memory is unreclaimable.

## 6. The kernel heap: slab caches, magazines, span arenas and large mappings

### 6.1 Routing

An allocation's layer is chosen from its `Layout`. The rows are tested in order, and the first match wins,
so each layout has exactly one layer:

| # | Request | Layer | Backing |
|---|---|---|---|
| 1 | size <= 4096 and align <= 4096 | slab cache of the class (6.2) | order-0 frames through the direct map |
| 2 | size <= 512 KiB and align <= 4096 | span arena running `heap_index` (6.4) | 2 MiB spans in the span window |
| 3 | otherwise: size > 512 KiB, or align > 4096 at any size | vmap allocation (6.5) | discontiguous order-0 frames in the vmap window |

- Alignment above 4096 is a property of the virtual address, so it goes to vmap, whose VA allocator
  aligns the extent to max(align, 4096). The frames under it need no alignment. Span arenas get only
  align <= 4096. `heap_index` places its boundary tag in-band before each block. A 4 KiB block aligned to
  2 MiB inside a 2 MiB span would have to start at offset 0, where the tag must be, so it cannot fit.
- An alignment larger than the vmap window returns `AllocError`. There is no fourth case.
- Zero-size layouts do not reach `GlobalAlloc` (Rust's allocation APIs handle them).

A free is routed by the pointer's address, not by its layout:

- an address in the span window or the vmap window belongs to that layer (two range compares);
- otherwise it is a direct-map address, and `FrameMeta.use` names its slab (6.2).

The layout passed to `dealloc` is then checked against the layer's own record of the block: the slab's
class, `heap_index`'s block size, or the vmap extent's length. A mismatch is corruption and panics with
both values, as in 6.2. So a `realloc` that keeps a block in place while its new size would route
elsewhere cannot send the later free to the wrong layer. An example is a 1 MiB vmap block shrunk to
300 KiB. The block stays in the layer that holds it until it moves.

The size limits are constants of the layout, not of RAM. The windows' sizes scale with RAM (section 9).

### 6.2 Slab caches

The design is Bonwick 1994's object caches over slabs, with single-page slabs, so no slab needs contiguous
frames and the heap works before the buddy lands.

- Classes, in bytes:
  - 16 to 160 in 16-byte steps;
  - 192, 224, 256, 288, 336, 400, 448, 512;
  - 576, 672, 816, 1024, 1360, 2048 and 4096.
  Above 128, each class is the largest multiple of 16 that fits a whole number of objects in a page (for
  example 816 is 5 per page and 1360 is 3). Each slab is one 4 KiB frame, reached through the direct map.
  The slab's bookkeeping is off-page (next bullet), so the whole page holds objects. Arithmetic: the tail
  left over in a page is at most 96 bytes (2.3%), for the 160 and 400 classes; it is 0 for each
  power-of-two class.
- A request with alignment above 16 bytes goes to the smallest power-of-two class at least
  max(size, align), up to 4096.
- The slab descriptor holds: cache, frame, the free-object list head (threaded through free objects), the
  in-use count, and partial/full/empty list links. Descriptors come from a self-hosting descriptor cache
  whose slabs hold their own descriptors in-page. `FrameMeta.use` points at the descriptor, so a free finds
  its slab from `pfn(ptr)` in O(1). A suite memory reading's release packs the descriptors into as few
  slabs as hold them (`SlabCache::pack`, DEV-351): each moves under its own cache's lock, and is recorded
  for its page before its old slot is reused, so the lock-free integrity check on free reads the
  record again after the descriptor.
- Per cache: lists of partial, full and empty slabs under the cache lock. At most one empty slab is kept;
  the rest go back to the page layer. The shrinker returns that last one too.
- Named caches with fixed object sizes and an optional constructor replace `memory/slab.rs`'s two bitmap
  caches. `SlabBox` keeps its API and loses its 64-slot limit.
- On free, a mismatch between the layout's class and the frame's cache is memory corruption, and it panics
  with both values. That is integrity, not allocation failure.

### 6.3 Per-CPU magazines

Bonwick and Adams 2001.

- Each CPU has, per cache, a loaded and a previous magazine of M rounds.
  - Allocation pops from the loaded one. If it is empty and the previous one is full, the two swap.
    Otherwise the CPU exchanges its empty magazine for a full one from the cache's depot. If the depot is
    empty, it fills from slabs.
  - Free is the mirror image.
  - M starts at 15, and grows when the depot lock is contended, as the paper describes.
- The magazine operation runs with local interrupts masked for a few instructions. On a CPU that is
  migration safety and interrupt reentry in one, and it allows allocation from interrupt handlers.
  - The fast path takes only its own CPU's magazine lock, which is uncontended unless a remote drain is
    running (as for the page caches in 5.4), and writes no cache line another CPU writes in normal
    operation.
  - It does not log, format or walk page tables, so it stays inside the interrupt-path rules in CLAUDE.md.
- Magazines come from a magazine cache that has no magazine layer of its own, which ends the recursion.
- Draining:
  - a CPU's magazines are flushed into the depot by its owner on request, or by any CPU under the per-CPU
    lock;
  - the depot's surplus beyond its recent working set is returned to slabs by a periodic trim from an
    existing kernel worker, not from the timer interrupt (a Tier-1 file), and by the shrinker.
  - Retained memory is bounded per CPU by 2 × M × object size per cache, plus the depot's working set.
    Hoard (Berger et al. 2000) names the failure such a bound prevents: memory freed on one processor that
    no other processor can reuse.

### 6.4 Span arenas running heap_index

- The span window is a kernel VA range divided into 2 MiB spans (6.5). A span is backed by 512 order-0
  frames mapped 4 KiB at a time. When the buddy can give an order-9 block (after E1-8), it is backed by that
  block with one 2 MiB mapping.
- Each span runs one `heap_index::Heap` (u32 offsets fit). Each CPU has an arena: a set of spans, a lock,
  and the spans ordered by free space.
- An allocation uses the arena of the CPU it runs on. A free goes to the span's owning arena, found from
  the address: `(va - window base) >> 21` indexes a span table. Taking another arena's lock for a
  cross-CPU free is correct; it is only slower.
- Growth: when no span in the arena has room, a new span is mapped. Shrink: a span whose `used()` drops to
  0 is unmapped, keeping one empty span per arena. The flush-before-free rule (6.5) applies to its
  frames.
- `heap_index.rs` gains two operations that use its boundary tags:
  - `grow_in_place(ptr, new)` succeeds when the next block is free and large enough;
  - `shrink_in_place(ptr, new)` splits off a free tail.
  This is the same algorithm. The two-class-head bound and O(1) coalescing still hold.

### 6.5 Kernel VA windows and the large-allocation layer

- Three windows in the kernel half, sized from RAM at boot:
  - span window: RAM size, rounded up to 1 GiB;
  - vmap window: 4 × RAM;
  - stack window (E1-10): reserved for kernel stacks.
  VA is plentiful: the 48-bit kernel half is 128 TiB, and mapping a window consumes table pages below its boot-installed root.
  The direct map (RAM), span window (RAM) and vmap window (4 × RAM) together take about 6 × RAM of it,
  which is the bound section 9 names.
- On x86-64, E1-2x preallocates a distinct PDPT for each kernel PML4 slot. The boot, master and
  process roots share those per-slot PDPTs. E1-5 reserves VA windows on that layout:
  - each window takes ceil(size / 512 GiB) PML4 slots of its own and uses the PDPTs installed by
    E1-2x;
  - a window mapper walks from the window's own PDPT and installs only lower-level entries;
  - an intermediate table is installed by a compare-exchange of the empty entry. The loser returns
    its zeroed page and uses the winner's. Leaf entries need no lock because the VA allocator gives
    each range to one owner.
- ARM64 has no TTBR1 page mapper today (`arch_impl/aarch64/mmu.rs` holds the boot-time block tables only).
  E1-5 adds one.
  - It installs table pages from the page layer, zeroed and made visible with `dsb ishst` before the table
    descriptor that links them is written. Then it writes 4 KiB or 2 MiB descriptors into invalid entries,
    then `dsb ishst; isb`.
  - Unmapping writes an invalid descriptor, then `dsb ishst`, then `tlbi vaae1is` per page (any ASID, inner
    shareable), then `dsb ish; isb` (Arm ARM, TLB maintenance). Without the `dsb ishst`, the TLBI can
    complete before a peer's table walker sees the invalid descriptor, and the peer can refill the old
    translation afterwards. The mapper calls the existing `arch_stub::tlb::flush_pages`
    (`memory/arch_stub.rs:937-948`), which already issues that sequence, instead of writing its own.
  - Kernel mappings are global and need no ASID, so this is independent of Phase 1.6's user ASIDs.
- vmap allocation:
  - VA comes from the vmap window's free-extent tree (ordered by start and by size). Its nodes come from a
    preallocated reserve, so it does not recurse into vmap.
  - Each allocation is followed by an unmapped guard page.
  - Frames are order-0 from the per-CPU caches and need not be contiguous.
  - `realloc` grows in place when the following VA is free. Otherwise it moves the PTEs to a new range
    without copying the bytes.
- Flush before free, for kernel mappings. Unmapped ranges go on a pending list, and their frames are not
  returned until one flush covers the batch.
  - On ARM64 the `flush_pages` sequence at unmap is that flush, since the TLBI is broadcast by hardware
    and the closing `dsb ish` waits for it to complete on each PE in the inner shareable domain.
  - On x86, whose kernel pages are global (Intel SDM vol. 3A §4.10, global pages and TLB invalidation),
    the batch is flushed on each CPU through the existing shootdown transport (`memory/tlb.rs`). That happens when the pending list passes
    16 MiB, when VA allocation fails, or from the shrinker.
  - That flush must remove global entries. The existing `tlb::flush_all` and its `KIND_ALL` request
    (`tlb.rs:185`, `:578`) reload CR3, and CR4.PGE is set at boot (`memory/mod.rs:123`). A CR3 load
    leaves global translations in place (SDM vol. 3A §4.10.4.1), so a CPU could acknowledge that flush and
    still translate the window page to a frame the allocator has recycled. E1-5 adds a request kind that
    does one of two things on each CPU, local and remote alike:
    - `invlpg` for each page of the batch, which removes global entries for that page, when the batch is
      at most 32 pages;
    - otherwise it clears and restores CR4.PGE, which invalidates the TLB including global entries
      (SDM vol. 3A §4.10.4.1). That is the
      same sequence as `arch_impl/x86_64/pat.rs`'s `flush_tlb`.
    `flush_all`'s existing callers are unchanged. Window frees use only the new kind.
  - Spans shrink with hysteresis and vmap frees are batched, so these flushes are rare. E9's IPI transport
    replaces the NMI underneath without changing this rule.

### 6.6 The allocator's front

- `#[global_allocator]` becomes `KernelAllocator`:
  - `alloc` routes by layout and returns null only after the slow path (7.2);
  - `dealloc` cannot fail. It routes by address (6.1);
  - `realloc` stays in place where the block's current layer allows it: the same slab class,
    `grow_in_place` or `shrink_in_place` in a span, or the vmap move. Otherwise it allocates in the new
    layout's layer, copies and frees. A shrink in place keeps the block in its layer. The layer records
    the new size, so a later `dealloc` with the new layout passes 6.1's check.
- Explicit APIs for code that can say more than `Layout` can:
  - `kmem::try_alloc(layout, Ctx)` and `kmem::alloc_pages(order, zone, Ctx)`.
- `Ctx` is `Normal`, `Atomic` or `NoReclaim`. Each is a list of steps the allocator may take, enforced in
  the allocator and not left to the caller:

  | Step | `Normal` | `NoReclaim` | `Atomic` |
  |---|---|---|---|
  | Own CPU's magazine or page-cache pop | yes | yes | yes |
  | Refill from a depot, slab list or zone, under its lock | lock | lock | `try_lock` only; busy means fail |
  | Grow a span or vmap (maps pages, may take table pages) | yes | yes | no |
  | Flush the pending-unmap list (an x86 shootdown waits for each CPU) | yes | yes | no |
  | Slow-path drains of other CPUs (`try_lock`, 7.2 step 2) | yes | yes | no |
  | Shrinkers (7.2 steps 3-4) | yes | no | no |
  | Emergency reserve (5.3, half of `min`) | no | no | yes |

  - The context is derived, not only passed: `GlobalAlloc` reads the CPU's interrupt nesting (the
    preempt count's interrupt bits, `in_interrupt()` in `per_cpu.rs:690` and `per_cpu_aarch64.rs:615`)
    and the `in_reclaim` flag. In an interrupt handler or inside a shrinker, a `Normal` request is
    lowered to `Atomic`. A caller holding a shrinker's lock passes `NoReclaim`. A request can be lowered,
    and is not raised.
  - So an interrupt-context miss reaches at most one `try_lock` per layer and the reserve. It does not
    spin on a contended refill, run reclaim or wait for a shootdown.
  - Each step checks the context in the allocator's code, and `kmem::stats()` counts refusals per
    context, so a refused step shows up in `/proc/breenix/kmem`.
- The fixed heap reservation goes on both architectures:
  - x86's 64 MiB window at `0x4444_4444_0000` is no longer mapped;
  - ARM64's `place_kernel_pools` no longer carves a heap, and `KERNEL_HEAP_MIN` and `KERNEL_HEAP_MAX` are
    deleted.
- `heap::free_bytes`, `heap_size` and `high_water_bytes`, which the console, procfs and `gpu/heap.rs` read,
  become `kmem::stats()`: frames in use by the heap, high water, per-class counts, and free frames per zone.

## 7. Allocation failure, reclaim hooks and the conversion of panicking callers

### 7.1 The error

- `kmem::AllocError` has a cause: `NoFrames { zone, order }`, `NoVa { window }` or `Refused` (a context
  that may not take more).
- Each layer returns it; no layer panics.
- `GlobalAlloc::alloc` returns null on it, which reaches `alloc_error_handler` only through Rust's
  infallible APIs. Section 7.4 removes those from the runtime paths.
- The OOM record (`report_oom`) moves to the common path, so ARM64 gets it too, and gains the zone, order
  and watermark state.

### 7.2 The slow path

The slow path is entered when a zone would go below `min`, or when a layer cannot be refilled:

1. Drain this CPU's page caches and magazines into the shared layers.
2. Drain the other CPUs' per-CPU memory, each under that CPU's per-CPU lock, taken with `try_lock` so an
   owner in its fast path is skipped rather than waited for:
   - their page caches, into the buddy;
   - their loaded and previous magazines, into each cache's depot. A magazine holds objects, not frames,
     so the step that frees memory is the next one;
   - their span arenas' retained empty span (6.4), which is unmapped onto the pending-flush list.
3. Return depot surplus to slabs and empty slabs to the page layer (the slab shrinker, first in 7.3), so
   that magazine rounds drained in step 2 become free frames.
4. Run the remaining registered shrinkers in cost order (7.3), asking for the shortfall plus 64 frames
   (`RECLAIM_BATCH_FRAMES`), so that steps 1 and 2 are not paid for again a few frames later. Stop as soon
   as the target is met.
5. Retry the allocation once.
6. Return `AllocError`.

The context limits the steps (the table in 6.6). `NoReclaim` runs steps 1, 2, 5 and 6. `Atomic` runs
step 1 with `try_lock`, then tries the emergency reserve, then step 6. It does not enter steps 2-4.

- The slow path holds no allocator lock while it runs shrinkers.
- A per-CPU `in_reclaim` flag makes any allocation a shrinker makes `Atomic`, and stops reclaim from
  recursing.
- The work is bounded: each shrinker scans at most its target plus a fixed batch.
- There is no sleeping and no waiting in E1. E2 adds a sleeping step 4b for contexts that may sleep, and E3
  adds waking the page daemon.

### 7.3 The reclaim registry

- `kmem::register_shrinker(&'static Shrinker)`, where
  `Shrinker { name, cost, count: fn() -> usize, scan: fn(target, ReclaimCtx) -> usize }` and both counts are
  in frames.
- Each E1 shrinker is non-blocking:
  - it takes its structure's lock with `try_lock` and skips when the lock is busy;
  - it does not sleep, wait for I/O or wake a thread.
  That makes it safe from any context the allocator runs in, including the x86 syscall path, which still
  runs with IF clear until E2 (T1). It also cannot deadlock against a caller that holds the scheduler's lock
  while it allocates: that existing scheduler -> heap edge is documented at `heap.rs:86-89`.
- The shrinkers E1 registers, in cost order:
  1. slab: empty slabs and depot surplus (cheapest);
  2. span arenas: empty spans; vmap: the pending-flush list;
  3. block cache: clean, unpinned entries. This needs a new non-blocking entry point in `block/cache.rs`;
     the cache bounds itself today but cannot be asked to shrink;
  4. BreenFS decoded-node cache, under the mount lock's `try_lock` (`fs/breenfs/mount_lock.rs:101`). It
     is registered only if its entries can be dropped from one end of an order in bounded steps. If
     `node_cache.rs`'s structure cannot do that without a full scan, it waits for E3 like the mapping
     cache below.
- The mapping cache is not an E1 shrinker. `evict` (`file_map.rs:1138`) takes its map lock with a blocking
  `lock()`, needs the filesystem write guard its caller holds, and is a full scan: `retain` over each cached
  page, testing it against each binding and population claim. That makes it O(pages × bindings). A
  shrinker built on it would block, and its work would not be bounded by its target. The mapping cache
  keeps today's eviction request at unbind (`file_map.rs:529`). E3's page cache, with an LRU that can be
  trimmed from one end under `try_lock`, is where file pages become reclaimable.
- Each registered shrinker meets two rules, tested in its own module: it takes its lock with `try_lock`
  only, and its work is bounded by its target plus a fixed batch, with no full scan. The block cache
  meets both with a new `shrink` entry point: its state is a spin `Mutex` with an LRU ordered map
  (`block/cache.rs:199`, `:276`), so it can pop clean, unpinned entries from the cold end.

### 7.4 Converting the panicking callers

The panicking callers are:

- each use of Rust's infallible allocation APIs: `Box::new`, `Vec::push`, `vec!`, `format!`,
  `String::from`, `Arc::new`, `BTreeMap::insert`, `collect`, `to_vec` and so on;
- the explicit `.expect` and `unwrap` calls on allocation results.

A pattern count over `kernel/src` at f52fd83c, which includes tests, gives a sense of scale:

- `.push(` 1,302 lines in 223 files;
- `format!(` 336;
- `.collect` 269;
- `.insert(` 250;
- `String::from(` 238;
- `Arc::new(` 165;
- `vec![` 139;
- `Box::new(` 94;
- `.to_vec()` 82;
- `BTreeMap::new` 67.
- `try_reserve` already appears on 533 lines in 142 files.
- The explicit frame-allocation panics are 11 lines. Ten are in `kernel_page_table.rs`'s
  boot-time setup, `init` and `build_master_kernel_pml4` with its kernel-stack and IST tables (lines
  70-713); the eleventh is a test.

The conversion rules, by context:

| Context | Rule | Error surfaced |
|---|---|---|
| Boot, before PID 1 runs | May stay as it is, but each site becomes an explicit `try_*().expect("boot: <what>")`. A boot that cannot allocate its own structures has no system to keep. | Panic with the OOM record |
| Syscall paths | Fallible. `AllocError` maps to the errno the call's POSIX or man page lists for resource exhaustion. | `ENOMEM` (mmap, brk, open, exec, most); `EAGAIN` for fork, clone and thread creation (POSIX fork: "lacked the necessary resources"); `ENOBUFS` for sockets |
| Page faults | Fallible. The fault returns a distinct `FaultOutcome::OutOfMemory`. In E1 it still delivers SIGKILL to the faulting process, the existing policy, now counted and recorded; E3 replaces that with victim selection by size. | SIGKILL (E1); E3 policy |
| Interrupt and receive paths | Fallible with the emergency reserve. On failure the unit of work is dropped and counted (a received frame, a refill), not half-applied. | Counter |
| Kernel workers (breenfs-commit, workqueues) | Fallible. Retry with backoff from the worker loop, keeping the operation's own reservation discipline (`file_map.rs:16-20`). | Retry; error to the waiter |
| Diagnostics (`/proc`, census, logging) | Fallible. `format!` becomes a bounded writer over a `try_reserve`d buffer. A `/proc` read that cannot allocate returns ENOMEM; logging does not allocate. | `ENOMEM` on read |

Mechanics:

- Fallible helpers in `kmem`: `try_box`, `try_arc` (the kernel already has `allocator_api` and uses
  `Box::try_new` on 13 lines), a `TryPush` extension for `Vec` and `VecDeque`, and `try_format!`. A
  `try_insert` for ordered maps is not offered by `alloc`'s `BTreeMap`. Those 67 sites move to a
  slab-backed ordered map with a fallible insert, or to a structure preallocated by the caller.
- One conversion PR per subsystem (section 11). Each is check-first: its structural guard, a host test
  that fails while the subsystem still names an infallible allocation API outside a `boot:` site, goes in
  red, then the conversion turns it green. Where the subsystem has a host-test crate, an allocation-failure
  sweep also runs: a counting `#[global_allocator]` that fails the Nth allocation, for each N in turn, through the
  converted path. An infallible allocation left on the path aborts the test process, which is a red result.
- The last PR builds `alloc` with the `no_global_oom_handling` configuration Rust's `alloc` crate provides.
  The infallible APIs then do not exist, so no new caller can come back. The textual guards are deleted as
  redundant. This passes a `--cfg` to the existing `-Z build-std=core,alloc` build and needs no change
  under `compiler/` or `src/llvm-project`, so it is not an O5 step.
  - Before the flip, the dependencies that use `alloc` infallibly are replaced or given fallible paths:
    `crossbeam-queue` and `futures-util` (both built with their `alloc` feature in `kernel/Cargo.toml`)
    and the in-tree `gpu-abi` with its `alloc` feature.

## 8. What E3 and E10 build on

The fixed heap's tenants move in their own efforts. E1 provides the mechanisms:

| Tenant today | Moves in | Where it goes | What E1 must expose |
|---|---|---|---|
| Block cache file data (`block/cache.rs`, `MAX_BYTES` = 8 MiB, "one eighth of the smallest kernel heap") | E3 | File data into the page cache (frames). The block cache keeps metadata only, sized as a fraction of RAM. | `alloc_pages` with the `RECLAIMABLE` or `MOVABLE` class; `FrameMeta` room for owner, index and LRU (5.7); the shrinker registry; `kmem::stats()` for RAM-relative sizing |
| Dirty data (`fs/breenfs/dirty.rs`, `DIRTY_BUDGET` = 8 MiB per mount) | E3 | Dirty becomes a page flag. The limit is a fraction of RAM, with background writeback below it (audit R11). | Zone pressure flags and watermarks (5.3); the context argument E2 extends to "may sleep" and "may write back" (7.3) |
| BreenFS PENDING quarantine loaded whole at commit | Phase 1.2 (still building at DEV-37) coalesces it; E3 sizes it | Slab and span memory, with failure as an error | Fallible APIs (7.4) |
| Syscall staging copies (write copy-in, read staging, pipe staging) | E3 (file I/O), E12 (pipes as page rings) | Copies straight between user memory and page-cache frames. Until then, chunked staging in vmap allocations, not the fixed heap. | vmap allocations (6.5); a frame-vector type (an ordered list of leased frames with offsets) for scatter-gather, which E4's DMA from pinned pages also uses |
| Mapping-cache vectors (`PageVec`, `file_map.rs:246`, a sorted `Vec` of the cached pages; population's own `read` vector, `file_map.rs:1600`; the 64 KiB staging buffer) | E3 | The page cache's radix tree of frames | Slab-backed tree nodes; `grow_in_place` until E3 lands (6.4) |
| Socket buffers (a fixed default, `BUF_DEFAULT` in `socket/opts.rs:49`, with no autotuning; on the heap) | E10 | Page-fragment-backed packet buffers, autotuned under a global TCP budget that is a fraction of RAM | A page-fragment allocator: sub-page pieces of order-0..3 frames with a reference count, per-CPU, interrupt safe. Named slab caches with constructors for descriptors. `kmem::stats()` and pressure flags for the budget. |
| Device rings and receive buffers | E4 and E10 | The DMA API | `dma::alloc` with address limits, `dma::bus_address` (5.6); the emergency reserve for receive refill from interrupt context |

E1 does not change these budgets. After E1-9 their comments' reason, "the smallest kernel heap", no longer
holds. E3 and E10 re-derive them from RAM with these mechanisms. Raising them before E1 would only move the
heap OOM (audit section 4).

## 9. No fixed ceilings

| Ceiling today | After E1 |
|---|---|
| 64 MiB x86 heap; 64-128 MiB ARM64 heap | The heap grows from frames until memory runs out, then fails with an error after reclaim |
| `MAX_REGIONS` = 128 memory-map regions | A range set that grows as needed (4.1) |
| ARM64 RAM above 4 GiB unused (`DIRECT_MAP_RAM_END`) | The direct map covers the described RAM (4.4) |
| ARM64 frame pool: 32 ranges (`MAX_RANGES`), a 40-bit output address width (`TCR_IPS_40BIT`) | Ranges fed straight into the growable set; IPS from the CPU's PARange (4.1) |
| ARM64 UEFI handoff: 32 entries in `HardwareConfig.ram_regions` (`MAX_RAM_REGIONS`) | The final UEFI map itself, of any length, passed by pointer and size (4.5) |
| `MAX_TRACKED_FRAMES` = u32::MAX frames (16 TiB) through u32 ordinals | u64 pfns and a sparse two-level directory whose only address-sized part is 8 bytes per 64 GiB (4.2) |
| Frame metadata inside the heap | Metadata from frames, 0.78% of RAM (4.2) |
| Contiguous runs only at the frontier | Buddy runs up to 1 GiB at any time (5.1, 5.6) |
| Kernel stacks: x86 fixed window (about 990), ARM64 32 MiB pool (about 480) | Stacks from the buddy in a stack window sized from RAM (E1-10) |
| Two 64-slot fd and signal-table slabs | Ordinary slab caches |

What remains is constant by design and is not a RAM limit:

- the slab, span and vmap size thresholds;
- the 30-bit generation, which wraps exactly as today (`& 0x3fff_ffff`);
- the per-CPU batch bounds.

The 48-bit kernel VA half (128 TiB) bounds the windows. The direct map, span and vmap windows take about
6 × RAM of it (6.5), which is about 21 TiB of RAM; x86 also needs one PML4 slot per 512 GiB of window.
Supporting more than that is a 5-level paging (x86)
or 52-bit VA (ARM64) question, outside E1.

## 10. Sources

- Jeff Bonwick, "The Slab Allocator: An Object-Caching Kernel Memory Allocator", USENIX Summer 1994.
- Jeff Bonwick and Jonathan Adams, "Magazines and Vmem: Extending the Slab Allocator to Many CPUs and
  Arbitrary Resources", USENIX Annual Technical Conference 2001.
- Kenneth C. Knowlton, "A Fast Storage Allocator", Communications of the ACM 8(10), 1965.
- Donald E. Knuth, *The Art of Computer Programming*, vol. 1, §2.5, "Dynamic Storage Allocation".
- Paul R. Wilson, Mark S. Johnstone, Michael Neely and David Boles, "Dynamic Storage Allocation: A Survey
  and Critical Review", IWMM 1995.
- Emery D. Berger, Kathryn S. McKinley, Robert D. Blumofe and Paul R. Wilson, "Hoard: A Scalable Memory
  Allocator for Multithreaded Applications", ASPLOS 2000.
- Juan Navarro, Sitaram Iyer, Peter Druschel and Alan Cox, "Practical, Transparent Operating System Support
  for Superpages", OSDI 2002 (for what E12 will need from the buddy).
- Uresh Vahalia, *UNIX Internals: The New Frontiers*, ch. 12, "Kernel Memory Allocation".
- Marshall Kirk McKusick, George V. Neville-Neil and Robert N. M. Watson, *The Design and Implementation of
  the FreeBSD Operating System*, 2nd ed., ch. 6 (the textbook; no source).
- Intel 64 and IA-32 Architectures Software Developer's Manual, vol. 3A, ch. 4 (paging; global pages and
  invalidation, §4.10).
- Arm Architecture Reference Manual for A-profile (DDI 0487): VMSAv8-64 translation table descriptors,
  translation table updates, TLB maintenance instructions, the address translation instructions
  (`AT S1E1R`, `AT S1E1W`) and `PAR_EL1`.
- Unified Extensible Firmware Interface Specification, version 2.10: §2.3.6 (AArch64 platforms), §7.2.1
  (`AllocatePages()` and the memory types reserved for OS loaders), §7.2.3 (`GetMemoryMap()` and
  `EFI_MEMORY_DESCRIPTOR`), §7.2.4 (`AllocatePool()`), §7.4.6 (`ExitBootServices()`).
- The API documentation of the loader's `uefi` crate, version 0.33 (`boot::exit_boot_services`,
  `MemoryMapMeta`, `MemoryType::custom`), and of `bootloader_api` at the pinned revision
  (`BootInfo::memory_regions`, `MemoryRegions`). These are interface documents; no bootloader or firmware
  implementation was read.
- System V Application Binary Interface, Generic ABI: the ELF section header and symbol table formats the
  loader's `find_symbol` already reads, and the symbol types, section indexes and `SHT_PROGBITS` and
  `SHT_NOBITS` section types that `find_object_symbol` checks.
- The Rust Reference, the `used` attribute (an item kept in the object file, which the linker may still
  remove), and the `uefi` crate 0.33's `table::set_system_table`, `MemoryMap` and `MemoryMapMeta`
  documentation.
- Raimund Seidel and Cecilia R. Aragon, "Randomized Search Trees", Algorithmica 16(4/5), 1996 (the
  treaps of E1-5's free-extent trees).
- J. W. J. Williams, "Algorithm 232: Heapsort", Communications of the ACM 7(6), 1964; Knuth, *TAOCP*
  vol. 3, §5.2.3.
- POSIX.1-2017 (The Open Group Base Specifications, Issue 7) and the Linux man pages, for errno values only.
- The Rust `alloc` crate's documentation of its allocation APIs and of the `no_global_oom_handling`
  configuration.

## 11. PR sequence

The PRs are in dependency order. Each is reviewable on its own and ships its tests check-first: the test
commit goes in first, red on the old code, then the change. The host tests run once at the PR's final head
(DEV-30). Each PR builds with 0 new warnings on x86-64 and ARM64. "x86-64" and "ARM64" say what the PR
changes there. "Boot" says whether one targeted ARM64 QEMU boot is needed, and why.

No PR runs an effort's suites. x86 evidence comes from the coordinator's batched R240 flash once QEMU shows
the gain (DEV-31(2)), and from the program's one final run (DEV-30(2)).

| PR | Title | Depends on | Size |
|---|---|---|---|
| E1-0 | This design | - | docs |
| E1-1 | One usable-RAM range set and a boot carve; the complete UEFI map handoff (`HardwareConfig` v8); no 128-region or 32-range limit | E1-0 | M |
| E1-2 | ARM64 direct map over the described RAM | E1-1 | S |
| E1-2x | x86 kernel half with per-slot preallocated PDPTs | E1-1 | S |
| E1-3 | Frame metadata sections replace the heap ledger; free list through metadata; drop the empty-span lock | E1-2, E1-2x | M |
| E1-4 | `AllocError`, allocation contexts, the reclaim registry and the first shrinkers; OOM record on both architectures | E1-3 | S |
| E1-5 | Kernel VA windows: x86 window allocator and the ARM64 TTBR1 mapper, with batched flush before free | E1-2x, E1-3 | M |
| E1-6 | Slab caches with per-CPU magazines for requests up to 4 KiB | E1-4 | M |
| E1-7 | `heap_index` span arenas, vmap large allocations, in-place realloc, the DMA bus-address check; built and self-checked, not yet routed | E1-5, E1-6 | M |
| E1-8 | Buddy allocator, zones, per-CPU page caches, mobility pageblocks, watermarks, `dma::alloc` with address limits; each direct frame caller in drivers converted; frontier and LIFO list deleted | E1-7 | M |
| E1-9 | Route the heap to span arenas and vmap; move heap buffers given to devices to `dma::alloc`; retire the fixed heap | E1-7, E1-8 | S |
| E1-10 | Kernel stacks from the buddy in a stack window | E1-5, E1-8 | S |
| E1-11..E1-20 | OOM conversions, one subsystem per PR (list below) | E1-4 (E1-9 for vmap-backed staging) | S each |
| E1-21 | Build `alloc` with `no_global_oom_handling`; replace infallible dependencies | E1-11..E1-20 | S |

### E1-1: one usable-RAM range set, the complete UEFI map handoff, and a boot carve

- Change, kernel:
  - a pure `memory/boot_ranges.rs` builds the normalised range set from either architecture's input, and
    `carve(bytes, align, below)` takes the highest fitting run. `frame_allocator::init` and
    `init_aarch64` consume it. `MAX_REGIONS` goes.
  - `boot_ranges::from_hardware_config` is the one function `init_from_parallels` calls for RAM. It
    accepts v7 and v8 (4.5.3). For v8 it validates, sorts and reads the map (4.5.5), builds the set in two
    passes, and releases the map's pages last (4.5.4).
  - It reads physical memory only through a `BootMemory` trait (read, write, and "does this page
    translate for a write, to itself, as normal memory"). The kernel implements the trait with the
    identity map and `AT S1E1W` with the `PAR_EL1` checks of 4.5.4.
  - The kernel exports `BREENIX_HANDOFF_VERSIONS = [7, 8]` in `.rodata.breenix_handoff`, and the ARM64
    linker script keeps that section (4.5.3). For a version it does not accept, it prints the refusal on
    the UART and halts, instead of the `assert!` (4.5.3).
- Change, `arm64-boot-contract`:
  - one `HardwareConfig` (`HardwareConfigV7` plus `UefiMapHandoff`), `HARDWARE_CONFIG_VERSION = 8`, and
    `BOOT_MAP_MEMORY_TYPE`;
  - a stride-aware descriptor reader with the checks of 4.5.5, which the kernel and the loader's
    runtime-region loop use, and `uefi_map::check_meta`, which the loader runs first (4.5.2);
  - `encode_uefi_map`, which the loader uses to fill `UefiMapHandoff` from the final map's `meta()` and
    buffer;
  - `handoff_decision(elf)`, which the loader uses to proceed or refuse, and the bounded
    `find_object_symbol` it reads the version with (4.5.3).
- Change, `parallels-loader`:
  - `exit_boot_services` with `BOOT_MAP_MEMORY_TYPE`;
  - `handoff::exit_and_encode`, which runs the exit, the metadata check, the runtime-region loop through
    the stride-aware reader, and `encode_uefi_map`, and writes `ram_region_count = 0`;
  - the buffer's pages mapped in TTBR0 only, writable with PXN and UXN where the granule permits (DEV-39), splitting a block whose
    attributes or output address cannot serve the buffer (4.5.4);
  - `handoff_decision` before exit;
  - the filter loop deleted, and `populate_ram_regions` writing a loader-local RAM base instead of
    `HardwareConfig.ram_regions` (4.5.2).
- x86-64: usable regions past the 128th are kept instead of dropped. Allocation behaviour is otherwise
  unchanged, and the bootloader handoff does not change (4.6).
- ARM64:
  - The device tree path feeds the growable set from `fdt::walk` (4.1).
  - The UEFI path takes the final map. Each conventional range the firmware describes reaches the pool,
    up to the 4 GiB clip that E1-2 removes. Specific-purpose memory and bytes that two descriptors
    describe are newly excluded (4.5.5), and the map buffer's pages are newly released.
  - A v7 loader still boots this kernel, with at most 32 ranges. This loader refuses a kernel older than
    E1-1 before it exits boot services.
- Tests (host, new crate `tools/kmem-host-tests`). It depends on `arm64-boot-contract` as a crate and
  includes `boot_ranges.rs` by `#[path]`.
  - The boundary tests run the code production runs on each side. They are joined only by bytes: a
    `HardwareConfig` and a map buffer in a simulated physical memory. The simulated memory implements
    `BootMemory`, and its pages translate only as the loader-built tables map them (the walker of the
    mapping check below).
    - The loader side is its whole post-exit sequence, not the encoder alone. In production, `main.rs`
      calls one function, `handoff::exit_and_encode(config)`, for everything from the exit to the
      encoded handoff. That covers `uefi::boot::exit_boot_services(MemoryType::custom(BOOT_MAP_MEMORY_TYPE))`,
      the metadata check of 4.5.2, the runtime-region loop and `encode_uefi_map`. The early map read,
      `populate_ram_regions`, runs before it, as in production.
    - The firmware under it is a fake. The test crate depends on `uefi` 0.33, without the loader's
      `panic_handler` and `global_allocator` features, and installs a fake system table with the crate's
      public `uefi::table::set_system_table`. The fake boot-services table implements the entries the
      crate calls: `GetMemoryMap`, `AllocatePool`, `FreePool` and `ExitBootServices`. Any other entry
      panics with its name. The pool it hands out is host memory, and its physical address is its host
      address, as under UEFI's AArch64 identity mapping (§2.3.6).
    - The fake keeps the specification's key rule: `ExitBootServices` accepts only the key of the latest
      `GetMemoryMap`, and each `AllocatePool` changes the key.
    - The kernel side is `from_hardware_config`, reading through `BootMemory`.
  - The first commit holds the checks. It also moves today's code, unchanged, into callable form, and
    switches the production callers to it, so each red result is the old code's:
    - the loader's filter-and-copy (`main.rs:376-387`), as `encode_v7_ram_regions(config, descriptors)`;
    - the kernel's array read (`platform_config.rs:894-912`), as the v7 arm of `from_hardware_config`;
    - the kernel's version check (`platform_config.rs:858-863`), which accepts only 7;
    - the loader's decision, which today proceeds with any kernel image.
  - The reference fixture is one final map:
    - 40 `EfiConventionalMemory` descriptors of 2 MiB, separated by 40 `EfiReservedMemoryType` descriptors
      so that no two merge;
    - loader, boot-services and runtime descriptors, and the buffer's own `BOOT_MAP_MEMORY_TYPE`
      descriptor;
    - shuffled with a fixed seed, at `DescriptorSize` 48 with nonzero bytes at offsets 40 to 47.
  - Check first, the boundary:
    - The old code gets the fixture's descriptors as tuples, as the `uefi` crate's iterator yields them.
      It passes 32 ranges, the pool is 16 MiB short, and no truncation is reported, which is red.
    - The new loader and kernel keep 40 of 40. The test compares the kernel's usable set, as a sorted
      list of `[start, end)` intervals, with the 40 intervals the fixture writes out, and the excluded
      intervals with the expected list for each reason. Counts and byte totals alone would pass with one
      interval dropped and another of the same size in its place. The same fixture at `DescriptorSize` 40
      gives the identical lists.
    - Stale key, one retry. The fake's first `ExitBootServices` returns `EFI_INVALID_PARAMETER`, so the
      exit is retried, as the specification requires. The test uses three maps that differ in their
      conventional ranges: the early map that `populate_ram_regions` reads, the map from the first exit
      attempt, and the map from the retry. The second and third both contain the buffer's
      `BOOT_MAP_MEMORY_TYPE` descriptor, so rule 6 alone cannot tell them apart. Only the retry's map is
      the reference fixture. The kernel's intervals must equal the retry map's exactly, and
      `UefiMapHandoff.map_size` must equal the retry's `meta().map_size`. A loader that encodes the early
      map or the first attempt's map fails on the interval lists. One that sends the length of the
      pool's whole `buffer()` fails the `map_size` check.
  - Check first, versions:
    - A v8 config is accepted, which is red on the old check.
    - A v7 config from `encode_v7_ram_regions` is accepted with at most 32 ranges under source
      `UefiRegionListV7`. This guards the older-loader direction.
    - A v9 config is refused with its reason.
    - On the loader side, `handoff_decision` gets minimal ELF images the test builds. One exports
      `BREENIX_HANDOFF_VERSIONS = [7, 8]` as an `STT_OBJECT` of size 8 in a `SHT_PROGBITS` section, as
      rustc emits a static, and the decision proceeds. That is red twice on the old code: the old decision
      proceeds with any image, and the old `find_symbol` skips an `STT_OBJECT`. The decision
      refuses, each with its own reason, an image with no such symbol, one exporting `[7, 7]`, one whose
      symbol is `STT_FUNC`, one whose section is `SHT_NOBITS`, and one whose `st_value` lies past its
      section's end.
    - Retention, on the real link. Symbol type and linker retention only show in a linked kernel, so
      `scripts/parallels/build-efi.sh` runs the production `handoff_decision`, as a host binary from
      `tools/kmem-host-tests`, on the ARM64 kernel ELF it has just linked, and fails the build if the
      decision refuses. The check is added in the first commit and fails on today's kernel, which has no
      such symbol. With the static, the `KEEP` line and `find_object_symbol` in place, it proceeds.
  - Check first, validation (one fixture per rule, each a single change to the reference map):
    - Structural cases are each refused with their own reason: `descriptor_version` 2; `descriptor_size`
      36 and 44; a `map_size` that is not a multiple; `map_phys` not 8-byte aligned; a buffer page that
      does not translate, one that translates read-only, one that translates to another physical address,
      and one that translates as device memory; and a buffer that no `BOOT_MAP_MEMORY_TYPE` descriptor
      covers, which is the map a `GetMemoryMap()` taken before the allocation would give.
    - Loader-side metadata. These run through `handoff::exit_and_encode` over the fake firmware. In each,
      the fake reports one bad value: `DescriptorVersion` 2, `DescriptorSize` 36 or 44, a `MapSize` that
      is not a multiple of the stride, and a `MapSize` larger than the pool it was given. Each map holds
      runtime descriptors. For each:
      - the runtime-region loop does not run, so `runtime_region_count` is 0 and `rtc_get_time` is 0;
      - `loader_check` names the rule;
      - the kernel refuses with that rule.
      Check first: today's loader runs its typed runtime-region loop on each. At the 44-byte stride it
      reads descriptors at offsets that are not multiples of 8, records runtime regions from them, and
      hands off with no refusal, which is red.
    - Per-descriptor cases each lose exactly the stated bytes and no others, and the counts match: a
      conventional descriptor that overlaps an `EfiACPIMemoryNVS` descriptor by one page, an unaligned
      start, a page count of 0, a range past `0xffff_ffff_ffff_f000`, and a conventional descriptor with
      `EFI_MEMORY_SP`.
    - The overlap and SP fixtures are red through the old path, which keeps those bytes usable.
  - Check first, the loader's buffer mapping (4.5.4). The test runs the loader's own table construction
    on the host, over a `PageTableStorage` with the buffer's range as input. The `adr` read and the UART
    output stay in the caller, so the construction is a function of its inputs. A walker in the test
    crate then resolves each buffer page through the built TTBR0 tables, following the Arm ARM's
    VMSAv8-64 descriptor formats, and checks four things: the output address is the page's own, AP allows
    an EL1 write, PXN and UXN are set, and AttrIndx is 1. Cases:
    - a buffer in the free pages at the end of a kernel rodata block;
    - one in a 1 GiB slot above 4 GiB that the loader does not map today;
    - one above 512 GiB;
    - on the VMware layout (`ram_base_offset` of `0x4000_0000`), one just above the relocated kernel.
    Today's construction leaves the rodata case read-only and the two high cases unmapped, which is red.
    With the change, each case passes. Each kernel segment page, and each page outside the buffer,
    resolves exactly as it did before, through both TTBR0 and TTBR1. That walk also confirms TTBR1 gains
    no entry. In the boundary tests, `BootMemory`'s translation is that same walker over the
    loader-built tables, so the kernel's probe sees the tables the loader built.
  - Check first, release: the simulated memory records each read and write. The
    `BOOT_MAP_MEMORY_TYPE` pages enter the set only after the last access to the buffer, and the first
    carve after the build may return them. The old code does not release them, which is red.
    - Release filters, compared by address. Each fixture lists the expected usable pages and released
      pages as exact sorted intervals, and the test compares the sets themselves, not their counts or
      byte totals:
      - the buffer's descriptor inside the per-CPU stack interval: no page of `0x4300_0000..0x4400_0000`
        is usable or released, and the boot line counts them as held back by a fixed range;
      - the buffer's descriptor overlapping an `EfiACPIMemoryNVS` descriptor by one page: that page is
        held back, and the rest are released;
      - a second `BOOT_MAP_MEMORY_TYPE` descriptor elsewhere in the map: it is not released;
      - the buffer's descriptor with `EFI_MEMORY_RUNTIME` set: no page is released.
      A release that adds each descriptor of the type after the build, as the plan first proposed, fails
      the first three. The fixtures are check-first in the sense of section 12: they are written before
      the release step and run against a release step without the filters.
  - Check first, x86: the existing region-extraction logic, moved unchanged into the pure module, is given
    200 usable regions. It keeps 128, which is red. After the change it keeps 200 of 200.
  - Check first, device tree: `frame_pool_from_fdt` on a device tree with 40 disjoint memory ranges keeps
    32 and sets `truncated`, which is red. The new path keeps 40 of 40.
  - Unsorted and overlapping firmware entries normalise to disjoint, page-aligned ranges, and the 1 MiB
    floor is applied.
  - A carve with alignment and a `below` limit returns the highest fitting run, or an error when no run fits;
    the range set loses exactly the carved bytes.
  - Range-set storage (4.1): the reference fixture with a 2 GiB conventional descriptor added above
    4 GiB, so the largest usable range lies outside the window. `BootMemory` refuses writes to pages its
    tables do not map writable. Each storage page lies inside the window, and the build completes. The
    old code has no growable set, so this tests the new rule. E1-2 repeats it with the clip removed.
- Boot: DEV-39(3) authorizes one `./run.sh --parallels` boot at the final head to verify that
  firmware describes its pool allocation with the custom type and that the MMU can write through
  the loader's TTBR0 mapping, then observe memory initialization and the rest of the boot path.
- Rows: no row expected to move.

E1-1 implementation decisions (DEV-39):

- A writable identity granule that intersects the UEFI loader image retains its execute permissions,
  because execution must survive the table switch. The loader gets the image extent from
  `EFI_LOADED_IMAGE_PROTOCOL` and applies PXN and UXN only to separate buffer pages or blocks.
- The valid check-first map uses 48-byte descriptors, since the old typed iterator needs an aligned
  fixture to deterministically expose the loss of ranges 33–40.
- The 36-byte stride, fractional and oversized lengths are exercised at the loader's production
  encoder boundary because the UEFI crate applies its own assertions and slice construction before
  returning the owned map. Version 2 and the 44-byte stride also go through the fake exit path.
- The host page walker maps the fake firmware allocation at a synthetic IPA because host pointers
  can exceed the loader's configured 40-bit physical address width. The decoder receives the wire
  bytes the loader wrote, including the original host pointer.
- The builder seeds the largest probed interval for growth and stages the release fragments in its
  range storage, because it may need more storage before the last descriptor has been read. Staged
  fragments are ineligible for storage and become allocatable only after the reader finishes.
- The existing ARM64 heap and stack sizes use the shared highest-fit carve, so their reservation
  remains driven by the usable map and their placement follows the carve's alignment and limit.
- The early loader reports the descriptor count and lowest RAM base because relocation needs that
  base alone. No bounded early RAM array is used in production.

E1-1 review evidence (PR #3259):

- The follow-up checks in `62fb595e` were replayed against `079583f2` before the final-head run
  because the original implementation commit `83345629` was already on the published branch.
- The x86 test feeds the same 200 disjoint usable spans to the old allocator's extracted `init`
  and to the current range builder because their entry points accept different types. The old
  allocator retained 128. The same flattened device tree yielded 32 in-window spans and
  `truncated=true` in the old `frame_pool_from_fdt`, against 40 expected spans.
- The same 48-byte descriptors went through the old loader's `exit_and_encode` and the old kernel
  decoder. They admitted the NVS-overlap page at `0x6000_8000` and the specific-purpose page at
  `0x6020_0000`. The current check compares the exact surviving intervals.
- The old TTBR0 builder was replayed with synthetic loader and table-storage IPAs and cache
  maintenance omitted because host pointers are not guest physical addresses. It left the buffer
  read-only at `0x4420_4000` and `0x8420_4000`, and unmapped at `0x1_2200_0000` and
  `0x80_2000_0000`. The current check also walks neighboring mappings and TTBR1.

### E1-2: ARM64 direct map over the described RAM

- Change:
  - a pure planner turns ranges above the boot window into a minimal list of 1 GiB, 2 MiB and 4 KiB
    descriptors;
  - kernel glue writes them into the live TTBR1 tables, using table pages carved below the boot window's
    end, which the existing direct map already covers (4.4);
  - `direct_map_ram_window`'s clip goes;
  - TCR_EL1.IPS comes from ID_AA64MMFR0_EL1.PARange instead of the fixed 40-bit constant, in `boot.S` and
    in `parallels-loader`'s `page_tables.rs`. RAM above the reported width is left out of the range set and
    counted (4.1). The same width bounds where the loader can map E1-1's map buffer (4.5.4). The loader
    computes the width once and uses it for both.
  - The order at boot is fixed. First the range set is built from the firmware description (E1-1). That
    includes reading the UEFI map through the loader's mappings and releasing its buffer. Then the table
    pages are carved, and then the direct map is extended. So a table page may come from the released
    buffer, and no code reads the map through the extended direct map.
  - Removing the clip lets the set describe RAM above 4 GiB before the direct map covers it. The set's
    own storage pages stay inside the boot window and pass the write probe (4.1), so building the set
    writes only to RAM the boot tables map. The set may describe unmapped RAM while E1-2 builds the
    tables for it.
- x86-64: no change.
- ARM64: RAM above 4 GiB joins the frame pool, up to the CPU's physical address width. That holds on both
  paths: the device tree, and E1-1's UEFI map.
- Tests (host):
  - Check first: the kernel's window choice (`direct_map_ram_window`) moves unchanged into
    `arm64-boot-contract` as a pure function, and `frame_pool_from_fdt` is called with it on a device tree
    describing 6 GiB at 0x4000_0000. The pool ends at 4 GiB, which is red. After the change it covers the
    6 GiB, less the fixed ranges and reservations.
  - Check first, the UEFI boundary. This is E1-1's reference fixture with its conventional descriptors
    moved to span 0x4000_0000 to 0x1_C000_0000 (6 GiB), and with the map buffer placed above 4 GiB. It goes
    through `encode_uefi_map` and `from_hardware_config`, as in E1-1.
    - On E1-1's code the pool ends at 4 GiB, which is red, and the buffer's released pages are clipped
      away with the rest.
    - After the change, the pool covers the 6 GiB less the fixed ranges, the non-conventional
      descriptors and the overlaps, and the released buffer pages are in it.
    - The buffer is read at its own address above 4 GiB, through `BootMemory`. Its readability does not
      depends on the direct-map window.
  - Planner: each page of each range is covered exactly once; no descriptor covers a non-RAM address;
    blocks are used wherever alignment allows; the number of table pages is minimal for the input.
  - Range-set storage: a variant of the 6 GiB fixture whose largest conventional descriptor lies above
    4 GiB, outside the window. `BootMemory` refuses a write to a page its tables do not map writable, as
    the MMU would fault. Each storage page the build uses, the first and each growth page alike, lies
    inside the window, and the build completes. The fixture describes enough
    ranges that the set grows at least once. Check first: the same build with storage taken from the
    largest range writes above 4 GiB and is refused, which is red.
  - Table placement: on the 6 GiB fixture, the planner's table pages are carved with an unbounded carve
    (the highest fitting run) and land above 4 GiB, outside the mapped window, which is red. With `below`
    set to the window's end, each table page lies inside the window. With the window's spare RAM made
    smaller than the tables need, the extension returns the shortfall and the pool stays at the window.
  - Address width: the IPS encoding is a pure function of PARange. For each PARange value the Arm ARM
    defines, the planner accepts ranges that end at or below 2^width and leaves out those above it, and
    the excluded bytes are counted. Check first: today's choice, extracted as a function that ignores
    PARange, returns the 40-bit encoding for PARange 0b0101 (48 bits). A device tree range at 2 TiB, which
    that CPU can address, then cannot be mapped, which is red. The new choice maps it.
- Boot: one ARM64 QEMU boot with the standard boot script and more than 4 GiB of guest RAM. Host tests
  cannot settle whether the MMU accepts the tables, which is a hardware effect. Cases: the boot-path
  milestone stages, and a census read showing frames above 4 GiB allocated. The prediction is written
  before the boot.
  - That boot reaches the planner and the MMU through the device tree path only. The loader's
    PARange-derived IPS and the UEFI path above 4 GiB run on Parallels and VMware, which the final run
    covers (14.8).
- Rows: no row moves on the 512 MiB rig, which has no RAM above 4 GiB.

E1-2 implementation decisions (DEV-39):

- Both boot paths cap IPS at 48 bits with the current 4 KiB descriptors and `TCR_EL1.DS=0`, since wider output addresses need another descriptor format. The kernel uses the installed IPS so an older loader's tables retain their configured output width.
- The kernel also excludes and counts RAM whose direct-map VA would overlap the existing ECAM and MMIO window, because the boot mapper must keep those virtual addresses available for devices.
- The QEMU assembly leaves the old high ECAM slot empty because the existing device-tree path already installs ECAM at its dedicated virtual address, and the obsolete 1 GiB Device block could obstruct RAM.
- The QEMU watchdog uses `pci_ecam_virt_base()` for its native-width configuration accesses because the removed boot alias no longer covers high ECAM.
- The UEFI loader maps its high image in TTBR0 and only its exact page-table storage in TTBR1, so the kernel can reach both roots through their live aliases and install finer leaves in neighboring slots without replacing valid translations.
- Older loaders' existing writable identity blocks are retained, because changing valid translations would require break-before-make and could remove the running roots' aliases.
- The existing low heap and stack reservations precede the table carve, so a table shortfall can retain a bootable low-memory pool. Heap sizing still uses the RAM in its low placement window.
- The host FDT fixture runs the production growable visitor and the UEFI fixture uses the production stride-aware encoder and table builder. These are the paths that make RAM allocatable after E1-1.

### E1-2x: x86 kernel half with per-slot preallocated PDPTs

- DEV-42 and #3264. Boot allocates 256 independent 4 KiB PDPT frames (1 MiB) and copies an existing
  PDPT only into the new table for its corresponding PML4 slot. The master inherits the boot root,
  and each process copies the master's 256 kernel entries. Later kernel mappings edit the shared
  tables below PML4. The frame allocator retains its boot order because the migration keeps its
  direct-map addresses backed by the same frames.
- DEV-42(2) offered two orders. E1-2x takes the translation-preserving migration rather than moving
  `kernel_page_table::init` ahead of `frame_allocator::init`: the migration needs 256 frames from that
  allocator, and leaving the boot translations unchanged makes the order irrelevant to direct-map
  pointers.
- After `build_master_kernel_pml4`, the kernel writes PML4 kernel entries only into a process root
  that `ProcessPageTable::new` has not yet published. The old `map_kernel_page` re-pointed slots at
  the shared PDPT and fell back to the active root before the master existed. That fallback is gone:
  the 3 of 3 `map_kernel_page` call sites (`kernel_stack`, `per_cpu_stack`, `gpu::dma`) run after
  `memory::init` publishes the master, and a call before then now returns an error.
- Implementation decisions (DEV-39(2)):
  - A copied PML4 entry's read-only or execute-disable restriction moves to its populated PDPTEs so
    existing access rights survive and later mappings can use empty PDPTEs without changing the root
    permissions. See [Intel SDM, Vol. 3A, paging and access rights](https://www.intel.com/content/www/us/en/developer/articles/technical/intel-sdm.html).
    XD is copied down only from a root entry that already sets it, which the CPU accepts only with
    `IA32_EFER.NXE` set.
  - The master uses the migrated stack and IST PDPTs (slots 402 and 403) instead of allocating
    fresh ones. The old fresh allocation existed only to undo the shared-PDPT aliasing, and replacing
    a per-slot PDPT would discard any boot mappings in those slots. `main.rs` sets the bootloader's
    physical-memory mapping to `Mapping::Dynamic` and keeps the default for the others, and the
    measured physical-memory and kernel offsets are lower-half. So these slots are expected to arrive
    empty, matching the old fresh tables. The next R240 flash shows it: a present PTE in the stack
    range would make `map_kernel_page` refuse a stack mapping and count it in
    `pte_overwrite_refusals`. Their stack ranges still receive the lower-level tables built at boot.
  - The master no longer aliases boot PML4[0]'s PDPT at slot 511. That alias did not serve
    `layout::high_alias_from_low`: `0xffffffff80000000` falls in PDPT index 510 of the aliased table,
    the low VA `0x7f80000000`, not `KERNEL_LOW_BASE`, and `syscall::entry_address` and the IDT setup
    use the high alias only for kernels linked in `[0x100000, 0x40000000]`, while the bootloader
    loads the PIE above that range (`0x8000000000` and `0x10000000000` observed). The alias also put
    the boot root's slot-0 hierarchy at slot 511 of each process root, which copies 256 to 511.
  - A process requires the master root: `memory::init` publishes it before `heap::init`, which
    process creation depends on, and the active root at process creation can belong to another
    process.
  - `memory::init` no longer calls `paging::init` before the CR3 switch. That call's only lasting
    effect was to fill the never-read `PAGE_TABLE_MAPPER` cell with a mapper over the boot root;
    the remaining call after the switch now fills it with the master.
  - Exec no longer clears PML4 slots 32 and 170 of its new root (`clear_user_entries`, removed).
    This defect predates E1-2x and was raised in the #3270 review. The root is fresh from
    `ProcessPageTable::new`, which on x86 fills those slots only from the master's supervisor-only
    entries, and the dynamic physical-memory mapping can place the direct map there. So the clear
    could only erase a kernel mapping. On ARM64 the fresh root is empty and the clear had no effect.
- Check first, exec root. The fixture `exec_root_keeps_a_direct_map_at_pml4_32` puts the master's
  direct map at PML4[32] and runs the production slot policy (`inherit_master_slots`) and exec's
  slot clear. It fails on the commit that moves them into `x86_kernel_half.rs` unchanged: low
  physical RAM does not translate under the exec root. The fix removes the clear.
- Check first. The #3264 fixture drives the production migration loop with slots 256 and 257
  sharing a PDPT index. Before and after migration, the expected translations are
  `0xffff800010000000` to `0x10000000` and `0xffff808010000000` to `0x8010000000`.
  The old loop sends both addresses to `0x8010000000`.
  The access-rights assertions (slot 256's root entry read-only and XD) were added after the
  migration change. They fail on a copy of the new helper with the push-down removed.
- Boot. The next coordinator R240 one-reboot flash supplies x86 hardware evidence under DEV-42.

### E1-3: frame metadata sections replace the heap ledger

- Change:
  - `FrameMeta` (4.3) in separately carved 4 KiB metadata pages under the sparse directory, before the heap exists;
  - the lease and refusal logic moves verbatim into a pure `memory/frame_meta.rs` over the array;
  - `frame_ordinal` becomes a pfn split;
  - the LIFO free list is threaded through `FrameMeta.use`, so the `Vec`, its capacity reservation and
    `LostContended` go;
  - `EXTERNAL_LEAF_SPANS` and its lock go;
  - `init_frame_ledger` goes;
  - the census walks sections.
  The frontier stays until E1-8. This PR moves storage and removes scans; it changes no allocation policy.
- x86-64 and ARM64: the same code on both. Up to 40-48 MiB of the R240's heap (at full frontier) and up to
  about 2.5 MiB of the rig's go back to other heap users. Boot memory order changes: the metadata now
  exists before the heap.
- Tests (host):
  - Lease equivalence: one property suite, with fixed seeds and a fixed operation sequence, runs against
    both the extracted old ledger and the new metadata. Double, stale, unallocated, untracked and
    live-leaf returns are refused identically, and generations only increase.
  - Check first: a return when the free list's reserved capacity is exactly full is `LostContended` on the
    old code, which is red. The new code records the return.
  - Check first: the old ledger built under a host allocator that fails returns `Err` (red). The new arrays
    come from carved ranges and need no allocator.
  - Lookup: a pfn in a section hole is untracked; each pfn in RAM maps to exactly one entry.
  - Sparse placement: a fixed map of 64 ranges of 768 KiB each, with the ranges spread across 1 TiB of
    address space. No range is 1 MiB long, so a layout that needs a contiguous 1 MiB array per section
    fits in 0 of the 64 ranges. The page-granular layout places the metadata (at most 192 pages), and its
    directory and descriptors total under 200 KiB: one root page, at most 16 leaf pages and at most 64
    descriptors. Each RAM pfn resolves, and each hole pfn is untracked.
  - Check first (#3276 review): 40 MiB dense plus 4864 two-page spans keeps at least 64 MiB after the carve,
    with at most 4 spare pages; 64 non-adjacent pages at 32 TiB build without a contiguous run.
- Boot: one ARM64 QEMU boot of the boot-path gate (`--features testing`). The change reorders boot memory
  initialisation, which is publication order that host tests cannot settle. Cases: the boot-path milestone
  stages and the frame census.
- Rows: `memory.anonymous-touch` and `process.fork-exec`. Each fault and each shared fork page loses the
  empty-span mutex and two or three O(regions) scans. The free list's global lock stays until E1-8. `memory.driver-mmap` and
  `memory.driver-map-touch` lose the same per populated page.

E1-3 implementation decisions (DEV-39(2)):

- `FrameMeta` holds the fields E1-3 reads: `state_gen`, `leaf_refs`, `site`, `owner` and one free-list link. It is
  `repr(C, align(32))`, so it stays 32 bytes, and the flag, order and zone bytes are padding until E1-8 reads them.
  E1-3 has 0 readers of those bytes, and an unread field is dead code.
- A frame inside a metadata page's 512 KiB that the range set does not hold gets state 3 (untracked), and lookups
  treat it as absent. The old ordinal lookup refused such frames as untracked, so the refusal taxonomy is unchanged.
- `frame_meta::build` carves its pages one at a time from the top before it places any, then walks the final set to
  place them. A carve can empty a 512 KiB span, a section, a leaf or a root, which lowers what the set needs. So the
  build recounts the set and carves a fifth of the shortfall per round until the pool covers the set as it is now.
  One carved page lowers the need by at most 4, so `spare_pages` is at most 4. Deviation (#3276 review): the first
  version carved what the starting set needed, which on a fixture of 40 MiB dense RAM plus 4864 two-page spans left
  2489 spare pages and 58.6 MiB, under the x86 64 MiB boot heap.
- Deviation from 4.2 (#3276 review): the root is not one contiguous array. A fixed 128-entry top inside the map,
  one entry per 32 TiB up to the 52-bit physical address limit, points at one-page roots of 512 leaf pointers.
  4.2's rule that each piece fits in one 4 KiB page is kept, because a root carved as a run needed two adjacent
  pages for RAM at 32 TiB and failed with `NoFit` on a map with no two adjacent pages. A lookup is the top entry
  and then the same four dependent loads. RAM above the 52-bit limit, the largest x86-64 MAXPHYADDR and ARMv8
  PARange, fails the build with `AboveAddressLimit`.
- Section descriptors are packed `PAGE_SIZE / size_of::<Section>()` to a carved page (2 at 32 bytes), which is what
  keeps the sparse fixture's directory and descriptors under 200 KiB.
- `FrameLease` drops its ordinal: the frame gives the pfn. It stays `Copy` until E1-8 adds `BlockLease`.
- The free list is singly linked (`next` only). A LIFO list needs no back link, and the buddy lists of E1-8 add one.
- `BOOTSTRAP_FREE_FRAMES` goes in E1-3 rather than E1-8. The metadata exists before the first allocation on both
  architectures, so no return can come before it.
- `FRAME_LOST_CONTENDED` and `record_pt_frame_lost` go with `LostContended` (`COUNTER_COUNT` 88 to 87).
  `PT_RETIRE_FRAMES_LOST` stays, because the retirement gates read it and its `lost=` fields, and it can now only
  read 0.
- The census owner moves to the frame (`FrameMeta.owner`), as section 4.3's table has it, and `FRAME_SITE_OWNERS`
  goes. An `allocate_frame_for` site gives each of its frames the same owner as before.
- The boot gates lose the halves that held the free list to force a loss: O2/E of
  `frame_custody_refusal_gate_test`, O2/E of `page_table_custody_disposition_gate_test`, and E1 to E11 of the x86
  `reclaim_progress_gate_test`. They tested a state that cannot occur now. The x86 healthy retirement after them stays,
  measured from its own start. D injects three distinct live frames, because an intrusive list cannot hold one frame
  three times.
- On ARM64 the metadata is carved in `with_kernel_pools` after `arm64_direct_map::extend`. Each page is written through
  `LiveBootMemory`, whose write probe (`AT S1E1W`) confirms the extended map before the first store.
- `contiguous::allocate` keeps its `prepare` hook with an always-true closure. E1-8 deletes the frontier and the hook.
- The check-first tests drive `tools/kmem-host-tests/tests/frame_meta/old_ledger.rs`, the old ledger's bodies with
  their statics as fields. The old free list reaches exactly-full capacity only through an allocation nested inside
  its own capacity reservation, the heap-growth path that `with_free_frames` guarded. The red test uses that path.
- The structure ratchets of `tests/teardown_structure.rs` are re-pinned to the metadata. Their old mutation probes
  targeted the `Vec` free list and the ledger chunks, and sat after a check of
  `deliberately_broken_variants_fail_the_ratchet` that already fails on main. They are replaced by probes of the new
  structure in `frame_metadata_ratchets_reject_broken_variants`, which runs them.

### E1-4: allocation errors, contexts and reclaim hooks

- Change:
  - `kmem::AllocError`, `Ctx`, and the `in_reclaim` flag;
  - the shrinker registry and the slow path (7.2) wrapped around the existing fixed heap: on failure the
    heap's `alloc` runs the shrinkers and retries before returning null;
  - the first shrinkers: the block cache (a new `shrink` from the LRU's cold end, under `try_lock`), and
    the BreenFS node cache if it meets 7.3's two rules. The mapping cache is not one (7.3);
  - `Ctx`'s step table (6.6) enforced in the allocator, with the context lowered to `Atomic` in
    interrupt context and inside reclaim;
  - `report_oom` on both architectures;
  - `FaultOutcome::OutOfMemory` with the existing SIGKILL policy, counted;
  - the caller inventory, `docs/plans/e1-oom-inventory.json`, and its scan `tests/kmem_oom_inventory.rs`
    (see E1-11 to E1-20): each runtime site with its owning PR, error surfaced and rollback point.
- x86-64 and ARM64: the same on both. A heap exhaustion that clean caches can cover is now survived instead
  of panicking. That is the #3226 and DEV-23 class.
- Tests (host):
  - Check first: a model heap filled to capacity, with a registered shrinker holding enough bytes. The old
    front (`alloc` then null) fails, which is red; the new one succeeds after one scan.
  - A shrinker that allocates gets an `Atomic` allocation and no recursive reclaim.
  - A shrinker whose lock is held is skipped, and the slow path returns `AllocError` without waiting, under
    a fixed interleaving in which the caller holds that lock.
  - Shrinkers run in cost order and stop at the target.
  - The block-cache shrinker has its own test in `block-host-tests`: it drops only clean, unpinned
    entries from the cold end, and the entries it visits are at most its target plus the batch. With the
    cache's lock held, it returns 0 without waiting.
  - Context enforcement, under a fixed schedule: an `Atomic` request whose own-CPU layer is empty and
    whose depot lock is held by another simulated CPU makes 1 `try_lock` attempt, takes the reserve or
    fails, and runs 0 shrinkers, 0 remote drains and 0 flushes. A `Normal` request made while the
    model's interrupt count is above 0 is treated the same way. A `NoReclaim` request runs 0
    shrinkers. Check first: today's front (`heap.rs` `alloc`) given the same held lock spins on it,
    which the model counts as a wait, and that is red.
  - Check first, inventory: the scan with an empty inventory reports each runtime site as unowned, which
    is red. With the filled inventory it passes, and a row with no owner, error or rollback point fails.
- Boot: not needed.
- Rows: no row expected to move. This is the failure path.

E1-4 implementation decisions (DEV-39(2)):

- On the fixed heap the heap mutex is the only refill lock, so `Atomic` takes it with 1 `try_lock` and then uses an
  emergency reserve: a separate `heap_index` arena at the top of the fixed heap with its own mutex, sized at half of
  5.3's `min` for a zone of the heap's frames (256 KiB of a 64 MiB heap). A reserve behind the heap mutex could not be
  reached while that mutex is busy, and without one an interrupt-context request that waits for the mutex today
  would fail on contention while its caller is still infallible.
- Each context's first attempt is the heap mutex's `try_lock`, and the context is derived only after a miss.
  The 3 contexts take the same first step (3 of 3), so an uncontended allocation reads no per-CPU state.
- `in_reclaim` is one owner word naming the reclaiming CPU, set with that CPU's interrupts masked for the shrinker
  phase, and a second CPU that finds it set skips reclaim (counted as `reclaim_busy`). The per-CPU slot table arrives
  with E1-6 and E1-8 (5.4a), and E1 adds no CPU cap.
- E1-4 enforces the steps of 6.6's table that exist on the fixed heap: waiting for a busy lock, the shrinkers and the
  reserve. Remote drains, span and vmap growth and the pending-unmap flush arrive with E1-5 to E1-8, each checking
  the context the same way, so the context tests count try_locks, waits, shrinker scans and reserve use, and no
  E1-4 code path can drain or flush.
- `AllocError` is `HeapExhausted` or `Refused`. The fixed heap is E1-4's only failing layer; `NoFrames { zone, order }`
  and `NoVa { window }` arrive with E1-8's zones and E1-5's windows, and E1-9 retires `HeapExhausted`.
- The reclaim target was the request's frames plus 8, the floor of 5.4's batch, because no per-CPU batch
  existed before E1-8. It is now the request's frames plus 64 (7.2).
- The OOM record runs on both architectures with the cause, context, reserve, reclaim and frame counts. Zone, order
  and watermark fields wait for E1-8's zones. The `OOM_FRAME` caller walk stays x86-only, because the ARM64 kernel is
  not built with forced frame pointers.
- The block-cache shrinker has cost 30, which leaves room for E1-6's and E1-7's cheaper shrinkers before it. Its
  count is its charged bytes in frames, an upper bound, and a scan visits at most its target plus 8 entries.
- The BreenFS decoded-node cache is not registered. Its insert picks the victim with `min_by_key` over the whole
  entry list (`node_cache.rs`), which is the full scan 7.3 rules out, so it waits for E3 with the mapping cache.
- `FaultOutcome::OutOfMemory` replaces `Signal(SIGKILL)` at the 5 sites in `anon_map.rs` where a frame, a page
  mapping or a shared-memory page could not be had. The fault handlers match on `delivered()`, which is
  `Signal(SIGKILL)` for it, so each takes the arm it took before. `ipc/shmem/fault.rs`'s own SIGKILL sites stay with
  E1-17.
- The inventory scan is `tools/kmem-host-tests/tests/oom_inventory.rs`, not `tests/kmem_oom_inventory.rs`, because
  the root crate's tests build the kernel and userspace through its build script. It parses with `syn`, so a site is
  matched by its function path, and code under `#[cfg(test)]` is skipped. A row groups a file's functions under one
  owner. A row with a `site` field describes one call of its one function instead, by the call's source text with
  whitespace collapsed (` #2` marks a repeat); once a function has site rows, each of its sites needs its own and no
  row may name the whole function (#4405 review: `Node::read`'s PCI row also covered its USB descriptor copy). Its rollback point is the owning PR's rule from the table above, which that PR refines per function when
  it converts the row. A row with no remaining site does not fail the scan, and
  `scripts/kmem-oom-inventory-fill.py` adds rows for new sites.
- `/proc/breenix/kmem` exists on x86-64 as well, and carries the allocator's counts on both architectures.

### E1-5: kernel VA windows

- Change: the span, vmap and stack windows (6.5), with a VA allocator per window.
  - x86-64 uses a window mapper over the slots and PDPTs preallocated by E1-2x (6.5), with
    compare-exchange table installs, and a pending-unmap list flushed through `memory/tlb.rs` with a new
    request kind that removes global entries (`invlpg` per page, or a CR4.PGE toggle; 6.5).
  - ARM64 gets a TTBR1 4 KiB and 2 MiB mapper. Its unmap flushes through the existing
    `arch_stub::tlb::flush_pages` (`dsb ishst`, `tlbi vaae1is` per page, `dsb ish; isb`).
  - Only this PR's own self-check at init uses the windows yet.
- x86-64: page directories and page tables for the windows are allocated on first use.
- ARM64: a new TTBR1 mapper.
- Tests (host):
  - Check first, flush before free: a fake per-CPU TLB that follows SDM vol. 3A §4.10.4.1. A CR3 load
    drops non-global entries only, `invlpg` drops the page's entry, global or not, and a CR4.PGE toggle drops
    global and non-global entries alike. The test drives Breenix's own boundary, not a model of it:
    - `unmap_kernel_page`'s contract, which leaves the flush to the caller (`kernel_page_table.rs:282-295`);
    - then the existing flush, with the shootdown's request-to-instruction choice (`tlb.rs` `service`,
      `KIND_ALL` -> `tlb::flush_all`) extracted unchanged into a pure function.
    The test maps a window page global on 4 CPUs, unmaps it, flushes, and checks whether any CPU's TLB
    still holds the translation when the frame is offered back. On the old choice all 4 CPUs keep it,
    which is red. With the new request kind 0 of 4 do.
  - The pending list returns a frame only after a flush that covers it on each CPU that may hold it.
  - A mapping that runs out of table pages part way unwinds, leaving no partial mapping.
  - Address space: use E1-2x's per-slot PDPTs, and check that a window of 4 × 128 GiB uses four
    slots with independent translation trees.
  - Check first, table install: two simulated CPUs make first mappings under the same empty PD entry, in
    the fixed order read-empty (CPU 0), read-empty (CPU 1), install (CPU 0), install (CPU 1). On the
    extracted old walk CPU 0's page table is overwritten and its leaf is lost, which is red. With the
    compare-exchange install both leaves are present and one table page is returned.
  - Free-extent tree: allocations do not overlap and each keeps a guard page; freed extents coalesce;
    exhausting the window returns `NoVa`.
- Boot: one ARM64 QEMU boot of the boot-path gate. That the new TTBR1 mapper's descriptors and TLB maintenance work on the CPU
  is a hardware effect. Case: the init self-check maps, writes, unmaps and remaps a page in each window, and
  reports through the boot-path stages.
- Rows: no row expected to move.

E1-5 implementation decisions (DEV-39(2)):

- Placement. x86 windows take the lowest runs of PML4 slots in 257 to 401 whose E1-2x PDPT is empty,
  in the order span, vmap, stack. ARM64 windows take invalid TTBR1 L0 entries above the RAM end (at least
  4 GiB) and below the ECAM reservation's entry (447), and `kva::init` links an L1 table under each. The
  design gives each window's slot count, not its slots, and these ranges hold no other region.
- The stack window is RAM rounded up to 1 GiB. Its stacks are backed by RAM, so the window does not limit
  them before RAM does, and E1-10 can resize it.
- Shapes: the span window hands out 2 MiB-aligned spans with no guard, so `(va - base) >> 21` indexes them
  (6.4); vmap allocations carry their guard page after them (6.5), and stacks theirs below (E1-10).
- No unwinding. `map_range` counts the table pages a range can need (another CPU only adds tables) and
  takes each of them before its first write, so a shortfall returns `NoTables` with no entry written and each
  page given back. An unwound leaf could have been cached by a speculative walk and would need a flush.
- An unmap clears only the valid bit, so the invalid descriptor keeps its address (SDM vol. 3A §4.5 and
  the Arm ARM ignore those bits). The pending list holds extents, not frame lists, and the flush finds the
  leaves and frames in the tables, so the unmap path does not allocate. Only a `Flushed` batch, which only
  `Batch::flush` makes, reaches the frames.
- The new shootdown kinds carry the page count in the kind byte and the list's address in the argument,
  because a request slot holds one word. The PGE toggle is `TlbOps::toggle_global_pages`, a CR3 reload
  when PGE is already clear, as `pat.rs` does.
- ARM64 flushes at each release, 32 pages per `flush_pages` call, so its pending list empties at once and
  it registers no shrinker. x86 registers `kva-pending` at cost 20, below the block cache's 30.
- `AllocError` gains `NoVa { window }`, with the window as its `WindowId` number because `kmem_core.rs` is
  included without the window module, and `NoFrames` with no zone or order until E1-8.
- The compare-exchange install also serves `map_kernel_page`, so its callers no longer serialize first
  mappings under one entry.
- The address-space fixture uses the vmap window of 512 GiB of RAM, 4 × 512 GiB, because 4 × 128 GiB is one
  512 GiB slot.
- The check-first flush test calls `tlb_request::kernel_unmap_request`. On the red commit it returns
  `unmap_kernel_page`'s documented flush, `tlb::flush_all`'s CR3 reload, so the test fails on that code.
- The free-extent trees are treaps (Seidel and Aragon 1996): split and merge give O(log n) expected with no
  rebalancing rules.
- The self-check maps 4 KiB pages. The 2 MiB leaf is covered by the host test in both encodings, because
  the boot has no 2 MiB-aligned contiguous allocator before E1-8.

E1-5 review decisions (DEV-39(2)):

- The `TLBI VAAE1IS` operand is `(va >> 12) & (2^44 - 1)` (`memory/tlbi.rs`): VA[55:12] with TTL 0 and the
  RES0 bits clear, because a TTBR1 address's VA[59:56] otherwise lands in the TTL as 0b1111 (64 KiB
  granule, level 3), which does not describe a 4 KiB entry (Arm ARM, TLBI VAAE1IS).
- When the RAM-sized windows do not fit their slots, `place` halves the three together, 1 : 4 : 1, down to
  1 GiB each, because with no RAM ceiling (DEV-29 Q5) smaller windows that run out of VA before RAM beat
  no windows; x86 at 16 TiB (192 of 145 slots) and ARM64 at 32 TiB (384 of 383 entries) need it.
- The free-extent search walks the size tree from the request's exact size and takes the smallest extent it
  fits at its actual alignment, because the worst-case padded size refuses an aligned extent that fits.
- Each allocation holds its retirement node from `allocate` until `retire` or `give_back`, because a shared
  spare pool can be emptied by unflushed unmaps, and an unmap that then needs a node page has no error path.
  `kva::reserve` is where a node page is added, and there a failure is an `AllocError`.
- `Batch::flush` takes a `KernelTlb` instead of a closure, and x86's (`tlb_request::KernelUnmap`) chooses the
  request and runs it here and then on each other CPU, because the host tests must drive the routing
  production uses; `tlb.rs` supplies only the two deliveries.

### E1-6: slab caches with per-CPU magazines

- Change:
  - pure `memory/slab_cache.rs` (classes, slabs, descriptors) and `memory/magazine.rs` (per-CPU layer and
    depot);
  - glue to frames through the direct map;
  - `GlobalAlloc` routes requests up to 4 KiB there, and the fixed heap serves only larger requests;
  - `memory/slab.rs`'s bitmap caches become named caches;
  - `/proc/breenix/kmem` gains per-class rows.
- x86-64 and ARM64: the same on both. Most allocations by count leave the heap's global lock.
- Tests (host):
  - Check first: 4 simulated CPUs, each allocating and freeing 64 B objects under a fixed schedule. The
    old heap front takes its global lock on each operation; the model counts acquisitions, which is red
    against the requirement of 0 on the fast path. The magazine layer takes 0 until a magazine
    empties.
  - Conservation: across any sequence of allocations and frees on any CPUs, live + magazine rounds + depot
    rounds + free slab slots = total slots. No object is handed out twice.
  - Cross-CPU free: allocate on CPU 0 and free on CPU 1; the object returns to a slab of the right cache.
  - Bootstrap and registration (5.4a): allocations and frees made before CPU 0's slot is published go
    through the shared path and are found there afterwards; CPU 2 registers while CPUs 0 and 1 run their
    fast paths, in a fixed order, and no object is lost or handed out twice; a machine described with 12
    CPUs gets 12 slots, so CPUs past 8 are not an array overrun in this layer. The model fails the test
    if any operation touches a slot before its owner publishes it.
  - Drain: after `drain(cpu)` for each CPU and a depot trim, each slab is empty and returned except the
    one kept per cache.
  - Pressure: the page layer is empty, and the only free objects of a class are in CPU 1's magazines,
    which fill whole slabs. A page allocation on CPU 0 succeeds after the slow path drains CPU 1's
    magazines (step 2) and returns the emptied slabs (step 3). A slow path that drains only its own CPU,
    as the first draft did, returns `AllocError`, which is red.
  - Alignment: each object meets its layout's alignment, and no object crosses its slab's page.
  - Each class's objects per page and leftover tail match section 6.2's arithmetic, and each class is a
    multiple of 16.
- Boot: not needed. The heap's interface and its callers are unchanged. Slab pages are reached through the
  direct map, which the anonymous fault already writes through (`zeroed_frame`, `memory/anon_map.rs:235`),
  and the magazine layer's interrupt masking is settled by the host model.
- Rows: `process.fork-exec`, since process and thread creation allocate many small objects (the
  population path now reads into frames and one staging buffer, so the driver rows are not expected to move
  here).

E1-6 implementation decisions (DEV-39(2)):

- `FrameMeta`'s slab record is a second word at bytes 24 to 31, beside the free-list link, so the entry stays
  32 bytes and E1-8 can make the two words 4.3's `use` union.
- The slot table and each CPU's magazine block come from the allocator's shared path, not the boot carve,
  because both architectures learn the CPU count after the carve has handed its ranges to the frame pool.
- ARM64 sizes the table from `smp::reported_cpus` (PSCI enumeration on QEMU, which passes the kernel no device
  tree, and the loader's MADT count elsewhere), read right after `per_cpu_aarch64::init` instead of later.
- The x86 boot CPU registers right after `smp::init`, because the MADT count it sizes the table from is read
  there; until then it uses the shared path.
- The shared path is the class's slabs under the slab lock, without the depot, because one object neither
  fills nor empties a magazine.
- One lock per CPU covers that CPU's magazine pairs for the 25 classes, so a remote drain takes one lock.
- A depot keeps filled magazines, full or partly full, and empty ones, so a drained CPU's partial magazines
  enter the depot without a flush to the slabs.
- A depot miss fills the CPU's magazine from the slabs in one slab-lock hold.
- No existing kernel worker runs periodically on both architectures, so the working-set trim runs at the
  first depot exchange after each 15-second interval, returns at most 8 magazines of each kind per update,
  and grows the magazine size (15, 31, 63, 127 rounds) when the depot lock saw more than 16 contended
  acquisitions in the interval. The slab shrinker retires at most its target plus 8 magazines per call, 8
  per depot lock hold, because it runs with interrupts masked and 7.2 bounds each shrinker's work by its
  target plus a fixed batch; it counts the slabs that empty while the rounds go back.
- An `Atomic` small request that misses uses E1-4's emergency reserve, and a small request that fails reports
  `NoFrames`.
- The free check reads the slab record before any lock is taken, so a corruption panic holds no allocator
  lock.
- The fd table's object is larger than a page, so its named cache takes objects from the larger-request layer
  (the fixed heap until E1-9); named caches have no magazine layer, since their objects are made at fork and
  exec.
- Named caches have no constructor yet, because `SlabBox` drops each value before its free, so no object
  returns to its cache constructed.
- Slab pages bypass the testing build's simulated frame exhaustion (`sys_simulate_oom`), which models user
  pages running out and did not reach the fixed heap.
- The pressure test's first-draft variant is the same model with step 2 limited to the CPU's own magazines,
  and `kmem_front.rs` keeps testing the fixed-heap path through a small-object layer that serves no request.

Decisions from the #3302 review (DEV-39(2)):

- On ARM64 a CPU names itself only when TPIDR_EL1 equals the address of an entry of the per-CPU array, and
  the entry's index is its number. 5.4a's "TPIDR_EL1 is still 0" test is replaced because the register's
  reset value is UNKNOWN, so firmware may leave any value there before `init_cpu`.
- A CPU with no magazine for a class takes the request's object from the slabs first, then builds a
  magazine if a page is left, so the request's page goes to the request before any magazine.
- A new magazine's round slots are written null when it is built, because the refill fills them through a
  typed slice, which must cover initialized values.
- A refill that may not wait (6.6's `try_lock`-only row) waits for no lock below it either:
  - the frame allocator pops its free list with one `try_lock`, then tries the lock-free sequential
    allocator, and reports `Busy`;
  - a new slab takes its descriptor first and keeps the descriptor cache locked until it has the page, so
    a missing page returns the descriptor without another lock;
  - the working set's surplus at an interval is left pending on the depot, for the next exchange that may
    wait or the shrinker, because returning it takes the slab and magazine caches' locks.
- After the registered shrinkers, the slow path drains the reclaiming CPU's magazines again and runs the
  slab shrinker for the same target, because a shrinker that frees through the allocator (the block cache)
  leaves its blocks in those magazines.
- 7.2's slow path also serves frame requests from outside the allocator before E1-8's zones: a frame
  allocation that finds no frame runs steps 1-4 once and retries once, except in an interrupt handler or a
  shrinker. Without that, pages idle in the slab layer are out of reach of a page fault, which would get
  SIGKILL.

### E1-7: span arenas and vmap allocations

- Change:
  - span arenas running `heap_index` (6.4), with `grow_in_place` and `shrink_in_place`;
  - vmap allocations (6.5);
  - the new `realloc`;
  - `dma::bus_address` (5.6), with its refusals.
  `GlobalAlloc` does not route to them yet; only the init self-check uses them. The fixed heap still
  serves requests above 4 KiB, so no device buffer changes here. Heap retirement waits for E1-9, after
  E1-8 provides `dma::alloc` with a 32-bit limit. Retiring it here would leave heap buffers given to
  devices with no low-address source: the frontier's contiguous runs have no address limit.
- x86-64 and ARM64: new code with no caller outside its self-check.
- Tests (host):
  - Check first: `heap_index` with a free block after an allocation. `realloc` to a larger size returns the
    same pointer, but the old `realloc` moves it, which is red.
  - The existing `tools/heap-host-tests` fixture runs unchanged against `heap_index` with the two new
    operations. The algorithm's visit bound still holds.
  - Span lifecycle: a span is mapped when no span fits and unmapped when its `used()` reaches 0, keeping
    one empty span per arena. The frames are returned only after the flush (fake TLB as in E1-5). Under
    pressure, the slow path unmaps each CPU's retained empty span, and its frames are free after the
    flush.
  - vmap: a 4 MiB allocation is backed by discontiguous frames; a `realloc` with free VA after it grows in
    place; one without moves the PTEs, and the bytes are unchanged with no copy (the model counts byte
    copies).
  - `dma::bus_address` refuses a span or vmap address and a direct-map range that crosses a discontiguity,
    and accepts a contiguous direct-map or image range.
- Boot: not needed. The window mapper's hardware effect was settled by E1-5's boot, routing is
  unchanged, and the self-check next runs in E1-8's boot.
- Rows: no row expected to move; 0 callers route here yet.

E1-7 implementation decisions (DEV-39(2)):

- The fixed heap's `realloc` also grows and shrinks in place (`Pool::resize`, `heap_index::resize_in_place`),
  because the check-first test drives the extracted `realloc` over `heap_index` and the fixed heap runs the same
  algorithm. It is E1-7's one change to requests `GlobalAlloc` serves today: a block above 4 KiB with free space
  after it keeps its address, and no row is claimed for it.
- A span's record sits in its first 1 KiB and is found by rounding the address down to 2 MiB, in place of a
  table indexed by `(va - window base) >> 21`, because the span window is 2 MiB aligned, so both are O(1) and
  the record needs no table sized to the window.
- An arena keeps its spans in bins by the binary logarithm of each span's largest free extent, instead of a
  list ordered by free space, because a span in a bin at or above the request's worst case fits it, where an
  ordered list is re-sorted on each change. Below that bin, each span of the bins from the unpadded block's
  size up is tried before a new span is mapped, because an extent smaller than the worst case can hold the
  block at its alignment (PR #3307 review: a 4097-byte request aligned to 4096 mapped a span beside a 5 KiB
  hole that held it).
- Each arena's kept empty span is given back by a registered 7.2 step-2 drain (`kmem::Drain`), run after the
  remote magazine drains, rather than by a 7.3 shrinker, because step 2 runs before each shrinker pass. The
  drain takes the arena's and the span window's locks with `try_lock`, because a frame request made under
  the window's lock reaches the slow path. On x86 the span's frames wait on the window's pending list for
  E1-5's `kva-pending` shrinker.
- A span or vmap block that cannot resize in place moves to a span for a size and alignment of 6.1 row 1, not
  to the slab layer (`kmem_core::moved_layer`), because `large::deallocate` frees by the span and vmap windows
  and would panic on a slab pointer until E1-9 routes `GlobalAlloc`'s free by address (PR #3307 review).
- A vmap growth into the free VA after the block holds one spare extent node from `Extents::extend` until
  `settle` keeps it or `retract` gives the VA back after its frames or table pages could not be had, because
  the window's lock is dropped while the frames are taken and a retract that needed a fresh node could fail
  (PR #3307 review: a failed 1 MiB to 8 MiB growth kept 8 MiB of VA).
- A vmap shrink records the new size and keeps its pages for a later growth or the free, because unmapping the
  tail would map the old guard page inside the allocation and need a flush path of its own.
- A vmap block's record (VA, mapped bytes, size, alignment) is a slab object named by the second `FrameMeta`
  word of its first frame, the word a slab page uses, because the extent trees hold only free VA and the first
  frame moves with the block's pages.
- A moved block's old leaves are marked forwarded with a software bit of the invalid descriptor (bit 9 on
  x86, which the processor ignores, and bit 55 on ARM64, reserved for software), so the window's flush covers
  them and reclaim clears them without giving their frames back.
- A span free or resize allows a usable size up to `heap_index::RESIZE_SLACK` (24 bytes) above the size the
  caller names, because `heap_index` records the block's size, not the request's: rounding to 8 bytes plus a
  remainder below the 16-byte minimum block.
- `dma::bus_address` counts as direct-map memory the frames that have a `FrameMeta` entry, and as the image
  `[__kernel_virt_start, __kernel_writable_end)` and `[__dma_start, __dma_end)` on ARM64 and
  `[__ehdr_start, _end)` on x86, and translates each page with `PhysAddrWrapper::from_kernel_virt`, because the
  CPU's translation is the address a device sees, the IPA on VMware. ARM64's two ranges leave out the gap the
  linker leaves before `.dma`, which holds the loader's boot stack (PR #3307 review).
- `kmem_core::route` is 6.1's table, and a size or alignment larger than the vmap window is
  `NoVa { window: vmap }`, the cause 7.1 names for VA; E1-9 points `GlobalAlloc` at it.
- The init self-check runs on both architectures after E1-5's and prints `[boot] Span and vmap self-check
  passed`, which `docs/boot-path.json` lists as an ARM64 arch-bring-up stage, so E1-8's boot checks it.
  Its steps live in `memory/large_check.rs`, which the host tests run over the real layers with each request
  failed in turn, and each exit frees its live blocks. It holds one 2 MiB span and 7 vmap pages of data frames
  at most, using 8 KiB vmap blocks aligned to 8 KiB (6.1 row 3 routes them by alignment) in place of 4 MiB
  ones, because its frames come from the frame frontier at boot, from which 32-bit DMA drivers later take
  contiguous runs (PR #3307 review: about 16 MiB before).

### E1-8: buddy allocator, zones and per-CPU page caches

- Change:
  - pure `memory/buddy.rs` (5.1, 5.5), `memory/zone.rs` (5.2, 5.3) and `memory/page_cache_cpu.rs` (5.4);
  - glue;
  - `allocate_frame`, `allocate_frame_for` and `allocate_frame_leased` keep their signatures and move onto
    it. `allocate_contiguous_frames` gains its address limit and its exact-run search (5.6);
  - `dma::alloc(bytes, limit)`;
  - each driver that takes frames for a device moves to `dma::alloc` with the limit its controller
    reports, in the same PR, because ordinary allocations now prefer `NORMAL` and a driver left on
    `allocate_frame` would get frames above 4 GiB while `DMA32` still has room. The drivers that call
    the frame allocator directly at f52fd83c (`rg 'allocate_frame|allocate_contiguous_frames'
    kernel/src/drivers` lists 11 files) and their limits:
    - AHCI: `Dma32` unless CAP.S64A is set (bit 31; `ahci/mod.rs:1793`, which today allocates, tests and
      gives up);
    - xHCI: `Dma32` unless HCCPARAMS1.AC64 is set (`xhci/mod.rs:243-252`, the same pattern);
    - RTL8139: `Dma32` (the driver already refuses a buffer above 4 GiB, `rtl8139.rs:173`). Its receive buffer is 3 frames, which must be one exact run
      (`rtl8139.rs:68`, `:169-176`);
    - e1000, NVMe, BCM5720 and virtio (`block`, `block_mmio`, `queue`, `net_legacy`, `sound`): the limit
      each device's specification gives, recorded in the PR next to the call;
    - `gpu/dma.rs` and `memory/stack.rs` call `allocate_contiguous_frames` too, and pass `Any`.
  - A structural host test lists each `allocate_frame*` and `allocate_contiguous_frames` call under
    `kernel/src/drivers` and fails on any that is not `dma::alloc`, so a new driver cannot skip its limit;
  - the frontier, `get_usable_frame`, the LIFO list and `contiguous.rs` go;
  - `/proc/meminfo` and `/proc/breenix/kmem` report per zone.
- x86-64: two zones on the R240 (8 GiB). DMA comes from `DMA32` by request.
- ARM64: one zone on the rig; two wherever RAM extends above 4 GiB (with E1-2, any VM given more than
  3 GiB at QEMU's and Parallels' 1 GiB RAM base).
- Tests (host):
  - Check first: `contiguous.rs` after the frontier has reached the end of a 64 MiB map, with 512 aligned
    frames freed back in random order. The old algorithm cannot return a 2 MiB run, which is red. The same
    sequence on the pure `buddy.rs`, which has no watermarks, returns the 2 MiB run. The fixture frees
    exactly 512 frames, so it runs below the zone layer: at the zone layer, taking those 512 would leave 0
    free frames, under `min`, and the watermark would correctly send it to the slow path.
  - The same 2 MiB run through the zone layer, with the fixture also freeing `min` frames elsewhere in
    the zone, succeeds without the slow path and leaves exactly `min` free.
  - Reserves: zones of 256 frames, 16,384 frames (64 MiB) and 2^20 frames (4 GiB), each under a `NORMAL`
    zone of 2^24 frames (64 GiB). For each one, a `DMA32` request succeeds until free frames reach `min`, and
    `min` and `high` stay below 1/10 of the zone and the fallback reserve at most 1/4. A `NORMAL` fallback succeeds
    until the reserve is reached. With the uncapped formulas, the 256-frame and 64 MiB zones fail one of
    these. That is red, against the design's own first draft rather than old code, because the old
    allocator has no zones.
  - Invariants, checked after each operation of a seeded random workload of 10^5 operations, with fixed
    seeds:
    - each free block is naturally aligned, in one zone, and on exactly one list;
    - no two blocks overlap;
    - free + cached + allocated = total;
    - no free head's buddy is a free head of the same order (full coalescing).
  - Fragmentation:
    - after freeing everything in a seeded random order, the free lists hold only maximal blocks;
    - with a mixed workload of 10% unmovable allocations held for its whole length, the number of 2 MiB
      pageblocks containing an unmovable frame stays within twice the minimum. The ungrouped variant fails
      this, as the check for 5.5.
  - Zones: a `NORMAL` request falls back to `DMA32` but does not take it below its reserve; a `DMA32` request
    does not get a `NORMAL` frame.
  - Check first, device limits: a two-zone map with free frames in both zones. The AHCI port setup on
    a controller without S64A is driven through today's path, `allocate_contiguous_frames` and then
    its own address test, over the zoned allocator. The run comes from `NORMAL`, and the port is not
    attached, which is red. Through `dma::alloc(bytes, Dma32)` the run is below 4 GiB and the port is
    attached.
  - Check first, exact runs: a zone whose free frames are an order-1 block at pfn 0x102 and an order-0
    block at pfn 0x104, with pfn 0x101 and 0x105 allocated, and no free order-2 block. That is 3
    contiguous free frames, not inside one aligned 4-frame block. A request for 3 frames rounded to
    order 2 fails, which is red, and that is RTL8139's receive buffer. The exact-run search returns
    pfn 0x102-0x104, and the rest of the zone is unchanged.
  - Per-CPU caches: refill and drain move `batch` frames per zone-lock hold; a remote drain under the
    per-CPU lock empties another CPU's cache; cached frames are not merged. Frames allocated before a CPU's
    slot is published come from the zone directly (5.4a).
  - Classes in the per-CPU caches: on one CPU, free a `MOVABLE` frame (filling the `MOVABLE` list), then
    make an `UNMOVABLE` request. It is served from an `UNMOVABLE` pageblock, not from the cached `MOVABLE`
    frame. A frame freed by a caller naming another class returns to its own pageblock's list. With one
    list per zone, the first case hands out the `MOVABLE` frame, which is red against the design's first
    draft; the old allocator has no classes.
  - Pressure across CPUs: the zone is empty except for frames in CPU 1's page caches. An allocation on
    CPU 0 succeeds after the slow path's step 2, and with CPU 1's lock held in the fixed schedule, it
    skips CPU 1 without waiting and returns `AllocError`.
  - Watermarks: an ordinary allocation stops at `min` and enters the slow path; an `Atomic` one may use
    half of `min`.
  - OOM: with each frame allocated, `alloc_pages` returns `AllocError` after draining and shrinking, and
    does not panic.
  - The lease suite from E1-3 runs again over buddy-backed frames.
  - Block returns. Block leases are new in this PR, so there is no old code for these to be red against.
    Each case is a return the two-pass rule (4.3) must refuse:
    - an order-2 block whose third frame has `leaf_refs` = 1 is returned. It is refused with
      `RefusedLiveLeaf`, and 0 of its frames reach a free list;
    - an `acquire_leaf_mapping` on a tail is interleaved between the two passes, in the fixed order
      check (return), increment (acquire), transition (return), re-check (acquire). Exactly one side
      wins: either the return is refused with the frame mapped, or the acquire backs out. In 0 runs is
      a mapped frame on a free list;
    - after `split_lease`, a block lease rebuilt from the head generation recorded before the split is
      refused as stale, so the block cannot be returned twice.
- Boot: one ARM64 QEMU boot of the boot-path gate. This replaces the allocator the boot stages use, and
  the driver conversions change what devices are given. Cases: the boot-path milestone stages, which bring
  up the virtio block, net and input devices, the census, and E1-7's span and vmap self-check.
- Rows: `memory.anonymous-touch`, since an allocation becomes a per-CPU pop; `process.fork-exec`, for
  page-table and copy-on-write frames; `memory.driver-touch`, `memory.driver-mmap` and
  `memory.driver-map-touch`, for frames per populated page.

E1-8 implementation decisions (DEV-39(2)):

- A seeded frame that no allocation has handed out stays `ST_NEVER` on a buddy list, rather than `ST_FREE` as
  4.3 puts it, because a return of such a frame must still be `RefusedNeverAllocated`, as the E1-3 lease suite
  and the boot gate's case C require; the list flags say where it is either way.
- The pageblock class is a byte in each frame's entry (`block_class`, in the layout's padding), not a separate
  per-pageblock array, because a sparse map would need that array carved by address range, and a re-tag
  writes at most one pageblock's 512 entries on the fallback path only.
- The flags' class bits hold the class the allocation named, and a free goes to the list of the frame's
  pageblock's current class (`block_class`), not of the class recorded at allocation, because the re-tag rule
  of 5.5 counts the frames a pageblock gives to each requesting class, and a re-tagged pageblock's frames
  should come back to its new class.
- The buddy's previous-head link is the entry's `slab` word, which a free frame does not use, and the buddy
  clears both list words when it hands a frame out, so an allocated frame's `slab` word reads 0 until its owner
  sets it.
- A per-frame return of a frame inside an allocated block (`TAIL`, or a head of order above 0) is refused as
  `RefusedStale`, since only the block lease, or `split_block` first, authorises it; no new refusal kind or
  counter is added.
- `split_block` takes no zone lock, because the buddy's merge reads only frames flagged `BUDDY_HEAD`, which an
  allocated block's frames are not.
- `allocate_contiguous_frames` and `dma::alloc` cut the order-k block to its exact length under the zone lock,
  before any frame is claimed, rather than claiming the block and `split_lease`ing it, because the excess
  frames then go back to the buddy unclaimed and keep their generations. `split_block` remains for
  `alloc_pages` callers.
- A run's frames come from the `UNMOVABLE` class, since 5.5 lists DMA as unmovable.
- `acquire_leaf` is split into `leaf_observe`, `leaf_count` and `leaf_confirm`, and a frame's move to free
  (`retire`, and each frame of `transition_block`) into `free_begin` and `free_finish`, so the host test can
  drive each of the 10 orders of those five steps.
- A return and a mapping acquire each write their own word and then read the other's (`SeqCst`): the return
  moves the state word to free and then re-reads `leaf_refs`, moving the frame back and refusing while a
  reference is counted, and the acquire counts and then requires the exact state word it observed,
  generation included. 4.3 had the return re-read the count before moving the state word, which leaves a
  window in which an acquire counts and confirms between the read and the move; a stalled acquire also could
  attach to the frame's next allocation. No data structure changes: the two words and their meanings are
  4.3's.
- A `NORMAL` request's fallback to `DMA32` takes one frame from the zone directly rather than through the page
  cache, so the fallback reserve is checked for each frame: `page_cache_cpu::allocate` pops a cache only for a
  request's first zone.
- A page-cache refill stops at the zone's `min` whatever the context, and only the `Atomic` request's own frame
  may use the emergency reserve, because a batch drawn from the reserve would leave it in one CPU's cache.
- The page caches' slot table is installed by `kmem::init_cpu_slots` from the heap, as E1-6's magazine table
  is, rather than carved from the range set, because the boot carve is closed by then and the heap exists on
  both architectures until E1-9. Each slot is published by its own CPU from `kmem::register_cpu`.
- A request that found a zone or cache lock busy, and may not wait, returns `AllocError::Refused`, not
  `NoFrames`, so the slab layer's `Busy` keeps its meaning.
- Slab pages and the x86 fixed heap's own frames come from `zone::HEAP_FRAMES`, a request of the new kind
  `Want::Low`: `DMA32` down to its `min`, then `NORMAL`, until E1-9 moves the heap buffers drivers give devices
  to `dma::alloc`. The frontier handed these out lowest first, so heap memory was below 4 GiB while low memory
  lasted. A `DMA32`-only request made the 16,384-frame x86 heap panic at boot on a machine with 64 MiB of
  `DMA32` and room in `NORMAL`; past `DMA32` the frontier, too, gave high frames, which x86 heap setup logs.
- The slow path drains the page caches again after the shrinkers run (`page_cache_cpu::release`), because a
  shrinker frees through the page caches and a retry of a run, a block or a fallback reads only the buddy.
  `allocate_run`'s slow path moves into `page_cache_cpu::alloc_run_or_reclaim` and runs with interrupts
  masked, as the order-0 path's already did.
- The census's lines are unchanged: `used` is the managed frames less those free on a list or in a cache,
  `free_list` is the free and cached frames, and `lost` is the frames that are neither free nor allocated
  (a refused block return's moved frames). `MemoryStats` names its fields `managed_frames` and `free_frames`,
  which its callers' formula for frames in use already computed.
- `/proc/meminfo` gains `ZoneDMA32Total`, `ZoneDMA32Free`, `ZoneNormalTotal` and `ZoneNormalFree` after its
  existing lines, for each zone with frames; `/proc/breenix/kmem` gains each zone's watermarks, reserve and
  pressure, its free blocks by class and order, and the page-cache slots.
- The span arenas keep order-0 spans; 6.4's order-9 backing is left for E1-9, which routes the heap to them.
- AHCI's port placement is extracted into `drivers/ahci/port_dma.rs`, a pure function the host test drives
  over the zoned allocator; it keeps the driver's own 4 GiB address check as a second guard.
- The driver limits recorded in the PR: AHCI `Dma32` unless CAP.S64A; xHCI `Dma32` unless HCCPARAMS1.AC64;
  RTL8139 `Dma32` (RBSTART and TSAD0-3 are 32-bit registers); e1000, NVMe, BCM5720 and the virtio drivers
  `Any`, from their 64-bit descriptor and ring addresses. Drivers that addressed chain memory by physical
  address (virtio `block_mmio`, xHCI) keep doing so with `DmaBuffer::phys`; the others use `DmaBuffer::bus`.
- The virtio legacy queue address and the MMIO v1 `QueuePFN` are 32-bit page numbers, which reach 16 TiB, and
  `Any` may place a ring above that. Each of the 10 writers goes through `dma::queue_page_number`, which
  refuses an address at or above 16 TiB (`DmaError::BeyondRegister`) and fails that device's setup, rather
  than a 44-bit zone or limit, because the zones are defined by the 4 GiB boundary (5.2) and only a machine
  with more than 16 TiB of RAM can reach the refusal.
- The teardown ratchets for R1, R7 and O2 (`tests/teardown_structure.rs`) and the virtqueue check
  (`tests/dma_and_log_sink_structure.rs`) pinned `FREE_FRAMES`, `with_free_frames` and the frontier, which this
  PR deletes. They are re-pinned to the same properties of the new structure, and each mutation case the
  ratchets carried is kept or replaced with one against the new code.

### E1-9: route the heap and retire the fixed heap

- Change:
  - `GlobalAlloc` routes requests above 4 KiB to E1-7's span arenas and vmap allocations (6.1);
  - each caller that passes heap memory to a device moves to a static or to `dma::alloc` with its limit,
    which E1-8 serves from the zones. `dma::bus_address` finds them: it refuses span and vmap addresses
    at the call;
  - the fixed heap is retired on both architectures (6.6). The heap init's "DMA will fail" warning goes,
    because heap memory is no longer DMA memory.
- x86-64: the 64 MiB window at `0x4444_4444_0000` is no longer mapped at boot, and the heap grows on
  demand.
- ARM64: `place_kernel_pools` keeps only the stack pool. On the rig that returns about 64 MiB of a 512 MiB
  VM to the frame pool, less what the heap actually uses.
- Tests (host):
  - An 8 KiB heap buffer that starts 64 bytes into its first span page is backed by three
    non-adjacent frames. The drivers' private translation, extracted unchanged (`ahci/mod.rs:118`,
    `platform_config::kernel_va_to_ipa` on ARM64 and the physical-memory offset on x86; 8 more copies in
    virtio list the same way), returns an address for it with no error. That address is not the first
    frame's, and the second page is not at +4096, so a device given it would write to the wrong memory,
    which is red. `dma::bus_address` refuses it, and the same buffer from `dma::alloc` is accepted.
  - Routing: for each size in {1, 16, 4096, 4097, 512 KiB, 512 KiB + 1, 4 MiB} and each alignment in
    {1, 16, 4096, 8192, 2 MiB, 1 GiB}, the layout reaches exactly one layer, and the allocation succeeds
    and meets its alignment. Check first: the table in this design's first draft, applied to the same
    grid, matches two rows for (4 MiB, 8 KiB), matches 0 rows for alignment 1 GiB, and sends
    (4096, 2 MiB) to a span that cannot hold it under `heap_index`'s in-band tag. That is red.
  - Cross-layer `realloc`: a 1 MiB vmap block shrunk in place to 300 KiB and freed with the new layout
    returns to vmap. A free routed by layout would send it to a span arena. A free of a pointer with a
    layout that disagrees with the block's record panics in the model with both values.
- Boot: one ARM64 QEMU boot of the boot-path gate. Retiring the heap changes boot memory order, and the
  conversions change what devices are given. Cases: the boot-path milestone stages, which bring up the
  virtio block, net and input devices.
- Rows: `memory.driver-mmap` and `memory.driver-map-touch`. Population reserves a vector entry per
  wanted page and merges it into the sorted `PageVec` (`file_map.rs:1600-1601`, `merge_reserved` at
  `:335`); for the 262 MB driver those are multi-megabyte contiguous reservations, which become vmap
  allocations that grow in place instead of copying. `process.fork-exec` may move a little.

E1-9 implementation decisions (DEV-39(2)):

- E1-4's emergency reserve stays: a `heap_index` pool with its own mutex, now one run of frames taken from the
  buddy at heap init, sized `reserve_frames` of the managed frames (half of 5.3's `min` for a zone of RAM's size:
  256 KiB on the 512 MiB rig, 4 MiB at 8 GiB). Without it an `Atomic` request whose magazine, page cache, zone or
  arena lock is busy fails while its caller is still infallible, which is E1-4's reason; the zones' own
  half-of-`min` reserve is behind the zone lock.
- An `Atomic` request above a page takes each arena lock with `try_lock` and maps no span or vmap pages (6.6), then
  tries the reserve.
- The front lowers a request above a page to its context before the first attempt instead of trying it as
  `Atomic` first, because the span and vmap layers count each step a context refuses in `kmem::STATS`, so an
  `Atomic` first attempt would count a refusal at each span growth. Those layers count their own refusals, and
  the front does not count them again.
- A larger-layer `Refused` in a context that may wait fails without the slow path: the layer refused the layout
  itself (a row-1 layout, or a span that cannot hold it), which reclaim does not change.
- A span or vmap block's `realloc` stays in those layers, and one that fails in a context that may wait runs
  7.2's drains, the shrinkers in `Normal`, and retries once; a failed resize leaves the block as it was (E1-7).
  An `Atomic` one the layers cannot serve moves to a new block, which may come from the reserve.
- Spans keep their 512 order-0 frames. 6.4's order-9 backing under one 2 MiB leaf is not done here: the window's
  reclaim returns a span's frames one at a time with `deallocate_frame`, and E1-8 refuses a per-frame return
  inside an allocated block, so it needs a block return in the window's flush path, which E12's superpages need
  as well.
- The drivers' 8 private `virt_to_phys` helpers (AHCI and 7 virtio drivers), e1000's ring and frame
  translations, the GPU core's `device_addr` and the virtio console's `phys_of` go. Each calls `dma::bus_of`, a
  wrapper over `dma::bus_address` for the page at the address that panics with the refusal, because each of
  them translates a static or a `dma::alloc` run by construction, and an address that is neither would have
  pointed the device at other memory. e1000 keeps each page's frame address, so its `release` needs no
  translation.
- The one heap buffer handed to a device was ARM64's `gpu::dma::DmaBox`, a cache-line-aligned heap block. It
  becomes a `dma::alloc` run of whole frames, still admitted by `arch_rules::device_span`. AHCI's, e1000's and the
  virtio drivers' DMA memory was already statics or `dma::alloc` runs (E1-8).
- The check-first test's red is a structural scan of `drivers/`, `gpu/` and `console/` for private translations
  (21 on the old tree). The design's semantic case (a private translation gives the 8 KiB span buffer an address
  with no error, `bus_address` refuses it) runs beside it and passes on both trees, since `bus_address` landed
  in E1-7. The routing and cross-layer `realloc` tests drive the routed front over E1-7's host span and vmap
  layers, and their red on the old tree is a build failure, because the old front has no larger layer.
- `zone::HEAP_FRAMES` and `Want::Low` go: slab pages take `Want::Any`, `NORMAL` first, since heap memory is not DMA
  memory. E1-8's host test of the x86 fixed heap's 16,384 frames goes with them.
- `AllocError::HeapExhausted` goes, and its stats code 1 is not reused.
- `kva::init` and `large::init` move to just after `heap::init` on both architectures, before the first request
  above a page; a window that cannot open is a boot panic, `boot: kernel VA windows`, since such requests have no
  other layer.
- `kmem::heap_stats()` gives the heap's live bytes (slab objects out of the magazines, span blocks with their
  headers, vmap blocks as sized, reserve blocks), the frames its layers hold and their high water.
  `/proc/meminfo`'s `KernelHeapFree` is the managed frames' bytes less the live bytes, so it falls and rises with
  the heap as it did on the fixed heap without counting other users' memory; `KernelHeapPeak` is the high water
  in frames. The console's terminal measure and the GPU heap trace read the same.
- The suite-case heap counts (`PR_HEAP_CASE`) move to the span arenas' locks, which replaced the fixed heap's lock
  for requests above a page; the report adds up the arenas whose lock is free and names the busy ones.
- `KernelPools` keeps only the stack pool; `kernel_heap_size`, `KERNEL_HEAP_MIN` and `KERNEL_HEAP_MAX` go, and the
  boot contract's and `boot_ranges`' carve tests check the stack pool alone.

E1-9 review follow-up (DEV-39(2)):

- Reserve the VirGL UNREF command's two DMA frames, a backlog slot, and its receipt at resource
  creation so retirement can use the existing queue and keep the backing pinned through the device's
  reply or a confirmed reset even when the buddy refuses more frames. DMA or queue-space refusal
  during reservation returns ENOMEM before the device resource is created.
- Carry the buddy's typed error through span and vmap backing and window metadata allocation so the
  OOM record shows the last zone tried and the failed order when available.

### E1-10: kernel stacks from the buddy

- Change:
  - kernel stacks become buddy blocks mapped into the stack window, each with an unmapped guard page
    below it;
  - x86 maps them on allocation instead of from a fixed eager window;
  - ARM64's 32 MiB physical pool and `ARM64_KERNEL_STACK_POOL_SIZE` go.
- x86-64 and ARM64: the thread limits of about 990 and 480 become memory limits.
- Tests (host):
  - Check first: the model allocates 1,000 stacks. The old ARM64 pool's bitmap refuses the 481st, which is
    red; the new window does not.
  - Each stack's guard page is unmapped. A freed stack's frames are returned only after the flush.
- Boot: one ARM64 QEMU boot of the boot-path gate. Stack memory is used from the first thread on, and its
  guard-page placement is an MMU effect. Cases: the boot-path stages.
- Rows: `process.fork-exec` (one stack per thread); recorded to show it does not regress.

E1-10 implementation decisions (DEV-39(2)):

- The check-first count is the 482nd stack, not the 481st: 32 MiB of 68 KiB slots is 481 slots, so the old pool's
  bitmap hands out 481 and refuses the next.
- The algorithm is a pure `memory/kstack_core.rs` over a `Space` (the window's VA, a block of frames, the release),
  which `tools/kmem-host-tests` drives over the real window code; the red commit extracts ARM64's bitmap into it
  unchanged.
- ARM64 stacks grow from 64 KiB to 128 KiB, x86 production's size. The bbench rig's production boot of the first
  head faulted in a thread's guard page at 64 KiB plus about 4 KiB, on the process paths whose frames run 5 to
  30 KiB (`sys_fork_aarch64`, `handle_thread_exit`, process-row B-tree node moves). The old pool's guard pages were
  mapped direct-map memory, so that overrun had gone unseen. 64 KiB fitted the fixed pool, which is gone; cutting
  those frames is process-manager work outside E1.
- A stack is one buddy block, of order 5 on ARM64 and in x86 production (128 KiB) and 7 in x86 diagnostic
  builds (512 KiB). Its block lease is split into per-frame leases before it is mapped, because the window's flush
  gives frames back one at a time and E1-8 refuses a per-frame return inside an allocated block. A block return in
  the window's flush path is the one E1-9's decisions leave to E12. There is no page-at-a-time fallback: after the
  slow path's drains and shrinkers, a zone with no block of that order fails the stack, as any `alloc_pages` caller
  fails; 5.5's grouping keeps unmovable blocks together.
  - Deviation (DEV-274(2), pre-approved there under DEV-39(2)): a stack's frames are now order-0
    (`kstack_core::BACKING_ORDER`), from the per-CPU page caches, mapped end to end in the stack window. The window
    gives the contiguous VA and a stack is reached only through 4 KiB leaves, so it does not need contiguous frames.
    The order-5 block failed `clone` 84 times in the all-rows sitting hl-enospclatch-20261205-a with about 1.1 GB of
    2 GB free, because the buddy has no compaction and churn leaves no free 128 KiB run
    (`tools/kmem-host-tests/tests/kernel_stack_churn.rs`). The per-frame leases and the flush's per-frame return are
    unchanged.
- Each stack has a slot, `(extent start - window base) / stride`, with the stride the stack plus its guard page.
  The boot-test cohort tables and the ARM64 dispatch diagnostics key on it. Live stacks' slots differ because their
  one-stride extents do not overlap. Each reservation is carved from the start of a free extent and each is one
  stride long, so stacks sit on that grid; `allocate` checks it and refuses a stack off it.
- The stack window stays RAM rounded up to 1 GiB (E1-5). It runs out only once stacks hold 128/132 of it on ARM64 and
  in x86 production, so frames end the stacks first; no resize is needed.
- x86 stack leaves are now the window's global leaves. The old allocator mapped stacks non-global because a CR3
  load keeps global entries; the window flushes with E1-5's kernel-unmap kind (`invlpg`, or a CR4.PGE toggle),
  which removes them, and returns frames only after it.
- x86 `release_batch` drops each stack, and the window's pending list batches the flush: one shootdown per 16 MiB
  of extents released (about 124 production stacks with their guards), where the old batch paid one per call.
- ARM64 still zeroes each stack when it is allocated (the launcher-spawn root fix), through the window mapping,
  because buddy frames hold their previous owner's data as the pool slots did.
- The boot-test cohort and the x86 quiesce census keep fixed tables of 8192 slots, a measurement bound and not a
  thread limit: the window reuses the lowest free one-stride extent first, and a slot past the table counts as a
  foreign return. A live-slot bitmap replaces the census's read of the old slot bitmap.
- The ARM64 dispatch canary packs 24 slot bits instead of 9, so a slot past 2^24 - 1 is recorded without a slot (code 0).
- Core-proof mutation M7's kernel half moves from `ARM64_STACK_BITMAP`'s type to `kva::with_window`'s unmasked
  hold of the stack window's lock, which is now the lock a stack's drop takes.
- `kva::write_stats` reads each window under its lock with interrupts masked and formats afterwards, because a
  reader preempted while holding the stack window's lock would leave a stack's drop on that CPU spinning masked.
- The boot tests' frame equalities now hold on both architectures: each stack maps and returns `KERNEL_STACK_PAGES`
  frames. ARM64's ownership and exec-detach oracles had pinned 0 for the physical pool. `frames_released` counts
  at the unmap; x86's frames return at the window's next flush.
- The x86 `testing` contract checks that TSS.RSP0 lies in the stack window, in place of PML4 slot 402.
- `place_kernel_pools`, `KernelPools` and `KERNEL_POOL_ALIGN` go from the boot contract and the kernel, with their
  tests; `with_kernel_pools` becomes `frame_pool_over`, which carves no pool.

### E1-11 to E1-20: the OOM conversions

Each conversion PR follows the same check-first shape (7.4): its structural guard goes in red, and where
the subsystem has a host-test crate, an allocation-failure sweep. Each converts its subsystem's runtime
paths and marks boot sites `boot:`. No row is expected to move; the rows are recorded to show that.

The caller inventory comes first, in E1-4, so no runtime caller is left without an owner:

- `tests/kmem_oom_inventory.rs` scans `kernel/src` for the infallible allocation APIs of 7.4, outside
  `#[cfg(test)]`. Each site must match a row of `docs/plans/e1-oom-inventory.json`. A row holds the
  file and function, the owning PR, the error surfaced, and the rollback point: the last state change
  that must be undone, or that has not happened yet, when the allocation fails. A site with no row, or
  a row with an empty field, fails the test.
- Check first: with an empty inventory, the scan over f52fd83c reports each site as unowned, which is
  red. E1-4 fills the inventory until it passes. Each conversion PR then marks its rows converted, and
  its guard fails while one of its rows still names an infallible call.
- The table below assigns each top-level part of `kernel/src`. A rough count at f52fd83c of the patterns
  in 7.4 found runtime sites in each of these; the inventory, not the count, is the list.

| PR | Subsystem | Error surfaced and rollback point | Host sweep in |
|---|---|---|---|
| E1-11 | Syscall entry, user copies and staging buffers (`syscall/` except the files other rows name), `time/`, `random/`, `interrupts/` (interrupt handlers may not allocate; a site there moves to preallocated state) | `ENOMEM`, before any user-visible effect | `regular-read-host-tests` |
| E1-12 | Memory syscalls and VMAs (`syscall/mmap.rs`, `syscall/memory.rs`, `memory/vma.rs`) and the rest of `memory/` | `ENOMEM`, before the VMA or page-table change is published | `pagetable-host-tests` |
| E1-13 | Process and thread lifecycle: fork, clone, exec, spawn (`process/`, `task/`, `arch_impl/` runtime paths) and signals (`signal/`, `syscall/signal.rs`) | `EAGAIN` or `ENOMEM` per the call. `sigqueue` returns `EAGAIN` (POSIX: no resources to queue), before the signal is queued. Kernel-generated signals use per-thread preallocated slots and do not allocate | structural guard only |
| E1-13c | Reclaim-queue room for each row's exit (`task/process_task.rs`; the creation paths in `process/`, `syscall/handlers.rs`, `syscall/clone.rs`, `arch_impl/aarch64/syscall_entry.rs` and the init launchers), DEV-108(1) | `ENOMEM` at fork, clone and spawn, and an error at process creation, before the row is published; the exit then queues its receipt into the row's room and cannot be refused | `tests/reclaim_room_host.py`; `kmem-host-tests` (structural) |
| E1-14a | Descriptor snapshots and table copies (`ipc/fd.rs` and callers across syscalls, process lifecycle and Unix sockets) | `ENOMEM` before the copy acquires endpoint references or installs descriptors | `ipc-host-tests` |
| E1-14 | VFS and path walk (`fs/vfs`, `fs/namei.rs`, `ipc/fd.rs`) and the other in-memory filesystems and locks (`fs/devfs`, `fs/devptsfs`, `fs/ufs`, `fs/flock*.rs`, `fs/locks.rs`) | `ENOMEM`, before the dentry, fd or lock is published | `vfs-host-tests`, `resolve-host-tests` |
| E1-15 | BreenFS and ext2 runtime (`fs/breenfs`, `fs/ext2`) | `ENOMEM` before any disk change, by the reservation rule | `breenfs-host-tests`, `ext2-host-tests` |
| E1-16 | Network and sockets (`net/`, `socket/`) | `ENOBUFS` on send, before the segment is queued; counted drop on receive | `net-host-tests`, `udp-host-tests`, `unix-host-tests` |
| E1-17 | IPC: pipes, SysV and POSIX IPC, shared memory (`ipc/` except `fd.rs`) | `ENOMEM` or `ENOSPC` per the man page, before the object is linked | `ipc-host-tests`, `shmsem-host-tests`, `shmem-api-host-tests` |
| E1-18 | Block layer and storage drivers' runtime paths (`block/`, `drivers/ahci`, `drivers/nvme`, `drivers/virtio/block*`) | I/O error to the request, before it is submitted; not a partial request | `block-host-tests` |
| E1-19 | Other drivers, GPU, console and windows (`drivers/`, `gpu/`, `console/`, `tty/`, `graphics/`, `window/` with its commit path, `input/`, `keyboard/`) | A window commit returns `ENOMEM` before the new buffer is published, so the last committed frame stays on screen. An input batch is dropped whole and counted, before it is published to readers. Other drivers: counted drop or the call's errno | `gpu-host-tests`, `console-host-tests` |
| E1-20 | Diagnostics (`fs/procfs` including `/proc/kmsg`, `capture/`, `tracing/`, `log_buffer.rs`, `serial/`, `test_control/`) | A `/proc/kmsg` read builds its buffer before it consumes from the log ring, so a failure returns `ENOMEM` with the read position unchanged. Logging itself does not allocate | structural guard only |

- `boot/` and the boot-time parts of other directories are `boot:` sites (7.4). The inventory lists them
  with owner E1-4 and the boot rule.
- `contracts/` (`testing` on x86), `proof/` (`coreproof` on ARM64) and `test_framework/` (`boot_tests` or
  `btrt`) are built only with those features (`kernel/src/lib.rs:143-167`, `:263`). Their sites are
  listed with the owner `test` and are outside the runtime rule, so they do not block E1-21's flip for
  production builds. They are converted when a test feature builds `alloc` with the cfg.
  `test_control/` is built in each configuration (`lib.rs:83`), so it is a runtime caller and belongs to
  E1-20.

- x86-64 and ARM64: the same on both.
- Boot: not needed. A fallible API has the same success path, and the sweeps settle the failure paths.

#### E1-11 decisions (DEV-39(2), DEV-64)

- Memory advice and placement helpers remain with E1-12 because their effects are VMA, page-table and frame
  custody changes. Non-descriptor clone construction remains with E1-13 because it prepares and publishes a
  child process and scheduler thread. The private descriptor copy already uses E1-14a.
- The jitter source and firmware RTC stay optional at boot because startup already handles their absence.
  The syscall EFER update is a register bit operation. The interrupt entry and handler audit found no
  in-scope allocations to relocate.
- Sendmsg keeps its control staging separate from the E1-14a counted copy so that the syscall can parse the
  bounded descriptor-number array before acquiring references.
- Recvmsg prepares its descriptor slots in the protocol's pre-copy callback, since AF_UNIX still owns
  the queued message there. A stream WAITALL with room for ancillary data may reserve slots before
  it first copies plain data, because a later chunk can carry rights after those bytes have been delivered.
- Futex ordered indexes use caller-reserved vector capacity because the current keys need ordered lookup
  and the standard tree cannot reserve an insertion before the user-word change or waiter wake.
- PI futexes reserve one grant slot per blocked waiter and one owner slot per contended key at wait
  admission because unlock and owner-death handoff must still complete when the heap is exhausted.
- The E1-11 guard includes the x86 interrupt root and scans for infallible allocation APIs.
  The host recvmsg fixture injects slot failure at the syscall boundary, where EMFILE and ENOMEM
  must produce different observable results.

#### E1-14a decisions (DEV-39(2), DEV-63, DEV-64)

- E1-14a moves `sendmsg` rights, poll/select and epoll lookups, non-sharing `clone`, table copying, and `metadata::descriptor_entry` ahead of the remaining E1-11 conversions because those paths depend on the same descriptor copy boundary.
- Prepare reserves the destination slots, shared-table allocation, batch storage and owned path bytes while borrowing the source, so publication can take references and fill the reserved storage without allocating.
- Read-only snapshots share the open description and backing objects without incrementing logical pipe, FIFO or PTY open counts, because an in-flight lookup does not create a descriptor slot.
- `dup`, `dup2`, `dup3` and `F_DUPFD*` join this conversion because each creates a counted entry, and the `dup2` replacement uses the single-entry close helper to avoid allocating after installation.
- Ordinary fork prepares its inherited entries in the existing process-manager completion phase before creating the child thread, skipping `FD_CLOFORK` there, while shared clone keeps the original table and private clone preserves the flags and slots it copied before this change.
- Exec makes a fallible private copy before address-space transfer or any close-on-exec removal, because the original table and staged image must remain in their existing custody if that copy fails.
- Unix receive uses the same counted batch for queued rights because a failed snapshot must leave the queue's original references available for retry or `MSG_PEEK`; receiver slot installation remains in E1-11 under DEV-64.
- Native `fstat`, `fstatfs`, `F_SETFL`, ioctl, file-backed mmap and message-queue target lookup use fallible snapshots because each retains descriptor state after its table lookup, and vectored I/O propagates snapshot `ENOMEM` before starting its transfer.
- The blocking I/O witness now keeps only the socket or pipe handles it inspects, because copying full descriptor kinds there allocated unused FIFO names.
- The fixed-size slab array copy becomes a fallible in-place initializer because the descriptor table was its caller and the array must stay off the kernel stack.

#### E1-16 decisions (DEV-39(2), DEV-68)

- TCP reports ENOBUFS at send-buffer admission and retries wire construction or output once bytes
  are accepted, because a failed syscall must not invite the caller to resend bytes TCP owns.
- A received TCP payload reserves its contiguous stream growth up front or stages every uncovered
  SACK span before committing, because sequence numbers, an accompanying FIN and the urgent byte
  must stay available for the peer to retransmit when memory runs out.
- A passive SYN reserves its indexes and builds the reply before publishing a child, because
  allocation refusal drops the input while a device transmit refusal still uses the retransmission timer.
- IPv4 broadcast prepares the Ethernet frame before admitting its local copy, because loopback
  acceptance makes a retry unsafe even if the device later refuses its copy.
- UDP retains the accepted MSG_MORE prefix on ENOBUFS from either a cork append or final output
  because the failed call reports that it accepted none of the new bytes.
- Unix send preparation reports ENOBUFS or a previously accepted stream prefix, while the E1-14a
  counted descriptor copy and user receive staging retain ENOMEM and preserve the original queue entry.
- Runtime name queries use the existing fallible protocol method because an owned Unix name can need
  memory. The UDP lock check follows that method and the infallible wrapper serves test fixtures.
- TCP records receive admission drops in its existing stats file, and the network diagnostics
  include UDP allocation drops, ICMP reply drops and ARP allocation drops during requeue, so
  receive accounting stays within the lane's files.
- Existing reserved vector and deque writes remain in the inventory with their reservation boundaries,
  because their capacity is secured before the allocation-sensitive operation publishes state.
- The net-host-tests sweep drives the real out-of-order span queue, and the TCP-specific host harness
  covers the socket-visible errno and receive FIN behavior because that harness already runs the
  production TCP connection and both send and receive entry points.

E1-16 follow-up, the #3348 review and DEV-111(3b) (DEV-39(2)):

- ARP builds its request and reply in a 60-byte stack frame (`net/arp.rs` `arp_frame`) instead of a
  heap Ethernet frame, because a 28-byte ARP packet fits the 60-byte minimum frame. A refused allocation
  can no longer drop the reply to a received request (an uncounted drop before) or the request an
  unresolved send waits on, so ARP needs no drop counter.
- Unix `getsockname` and `getpeername` report a refused name copy as ENOBUFS instead of ENOMEM, because
  [getsockname(2)](https://man7.org/linux/man-pages/man2/getsockname.2.html) and
  [getpeername(2)](https://man7.org/linux/man-pages/man2/getpeername.2.html) list ENOBUFS and no ENOMEM.
  The helper send used for the same mapping is renamed `buffer_errno` because it now serves both.
- A UDP send that waits for another send's cork flush reports ENOBUFS when registering its waiter is
  refused, because the plan's send rule is ENOBUFS and the TCP and Unix sends already map the shared
  wait's ENOMEM that way. The udp-host-tests wait models that registration and its IP output runs a
  second send during a flush, since the host cannot block a thread on the kernel's wait.
- The E1-16 guard now has the E1-17 shape: each allocation site in `net/` and `socket/` must lie in a
  converted row and each E1-16 row must be converted, because the unconditional-only check passed a
  `push`, `insert` or `extend` with no reservation. The 14 rows without a status are marked converted;
  each reason names the reservation that backs its sites. A same-function `push` added later without a
  reservation still passes, the scan's function granularity shared with the E1-17 guard.
- The two TCP rows (`net/tcp/buckets.rs`, `net/tcp/receive.rs`) change only their status, because
  E10 PR 6 (#3365) restructures those files and their sites already reserve before publishing.

From #3388's review:

- The pending-ARP queue moves unchanged out of `net/mod.rs` into `net/arp_pending.rs`, with its own
  inventory row, because net-host-tests can compile that file and no host harness compiles `net/mod.rs`.
- Its flush no longer zeroes `LOOPBACK_QUEUE_BYTES`, a line copied from the loopback queue's take that let
  sends past the 1 MiB loopback bound while loopback packets were still queued.
- A replayed packet whose send fails is dropped and counted instead of requeued, because the ARP cache
  now holds its hop's address, so later sends bypass the queue and the packet waited uncounted for another
  ARP packet from that hop or its expiry. A requeue into a queue other contexts refilled counts the rest,
  as a refused slot already did. The counter becomes `ARP_PENDING_DROPS` (`arp_pending_drops`): accepted
  packets dropped before the device took them, other than by expiry.
- TCP's `send_user` (write, send, sendto) maps the wait's refused registration to ENOBUFS, as TCP's
  `sendmsg` already did. tcp-host-tests' wait shim can refuse a registration as the kernel's does.
- A port-unreachable error that IP output refuses gives back the rate-limit allowance it took, unless
  another error moved the limit since, because the error did not go out and the next one would otherwise
  be limited for up to 100 ticks.

Left for E10 PR 6 (#3365), whose files hold the code, from the #3348 review:

- A segment that would exceed the span cap (`MAX_SPANS`) is refused whole and counted in
  `rx_admission_drops` with allocation refusals (`net/tcp/receive.rs`), where the uncovered pieces that
  fit were saved before #3348. Separating the two counts and keeping the pieces that fit is a receive-state
  change.
- The tcp-host-tests receive check is red on the parent only for its missing counter; the FIN half and the
  urgent-pointer and OOB rollback have no check. The send check covers only the first allocation, not a
  segment build or batch output refusal after admission, where the call must return the accepted count
  with the bytes queued and the timer armed.
- The UDP, ICMP and ARP pending drop counters are printed only by `dump_loopback_state`. A proc file for
  them is a `fs/procfs` change (lane A's tree), and the existing `/proc/net/tcp_stats` text is the file
  E10 PR 6 extends.

Left elsewhere:

- `send_all`'s staging buffer (`syscall/socket.rs`, E1-11's row) still reports ENOMEM before a UDP or Unix
  send reaches its protocol. [send(2)](https://man7.org/linux/man-pages/man2/send.2.html) lists ENOMEM, so
  the errno is the man page's, and removing that copy is E3's design (the staging-copies row of section 8).
- A refused copy of a Unix destination name (`socket/addr.rs` `owned_name`, read by `sys_sendto` and
  `sys_sendmsg` before the protocol) reports ENOMEM, which send(2) lists. It is one of the syscall layer's
  argument copies, beside `read_iovecs` and `read_rights` (E1-11's row) and `clone_send_rights` (E1-14a's)
  in `sys_sendmsg`, each ENOMEM, and the inventory's `socket/addr.rs` row names ENOMEM. Mapping only this
  copy to ENOBUFS would give one `sendmsg` call two errnos for the same refusal depending on which copy
  met it, so E1-16's ENOBUFS rule stays with the protocols' own buffers.
- A device refusal of the wire copy of an IPv4 broadcast (`net/mod.rs` `ip_output`) is still not counted
  after loopback accepted the datagram. It is a device refusal, not an allocation, so E1-16 leaves it.

#### E1-17 decisions (DEV-39(2), DEV-68)

- The remaining scalar pipe read caller uses the existing fallible waiter API before blocking because
  an allocation failure must reach the reader before it can sleep without a waiter.
- POSIX queue creation prepares the descriptor before linking the name because descriptor allocation can
  fail after the queue itself has been built, and queue drop returns its charge in that case.
- POSIX queues and shared memory use typed descriptor reservation and held-slot installation because
  a descriptor limit is EMFILE and an allocation refusal is ENOMEM, and installation needs no allocation.
- Shared-memory creation allocates the name and object only after finding the name absent, and truncates
  only existing objects because a newly linked object already starts empty.
- Shared-memory writes prepare and commit a page at a time because allocation failure must preserve EOF
  on the first failed chunk and report only the committed prefix after partial progress.
- SysV undo sharing reserves room for both task entries because failure inserting the child's row should
  leave the parent's prior undo state intact.
- Shared-memory mapping and CoW allocation failures use the existing counted OutOfMemory result and
  its SIGKILL delivery because these faults have no syscall errno to return.
- IPC retains ENOSPC for queue and identifier limits and uses ENOMEM for allocator failures. See
  [mq_open(3)](https://man7.org/linux/man-pages/man3/mq_open.3.html),
  [msgget(2)](https://man7.org/linux/man-pages/man2/msgget.2.html),
  [semget(2)](https://man7.org/linux/man-pages/man2/semget.2.html) and
  [shmget(2)](https://man7.org/linux/man-pages/man2/shmget.2.html).

E1-17 follow-up, review findings 4 and 5 on #3349 (DEV-111(3a), DEV-39(2)):

- Listing /dev/mqueue or /dev/shm stages its records in a 1 KiB stack batch (`ipc/object.rs`
  `DirentBatch`) instead of a heap buffer of up to 64 KiB, and returns a short batch past it, because
  [getdents(2)](https://man7.org/linux/man-pages/man2/getdents.2.html) lists no ENOMEM and permits a
  short batch, so the listing now has no allocation to refuse.
- A /dev/shm write whose first chunk cannot be backed returns ENOSPC instead of ENOMEM, because
  [write(2)](https://man7.org/linux/man-pages/man2/write.2.html) gives ENOSPC for no room for the data
  and lists no ENOMEM. A later chunk's refusal still returns the committed prefix. The copy-in before it,
  `copy_from_user` in `syscall/handlers.rs`, is E1-11's row and still returns ENOMEM before any
  user-visible effect, because removing that copy is E3's design (the staging-copies row of section 8).
- Five calls keep ENOMEM for a refused allocation although their man pages list no errno for one:
  `mq_timedsend` (the message copy), `mq_timedreceive` and `msgrcv` (the wait's registration, and
  MSG_COPY's copy), `semctl` GETALL and SETALL (the value staging) and `shmdt` (its list of the
  attachment's VMAs). No listed errno describes a refused allocation (EAGAIN would report a full or
  empty queue), and POSIX (XSH 2.3) lets an implementation report errors beyond those it lists.
  Removing these allocations means a per-queue message pool sized at `mq_open`, a per-thread wait entry
  or a VMA walk that drops the address-space lock between unmaps, each a data-structure or lock-order
  change that DEV-39(2) reserves for the coordinator.
- `MessageStore::reserve` became `try_reserve_notification` in #3349 so the E1-17 allocation scan no
  longer matches its `.reserve(` call. It makes 0 allocations, and its 2 doc comment references now
  name it.
- The scan reports `DirentBatch::push` by its method name, so the inventory keeps a converted row for each
  listing (`MqDirectory::batch`, and `dirent` in a row of its own) that says it is a stack append, the
  scan's documented practice for a same-named method of another type.
- The creation-sweep check that the next open takes fd 1 (#3349 review finding 5) is a guard that passes
  on the parent, because the parent's `Slot` drop (`ipc/shmem/namespace.rs`) already releases a slot it
  did not install, so there is no kernel change for it to fail against.

E1-17 follow-up, review of #3387 (DEV-39(2)):

- A /dev/shm shrink walks the rows' address spaces in PID order, 16 per PROCESS_MANAGER hold in a batch
  on the stack, instead of building a heap list for each 64-page chunk, because a refusal after a chunk
  had discarded private copies returned ENOMEM with the old size kept and those writes lost. PID
  allocation has no reuse, so a row a fork publishes during the walk is reached in a later batch. The
  `invalidate_object` inventory row is removed: the function makes 0 allocations.
- `shmdt` returns the first refusal of `munmap` for one of the attachment's VMAs, which leaves that VMA
  and the later ones attached for a retry at the same address. This ENOMEM joins `shmdt`'s deviation
  above.
- A SEM_UNDO `semop` drops, in the same SEM table hold, an undo record it made for operations that did
  not apply, because exit applies each record a list holds, setting sem_otime and waking the set.
- A `semop` that must sleep reserves room on the set's queue for the count it would make before it
  counts itself (`Waiters::try_reserve`), with the table unlocked, and then tries the operations again,
  because reserving under the table would add a SEM-table-before-queue lock order. `semop_as` joins
  `sem.rs`'s inventory row for that call.
- The SysV checks compile the production `state.rs`, `shm.rs` and `sem.rs` in shmem-api-host-tests with
  stand-ins for `sysv/mod.rs` (the caller, the clock, and a model of a queue's room), because the real
  `Waiters` sits on the kernel wait queue, which no host crate builds.

#### E1-18 decisions (DEV-39(2), DEV-69)

- E1-15 owns the BreenFS pressure callback at `fs/breenfs/vfs.rs:4323` (at `4bed3f65`) and must
  allocate it fallibly, call `WriteGroup::try_ready_hold`, and use the existing abandon path with EIO
  before publishing the frozen generation. Until then the current caller receives a refused group
  on allocation failure, which `write_cached` rejects before staging or issuing any I/O.
- E1-14 can use `block::try_devices` for device discovery errors and E1-20 can use
  `cache_report::try_render` for ENOMEM, because the current devfs and procfs callers still use
  signatures that return a device list and a string directly.
- Cache admission refusal returns an I/O error before submission. Refused write coalescing
  workspace uses the allocation-free cache fallback because the staged snapshots already own
  their bytes and an I/O error would fail BreenFS publication. Coalesced reads keep clean copies
  opportunistically so a refused snapshot cannot cut a multi-run request short.
  The existing single-block verified-read contract reports snapshot refusal without publishing it.
- The system cache uses a static accounting counter because its first access may come from a runtime
  report or mount, while independent host caches share an owned counter with their snapshots.
- VirtIO slot waiters may return an I/O error before the first chain, but back off and retry on waiter
  allocation failure after any chain has been submitted, since the prefix may already be on the media.
- Recovery-install scratch for both copy and readback is reserved before the first write because the
  installer must be able to verify the replacement record without another allocation.
- The sparse RAM device prepares missing frames for the whole write before changing sectors, because
  a backing allocation failure after changing an already resident page would leave a partial write.
- Boot attachment reserves controller tracking before starting an individual controller; PCI discovery
  and AHCI poller thread construction remain in the existing PCI and task bootstrap APIs.

#### E1-15 decisions (DEV-39(2), DEV-69, DEV-71, DEV-72)

- The pressure callback and the ready write group are allocated before the freeze, not after it with
  the abandon path the E1-18 decisions name, because neither depends on frozen state: a refusal returns
  ENOMEM with the generation open and its commit requests restored.
- The commit worker retries a pass that returned ENOMEM after 10 ms instead of exiting, because a
  refused allocation leaves the generation open and an exited worker would end the mount's background
  publication.
- The prepared commit's shared slot is reserved with the write group, while preparation's other
  allocations follow the freeze and keep the abandon path, because unfreezing a generation would move
  the publication phase boundary. The same holds for a refusal while N+1's record replays onto
  installed N. DEV-79 and DEV-80 rule on the follow-up to review C3 on #3356 below. Before E1-15
  these allocations were infallible, so a refusal stopped the kernel.
- The frozen layer of `Transaction::fork` and freeze's page map are the only refusable steps of the
  freeze, and both come before any map moves, so their refusal returns ENOMEM with the generation open
  and its commit requests restored, as a refused write group does (review C3).
- A refusal inside a B-tree edit fails the open transaction, as any error there already does, because
  undoing a half-applied copy-on-write edit or reserving each edit's node memory first would change the
  transaction's structures. DEV-79 rules on the follow-up below. Until it lands, a refusal
  mid-edit fails the mount when the edit returns (below), and writes acknowledged since the last durable
  generation are lost with it.
- An operation that fails after its first transaction change poisons the transaction, and `edited`
  then fails the mount and reports EIO (review C1 and C2). `Transaction` counts its successful changes
  and `Files::whole` compares the count around each multi-step operation, because the operations
  interleave fallible reads and copies with their edits and reserving each step's memory first is the
  data-structure change named above. A refusal before the first change still returns ENOMEM with the
  mount writable. ROOT changes reserve their queue slot before the reference or tree they record, so a
  refused slot is one of those early refusals.
- Write, mapped writeback and resize read the inode their replay record compares against in their
  admission closures, before the page edit, and a step that fails after a page edit fails the mount,
  because no step undoes a page edit (review C4). A successful resize stores its inode in the VNode, as
  a write does, so the cache transition follows the new size even when `edited` cannot read the inode
  back (review M1).
- A refused sync receipt waits for the open generation it would have named to become durable, or for
  the mount to fail, instead of returning ENOMEM (review M4), because snapshot create, delete and
  rename change the root table before their sync and the next commit publishes that change.
- Writable recovery's own writes (erasing unusable superblock slots, restoring M's companion and
  reclaiming zero-link orphans) can precede a later refusal in the mount, because they are the crash
  repair any writable mount of the image performs first: a refused mount and its retry reach the same
  image, and no file's contents or names change (review M3).
- `format::Error::NoMemory` maps into each error type's existing allocation channel
  (`ReadCause::Allocation`, `ops::Error::ENOMEM`, `BlockError::OutOfMemory`), so a refused copy reports
  ENOMEM rather than corruption, EIO or a latched metadata failure.
- Variable-length records (`DirRecord`, `Root`, `Ref`, `Xattr`) return their encoding as a `Result`, and
  directory buckets and xattr sets append each record into room reserved for the whole item value,
  because one item holds several records.
- `BTreeMap` and `BTreeSet` keep their infallible inserts in BreenFS and ext2 (plan 14.4), because `alloc`
  offers no fallible insert and replacing the maps (transaction nodes and counts, roots, orphans, the
  ext2 quarantine) is a data-structure change across the subsystem. The three functions that build
  one by `collect` have `ordered-map` rows; the inserts are conditional sites in their converted rows.
  DEV-79(4) assigns the fallible ordered map to E1-21a. Each `ordered-map` row names its
  `collects` count, and the guard excepts only that many `collect` sites in its function (review M6).
- The inventory scan skips `reserve` and `reserve_exact` calls whose arity is not one, because the
  collections' methods take one argument and BreenFS's block-reservation ledgers share the name. The
  one-argument replay-room methods are renamed `make_room`.
- Allocations outside the textual list stay: `clone` of owned values, `Arc::from` of a slice and ext2's
  lossy directory-entry `String`, because E1-21's `no_global_oom_handling` build reaches them.
- `CachedNodeStore` holds its `NodeDevice` inline, because its cache identity has been a counter since
  `43a229220` and the box no longer gives it one.
- The scrub reader returns the node buffer and the item's range instead of a copy, so its walk has no
  allocation to refuse.
- A replay record past its room takes a page if the heap gives one and stops the kernel otherwise,
  because each caller makes room before it changes the open view and a record past it is a defect.
- ext2 allocates each mount's backend and path, and registers the mount, before activation writes
  `s_state`, and removes the registration if activation fails (review M2). A root registration that
  fails at a later bind removes its earlier entries before the table lock drops. A refused live-inode
  batch makes the service retry (`Finalize::Retry`), because a batch is optional work.
- A refused tail batch during suffix reclamation is `ReclaimError::NoMemory`, which `Reclaim::finish`
  reports as more work, because a shrink has already published its EOF and failing the truncate then
  would report a change that took effect (review C5). `finish_shrink` pauses and continues.
- A refused descriptor-table buffer, ROOT name copy, orphan-recovery copy or status node read reports
  ENOMEM, not EIO (review M5).
- The ext2 `fault.rs` and `lock_race.rs` rows move to `test`, because `ext2/mod.rs` declares those
  modules only with the `fs_fault_inject` and `ext2_lock_race` features.
- ext2's `find_entry_location` is removed and `parse_directory` is test-only, because neither has a
  runtime caller.
- `fs/path_bytes.rs` and `fs/namespace_walk.rs` keep the converted E1-14 rows that #3357 restored for
  #3347 on main, because they replace the E1-20 rows this PR had added for the same five sites.
- The BreenFS and ext2 report renderers #3357 gave E1-15 append through `format::Appender` and ext2's
  `ReportText`, which reserve before each append, because the `FileSystem` report methods take a
  `String` that E1-14 owns. A refusal is ENOMEM ("No memory for ext2 report" in ext2).
- E1-15 used selected allocation refusals because a refusal at an infallible site in the same call stops
  the host test process. Each review finding instead has a check that refuses one chosen allocation
  (by size and order, or through a `cfg(test)` seam for the sync receipt and the ext2 tail batch) and
  reads the live mount and the cold image. No boot: the host checks settle each effect (DEV-30).

#### E1-15b publication and edit reservations (DEV-79, DEV-80, DEV-88)

- DEV-79(3) requires that no allocation refusal discard the frozen generation, lose an
  acknowledged write or take the mount offline. DEV-88(3) amends its mechanism: preparation is
  restartable from the immutable frozen layer, and the freeze stays pointer, map and queue moves
  plus the copy of the state preparation edits, taken before anything moves. Rename, create,
  unlink and snapshot create and delete also reserve worst-case B-tree edit capacity, including
  split nodes and new records, before their first change. The read-only latch is for I/O errors
  and corruption.
- DEV-80 charges N+1's edit storage to each mutation admitted while N is frozen, and admission
  returns ENOMEM before changing the scratch view if that reservation is refused. There is no
  fixed limit on the number of admissions. The replay itself restarts from N's installed view
  (the deviation below).
- The host allocation sweep counts requests on a successful fixture and refuses each ordinal in
  a fresh child. A child that aborts identifies an allocation that still has no refusal path.
  The live checks cover writability and operation results, and a cold remount checks that
  acknowledged writes and namespace changes survived publication.
- Create, link, unlink, rmdir and rename run in two passes (`Files::staged_whole`). The first pass
  runs the operation against a staged edit list, which its reads see over the tree (`search`,
  `visit`, `range`). Its reads, copies and encodings happen there, with the transaction unchanged.
  Files state that follows the edits (the next inode number, the orphan sets) is recorded as a
  follow-up. Then each staged edit is planned against the trees as they stand
  (`Transaction::plan_change`, `btree::plan`), the plans are reserved (`reserve_planned`), and
  only then is the list applied as one unit.
- `btree::plan` fills an `EditPool` with what a change can draw on:
  - owned copies, with room, of the shared nodes on the path and next to it;
  - room in place in the transaction's own unshared nodes (`reserve_owned`);
  - empty `Arc` shells for each written node;
  - spare nodes for split halves and a new root;
  - the new item value;
  - room in the staged-write list.
  `prepare_node`'s counts, including the references a shared copy takes, are read into the count
  cache during planning. A change running with the pool makes no heap request while the pool
  holds what it needs, and falls back to the heap only when planning missed a case.
- Design details (DEV-39(2)):
  - Planning reserves both neighbours of a child that can fall below a quarter full. The editor
    picks the neighbour by index in the current parent, and an earlier change of the same
    operation can split that parent.
  - `btree::insert` and `delete`, and `Transaction::insert` and `delete`, return the old value as
    the shared `Arc<[u8]>`. A copy after the operation's first change would be a refusable
    allocation.
  - `reserve_planned` promotes eligible PENDING before the first change when the FREE index
    cannot supply the planned worst-case node addresses. Design 2.5 promotes only when one
    allocation finds FREE short, but promotion reads PENDING and allocates, so it must come before
    the first change.
  - Snapshot create checks its ROOT encoding (`check_root`) and copies the record for the ROOT
    index before it takes the reference. It then records the ROOT with `update_checked_root`.
    Snapshot rename and delete make the ROOT index unshared before their change. An empty root's
    tree is created with its first inode (`create_tree_with`), built before the address is
    allocated.
  - The ordered map's reservation method is `reserve_inserts`, because the inventory scan reads a
    one-argument `reserve` as alloc's infallible one.
- Plan 14.4's reservable ordered map is `fs/breenfs/ordered.rs`: sorted 64-entry chunks under a
  directory searched by first key. Its allocations are `try_reserve` calls. `reserve_inserts(n)` sets
  aside the chunks and directory room that n inserts can split into, so `insert_reserved` does
  not allocate. Its host tests are a model check against alloc's map, no heap request inside a
  reservation, and an unchanged map after each refused allocation.
- DEV-88 answered ledger lines 351, 352 and 358:
  - (1) The ordered map holds the transaction's node, count, allocation, data-allocation and head
    maps, the DEAD and FREE indexes, the quarantine runs, the publication reads, the ROOT index and
    changed-root set, and the orphan sets. Preparation's data map (`Files::data`), the prepared
    commit's node and data maps and `FrozenCommit::prepare`'s fill maps use it too, each reserved
    before it is filled. E1-21a keeps the other ordered-map rows.
  - (2) A B-tree item's payload is a `btree::Value`, a range of one fallibly allocated buffer that
    a decoded leaf's items share. An unplanned edit's copy of a shared node is `Node::try_clone`.
  - (3) Preparation is restartable. The freeze (`Files::fork_restartable`) copies N's unfrozen
    state before anything moves: the heads, staged releases, ROOT changes, promotion, the space
    state (DEAD, FREE and quarantine) and the Files state (roots, orphans, changed roots). A refused
    copy is ENOMEM with N still open. N's own view stays the seed, which preparation does not edit. Preparation
    edits the copy, which shares the frozen layer. A refusal in preparation (`park`) drops
    the copy and leaves N, its pages and its slot in `MountState::parked`. N's receipts keep waiting,
    and the mount stays writable. The next publication call prepares a new copy of the seed
    (`restart_copy`). The touches slot is read in place, and the dirty pages are drained in place
    (`DirtyPages::write_runs_shared`), so a retry finds both whole.
  - Retries wait for memory (`vfs::memory`). A refusal records the page daemon's pass count. A
    retry runs once that count has moved or no zone is under pressure, and is otherwise refused
    without an attempt. The commit worker looks again one page-daemon period (200 ms) after a
    refused pass. A mount that fails while N is parked abandons N, waking its receipts with EIO.
  - Replay is restartable too (see the deviations below). Install keeps N's next view as the replay's
    seed (`replay_seed`). Replay applies N+1's record to a copy of the seed, which preparation takes
    outside the exclusion when the replay log's `recorded` flag shows N+1 has changes (a change
    recorded after that read leaves the first replay share to take the copy). The record is read in
    place (`ReplayCursor`) and kept whole until the replay completes. A refused replay step drops
    the copy. Once memory frees,
    the replay starts again from the first record on a new copy of the seed. Until then the scratch
    view serves N+1, N+1 keeps admitting changes, and the next freeze waits.
- Design details (DEV-39(2)) of this round:
  - DEV-80 has each mutation admitted after a freeze reserve its replay cost at admission. The
    replay's cost is reads, edit pools and map room in a view that does not exist until install,
    and no allocation interface hands memory reserved at admission to those calls. Replay
    restarts from the installed view instead, and DEV-80's outcomes hold: a refusal loses no
    acknowledged write, discards neither generation and does not latch the mount. An admitted
    mutation still reserves its own record, its copies and its edits (E1-15, DEV-79(3b)).
  - The write path's dirty maps also move to the ordered map: `DirtyPages`' pages, the open
    generation's dirty and node maps, and the dirty and refresh sets. The sweep's admitted-write
    case needs each entry taken before the page edit (`MountState::reserve_dirty`). DEV-88(1)
    named only the transaction and space maps.
  - `kernel/src/block/cache.rs` `enter` reported a refused device-queue entry as `IoError`. It now
    returns `OutOfMemory`. The defect lives there, outside BreenFS, and it turned a refused read
    during preparation into an I/O failure that latched the mount.
  - Snapshot create reads its root's reference count (`Transaction::read_count`) before the
    increment. An empty root's leaf is built (`btree::new_leaf`), and its address's map and FREE
    room reserved (`reserve_allocations`), before the tree is created. Without that, a refusal in
    either would poison the transaction after the operation began.
  - The sweep's replay case asserts that one share completes only when no refusal was reached: a
    refused share leaves the replay to restart, and the case's publication finishes it.
  - The host-only SPACE consistency check in `settle` compares only what it could read when the
    sweep refuses its own reads.
  - The host-only `Retain` replay record holds a shared snapshot, so records replay by reference.
  - The latch-branch source check (`failure_latch_error_arms_are_named`) reads the branch names from
    preparation's error tuples and the one `abandon` dispatch, which the restartable preparation
    uses in place of an `abandon` call per step.
- Review answer on #3362 (DEV-39(2) details):
  - `OrderedMap::reserve_inserts` bounds repeated splits by HALF inserts each, not HALF + 1. The
    half that takes a split's insert holds HALF + 1 entries, so it splits again HALF inserts later.
  - Promotion inserts into a copy of the FREE index and swaps it in only after both PENDING scans,
    because undoing coalesced inserts after a refused read would itself need room. The copy
    reserves the room earlier callers held in FREE (`FreeIndex::reserved`).
  - `Files::open_inodes`, the mount's snapshot catalogue and the touch map move to the ordered
    map, beyond DEV-88(1)'s list. Open and close replay, snapshot create and retention insert into
    them after an operation began, and alloc's maps cannot report a refusal there.
  - `Files::prepare` and `apply_prepared` are `staged_whole`'s two passes, split so a write,
    a mapped writeback and a growing resize plan their inode edit before the page edit. Each path
    computes the inode it stores first, because a planned value is matched by its bytes.
  - The sync after a snapshot change retries after 200 ms while it returns ENOMEM, because the
    change is made and ENOMEM would report it as refused. fsync waiters wait the same way
    (DEV-88(3)).
  - A shutdown whose sync fails for allocation reopens admission and returns ENOMEM, as a refused
    writeback does. The failing sync is ENOMEM, or ETIMEDOUT with N parked or a refusal recorded.
    A shutdown of a failed mount abandons a parked N before the worker stops. The scrub that
    shutdown stopped stays stopped.
  - `park` wakes the waiters but not the worker, so the worker keeps its 200 ms retry delay.
  - The allocation sweep's parent checks that each child reached its ordinal. Edit(EmptyRoot)
    counted 797 and 798 allocations on different launches of one binary. So one launch may end one
    short of the baseline's last ordinal, and that is reported rather than failed. The cause of the
    variation is not identified.
- Rulings on the items the #3362 review answer left open:
  - C3, a refused AHCI waiter during publication writes, goes to the block drivers in a
    separate PR, not BreenFS (DEV-93(3)): admission is to wait for a slot preallocated at port
    setup, without allocating.
  - M10, replay's allocations after acknowledgement, is closed by DEV-92(1a): replay restarts
    from N's installed view instead of reserving per mutation at admission.
  - C2's shrinking resize (DEV-93(4)) now plans its extent trim and inode edit before the page
    edit, the same two passes as write and grow (details below).
- C2's shrink path (DEV-93(4), DEV-39(2) details):
  - `remove_range` stages the increments for the ends it keeps and its explicit release (`StagedCount`) with
    the position among the staged edits where each was made, and `apply_prepared` applies each
    one at that position. An EXTENT edit then sees the counts it saw when the operation ran.
  - Planning reads each staged count (`Transaction::plan_count_change`) and counts it, with each
    EXTENT edit's release of a different replaced reference, so `reserve_planned` adds a head and
    a count entry per data reference change. Before, an EXTENT edit's release could open a head
    the reservation had not counted.
  - The resize computes the inode it stores before the page edit, so its mtime and ctime are
    taken there. `prepare_trim` plans the trim and the inode edit, with nblocks from the staged
    extents, and `put_prepared_trim` applies both and records Trim, then the inode record, in the
    room taken before the page edit. `OpenFiles::trim_mappings` has no caller left and is removed.
  - The sweep's Shrink case is the check: it was red on 4a7442dd2 at allocation 29 of 42 (the
    mount latched at resize-trim). The fix adds planning allocations, so the case has 78.
- After merging origin/main with #3368 and #3370 (DEV-96(3b)):
  - C3 is closed in the block drivers. AHCI write admission sleeps on a stack wait node
    (`drivers/block_wait.rs`) and maps no admission failure to `BlockError::OutOfMemory`, and
    no block driver returns that error now. `write_cached`'s `DataWrite` arm, which abandoned N,
    is therefore unreachable from a refused allocation in the driver. The driver check is
    `contended_publication_write_completes_when_heap_refuses_a_waiter` (`tests/ahci_admission_test.py`).
    BreenFS's in-memory sweep device cannot reach the driver, so no BreenFS-side check is added.
  - The RAM block device (`block/memory_device.rs`) under the volatile BreenFS mount of /tmp
    and /run took a heap entry and a frame on a page's first write and reported a refusal as
    `IoError`, C3's mechanism on a device #3368 did not cover. The second review's C1 closes it
    (below).
  - `tools/vfs-host-tests` compiles the BreenFS core through its own module list. It now declares
    `ordered`, and its error adapter drops `AhciReadError::WaiterAllocation`, which #3368 removed.
  - `tests/breenfs_commit_preemption_test.py` follows the loops this PR moved: `drain_dirty`,
    `replay_share`, `write_runs_shared`, `prepare`'s `for` and `pop_first` loops, both of
    `promote`'s PENDING walks, and the free `btree::range`. It found two loops without a point,
    which now have one. `reclaim_orphans` takes one orphan at a time by cursor, because the merged
    orphan map's `find` skipped entries without work. `prepare` sizes its node maps with a count
    that reaches a point per write. The test's two failures that origin/main shares (the
    `commit_generation_up_to` touched loop and the dirty-run bound text) are unchanged.
  - The OOM inventory gains rows for `AdmissionWait::wait` (an intrusive push with no heap
    request; from #3368) and `Files::change_count` (the shrink path's staged counts, reserved by
    `try_reserve` before the push).
- The #3362 review's Minors, recorded rather than changed (DEV-39(2)):
  - A refused `reserve_inserts` keeps the chunks it already made as spares, `trim_spare` has no
    caller, and a refused `reserve_dirty` leaves an empty inode entry. These keep memory until
    reuse or generation turnover, and lose no data. Trimming on refusal is a follow-up.
  - The host-only SPACE check in `settle` compares only what it could read while the sweep
    refuses its reads. Running the whole comparison after the injector exits is a follow-up.
  - DEV-88(2) asks for one decode allocation. A leaf's items share one payload buffer, as ruled,
    but the decode makes five fallible requests: the workspace, the payload bytes, the payload's
    `Arc`, the item vector and the node. Each comes before any state changes. Getting to one
    would change the node's data structure, so that is left to the coordinator.
- Second review of #3362 (3 Critical, 4 Major; DEV-39(2) details):
  - C1: the RAM disk takes and zeroes its 16,384 pages in `MemoryDevice::new`, and
    `write_blocks` only copies, applying DEV-93(3)'s rule (a block driver does not allocate to
    admit a write after setup) to this device. The design had it sparse; dense costs its whole
    64 MiB of frames, but only on boots with a read-only root and a format-3 intent, and a
    refusal now meets the boot's volatile mount (ENOMEM) instead of a publication.
  - C2: `MountState::memory_waits` counts refused publication steps (`wait_for_memory`).
    Shutdown reads the wait state and the count when it closes admission, and takes a sync
    timeout for a memory wait when N waited then, a step was refused during the sync, or N waits
    now, because install clears `parked` and `memory_wait` before shutdown can read them.
  - C3, rebutted for this PR: the infallible deadline push is in `task/completion.rs` and the
    scheduler's deadline heaps, which this PR does not change. It is on main (#3369, against
    8faaf018e), and DEV-96(2) leaves it to E1-13's timer reserve.
  - M1: `reserve_root_release` reserves the count entry too. A count read from frozen N lives
    in N's map, so N+1's release inserts a new one. Snapshot create needs no change: it syncs
    first and waits while N is frozen or a replay runs.
  - M2: `Files::reserve_open` unshares the open set and reserves its insert, and `create_open`
    takes it before the namespace edit. The host stub of `MapState::new` uses `Arc::try_new`,
    as the kernel's does, so the sweep can refuse it.
  - M4, rebutted for this PR: the VirtIO stop, broken-ring and NVMe wedge cases came with
    #3370 (4efb262dc on main); this PR's diff touches no driver or driver test.
  - M3, open for the coordinator: a shrink plans the trim's EXTENT deletions into one
    `EditPool` (`OpenFiles::prepare_trim`), and `btree::plan` adds per change 2 spare leaves, 2h+1 spare internal nodes and
    3h+4 shells, plus, once a node's planned shrink crosses the merge threshold, its sibling's
    entries as room again for each later change. The pool grows with the extent count.
    Bounding it changes either the B-tree's interface (a planned range delete, whose cost is
    the two boundary leaves and the path, with interior leaves released whole) or the trim's
    phase boundary (trims in bounded batches after the size edit, with a recorded pending trim
    beyond EOF). Both are DEV-39(2) architecture, so the second answer left it to the
    coordinator. DEV-97(3) ruled for the batches; the section below closes it.
- M3 closed by bounded batched trims (DEV-97(3)). This changes the trim's phase boundary: a
  shrink now removes at most 16 extents past its new size in its own unit.
  - The record is an on-disk item, stored as the ORPHAN items are: TRIM 0x41 at
    (0xFFFF_FFFF_FFFF_FF00, 0x41, ino), with an 8-byte little-endian payload, the file's new size
    (`format::TRIM`). `docs/fs/breenfs-format.md` and `docs/fs/breenfs-design.md` gain the row, and
    F7 now allows a file with a TRIM item to hold extents at or past that size rounded up to
    4 KiB. Those extents count in `nblocks` and keep their bytes until a batch removes them.
    The item's size equals the file's size: only a shrink writes it, and a growth past it
    finishes the trim first.
  - A batch (`Files::trim_batch`) changes at most `TRIM_BATCH` = 16 EXTENT items at or past the
    size rounded up, in key order, plus the TRIM item and the inode. The item that crosses that
    offset keeps the blocks before it as an item, the same reference changes `remove_range` makes; it
    starts less than 256 blocks before the offset, since a data REF covers at most 256 blocks,
    so the batch visits from there without collecting the file's extents. The TRIM item is
    written when extents remain past the batch and removed once a batch reaches the last one. `nblocks` is the
    stored value less the blocks the batch unmapped. A write unit plans up to 256 EXTENT
    inserts for one run (`reserve_data`), so a batch's plan fits what one unit reserves.
  - The shrink itself is the first batch (`OpenFiles::prepare_trim`, planned before the page
    edit as before), and publishes its size, its first batch and the TRIM item together.
    Deviation (DEV-39(2)): DEV-97(3) has the worker trim the extents past the size; the shrink trims the
    first 16 itself, so a file with at most 16 extents past its new end is trimmed in one unit
    without a TRIM item, as before this change.
  - The worker runs one batch of the lowest pending trim per generation, in preparation after
    orphan reclaim (`Files::prepare_commit_trimming`), when the ledger grants the batch's
    blocks (`trim_batch_estimate`, `Operation::Truncate`), as reaping does. Since January 2027 that
    batch has up to 1000 items (`SERVICE_BATCHES`), and a smaller one is tried where the ledger
    or the memory refuses it. A refused grant
    leaves the trim pending and asks for no publication; a refused allocation parks N like any
    preparation step (DEV-88(3)) and is not reported to the caller, who has returned. Install
    asks for the next publication while a trim remains, and refreshes the trimmed file's
    cached inode, whose `nblocks` the batch changed.
  - Mount continues a pending trim from its record: the mounted writer's publications run its
    batches, and the mount asks for the first (third review M6 below; this replaced
    recovery's commits until no trim remained). Orphan reclaim removes a reclaimed file's
    TRIM item.
  - A write that ends past the TRIM item's size, an append, and a growing resize first finish
    the trim (`BreenFs::finish_trim`). Each batch is its own unit, with a grant at the
    worker's batch price (third review M7) and a `Change::TrimStep` replay record; a refusal returns ENOMEM before
    the growth, keeping the batches that ran. `ops::write_edits` returns EIO for a write that
    would map blocks past a pending trim's size, which the VFS does not issue, and the
    whole-file `ops::truncate` (host tools) finishes a pending trim in its one unit.
  - Replay: `Change::Trim` replays the bounded shrink, continuing from what N's preparation
    left, and `Change::TrimStep` replays one batch, a no-op when N's preparation finished
    the trim.
  - Design details (DEV-39(2)): the scratch fork copies the trim index, which the orphan sets
    do not, because N+1's writes must see a trim N has pending. The freeze's replay-bounds
    shortcut is off while a trim is pending, as with orphans. The commit-preemption source
    check names `prepare_commit_trimming`, where `prepare_commit`'s body moved. The OOM
    inventory gains rows for `Files::trim_batch`, `Files::set_trim` and the trimmed file's
    refresh entry in `BreenFs::prepare_frozen`.
  - Host test details (DEV-39(2)): `frozen_review.rs` also builds in `tools/vfs-host-tests`,
    so the M3 checks run `breenfs-check` themselves, and that crate takes the checker
    artifact. Its two decode-count checks (`manifest_walk_sample_reuses_verified_decoded_nodes`,
    root_cost) now run in a child process (`in_own_process`): they share the host's
    process-wide decoded-node budget with the rest of the crate, and in a parallel run at
    `33c4fa373` the budget was full when they started and both counted each node twice.
    A probe in a scratch tree showed the same holders with 30b75064's kernel, so the
    hazard predates this change; run alone, both count what they did at 30b75064.
  - The checker: N6 accepts a TRIM item in the orphan object with an 8-byte payload, F7
    accepts extents at or past its size rounded up and requires the item to name a regular
    file whose size it records, and the full-mode check of bytes past the size skips those extents.
    `ownership.rs` attributes a TRIM item to its inode.
  - The checks, red on 30b75064 (the shrink returned ENOMEM):
    `m3_truncating_a_fragmented_file_under_a_heap_cap_completes` and
    `m3_a_crash_between_trim_batches_resumes_at_mount` (`frozen_review.rs`), on a file of 400
    one-block extents under an 8 MiB heap allowance (`dirty_heap_bound::with_heap_cap`).
    Measured once each with a probe that was not committed: at 30b75064 the shrink alone
    peaked at 19.2 MB above its start; with the batches the shrink peaked at 0.49 MB, and the
    shrink, fsync and the 23 further publications that finished the trim at 1.46 MB.
  - Open for the coordinator: orphan reclaim still deletes an unlinked file's items in one
    preparation unit (`delete_inode`), so reclaiming a fragmented file grows preparation's
    heap with its extent count. A refusal there parks and retries, but under a cap that stays
    full it does not finish. Bounding it the same way is a follow-up. (The feature-bit item
    this list held is closed by the third review's C2 below.)
- Third review (of the changes since 30b75064): three Criticals and five Majors. Each closed
  item has a check committed before its fix, red at c6f73714 (M6's at 8f4ab2cd), in
  `frozen_review.rs`.
  - C1, a replayed trim under a replayed growth: N's drain can map pages past a size N+1
    shrank to while N was frozen, so N+1's `Change::Trim`, replayed onto N's installed view,
    can leave a trim N+1's view did not hold, and N+1's growth recorded no `TrimStep`.
    `Change::Inode`'s replay of a size increase now runs `Files::trim_step` until no pending
    trim covers the new size. Check: `c1_growth_after_a_shrink_during_a_freeze_finishes_the_replayed_trim`.
  - C2, an A/B rollback to a kernel that ignores TRIM: ro_compat bit 0 (`RO_COMPAT_TRIM`) is
    set while some root holds a TRIM item. The commit sets it when the committing view has a
    trim pending; when the durable superblock had it, or a trim was pending at some point of
    the generation (`Files::trim_seen`), it reads each ROOT item's orphan-object TRIM range
    (`ops::any_trim`), so a snapshot that copied the item keeps it set. breenfs-check's F7
    requires the bit with a TRIM item. Deviation (DEV-39(2)): the previous answer left the
    bit to a ruling as a format compatibility change. It is resolved here because the format
    already fixes the mechanism: an unknown ro_compat bit means a read-only mount only
    (`docs/fs/breenfs-format.md`, offset 72), section 2.9 asks for a feature bit for a change
    an older reader misreads, and the kernel on main refuses a writable mount when ro_compat
    is nonzero; the TRIM item itself is DEV-97(3)'s, so no new structure is chosen.
    Check: `c2_a_pending_trim_sets_the_read_only_compatible_bit`.
  - C3, a refused staging attach: `attach_staging`'s failed root read now drops the draft's
    indexed orphans and trims (`Files::abandon_staging_tree`) and reports the read's error,
    and `include_orphans` removes its tag's entries when refused part way. Check:
    `c3_a_refused_staging_attach_leaves_no_staged_work_indexed`.
  - M4, extent lists on an unaligned shrink: `Files::backs` answers for one block and
    `Files::extents_within` returns only the items a range reaches, each visited from 255
    blocks before it (design 2.4), and `write_edits` sets `nblocks` from the stored value less
    what it unmapped plus what it maps. Check: `m4_an_unaligned_shrink_collects_no_extent_list`
    (largest allocation below the 96000-byte list of a 2000-extent file; 98304 bytes before).
  - M5, durability of a truncate: rebutted. DEV-97(3) has the size and the TRIM item publish
    in one unit, which `put_prepared_trim` applies from one prepared plan, and truncate
    returns once that unit is in the open generation. A truncate on main returned the same
    way (`resize` neither publishes nor syncs), as BreenFS's other edits do: it is durable at
    the next publication or fsync, and POSIX ftruncate asks for no more. A crash before that
    leaves the old size and its bytes, the state before the call.
  - M6, recovery and refused batches: recovery no longer runs trim batches
    (`Files::fsync_reclaiming`); the mount asks for a publication when a trim is pending,
    and the writer's publications park a refused batch. Deviation (DEV-39(2)): DEV-97(3)
    has mount replay continue a trim through the orphan path; it continues in the mounted
    writer's publications, which reclaim orphans in the same preparation, because a pending
    trim is consistent as it stands and recovery's commits turned a refusal into a failed
    mount. `m3_a_crash_between_trim_batches_resumes_at_mount` now checks the file served with
    its trim pending. Check: `m6_a_refused_trim_batch_does_not_fail_a_writable_mount`.
  - M7, the batch price on a nearly full volume: `trim_batch_estimate` prices the three item
    paths a batch edits (its contiguous EXTENT run, the inode, the TRIM item), as
    `reserve_data` prices a run's up to 256 inserts, where it priced 18 edits; `finish_trim`
    uses it, and a shrink's reservation adds one batch at that price (`reserve_shrink`).
    Deviation (DEV-39(2)): the batch's price changes from one edit path per item to one per
    item path, a sizing detail of the existing estimate. Check:
    `m7_the_space_that_admits_a_shrink_finishes_its_trim`.
  - M8, RLIMIT_FSIZE before the trim: `write_part` compares the write's start with the limit
    before `finish_trim`, and finishes the trim only up to the limit. Check:
    `m8_a_write_at_the_file_size_limit_reports_the_limit_before_a_pending_trim`.
- DEV-275(2), the R-run's `edited-partial` latch (DEV-39(2) details):
  - Cause: setattr, xattr, the deferred touches a lookup applies (`apply_inode_touches`) and the
    adapter's inode stores (`put_recorded_inode`) edited the tree without a plan (`Files::whole`,
    `Files::put_inode`). A refused allocation inside the B-tree insert, such as
    `Node::try_clone`'s copy of a shared node, became the transaction's failure, and
    `MountState::edited` latched the mount. The DEV-79(3) bullet above named rename, create,
    unlink and snapshot create and delete, and these four entry points were outside it.
  - Fix: the ruling's first design, taking the allocations before the first change. setattr and
    xattr run in `staged_whole`, and the inode stores go through `vfs.rs` `store_inode`
    (`Files::prepare`, then `apply_prepared`). The Normal-context retry was not chosen, because a
    planned edit returns ENOMEM before its first change whatever context refused it.
  - A touch refused this way stays pending and the next lookup applies it (review M2 below). The
    check's Touch case compares the stamp on success, and after a refusal it retries the lookup
    unrefused and compares then, because the getattr that reads it back can itself return ENOMEM
    after the touch applied.
  - The three latch lines end with the allocator's last refusal (`vfs.rs` `LastRefusal`:
    `kmem_cause` with its zone and order or its window, `kmem_ctx`, `kmem_size`), or the token
    `kmem_cause=none`. Deviation: it is the allocator's last refusal, not necessarily the edit's,
    because a fallible refusal records only the shared last-failure fields and naming the edit's
    own refusal would change the allocation interface. `alloc_pages` refusals record there too
    (`Stats::note_last`), without counting a failed heap request. claim-lint:ok:
    kernel/src/fs/breenfs/vfs.rs LastRefusal writes the literal token.
  - Not established: why the guest refused with about 1 GB free. Serial line 23647 excludes a
    virtio waiter refusal (no `virtio_reason`) and the transaction and space sites that report
    address 0. Candidates in the code are the block cache's order-2 node snapshot (`finish`), for
    which the buddy allocator has no compaction, and the cache index insert in `begin`. The new
    latch field names the layer at the next refusal.
  - Check: `tools/breenfs-host-tests/src/nomem_latch.rs` refuses each allocation fifteen edits
    reach, on a fresh mount per ordinal. It was red on 9b3a8ebd8 in 5 of 15 sweeps (touch, chmod,
    utimes, xattr set and remove, each EIO with the mount latched).
  - The same latch, left in two places (2026-12-28). A 1 GB machine whose memory was full latched
    its root read-only twice.
    - An edit that the front end does not take first settles the front end: it makes the deferred
      changes in the open view's tree. An inode change (`Change::Inode`), a trim, and a create that
      its unlink canceled were made there without a plan, so a refused request inside one latched
      the mount.
    - An ACL edit made each attribute and the inode as an operation of its own, and a refusal after
      the first latched it.
    - Each is now one planned operation (`Files::staged_whole`), which a planned operation may
      call: the inner one's edits join its list.
    - Check: `tools/breenfs-host-tests/src/full_memory.rs`, on a journaled mount that keeps no
      decoded node. It refuses each memory request of each kind of edit, first with nothing else
      under way, and then with changes deferred, during a commit, and after one. Before the repair,
      1,058 of 40,642 refusals latched the mount, by 18 of 33 kinds of edit. Now none does.
    - Review of #4706: a refused first ACL or inode flag left its incompat bit in the open view, and
      the next commit stored it for good, so that older kernels refused a volume that needs no such
      bit. A planned operation now keeps the bits of its inodes (`Staged::incompat`) and adds them
      when it is applied. The same check compares the superblock's bits with what the inode needs.
      Before, 516 of 6,632 refusals in the sweeps of these two edits left a bit. Now none does.
  - The OOM inventory gains eight E1-15 rows for the 11 BreenFS sites the scan reported unowned,
    each a push or extend into room a `try_reserve` took for it.
  - Review of #3581:
    - M1, a planned merge that no plan sized. `btree::plan` sizes the neighbours each change has
      in the tree before the operation. removexattr's bucket delete can empty and remove the
      bucket's leaf, and the inode store then merged an under-quarter inode leaf with the leaf
      beyond it. The merge grew the planned copy past its room: a heap request after the first
      change. Deviation (DEV-39(2)): in a planned FS-tree change, `Edit::rebalance` takes a
      merge's heap requests before the merge changes anything: room in the left node and a spare
      for any split, and for a shared sibling no plan sized, its copy. It moves such a sibling only
      when `NodeStore::prepare_move` finds its count is 1 and the room the transaction still holds
      covers the move. A refusal, or too little room, leaves the child under a quarter full.
      Reason: merging is a space policy, not a correctness rule. Recovery's shrinking deletes
      already leave such nodes, and the checker only warns on them. Planning each change against
      the tree its predecessors leave would change the planner's structure. The first version of
      this fix skipped a merge it found unreserved even with memory free. That changed tree shape in ordinary
      planned unlinks, which merge with unplanned shared siblings, and
      `snapshot_ioctl::a_pricing_failure_never_fails_the_sync` caught it. Check:
      `planned_merge::a_merge_no_plan_sized_takes_no_heap_request`.
    - M2, a refused touch lost its stamps. `apply_touches` took them before the store. A refusal
      that leaves the mount writable now gives them back (`TouchedTimes::restore`) and queues
      the inode again. The Touch sweep retries the lookup after each refusal and requires the
      stamp.
    - M3, `scan_space`'s visited set was a `BTreeSet` with an infallible insert. It is an
      `OrderedSet` now, and its inventory row names the set. Check:
      `a_refused_space_scan_reports_out_of_memory`, which sweeps in a child process because a
      refusal in an infallible container aborts.

#### E1-19 (DEV-39(2), DEV-69, DEV-70, DEV-71)

- `gpu/dev.rs` now splits preparation, admission and dispatch. Callers reserve the SVGA
  command header and payload before queueing, then commit the screen plan at admission
  because another queued binding can depend on that plan. Dispatch assigns the fence slot
  and consumes the prepared DMA and a slot from the device's probe-time queue reservation.
- SVGA requests take ownership of the encoder's transient ID vector and store single-object
  release records inline because a second vector can allocate before request preparation.
- Virtual context and resource retirement use the existing core backlog and receipt
  reservation, with SVGA reserving its own command and effect storage at creation. The
  VirGL reservation still wraps its native UNREF or DESTROY request.
- Window commit prepares damage, history capacity and the seal's writer references before
  installing a pending frame. The publisher walks window IDs and takes ready state in place
  because copying pending damage during publication could allocate after acceptance.
  Presentation keeps the existing 16-rectangle limit and bounding-rectangle collapse in
  inline storage, so publishing a ready commit merges damage without allocating.
- Hardware input prepares both reader views before updating the ledger, device state or
  reader queues. A refused physical batch advances the detachment barrier, increments
  `input_oom_batches` and marks the next report from that device with loss. A loss-only
  report stays queued until it can be delivered.
- SVGA applies the original queue's terminal effects once, then builds teardown batches
  from the remaining old-generation objects, keeping each object's commands together in
  context, surface and screen order. Attachment reserves one 524,288-byte DMA payload,
  header and matching command/effect scratch, reused after each completion because the
  surface table and per-owner quotas allow more objects than one command buffer can hold.
  Reset is confirmed only when the last batch has completed and no teardown remains.
  Orphan cleanup borrows the same reservation while active and returns it during the
  initial drain. The virtual backends retire confirmed requests from their existing
  queues, and the core retains a failed reset's backlog in place, so neither operation
  needs a second queue to hold the same requests.
- xHCI uses the existing posted-slot and 16-bit transfer bounds for report and EP0
  workspace. The input stream reserves device and reader rows before registration and
  keeps room for each admitted key recipient's eventual release.
- Native CE encoders reserve their method storage from the packet widths and the plan's
  existing launch count. PROM reading reserves the header before selecting the aperture
  and restores the selector if it cannot reserve the remaining bytes. VT-d mapping reserves
  bookkeeping before mapping the first unit, and retains the map result once mapping begins
  because a later retry could otherwise duplicate successful mappings from a partial attempt.
- GPU attachment batches distinguish failure to prepare the batch from per-request
  completion, so callers can release held resources on either failure. Console and private
  window work prepare the command headers and responses before publishing encoder state.
  VirGL terminal submission reads descriptors from the retained request under its existing
  descriptor limit because the requests already retain the same buffers.
- The native resource registry reserves its key-ordered entry and retirement history
  before programming mappings. Retirement scans the stored entries and empty tables
  in place because a failed heap allocation must not retain a resource after confirmed
  invalidation. Native contexts reserve the address range's additional table pins before
  mapping and attach the pins to their existing residency after publication.
- GK208 register capture uses the existing clock topology and VM fault mask to bound inline
  observation storage. Variable probe buffers reserve their full extent before use, and evidence
  writers report allocation failure while retaining the existing record and digest formats.
- GPU and window registries reserve rows in key order to preserve lookup and teardown order
  with the current limits. Synchronous GPU requests install a pending answer row at admission,
  and each issued fence reserves its possible out-of-order and error records. The window
  registry reserves a potential remnant for each live window because exit must be able
  to transfer its front buffer under memory pressure. Native submissions carry a preallocated
  sampling-pin batch so completion can release pins outside the core lock.
- E1-20 owns the procfs caller rows for diagnostic reads and frame censuses because those
  callers must thread the fallible renderers through the existing read errno boundary.
  The legacy String-returning entry points use an empty snapshot on allocation refusal
  until E1-20 changes those callers.

#### E1-20 decisions (DEV-39(2), DEV-69, DEV-71 and DEV-73)

- A refused `/proc/kmsg` snapshot leaves the ring head and sequence unchanged. The sequenced reader
  reserves its ring-sized copy and hex output once and reuses them on retries.
- The full-ring fixture propagates snapshot errors before comparing the same offsets and payload
  because the readers now return allocation failures to their callers.
- Proc text renderers append through a fallible writer. The CPU feature flags and xHCI pointer
  formatter write into that buffer directly, and the boot ribbon uses its static marker lengths
  to reserve before scanning.
- The ownership, window, input and block-cache readers use their existing fallible renderers,
  so an allocation failure returns ENOMEM through the open-time snapshot path. The live clock
  reader propagates allocation refusal and returns an empty snapshot when no device is registered.
- The GPU evidence reader reserves the display catalogue suffix before it removes the assembled
  upload rows. The device-owned exporters still follow their existing per-record error contracts.
- Stage-control and per-PID teardown output reserve space before firing test points or registering a PID.
  The already allocation-free capture recorders, serial log producers and test-control tables keep
  their existing buffers. The serial command worker discards an unfinished line on refusal.
- The notice host fixture checks the lifetime, reuse and truncation of lines queued in static nodes
  because the removed heap-owned notice's drop-time drain and decimal suffix have no production callers.
- E1-14 owns fallible VFS mount snapshots for `/proc/mounts` and the filesystem reports.
  E1-15 owns the BreenFS and ext2 report renderers. E1-12 owns the frame-census text sizing in
  `memory/`. Procfs preserves ENOMEM from those existing result boundaries.
- Issue #3347's VFS rows follow ancestry and the byte-path helpers to their new files under E1-14.
  Those helpers already reserve before growing their buffers.

#### E1-12 decisions (DEV-39(2), DEV-69, DEV-71 and DEV-72)

- Most E1-12 rows were already backed by reservations made before the change they guard, by E3
  (the file mapping, readahead and fill paths in `file_map.rs`) and by earlier work on the memory
  syscalls (placement, `MmapGaps`, memory locks, mprotect and munmap splits, madvise and msync).
  Each row is marked converted with the reservation that backs it, and the page-cache modules keep
  their semantics. The other rows' `insert` sites are page-table flag bits, intrusive-tree links
  (`heap_index`, `kva_extent`, the LRU) or range-set storage, which do not use the heap.
- A page-table frame the mapper asks for is recorded in room reserved before the frame is taken,
  because the frame would otherwise be in the table with no custody record. A refused record is the
  mapper's existing frame-allocation failure, so the leaf is not installed.
- `UnpublishedPageTable::new` returns an error and retires the table itself when the box is refused,
  because dropping an undecided `ProcessPageTable` keeps its frames. Its callers in `process/`,
  `syscall/handlers.rs` and `arch_impl/` pass the error to the error return each already has for a
  failed page-table build (ENOMEM for fork), which is the smallest change outside `memory/` the
  new signature needs.
- `SlabBox<SignalTable>` gains a fallible `try_clone`. Its `Clone` row moves to E1-13 because
  `SignalState` derives `Clone` and `SignalState::fork` copies the table through it, alongside its
  own infallible `Arc`; until E1-13 changes those callers, a refusal still stops the kernel.
- The slice `SlabBox` clone is removed because no slice `SlabBox` is ever built. `VmaList` is
  removed because it had no caller: process VMAs live in `Process::vmas`, whose growth sites
  reserve before they change it.
- The frame census writes through a writer that reserves before each append, because its first
  reservation is an estimate that a long source path can exceed; a refusal is ENOMEM.
- Both stack allocators reserve the frame-record vector before the first frame is taken. The serial
  `MEM` handler's test vector reserves fallibly and logs a refusal.
- The E1-12 guard excepts code built only with a test feature and sites whose row names another
  conversion PR, because those callers still use the infallible form (DEV-69). `gate_sentinels`
  moves to a `test` row, and the `frame_allocator_tests.rs` row, the `VmaList` row and two
  function names leave the inventory because those functions no longer exist.
- `pagetable-host-tests` checks `table_prepare.rs`, the one page-table step the review round
  made host-buildable: the count of missing tables matches what the build links. The other
  changed paths (page-table custody, frame leases, the census, the memory syscalls) are
  kernel-only, so their checks are structural (`tools/kmem-host-tests/tests/e1_12_publication.rs`
  and the inventory guard). No boot: the changes do not depend on timing, hardware or
  publication order (DEV-30).

#### E1-12 review round (DEV-39(2))

The review found refusals that came after a change was published. Each now comes first:

- MAP_FIXED. `clear_for_mapping` and `unmap_range` refuse before they remove anything. The
  eager anonymous path makes the range's page tables and leaf records
  (`ProcessPageTable::prepare_user_range`) before the clear, and the clear keeps the tables it
  empties (`EmptyTables::Keep`). The file path registers its binding covering no page
  (`file_map::bind_pending`) before the clear and widens it after (`Binding::cover`), because a
  binding with no pages is found by no fault, writeback or eviction. This reverses the order
  `root_freeze_mmap_structure` asserted (clear, then bind), which the check now asserts as claim,
  binding, clear, cover.
- MAP_LOCKED on shared memory charges RLIMIT_MEMLOCK (EAGAIN) and reserves its lock before the
  clear, records it in the publishing section, and populates as far as it can, because mmap(2)
  says MAP_LOCKED does not fail the mapping when population runs out of memory. It no longer
  calls mlock after publication and munmap on refusal.
- munmap whose ends fall in two file VMAs joins the first split back if the second is refused
  (`file_map::rejoin`), using the room the split left in the first binding.
- mprotect prepares the VMAs of its range before changing one: copy-on-write copies, then each file part's
  custody check, references, authority and split (`file_map::protect_prepare`). A refusal
  abandons the prepared parts (`ProtectPlan::abandon`). The commit pass needs no allocation.
- MADV_DONTNEED checks the whole range and copies its shared copy-on-write pages outside a VMA
  in one pass, then discards in a second. A fork by another thread between the passes can share
  a page again; its second copy's refusal is the one ENOMEM left after an earlier batch was
  discarded, because preventing it would hold PROCESS_MANAGER over the whole range.
- `map_page` and `brk` make their page tables from frames taken before any is linked
  (`table_prepare`), so a refusal links no table. `map_page` therefore walks the tree twice for
  a user page; the second walk finds the tables present.
- The set-ID clear of a shared writable mapping takes the filesystem lock, which
  PROCESS_MANAGER may not hold, and must precede publication. mmap's population and room for
  the VMA and binding, and mprotect's coverage, access and RLIMIT_DATA checks and room for its
  splits, now come before it. The refusals that need PROCESS_MANAGER (another thread's change to
  the range, room another mapping used meanwhile, mprotect's copies and file splits) can still
  follow it; clearing set-ID bits only removes privilege.
- mmap under MCL_FUTURE returns EAGAIN past RLIMIT_MEMLOCK and ENOMEM when the lock record is
  refused (`prepare_future_mapping`). A failed eager mapping removes its locks through
  `MemoryLocks::try_remove`, which needs only the interval a removal can split. Every call that
  changes the locks also leaves room for the one interval that a growth of the stack can add,
  or fails: the page fault takes no memory for it.
- x86 `ProcessPageTable::new` reserves custody and finds the master root before it takes the
  root frame, and returns the root when the PDPT frame is refused.
- libc `brk` succeeds only when the kernel returns the requested break (`program_break.rs`).
- The teardown censuses pin the new sites: two `return_lease` callers for frames not yet
  linked into a table, `UnpublishedPageTable::new`'s retirement of its uninstalled table, and
  `table_prepare`'s root-slot claim.

#### E1-13 decisions (DEV-39(2), DEV-68, DEV-69, DEV-71, DEV-79, DEV-94(2))

- The scheduler admission interface (DEV-68(2)) is `scheduler::reserve_admission`. It returns an
  `Admission` holding the scheduler's box for the thread, its wake record, x86-64's publication node
  and thread-index slot, and one counted entry of room (`ADMISSION_RESERVED`) in the thread list,
  each per-CPU ready queue, each CPU's timer heap and the interval-timer group list.
  `spawn_admitted`, `spawn_front_admitted` and `spawn_on_cpu_admitted` publish into it and cannot
  fail. Boot and test publications keep `scheduler::spawn`, which reserves as it admits and stops the
  boot on a refusal (7.4). The reserve step takes the scheduler lock, so fork, clone, spawn and
  kernel-thread creation call it before PROCESS_MANAGER, which nests inside the scheduler lock.
- x86-64's ready queues are reserved per thread as ARM64's already were, because the room the ruling
  gives the timer heap is the same per-thread bound and a queue holds distinct threads on both.
- A timer heap keeps the entries of waits a wake ended early, so one slot per thread (DEV-94(2),
  #3369) holds only if a full heap first drops those and any repeats. `DeadlineHeap::push` compacts
  in place (`into_vec`, `retain`, `sort_unstable`, `dedup`, `from`) before it pushes. This keeps the
  heap a `BinaryHeap` rather than adding removal on wake.
- Thread reclamation filters the thread list in place (`extract_if`) instead of rebuilding it,
  because a rebuilt list drops the capacity admission reserved. A pass that cannot allocate its
  bookkeeping returns before it frees a thread and is retried, as kernel workers are (7.4).
- A refused allocation in fork, clone and spawn is ENOMEM, and a full x86-64 thread index is EAGAIN.
  The table's "EAGAIN for fork, clone and thread creation" is narrowed because fork(2) and clone(2)
  give ENOMEM when the kernel cannot allocate a task's structures, and sys_fork already returned it.
- fork, clone and spawn make the scheduler's copy of the child's main thread
  (`Thread::try_publish_to_scheduler`, which copies the name first) before they insert the row:
  `finish_fork` and `spawn_process` return the copy. The x86 sys_spawn and sys_fork teardown arms
  for a published row without a main thread are removed, because no such row can be published now.
- clone and `complete_fork` take the child's descriptor references last, after their refusable steps,
  because a refusal after them would drop descriptor references under PROCESS_MANAGER (#813).
- x86-64 fork reserves the child's TLS table entry in `complete_fork`, under PROCESS_MANAGER, because
  the child's thread ID is allocated there. The reservation takes the TLS lock with interrupts
  masked and does not log, which #745's reason for moving registration out of that window was.
  clone's registration failure is now ENOMEM instead of a warning, because dispatch needs it.
- DEV-68(1)'s two filesystem APIs are `SharedWorkingDir::try_copy` and `try_new` and
  `LockOwner::try_new`.
- `SignalState` no longer derives `Clone`, and `SlabBox<SignalTable>` has no infallible `Clone`:
  `SignalState::try_fork` and `try_new_thread` copy the table with `try_clone` (E1-12's row).
- The group signal send walks the thread index without collecting (`find_group_signals`), and the
  process-group send falls back to its process-manager path when its list is refused, because that
  path settles the cases the lockless one leaves to it. A refused kill claim leaves SIGKILL pending, as
  a thread in kill custody already does.
- exec copies its new name and reserves room for the old page table and the ready-queue entry before
  its publication, which has no error return. Its peer list is fallible and is marked in place.
- Fault exits drain into fixed per-CPU arrays and take the overflow list whole, because a fault exit
  cannot be refused.
- `Work::try_new` is the fallible work-item constructor. Its remaining `Work::new` caller is the AHCI
  overdue scan in drivers/ahci, so that row is E1-18's (DEV-69(2)); this lane does not edit drivers/.
  The `block_wait.rs` row #3368 merged without is added for E1-18; its push links an intrusive node.
- `BTreeMap` inserts stay in the kernel-thread registry until E1-21a's fallible ordered map
  (plan 14.4), as in E1-15. The process table reserves a row's room before a fork, clone, or spawn
  publishes anything (`process::rows::Rows`).
- Allocations outside the textual list stay, as in E1-15: clones of owned values such as
  `exe_path`, `cmdline` and `Thread::clone`'s fields, which E1-21's `no_global_oom_handling` build
  reaches.
- Open item for the coordinator: the exit and group-kill bookkeeping. `thread_group_peers` for a
  group kill, `groups_orphaned_by_exit`, `reparent_children_to_init` and `exec_take_over_group`
  grow lists sized by the live rows, where no error can be returned. Reserving them needs either a
  cursor walk of the kill path or per-row descendant accounting at fork, which is a structure change
  (DEV-39(2)). Their row has status `exit-path`, and the guard excepts exactly its `sites` count. E1-13b closes
  it (section below).
- The sweep (the brief's "allocation-failure sweeps over fork, clone and exec") has two halves,
  because the kernel paths do not build on the host. `lifecycle_sweep.rs` refuses each allocation of
  a clone's preparation in turn through the production `task::fallible` helpers and the
  `DeadlineHeap` reservation, and `e1_13_lifecycle.rs` holds clone, fork, spawn and exec to making
  their allocations and refusals before their publication step. No boot: the changes do not depend
  on timing, hardware or publication order that those checks leave open (DEV-30).

#### E1-13 review answer (#3371; DEV-39(2))

- exec detaches a CLONE_FILES caller's descriptor table (`unshare`) as its last refusable step,
  after the new address-space lifetime is allocated, because a refusal after the unshare left the
  row on a private table its lockless lookup did not read.
- clone's scheduler copy is made `Ready` before `spawn_admitted`, because the copy is now taken
  from the unpublished row's `Blocked` thread and x86-64's held placement (`rq::place_held`)
  drops a thread that is not `Ready`.
- The ARM64 row build uses `Process::try_new` and `try_string`, and ARM64 spawn returns the errno
  of a failed argv copy, as x86-64 already did.
- `Thread::try_clone` (built on `clone_named`, which `Clone` uses too) is the fork snapshot of the
  parent thread, because `Thread::clone` copies the owned name infallibly.
- CLONE_CHILD_SETTID is stored into the child's unpublished table in `complete_fork` and
  `complete_fork_aarch64` (`store_child_set_tid`), because after publication a refused
  copy-on-write frame could only be ignored. `ProcessPageTable::try_store_user_u32` tells that
  refusal (ENOMEM) from a word the table does not store to, which stays ignored, since clone(2)
  names no error for that word.
- `terminate_peers_for_exec` returns its errno (`Result<(), u64>`), because a refused peer list or
  reservation is ENOMEM and only the marked-first case is EINTR.
- exec holds one entry of reclaim-queue room before `kill_other_threads` and its commit
  (`reserve_process_reclaim`, `enqueue_reserved_process_reclaim`), counted like admission's room
  (`RECLAIM_ROOM_RESERVED`, the queue's other pushes keep that many spare entries), because a queue
  that cannot grow after the commit abandoned the superseded roots' receipt.
- A refused clone or spawn after x86-64's TLS registration leaves its entry in place, because
  thread IDs are never reused (`allocate_thread_id`) and no exit clears an entry either: the slot
  is one no thread can be dispatched with.
  claim-lint:ok: kernel/src/task/thread.rs allocate_thread_id is a fetch_add counter, and kernel/src/tls.rs writes tls_blocks only in registration.
- Major 8, ruled by DEV-98(2): exec's point of no return moves to the kill, the first
  `terminate_peers_for_exec` that marks the other threads. Before it, `prepare_exec_room` makes, in
  `hold_exec_room`, `NullStdio`, the old-root room, the ready-queue room, the descriptor-table unshare room
  (`ExecFdRoom`) and the deferred-close room, both sized from the table at that moment, and the
  new address space's lifetime record. A refusal there returns ENOMEM with no thread ended. After
  the kill, the commit grows the descriptor room to the table as it is then (`ExecFdRoom::cover`,
  `DeferredFdCloses::cover`). Only a refused growth there gives `EXEC_PAST_POINT_OF_NO_RETURN`,
  and exec ends the process with SIGKILL, as execve(2) describes. `syscall::exec_point::run`
  orders these steps for each of exec's 3 arms, and `tests/exec_point.rs` drives it on the host.
  Deviations (DEV-39(2)), one sentence of reason each:
  - The lifetime record is prepared before the kill too, because it was a sixth refusable step
    after it.
  - (Superseded by the second review answer below: the wait's entry is held, the kill runs once,
    and the commit's top-up is the unshare room's alone.)
  - (The room for the process manager's own ready queue went with that queue: only the scheduler's
    queues ever chose what runs.)
  - The old-root room stays reserved on the row (`pending_old_page_tables`), because only exec's
    commit pushes to it, and `exec_take_over_group` moves the row with its capacity. (The second
    review answer below sizes it for the roots the address-space handoff brings.)
  - The fatal path returns EINTR, which the caller does not see, because SIGKILL left pending on the
    calling row ends the thread at its return from the system call, as for a peer exec's mark.
  - (Superseded by the second review answer below: the credentials are settled at the kill, and
    only a fatal signal ends the wait.)
  - The room carries the deferred-close room (`ExecRoom::closes`), and a committed exec hands the
    closes back to its system call (`take_closes`), which closes them as its last step, as before,
    because the preparation and the commit are separate closures that cannot both borrow one
    caller-owned value. The boot-test exec oracles, which hold PROCESS_MANAGER, use
    `prepare_exec_room_locked` and exchange their closes with the room around the commit
    (`swap_closes`), so no closes are dropped under that hold.

#### E1-13 second review answer (#3371; DEV-39(2), DEV-98(2))

exec's point of no return is the mark of the other threads, in `terminate_peers_for_exec`. Under the
PROCESS_MANAGER hold that marks them, `recheck_exec_room` runs first (`before_mark`): the prepared
credentials must still be what an exec of the image gives (EAGAIN), and the descriptor-table unshare
room and the close room grow to the table as it is (ENOMEM). An error there ends no thread. After
the mark, `exec_point::run` only waits for the ended threads (`wait_for_other_threads`) and commits.
The commit's one refusal is the unshare room's top-up for a table shared outside the process, and
any refused commit ends the process with SIGKILL. Deviations, one sentence of reason each:

- The handoff of an ended thread's address space merges its superseded roots into the heir's list
  (`fallible::merge_reserved`), and `hold_exec_room` reserves room for the roots the other rows on
  the caller's address space hold as well as its own (`old_roots_on_address_space`), because the
  handoff assigned the leader's list over the room a non-leader exec reserved, and the commit's
  `push_reserved` asserted.
- The kill runs once and later passes only wait, because marked threads cannot clone, so a second
  peer list (refusable past the kill) finds no new thread to end.
- The wait past the kill is killable (`wait_prepared_killable`) on an entry of `OTHER_THREADS_WAIT`
  held by the exec room (`reserve_other_threads_wait`, counted in `OTHER_THREADS_WAIT_HELD` under
  PROCESS_MANAGER, grown with `WaitQueueHead::try_reserve_waiters`), because a refused entry or a
  caught signal there returned to a caller whose threads were gone.
- A thread an exec or group exit has marked gets EINTR from set*id (`change_credentials`), and the
  commit accepts the prepared credentials when they equal the answer an exec gives with the
  file-system context still shared (`exec_credentials_hold`), because after the mark only an outside
  CLONE_FS sharer's exit changes the answer, and committing the prepared one is what an exec a moment
  earlier gave.
- Past the kill a refused commit ends the process, whatever its error, as execve(2) describes for
  a failure after the point of no return; with the steps above, the unshare room's top-up is the only
  refusal left, and the others (a missing row, a missing process manager, credentials) are kept as
  backstops.
- The close room is sized by the FD_CLOEXEC descriptors (`cloexec_fd_count`), topped up only at the
  kill, and `close_cloexec` stops at it; any FD_CLOEXEC descriptor past it is closed after the commit,
  outside PROCESS_MANAGER, one per hold with no allocation (`close_remaining_cloexec`), because a
  thread of the group can finish an `open(O_CLOEXEC)` or `fcntl` it entered before the kill, and the
  table is private by then.
- A fatal exec leaves its reclaim-queue room on the row (`exit_reclaim_room`), the exit's receipt
  carries it (`PendingProcessReclaim::room`) and its queueing spends it, because the exit queued the
  running image's roots with no room and abandoned them when the queue could not grow.
- A fatal exec marks its thread kill-pending (`mark_kill_pending`), as a deferred kill does, because
  x86-64's contended syscall return and its lock-free timer delivery read that mark, not the row.
- The exit path's own list growth (`thread_group_peers` and the others DEV-98(3) names) stays with
  E1-13b.

This round left one item to the coordinator: the unshare room's top-up past the kill was also needed
when a thread of the group finished, after the kill, a system call it entered before it that grew a
table shared outside the process (a new slot, or a FIFO or procfs path). DEV-101(5) ruled option (a),
without a new lock order; the next section answers it.

#### E1-13, DEV-101(5): a marked thread's additions to a descriptor table are refused

Option (a) applies, not (b). The descriptor table has no lock of its own: changes to it are made
through a row under PROCESS_MANAGER (`SharedFdTable`), and the exec's marks (`exec_victim`, stored in
`terminate_peers_for_exec`) are made under PROCESS_MANAGER too. So `ipc::fd::refuse_marked_installer`
reads the calling thread's mark (`task::thread::current_thread_exec_victim`) under the lock that
already serializes the table, which adds no lock order. The marks are published in the kill's hold,
and the commit tops up the unshare room (`ExecFdRoom::cover`) in a later hold, so an addition by a
thread of the process either precedes the mark, and is counted in that top-up, or sees the mark and is
refused. An outside sharer's growth can still reach the fatal case (DEV-98(2)). Details, one
sentence of reason each (DEV-39(2)):

- The check is in 4 primitives: `free_slot` (allocations, reservations and `dup_at_least`), `dup2`,
  `install_held` and `install_reserved`, because `fds` is private to `ipc/fd.rs` and these are the
  writers a thread's system call adds a slot or a descriptor through; its other writers
  (`open_closed_stdio`, `unshare_into` and the table constructors) are exec's own steps or fill a
  table no other row holds yet.
- The refusal is EINTR, because the thread is ending and its caller does not see the value, and EINTR is
  what its other refusals give once the kill has marked it (set*id, `terminate_peers_for_exec`).
- A refused held-slot install gives the slot back itself, because several callers forget their slot
  guard before the install (`ReservedSlot::install`) or treat the install as one that cannot fail, and
  a slot left held in a table an outside sharer keeps would stay unusable.
- Both PTY slave opens (`handle_devpts_open`, `open_tty_slave`) ask the same question before they take
  the slave reference, in the hold that installs, because their install ignores its result and a
  refused entry dropped there would leave the slave's open count raised.
- A marked thread's `fcntl(F_SETFD)` can still mark a descriptor FD_CLOEXEC after the kill; that is
  not an addition, and `close_remaining_cloexec` closes such a descriptor after the commit.

Check first, in tools/ipc-host-tests on the production `ipc/fd.rs` (`allocation.rs`,
`a_marked_thread_cannot_grow_the_table_past_execs_room`), with the host's mark set for the peer's
calls: red on 2695fd12e's kernel code with 5 findings (the held install, a slot past the table's end
and a dup2 past it are made, the top-up past the kill is refused with ENOMEM, and the refused install's
slot is not the lowest free one).

#### E1-13, #3371 third review: the callers of the refusal, and SIGKILL in the marking hold

A refused install gives its held slot back itself, so the slot is no longer the caller's, and its
number may be a CLONE_FILES sharer's by the caller's next PROCESS_MANAGER hold. Two callers still
treated it as their own, and a marked peer could see the refusal's result:

- Major 1: `syscall::socket::install` now returns how many held slots it filled, and
  `deliver_rights` returns those, so recvmsg's rollback (`close_own`) after a failed header copy
  closes the slots this call installed and leaves the others to their holders.
- Major 2: `ipc::shmem::namespace::Slot::install` counts its hold spent before `install_held`, so
  its drop does not release the number again.
- Major 3: `signal::delivery::terminate_peers_for_exec` publishes SIGKILL and claims each peer
  (`syscall::signal::claim_kill_locked`) in the hold that stores `exec_victim`, and
  `kill_process_now` acts on that claim. A marked peer in a system call is refused from a later
  hold, with SIGKILL already pending, so its return to user mode ends it. A claimed peer cannot
  enter a section (`Thread::claim_for_kill`). This adds no lock order: `kill_process_now` already
  claims under PROCESS_MANAGER.

Details, one sentence of reason each (DEV-39(2)):

- socket(), socketpair() and accept() fail with EINTR when their install is short
  (`install_all`), because a short install comes from a marked thread (SIGKILL pending) or a process
  that is gone, whose caller does not see the value, and reporting a descriptor that was not
  installed is a false success.
- The claims' room is a vector reserved before `before_mark`, refused with ENOMEM like the hold's
  other reservations, because a claim made after the marks must not allocate.
- The checks for Majors 1 and 2 drive the production `sys_recvmsg`/`deliver_rights` and
  `ipc/shmem.rs` in regular-read-host-tests and shmem-api-host-tests, with the sharer's
  reservation made by the stand-in table between the refusal and the caller's next hold; Major 3
  and the socket calls' results are checked over the source (`tests/exec_victim_install_structure.rs`),
  because no host crate compiles `signal/delivery.rs` or the socket calls.
- The recvmsg fixture had not compiled since 634c1e415 added the TCP byte path; it gains stand-ins
  for that path, which its AF_UNIX socket does not take.

#### E1-13b: the exit path builds no list (DEV-98(3), DEV-106(2)(b); DEV-39(2))

The exit and group-kill bookkeeping DEV-98(3) names no longer allocates, so an exit cannot be refused
memory. E1's rules hold: a refused allocation still returns ENOMEM before publication (fork, clone
and spawn reserve a child's list node with the rest of their room), and exit allocates nothing.
Address spaces and the fault path are not touched (E2.8, E2.9).
claim-lint:ok: tests/exit_walk_host.py an_exit_with_every_allocation_refused_completes counts 0 refused requests over the exit's children step and a group kill.

- The group kill (`signal::delivery::terminate_thread_group_peers`) marks each peer in place in
  one PROCESS_MANAGER hold, as before (`ProcessManager::mark_group_peers_for_exit`), so a marked
  peer's clone is refused. It then kills them with a cursor walk over the process table in PID
  order, one hold per step (`next_group_peer_to_end`), with no list. PIDs are not reused, so a row
  created during the walk is met and killed, a row that exited or was reaped before the walk reached
  it is passed over, and no row is killed twice. The old snapshot killed exited and reaped rows
  again and missed a row created after it.
  claim-lint:ok: kernel/src/process/manager.rs allocate_ordinary_pid takes PIDs from a fetch_add counter and no path frees one.
- `thread_group_peers` is removed. exec's fallible peer list (`try_thread_group_peers`) stays: exec
  can still return ENOMEM before its point of no return (DEV-98(2)).
- The orphaned process groups are marked on their members (`JobControl::orphan_hangup`) by
  `mark_groups_orphaned_by_exit`, and the exit's caller takes them one per hold once
  PROCESS_MANAGER is released (`take_orphaned_group`, `syscall::signal::signal_orphaned_groups`).
- `settle_exit_children` is an exit's one step for its children. `reparent_children_to_init` sets
  each child's parent and returns the adopter. The orphaned groups are marked next, while the
  former children are still a list of their own. Then the adopter's list takes their nodes.
- The inventory's `exit-path` row is converted, and the E1-13 guard no longer accepts the
  `exit-path` status. The re-keying insert in `exec_take_over_group` puts the row back in
  its own box and allocates nothing (`process::rows::Rows::put`).

Deviations, one sentence of reason each:

- A row's children stay a list on the row, now a list of nodes (`process::child_list::ChildList`),
  instead of being found by walking the table for each child's `parent`, because procfs (in fs/,
  which lane A owns) reads `Process::children` for /proc/<pid>/status's Children line, and
  splicing nodes moves an exiting row's children to their adopter with no allocation.
- A group is marked on each of its members rather than on one row, because a member can exit, be
  reaped or change group before the signals are sent, and the mark names the group so that the
  signals go to that group; a member that leaves hands the mark on (review of 61b2195a6 below).
- When the last row that carries a group's mark leaves it, the members then in the group are
  marked (`hand_on_orphan_hangup`, from `take_row_unconditionally`, `reap_row` and
  `set_process_group`), instead of a fork or setpgid copying the mark to each joining row, because
  a row leaves a group in three places and joins one in many, and a
  member forked into the group after the exit would otherwise outlive the marked rows and lose the
  signals (review of ff66f8a43).
- A group another exit marked is signalled by whichever exit takes it first, and once, because only
  one exit newly orphans a group, and the marks record the group rather than the exit.
- The orphan check runs inside `exit_process_locked`, before its SIGCHLD step, instead of after it
  in `exit_process_and_retire`, because it must see the former children before the adopter's list
  takes them, and the SIGCHLD and report steps write no field it reads (pgid, sid, parent, stop).
- An exit from `handle_thread_exit` whose children no row adopts keeps them on its list, where the
  old path dropped the list it took, because the list now leaves the row only by `append`.

Check first: `tests/exit_walk_host.py` copies these production functions out of process/manager.rs,
process/process.rs and signal/delivery.rs and runs them against stand-in rows. It was red on
3f7f33c6c in both tests. The group kill killed its snapshot [11, 12, 13, 14], so thread 15, created
during the walk, survived. The exit with every allocation refused aborted on a refused 32-byte
allocation.
claim-lint:ok: the red results are tests/exit_walk_host.py's at 61f2a75d8 on 3f7f33c6c's kernel code.
No boot: the change has no timing, hardware or publication-order effect those tests
leave open (DEV-30). The workflow's boot gate boots the head before merge (DEV-101(3)).

Review of ff66f8a43 (three Majors):

- An orphaned group's signals were lost when the members the exit found were reaped before
  delivery while a member forked in between lived on. Closed by the row-removal handoff in the
  deviations above; `an_orphaned_group_is_signalled_after_its_found_members_are_removed` was red at
  ff66f8a43 and green on the parent and on the fix.
- The shared exit hook (`handle_thread_exit`) and ARM64's `sys_exit_aarch64` and
  `exit_by_signal_aarch64` cloned the process name for their log lines, which panics when refused.
  They copy it onto the stack instead (`process::LogName`, 64 bytes, cut at a character boundary),
  because a log line needs no more and the copy cannot fail;
  `e1_13_lifecycle an_exit_logs_its_process_name_without_allocating` was red at ff66f8a43.
- Open, for the coordinator: an ordinary exit's reclaim receipt still grows `PENDING_PROCESS_RECLAIMS`
  after the exit has committed (`push_pending_or_abandon`), and abandons the page tables, a leak,
  when it cannot. Only a fatal exec carries room for it (`exit_reclaim_room`). Closing it means each
  row that can produce a receipt holds a `ReclaimRoom` from before its publication, reserved outside
  PROCESS_MANAGER because the queue's lock is not taken under it. That adds a room to the interface
  of each creation path (fork and spawn on both architectures, clone, `create_process`), and it
  changes the queue's capacity contract from one held entry per pending commit to one per live row.
  That is a subsystem interface beyond the four DEV-98(3) list sites. DEV-108(1) approved that
  design as its own row, E1-13c, and ended the scope of PR #3382 there.

Review of 61b2195a6 (two Majors):

- A group's signals were lost when the last row carrying its mark joined another group whose own
  handoff then overwrote that row's mark. A setpgid or setsid now goes through
  `ProcessManager::set_process_group`, which clears a leaving row's mark and hands it to the rows
  still in the group, so a row only ever carries its own group's mark;
  `a_group_keeps_its_signals_when_its_last_carrier_changes_group` was red at 61b2195a6 (only group
  40 taken).
- A mark could outlive its group on a tombstone and reach a new group with the same number. The
  handoff marks no tombstone, and `reap_row` hands on the mark of the row it makes a tombstone, so
  a group with no member left keeps no mark;
  `a_new_group_with_an_ended_groups_number_is_not_signalled` was red at 61b2195a6 (group 21 taken).
- Deviation, one sentence of reason: a row that changes group gives up its mark instead of keeping
  it, because the signals go to the group's members when they are sent, so a mover would not
  receive them anyway, and a mark on a non-member is what let another group's handoff erase it.

#### E1 owner guard: two sites from E2.9 without rows (DEV-108(2))

`every_runtime_allocation_site_has_an_owner` failed on origin/main 29119c157 on two sites added by
E2.9 without inventory rows.

- `arch_impl/aarch64/user_space_probe.rs` `start_probe` (E2.9's M7 and M8 kernel tests) is owned by
  `test`: `arch_impl/aarch64/mod.rs` declares the module only with the `boot_tests` feature, which no
  production kernel enables.
- `signal/delivery.rs` `install_user_handler_x86_64` no longer allocates, so it needs no row. It
  reserved a heap buffer for the xstate image after writing the fallback trampoline to the user stack,
  and a refused reservation kept the signal pending, to be retried at the next return (#3383 review).
  Each user thread already owns a signal-image scratch, `FpuState::standard`, allocated fallibly when
  the thread is created, and `export` fills it in place. `fpu::export_signal` now hands that scratch to
  its writer after interrupts are restored, and the installer writes the image to the user stack from
  it, before the trampoline. `x86_signal_frame_install_allocates_nothing` checks that the installer has
  no allocation site.
- Deviation (DEV-39(2)), one sentence of reason: DEV-108(2) asks for a conversion that returns ENOMEM
  before publication, and signal delivery has no caller to return ENOMEM to, so the buffer's
  allocation stays where the thread is created, which already refuses a failed one before the thread
  is published, and delivery takes no allocation at all.

#### E1-13c: a row holds its exit's room on the reclaim queue (DEV-108(1); DEV-39(2))

An exit cannot be refused once it has committed, so its reclaim receipt must reach
`PENDING_PROCESS_RECLAIMS` without growing it. Before this row only exec held room for a receipt
(`reserve_process_reclaim`), and an ordinary exit's receipt grew the queue in
`push_pending_or_abandon`; a queue that could not grow abandoned the receipt and leaked its page
tables. DEV-108(1) approved the design: each row that can produce a receipt holds a `ReclaimRoom` from
before it is published, and the queue's capacity contract becomes one held entry per live row. E1's rule
holds: a refused reservation is `ENOMEM` before publication, and the exit does not allocate. The lock
rules of E2.8 and E2.9 are unchanged, and no lock order is added.

- Creation. fork and spawn on both architectures, clone, `create_user_process` (both
  architectures) and the init launchers reserve the room with `reserve_process_reclaim`, after
  `reserve_admission` and before the PROCESS_MANAGER hold that builds the row, because the queue's lock
  is not taken under PROCESS_MANAGER. A refusal is `ENOMEM` for the system calls and an error for the
  boot creations. The room is an argument of `begin_fork`, `spawn_process`, `create_process`,
  `create_process_with_argv` and the init constructors, and the row builders put it on the row
  (`Process::exit_reclaim_room`) before `processes.insert`; clone puts it on its row before
  `insert_process`. A creation refused after its reservation drops the unpublished row, and the room
  with it.
- The exit. `defer_process_resources` moves the row's room into the receipt, as it did for a fatal
  exec, and the queueing spends it.
- The queue's contract. `RECLAIM_ROOM_RESERVED` counts the rooms not on a queued receipt: one for each
  live row, each exec holding room for its superseded roots, and each receipt the drain has taken out of
  the queue or parked. Under the queue's lock the spare capacity is at least that count. A receipt keeps
  its room until it is dropped: queueing spends it into the entry it takes (`ReclaimRoom::spend`), and
  the drain's removal holds it again in the same hold (`taken_from_queue`, `hold_again`). So a requeue
  after a blocked root check, a park whose own queue cannot grow, and an ended park each queue into
  spare capacity. The unpark sweep moves ended parks one at a time: each leaves the parked queue in one
  hold and is queued by `push_pending_or_abandon` after that hold ends, so it needs no staging
  allocation and no hold takes both queues (#3385 review). `room_needed` sizes a queueing as the held count plus one entry per receipt with no room. A
  dropped room that is still held is given back (`Drop`), whether its row, its receipt or its exec ends.
- exec. A committed exec still queues its superseded roots into the room it reserved
  (`enqueue_reserved_process_reclaim`); that receipt is separate from the row's exit, which keeps the
  row's own room. A fatal exec gives the row exec's room only when the row lacks one.

Deviations, one sentence of reason each:

- The room stays on its receipt until the receipt is dropped instead of being spent at the first
  queueing, because a receipt the drain takes out of the queue leaves an entry that rows created in the
  meantime could reserve, and its requeue then needed growth (the check below found this on the old
  contract).
- `begin_fork` takes `Option<ReclaimRoom>`, and the boot fixtures that fork under PROCESS_MANAGER
  (`fork_process_aarch64`, `fork_process_with_context`, `fork_process_with_page_table`) publish their
  rows without a room, as do the boot fixtures that insert rows they built themselves (`insert_process`),
  because they cannot take the queue's lock under that hold; their exits queue with growth, as an
  ordinary exit did before this row.
- `ReclaimRoom` and `reserve_process_reclaim` are `pub`, because the init launchers in the kernel
  binaries (`main.rs`, `main_aarch64.rs`) reserve init's room before they take PROCESS_MANAGER.
- The boot and test fixtures that create rows through `create_process` and `create_process_with_argv`
  reserve their rooms before their PROCESS_MANAGER hold, and map a refusal into the error each fixture
  already reports.
- The queue's capacity now rises with the peak number of live rows, one receipt's size each, and does
  not shrink, because the room for an exit that cannot be refused has to exist before the exit.
- The unpark sweep no longer stages ended parks in a fresh vector and queues them as one batch; it moves
  them one at a time through `push_pending_or_abandon`, because the staging allocation was refused under
  heap exhaustion and left receipts parked whose rooms already held their entries (#3385 review). A
  receipt with no room (the fixture rows above) that the queue cannot take is now abandoned and counted
  at the sweep instead of staying parked, as a failed batch already did. The #1693 shape pins in
  `tests/teardown_structure.rs` follow the new shape and keep their properties: the sweep holds only
  the parked queue, takes no try-lock and abandons only through `push_pending_or_abandon`, and the
  mutation that drops receipts is still rejected, with one more mutation for a sweep that takes the
  pending queue inside its parked hold. `unpark_sweep_with_snapshot` leaves the E1 OOM inventory's
  `process_task.rs` row, because it no longer allocates.

Check first, two checks, red on e79b2f6e7:

- `tests/reclaim_room_host.py` copies `ReclaimRoom`, `RECLAIM_ROOM_RESERVED`,
  `reserve_process_reclaim`, `room_needed`, `push_pending_or_abandon`, `enqueue_process_reclaim`,
  `enqueue_reserved_process_reclaim` and `taken_from_queue` out of `task/process_task.rs` and runs them
  with the allocator refusing while rows exit. 8 rows are created with their rooms and exit; the drain
  takes their 8 receipts; 8 more rows are created and exit; the 8 taken receipts are queued again. Each
  exit and requeue must queue with no allocation request and no abandon, and at the end no room is held.
  On e79b2f6e7's queue it failed: pid 1's receipt was abandoned at its requeue.
  claim-lint:ok: the red result is tests/reclaim_room_host.py run against a detached e79b2f6e7 worktree.
- `e1_13_lifecycle every_row_creation_holds_a_reclaim_room_before_publication` checks the 9 creation
  bodies reserve the room before the PROCESS_MANAGER hold that builds the row (with `ENOMEM` for the 5
  system calls), and the row builders and clone put it on the row before the insert. On e79b2f6e7 it
  reported 16 findings.
- After the #3385 review, `tests/reclaim_room_host.py` also copies `unpark_sweep_with_snapshot`. Its
  second schedule parks 4 taken receipts, ends 3 of the 4 parks and runs the sweep with the allocator
  refusing; each ended park must reach the pending queue with no allocation request and no abandon. At
  9bc19dd46 it failed: 4 of 4 receipts stayed parked.
  claim-lint:ok: the red result is tests/reclaim_room_host.py run at commit bac6c23cd, whose kernel tree is 9bc19dd46's.

No boot: the change has no timing, hardware or publication-order effect those checks leave open
(DEV-30). The workflow's boot gate boots the head before merge (DEV-101(3)).

#### E1-13, DEV-138: init starts on the console descriptors, a spawned child on its parent's

#3371 made `build_process_with_argv_at` fallible on both architectures by building the row with
`FdTable::try_empty`. `Process::new`'s table had held descriptors 0, 1 and 2 on the console, so PID 1 lost
its stdout and the suite runner's records failed with EBADF. The runner dropped the error, and a boot of 18
suites reached serial with 0 SUITE lines (phase 2's first pass). Both bodies now take their table from
`FdTable::try_for_new_program`, which refuses with `ENOMEM` before publication. Init, with no parent table,
gets the console's StdIo 0, 1 and 2, the fallible form of `FdTable::new`. A spawned child gets only its
parent's descriptors 0, 1 and 2 that neither `FD_CLOEXEC` nor `FD_CLOFORK` would close, through
`prepare_copy`'s path, on the parent's open file descriptions. Fork and clone keep `try_empty`, since they
copy the parent's descriptors into it.

The suite runner's record writes (`write_record`) stop the process when a record cannot be written whole.
The `SUITE_RECORD_WRITE_FAILED` line goes to the first sink that takes it: the console device, the
controlling terminal, then stderr unless stderr is the failed descriptor or the null device. The process
exits with status 117, and the runner names that status when a case exits with it. `wait-boot-done.py` gives
the line as the run's failing verdict, and `watch-qemu.py` stops on it as `runner-failed`.

Deviations (DEV-39(2)):
- The constructor is in `kernel/src/ipc/fd.rs`, beside `FdTable::new` and `try_empty`, and its host tests
  are in `tools/ipc-host-tests`, outside the lane's `kernel/src/process`: the table's private `FdTableInner`
  can only be built there, and ipc-host-tests already compiles that file.
- DEV-138(3a) says spawned children get descriptors 0, 1 and 2 on the console. They get their parent's 0, 1
  and 2 instead, because a fresh console grant let a non-root child in any session read tty1's input, which
  `/dev/console`'s root-only open refuses (#3420 review). Children of init still get the console this way.
- The runner reports a lost record on the console, the controlling terminal or stderr, and exits
  with its own status, because a non-root runner cannot open `/dev/console` or `/dev/kmsg` (both root's in
  devfs), and a case process's stderr is `/dev/null`.
- The record path goes through a `RecordIo` seam (`SystemIo` in production), so a host test can fail the
  record descriptor. The seam commit is behaviour-preserving and its build has 2 dead-code warnings,
  which the fix removes. The test commit after it also leaves one unread test field until the fix.

Checks:
- `e1_13_lifecycle init_starts_on_the_console_and_spawn_on_its_parents_descriptors`: init and spawn on both
  architectures build through `build_process_with_argv_at`, whose only table constructor is
  `FdTable::try_for_new_program`, given the spawn parent's table and no table for init; with no parent, that
  constructor installs StdIo 0, 1 and 2; neither the build nor `finish_build` replaces the table. Red at
  45ce76097 with 6 findings.
- `ipc-host-tests a_spawned_table_holds_only_the_parents_kept_stdio` (with the fix, since the constructor
  is new): a parent with a FIFO at fd 0, fd 1 close-on-exec, fd 2 close-on-fork and fd 3 open gives a child
  holding only the FIFO at fd 0, on the parent's description and counted once more; each refused
  allocation gives `ENOMEM` and leaves no count. `a_table_with_no_parent_starts_with_the_console_descriptors`
  checks init's table under each allocation budget.
- `suite_watcher_test test_runner_record_write_failure_stops_as_a_runner_failure`: the line before START,
  after START and in a sequence gives a failing verdict naming it and a `runner-failed` stop. Red at
  18ceea12f in 3 of 3 subtests.
- `breenix-suite record_write_tests`: `emit_through` and `write_record_through` with a fake whose record
  descriptor fails: status 117, not 1, named by the runner; the line on the console, else the terminal; a
  null stderr is not the report. Red at cece3fcc9 in 3 of 7 tests; a mutant that drops the error also
  fails 3 of 7.

#### DEV-139: a suite's memory reading releases the clean block cache first

After #3420 the console suite ran 88 of 88 cases, and its memory case failed 610 to 635 pages short, in
`other`, with the kernel heap's live bytes up about 2.1 MB. One local census boot (main plus a runner that
printed `/proc/breenix/kmem` and `/proc/breenix/frames` around the cases and the heap's live bytes after
each case) put the growth in the chvt and getty cases, the first to run new binaries from the ext2 root,
and in 3 slab classes: 512 bytes (+2,625 objects), 96 (+2,581) and 816 (+662). The slab frames rose from
818 to 1,438; `buffers` and `page_cache` did not move. That is the system block cache: ext2's
`MountDevice` reads through it keyed by the device's 512-byte sectors, and an entry under a frame keeps its
bytes as a slab object (`Storage::Heap`), with an `Arc<Buffer>` and a share of an 8-entry index leaf, by
design and within `bound_for_memory` (RAM/32). Neither named candidate applied: the path cache serves only
BreenFS (`pathname_cache`) and this boot mounts only the ext2 root, and #3420 adds three descriptions per
init or spawned table, freed at exit.

The fixed 64 MiB heap hid this before E1-9: on Nov 27, suites' `heap_free_kb` fell by up to 3 MB while
`free` held. Two commits changed the observation: 4f91621ad (E1-9, the heap grows from frames, so retained
heap lowers MemFree) and daa37b47f (E3-10, the cache at RAM/32 with sub-frame entries as slab objects).

The fix gives back what the cache keeps by design before counting. `BufferCache::release_clean` drops the
clean, unpinned entries with no waiter, by the shrinker's rule over the whole LRU, in batches of 64 per
hold of the state lock. Test control op 6 `RELEASE_CACHES` (suite boots, root, `arg` and `len` 0)
calls it and then `kmem::release_slab_caches` (each CPU's magazines to the depots, the depot to the slabs,
the empty slabs to the page layer, as reclaim's `release_freed` does with no target), and
`suite_memory::settled` calls the op beside the runner's own allocation-cache release before each
reading. The count and the allowance do not change. Live kernel objects still count, and the failure
detail prints `/proc/breenix/kmem`.

A reading needs a complete release (the review of #3421). What a release skips, a later one could give
back: 20 pages kept at the before reading and freed by the after reading's release would let a 49-page
leak read 29 short and pass the 48-page allowance. So op 6 returns EAGAIN when the release was incomplete:
- the block cache kept an entry when its walk ended (in use, in flight or dirty), counted under the
  same lock hold (`Release::kept`). For a dirty entry it asks the holder for a commit, as a full cache
  does (`request_commits`), so the entry can be clean and go at the next try;
- a CPU's lock or a depot's was busy and left a magazine with the CPU (`Kmem::drain` now returns false
  for a busy depot too; its callers in reclaim ignore the result), or the shrinker could still give
  pages back after the release (`Kmem::reclaimable`, `slab::reclaimable`), as a busy slab or depot lock
  leaves them. The named caches release first, because their descriptors go back to the descriptor
  cache `Kmem::release_cached` empties last.

`suite_memory::settled` releases at each 100 ms step and holds still only after two complete releases
in a row. A release still refused or incomplete when the 5 s wait ends is an error, so that side prints
`SUITE <id> ERROR memory ...` and the verdict is FAIL, on either side. This replaces the earlier rule that
a refused release left the caches counted, which hid a leak when the refusal fell on the before side.

Two acceptance boots of the console suite, each 88 of 88 cases, shaped the release:
- At adff44a42, with the cache release alone: 79 pages short. The live heap grew 51 KB, and the released
  entries' slab pages stayed in the magazines and depot, which give them back only when reclaim runs
  (`kmem::slab_scan`, `Magazines::shrink`).
- At 1d31e017c, with the kernel's full reclaim path (`heap::reclaim_frames`) after the release: 546 pages
  short. Slab frames after the suite fell from 959 to 177, but the before reading's reclaim also gave
  back a span arena's kept empty 2 MiB span (`large.rs` `drain_retained`), and the suite's heap growth
  mapped one again, which the after reading could not give back while it held live blocks. So the release
  returns only the slab layer's cached objects, and the spans and page caches stay as both readings find
  them.

Deviations (DEV-39(2)):
- DEV-139(3) names an owner the check verifies is bounded. The reading releases the cache instead,
  because a slab object has no frame owner, and crediting the cache's charge would credit about 3.6 MB for
  2.1 MB live (each entry is charged a whole index leaf), hiding a real leak of up to about 1.5 MB.
- Op 6 is the first op past `RESIDENT_CENSUS`. The breengel isolation case's undefined-op probe moves
  from `RESIDENT_CENSUS + 1` to `test_control::LAST + 1`, and init's absence sweep covers op 6, since a
  defined op must not be probed as undefined.
- A dirty entry makes the release incomplete, though the cache cannot drop it without a write, because a
  commit between the readings would make it clean and the after release would drop it. The op asks for
  that commit rather than writing itself; under ext2's write-through use of the system cache no dirty
  entry outlives a write.

Checks:
- `tests/suite_memory_cache_release_test.py`: the production reader and settle loop with fixture proc
  files, in 4 scenarios.
  - 600 pages of clean cache do not count, and a 49-page leak beside them fails the 48-page allowance.
    Red at 56ac0dc52: "the reading did not ask the kernel to release its cache".
  - A release incomplete throughout the before reading, then complete, with a 49-page leak: the verdict
    fails and the before side is an error naming EAGAIN. Red at bcd52f619: "an incomplete baseline
    release hid a 49-page leak: ... free_before=980 free_after=951".
  - A release busy for 3 steps: the reading waits for the complete release and counts its pages.
  - A refused release, on the before side and then on the after side: each is an error and the verdict
    fails.
- `block-host-tests release_clean_drops_every_clean_unpinned_entry`: of 150 cached sectors, the 147 clean
  and unpinned ones go across 3 batches, 2 pinned and 1 dirty stay with their charge and are reported
  kept, the dirty entry's holder is asked for 1 commit, and the resident charge falls only as each
  released buffer drops. It does not build at bcd52f619.
- `kmem-host-tests a_release_that_meets_a_busy_depot_lock_is_incomplete`: with a depot lock held, CPU 1's
  magazines stay with it and the release reports itself incomplete; with the lock free, the release is
  complete, the class holds 0 slabs and `Kmem::reclaimable` reads 0. It does not build at bcd52f619.

#### DEV-141(3): kept spans, the console's suite model and smbfsd's I/O pages

On main at cf1496f15 the phase 2 boot's processes, breengel and gui-apps memory cases read 510, 57 and
583 pages short against the 48-page allowance, most of it in `other`. Only a failing after-reading
printed the heap's counts, so the first change makes both readings print `/proc/breenix/kmem`'s heap,
span and vmap lines, and `/proc/breenix/kmem` gains a row per span arena (its spans, whether one is its
kept empty span, its blocks' bytes).

Two local census boots (not pushed) ran processes, breengel and gui-apps with a table of live heap
blocks and their frame-pointer call chains, printed at both readings. The first (Vigil
20261201T104740Z-qemu-23154, on main plus the rows) tracked blocks above 512 bytes:
- processes, 569 short: arena 0 went from `spans=1 kept=0` to `spans=2 kept=1`, 512 pages, while
  `heap_live_bytes` rose 101 KB. The suite's peak needed a second span on CPU 0, and the arena kept it
  empty afterwards, as an arena does by design (6.4). The rest: 32 kernel-stack pages (below) and
  about 25 pages of slab frames, page tables and buffers.
- gui-apps, 582 short: arena 1 the same, 512 pages, with the live heap up 197 KB. The read-write SMB
  mount's smbfsd went from 15 to 48 user pages, as in the phase 2 boot, and slab frames rose about 33.
- breengel, 29 short, but the 32-page kernel stack processes left was freed during it, so its own
  shortfall was about 61, as in phase 2 (57). Its heap frames rose 54 with the live blocks above
  512 bytes steady in count.

Both census boots tracked the 32-byte class across breengel: the first went from 153 to 796 objects,
the second, at this branch's head before the console change, from 151 to 795. The second's symbolized
chains name the owners: +329 objects in the console's suite model (`console::status::SuiteStatus::observe`,
a string per case name, freed at the next suite's START) and +245 in the render thread's copy of that
model, which it takes on each panel update and keeps in its panel.

Fixes:
- Test control op 6 gives back, last, each arena's kept empty span, the arena's only span included
  (`Arena::release_retained`), and flushes the span window so the frames are free before the reading.
  A busy arena or window lock leaves the span kept and the op returns EAGAIN, so no reading is taken
  from it (DEV-139's rule). A span holding a live block stays. (Until the review of #3426 an arena's
  only span stayed; see below.)
- The console's suite model keeps its case names end to end in one string, with a vector of where each
  ends and a vector of outcomes, so the render thread's copy is 4 blocks whatever the case count.
- smbfsd writes each page of its two 64 KiB I/O buffers before its first request, so they are
  resident at both readings. Growth in a daemon that lives through both readings is the suite's memory
  (DEV-141(3)); gui-apps' large saves and reads had left up to 16 more pages of each buffer resident.
  (Until the review of #3426 the daemon gave the used pages back before each blocking read; see below.)

Tried and taken out, each on one boot's evidence:
- Releasing an arena's only span (f071b36f4): the before reading left arena 2 with no span, and the
  suite's first long-lived blocks on CPU 2 mapped a new one, which held 6 KiB at the after reading:
  processes read 527 short. (Restored after the review of #3426, under Deviations: the release it
  replaced was not complete.)
- Serving slab refills from the fullest partial slab (bf62de1ec): breengel read 76 short with 70 more
  heap frames, against 54 in the first census boot without it.
- Releasing blogd's freed allocator pages before each sleep (7d93092b2): blogd read 11 user pages at
  gui-apps' before reading and 37 at its after reading, since each 250 ms pass rebuilds the whole log
  snapshot and a reading lands anywhere in that cycle. Without the release blogd sits at a steady
  high-water mark that both readings see.

Class T (DEV-124(2)), for the span release, which DEV-140(3a)'s reading of #3421 may not need:
1. The commit that changed the observation: 4f91621ad (E1-9) routes the heap to span arenas backed by
   frames that MemFree counts. Before it the heap was a fixed carve-out: at b31413d1c `other` held 130
   pages before and after each suite.
2. The behavior is correct by the design: `span_arena.rs` gives a span back when its last block is
   freed "except one empty span the arena keeps" (6.4), and 7.2 step 2's drain gives that span back
   under pressure. At most one per arena is kept, 512 pages each.
3. Why the old reading no longer measures what it meant to: the free count falls by 512 pages when a
   suite's peak needs one more span on a CPU whose arena kept no span, however little the suite retains. The
   census boot read 569 short with 101 KB more live. A leak that fills a span still counts, since the
   release gives back only kept empty spans, keeps a span with a live block, and keeps no empty span
   through the before reading that a leak could fill unseen
   (`a_reading_release_gives_back_the_kept_span_and_keeps_a_live_one`,
   `a_leak_filling_the_kept_span_reads_a_span_short`).

Deviations (DEV-39(2)):
- DEV-141(3) allows releasing a by-design cache or giving it a bounded owner. The kept span is released,
  as #3421 released the block cache, because it holds 0 objects and an owner credit would trust the
  arena's own count, which a release does not.
- The smbfsd check is `tests/smbfsd_idle_io_pages_test.py`, which builds the production request loop
  alone, because `tools/ui-host-tests` did not build on main from 238ccd93c until #3428 (its harness lacked
  `malloc_thread_cache`). It reads page residency from the host kernel (`mincore`) under an allocator
  that maps each block of 32 KiB or more on its own, because the loop's effect is which pages are
  resident and no fixture callback can show that.
- The review of #3426 (two Majors): smbfsd's buffers are made resident once rather than released
  before each wait, because a release the daemon runs on its own schedule has no completion the
  sampler can require on both sides (#3421's rule); resident from the start, both readings hold them
  alike. Each smbfsd keeps 32 pages resident for its lifetime.
- The review of #3426 (a Major): an arena's only empty span is now released too, because a kept
  span is capacity a leak fills without a frame mapped, so a release that kept it was not complete.
  This undoes the f071b36f4 lesson below on purpose: the count is again span-granular for span
  blocks, and a suite whose long-lived blocks land in a span no arena held at the before reading reads
  512 pages short. Counting span blocks by their bytes instead would change how the check counts
  memory, which DEV-139(3) puts under its owner rule; DEV-144(2) approved it (below).

Left for other items, and reported:
- The 32 kernel-stack pages in the first census boot's processes reading: on ARM64 a switch to an idle
  thread with no kernel stack of its own leaves the CPU's `kernel_stack_top` naming the last thread's
  stack (`arch_impl/aarch64/context_switch.rs`, `set_kernel_stack_top` only on `Some`), and
  `is_kernel_stack_slot_live` then keeps that exited thread's stack until another thread runs on the
  CPU. Its receipts and `reclaim outstanding` read 0, so the settle loop does not wait for it. This is
  scheduler code, beside item A2 (threads' reclaim).
- blogd's high-water mark grows as the kernel log ring fills (37 to 45 over gui-apps in phase 2).
- Breengel's remaining slab growth outside the 32-byte class: in the census boots the 816-byte class went
  from 10 to 23 slabs and the 2048-byte class from 20 to 26 with the live blocks above 512 bytes steady
  in count, most of them the console render thread's per-update buffers.

Checks:
- `kmem-host-tests a_reading_release_gives_back_the_kept_span_and_keeps_a_live_one`: a busy window keeps
  the span and reports the release incomplete; a free one gives back exactly the kept span, whose 512
  frames come back after the flush; a span holding a live block is not offered (its unmap would panic),
  and an arena's only span is given back when it is empty. It does not build at 7f893514a; its
  only-span step is red at c6145e5de's parent 9737460cb ("the arena's only empty span was kept
  through the release").
- `kmem-host-tests a_leak_filling_the_kept_span_reads_a_span_short`: the review's sequence, an only
  empty span through the before reading, six never-freed 300 KiB blocks filling a span and scratch
  that maps and frees a second; the after reading must hold one span more than the before reading.
  Red at 9737460cb (1 span at both readings).
- `tests/console_status_test.rs a_copy_of_a_large_suite_takes_a_few_blocks`: a copy of a 401-case model
  takes at most 4 allocations and gives the same counts, current case and outcomes. Red at b18985501:
  "a copy of a 401-case suite took 403 allocations".
- `tests/smbfsd_idle_io_pages_test.py`: at the daemon's first blocking read and again after a
  60,000-byte request and reply, its two I/O buffers are its only mapped blocks and the host kernel
  reports 5 of 5 host pages of each resident. Red at 9737460cb, with the old fixture
  discard a no-op: "at the first wait: 0 of an I/O buffer's 5 pages are resident". A `make_resident`
  that writes nothing fails the same way.

#### DEV-144(2): span blocks counted by their bytes

DEV-144(2)(a) approved the count left open above, under DEV-139(3)'s owner rule, as a class-T change.
At each reading, after op 6's complete release (no empty span left mapped, or EAGAIN fails the
reading), each span arena reports its slack: its spans' mapped pages less `ceil(used_bytes / 4096)`.
The verdict takes the span credit off the free count's shortfall: each arena's slack growth between
the readings, but no more than the span pages it newly mapped (the ruling wrote the growth in total
slack; see Deviations). It fails the reading, naming the arena, when one arena's slack grows by more
than one span (512 pages). The allowance stays 48.

How it is measured:
- `Arena::slack_pages` is `spans * 512 - ceil(used / 4096)`. `map_span` maps a span whole
  (512 order-0 frames, counted in MemFree), and `used` is the live blocks' bytes with `heap_index`'s
  header and rounding, kept by `alloc` and `free` under the arena's lock. So slack is exactly the
  mapped span pages no block's bytes need, and the rest of the shortfall is live bytes page for page.
- The arena records its spans, bytes and slack in the same lock hold as op 6's release
  (`release_kept_spans`), stamped with the release's epoch; a complete release publishes its epoch.
  `/proc/breenix/kmem` prints `span_release last= complete=` and a `span_slack_<arena>` row per arena.
  The reader takes these rather than the live `span_arena_<arena>` rows because its own kmem buffer
  (more than a page) is a span block: read live, it would sit in some arena's bytes, or map a span
  the free count read before it had not seen.
- The same release records MemFree's figure (`MemoryStats::free_kb`, which `/proc/meminfo` prints)
  after its flush, as `span_release ... free_pages=`, and that is the reading's free count. It
  compares the span window's map and unmap counts at its start and end: a span anyone else mapped or
  unmapped during the pass could have moved the free count after an arena's stamp, so the release is
  then not complete.
- A reading holds still only when two in a row have the same free count and the same spans in each
  arena, from complete releases, and a further complete release records them again; the reading
  takes that closing release's stamps (DEV-149(2), below). Without the closing release, a block
  allocated from a mapped span after the stamp would pair it with a stamp from before it (the
  review of e2542277f: 2 short, where the coherent reading is 51). When the settle wait ends, a
  reading whose free count or spans changed after its release is an error naming what moved. Its MEMORY line carries the total
  as `span_slack=`, and a `SUITE_MEMORY_DETAIL <id> <when> slack arena=...` line per arena; before
  its verdict it prints `SUITE_MEMORY_DETAIL <id> verdict free_short= span_slack_before=
  span_slack_after= counted_short=`, with the arena problem if any.
- The credit (`span_credit` in the runner, `span_slack_check` in the scorer) is, per arena,
  `min(slack growth, max(0, newly mapped spans * 512))`. A fresh span's unused pages are what the
  free count lost to mapping it whole, so they come off; a fall in slack (live bytes filling mapped
  spans) is credited in full, so it adds; blocks freed inside a span that stays mapped give back no
  frame, so they earn no credit against a leak elsewhere. With no span newly mapped, the counted
  shortfall is at least the free count's. Within one arena that maps a span between the readings,
  frees in its other spans can still offset bytes in the new one; telling them apart needs each
  span's bytes in the stamp.
- `scripts/suite-verdict.py` recomputes it: each row's slack from its spans and bytes, each side's
  rows against its `span_slack`, the same arenas on both sides, the credit, the per-arena bound read
  from `SPAN_SLACK_GROWTH_LIMIT_PAGES`, and the verdict from the counted shortfall. A record whose
  MEMORY lines carry `span_slack` fails a caller that gives no slack rows; `memory_details` gives a
  caller them, and the GT710 tools (core producer, BreenGL, resources, step capture) pass the rows
  from their serial. GT710's BreenGL failure-reason exception checks `span_slack` apart from the
  frame owners, raises on a slack problem, and takes its residual from the counted shortfall.
  `scripts/screen-proof-acceptance.py`'s R240 memory check counts the same way.

Class T (DEV-124(2)):
1. The commit that changed the observation: 4f91621ad (E1-9) put kernel heap blocks above a page in
   2 MiB span arenas, each span mapped whole from frames MemFree counts. Before it the heap was a fixed
   carve-out (at b31413d1c `other` held 130 pages before and after each suite).
2. The new count is exact: slack is computed from the arena's own span count and block bytes under its
   lock, at the release the reading counts, and the scorer recomputes it from the printed spans and
   bytes. A live block counts `ceil` of its bytes, header included, so the count takes off at most
   the mapped pages no block holds.
3. Why counting mapped spans no longer measures leaks: a span is 512 pages whatever it holds. A suite
   whose long-lived blocks land on a CPU whose arena held no span at the before reading maps one, so
   processes read 527 short at f071b36f4 for 6 KiB live; and a leak that fills a span already mapped
   moves no free page at all (the review's 510 pages in a kept span). Counting bytes fails the second
   and passes the first.

Checks (`tests/suite_memory_span_slack_test.py`, the production runner against fixture proc files and
the production scorer against the runner's records): a 49-page live leak fails; 6 KiB live in a span
mapped after the before reading passes; the review's 510-page live leak in a kept span fails, both
with the span kept through the before reading and with op 6 having given it back; one arena's slack
growing by two spans fails, and the scorer names the arena. Red at 24e5d8b17: the runner read "6 KiB
live in a new span failed the reading" and the scorer failed four cases.

Checks added for the review of e2542277f, each committed before its fix:
- 49 pages allocated from a fresh span between the after reading's second stamp and its free count
  fail at 51 counted (c18e20bec; red at e2542277f, PASS at 2 short). The fixture kernel now prints
  the stamp op 6 took, not the arenas' live shape.
- A page freed inside a span mapped on both sides offsets no 49-page leak outside the spans: the
  runner and the scorer fail it at 49 counted (db1c28fbb; red at eb2769bdb, PASS at 48).
- GT710's BreenGL exception keeps its accounted result (2 reason pages, 47 residual) with valid slack
  rows on both samples, and a producer PASS whose arena 0 slack grew 1,019 pages fails naming the arena
  (f62430159; red at 04c567d75, the owner-key check raised and the PASS was accepted).
- The slack-row check starts from a raw-pass control and asserts the row-specific reasons, and 49 live
  pages inside a span mapped on both sides fail while 48 pass (b7e985f76; test-only, red against
  24e5d8b17's scorer).

Checks added for the review of 03982e437, each committed before its fix:
- A worker's span mapped after each of the before reading's releases and given back by the next one
  hides no 49-page leak: the reading counts 49 and fails (03047ae9b; red at 03982e437, PASS with
  `free_before` 512 pages low).
- GT710's BreenGL exception takes its residual from the counted shortfall: with arena 0's live bytes
  grown 2 pages inside its mapped span (span credit -2), a 49-page loss less 2 reason pages is 49
  residual and raises (ab4c5041f; test-only, red with the residual's old `loss - pages`, which accepts
  it as 47).

Checks added for the review of f498c4d71, committed before the fix (2b0891f60, red at 3f341df71):
`tests/span_release_interleaving_test.py` compiles large.rs's span map, unmap, drain, release and
`write_stats` against stand-in frames, windows and one arena, and runs two host threads through each
two-switch schedule at the stand-ins and large.rs's atomics. A record the runner would accept must
carry the free count its own release measured, and that count, the frames outside spans and 512 per
stamped span must add up to the model's 100,000 frames.
- A span map straddling a release left 512 frames outside the stamps ("account for 99488 of 100000
  frames"): `map_span` took the frames before it counted the span, and the arena adopted it later.
- A span unmap straddling a release did the same: `unmap_span` counted the span before its frames
  went back.
- Two overlapping releases published epoch 2's arena rows with a free count of 99,488 that only epoch
  1 measured (epoch 2 measured 99,481).
- 7.2's drain against a release passes on the old code, because the drain holds the arena lock through
  its unmap; it stays as a control, with a release run alone before and after each operation.

The fix (c65d14fc3) holds a `SpanOp` from before a span's first frame or arena change to after its
last: around `span_allocate`'s map and adopt, from inside `span_free`'s arena lock hold through its
unmap, and around `try_unmap_kept`. A release is complete only when the begun and ended counts were
equal at its start and the begun count grew by its own unmaps alone before its free count. A
`ReleaseTurn` lets one release run at a time.

The boot gate at ef485d47d (DEV-149(2)): the ARM64 console suite ran 88 of 88 cases, and both
readings scored ERROR, "the free count or the span arenas changed after the reading's release
after 5038 ms".
- Cause, from the code: `settled` held a reading still only when three complete releases in a row
  stamped each of its 5 arenas alike, `used_bytes` and slack included (`now.arenas == last.arenas`, then
  `stamp_holds`). Bytes inside a mapped span move no frame, and kernel threads that run through a
  suite allocate and free there between releases: the console's render thread sleeps 20 ms
  between drawing passes and rebuilds its panel model up to four times a second (`refresh_panel`,
  `kernel/src/console/mod.rs`). So on a live system the stamps rarely match three times running.
  In DEV-147(2)'s boot of processes, breengel and gui-apps at 0a18839c5 they did, each reading
  within 102 to 403 ms.
- The serial's after detail does not show which field moved. Its live `span_arena_1` row reads
  38,216 bytes against the stamp's 29,856. The difference, 8,360 bytes, is the detail reader's own
  `/proc/breenix/kmem` buffer: (3 + `STATS_LINES` 84) × 96 bytes plus an 8-byte block header, live
  while that row is written. The runner's error now names what moved: the free count, an arena's
  spans, or a closing release that was not complete.
- Check 0b5f81c56, `tests/suite_memory_live_settle_test.py`: the production reader, settle loop and
  verdict against a fixture kernel whose live allocator holds an 8,360-byte block in arena 1's
  mapped span at alternate releases. Both readings must settle before the wait ends, a suite that
  left no memory passes, and 49 frames outside the spans or 49 live pages in arena 0's mapped span
  fail beside it. Two controls still end the wait in an error: a span mapped at alternate releases
  with the free count held still, and a free count one page apart at alternate releases. Red at
  b81b0c844 (the runner as at ef485d47d), with the gate's own message.
- The fix (526d85dbc: `libs/libbreenix/src/suite_memory.rs`, and the rule in
  `docs/suites/README.md`): the settle compares, between its two releases and against the closing
  one, the free count and each arena's spans, which is what the free count can see. It no longer compares bytes inside a mapped span. The reading takes the
  closing release's stamps. Each complete release records its free count and stamps as one state.
  Equal free counts and spans mean no frame moved between the two releases. So the closing stamps
  describe the reading's free count, and they include a block allocated from a mapped span after
  the reading's own release; the review of e2542277f's 51-page case still counts 51.
- Mutation check: with the spans comparison removed, the flapping-span control is red; with the
  reading keeping its own release's stamps, `suite_memory_span_slack_test`'s "49 pages between
  the stamp and the free count" is red at 2 short.
- What it keeps. The verdict, op 6 and the kernel's release are unchanged, so a span map or unmap
  straddling a release still makes it incomplete (EAGAIN). Overlapping releases still cannot pair
  one's free count with another's epoch. The verdict's leak cases still fail, and the wait still
  ends at `SETTLE_MS`.
- An allocation still growing inside a mapped span when the free count and spans have held still
  is counted as far as the closing release saw it, as the free count reads a frame allocation that
  pauses for one 100 ms step.

The review of dbb163603 (Major): a real 49-page leak in the live allocator's own arena passed.
- Cause, from the code: both readings counted their closing release's stamps. The fixture's
  allocator holds its 8,360-byte block at alternate releases, so it is present at the before
  reading's closing release (its third) and absent at the after reading's (its sixth). Arena 1's
  used pages then read 3 more at before than the suite left them, and 49 leaked pages there
  counted as 46 against the 48-page allowance. 526d85dbc had recorded this as an accepted limit.
- Check 8a8ccea2b: the live-settle fixture's "49 span pages in its own arena" scenario. Red at
  dbb163603 with `reclaimed=PASS free_before=97952 free_after=97952 allowance=48`.
- The fix (`libs/libbreenix/src/suite_memory.rs`, and the rule in `docs/suites/README.md`): a
  reading keeps, beside its closing stamps, a floor, which is each arena's stamp with the fewest
  block bytes among the releases it held still across (`hold`). Each of those releases recorded the
  reading's free count and the same spans, so each describes that free count. The verdict counts
  the before reading at its floor and the after reading at its closing stamps (`Sample::counted`),
  and the before side's detail rows and `span_slack` print the floor, so
  `scripts/suite-verdict.py` recomputes the same figures unchanged. The floor only lowers the
  before side's bytes, so against the closing stamps it can only add to the counted shortfall.
  The after reading keeps its closing stamps because the review of e2542277f's 51-page case
  allocates after the after reading's own release.
- What stays as DEV-146(2)(b) ruled it: the check measures each arena's net live bytes. A block
  held at the before reading's 2 or 3 releases and absent at the after reading's is a fall in
  those bytes, which the runner cannot tell apart from a block the suite freed in that arena, so
  it still offsets the arena's own bytes; telling them apart needs per-allocation ownership in the
  stamp, a data-structure change. A free inside a mapped span still earns no credit against frames
  outside the spans or against another arena.

Acceptance boot (DEV-144(2)(b)), one ARM64 QEMU boot of processes, breengel and gui-apps at
fd30936b3, 9:01-9:07 AM ET, Dec 1. The 9737460cb figures are recounted the same way from its
`span_arena_<arena>` detail rows (spans and used bytes, the live rows):

| head | count | processes | breengel | gui-apps |
|---|---|---|---|---|
| 9737460cb | free pages (its verdict) | 27 | 76 | 53 |
| 9737460cb | span bytes, total slack growth (recounted) | 50 | 112 | 89 |
| 9737460cb | span bytes, per-arena credit (recounted) | 50 | 125 | 89 |
| fd30936b3 | free pages | 27 | 42 | 58 |
| fd30936b3 | span bytes, total slack growth (its verdict) | 34 PASS | 79 FAIL | 93 FAIL |
| fd30936b3 | span bytes, per-arena credit (recounted) | 34 PASS | 86 FAIL | 98 FAIL |

The per-arena rows are recounted from the same serials, with no new boot (`review3/recount.py`):
fd30936b3 from its slack rows, 9737460cb from its live `span_arena_<arena>` rows (fd30936b3's live
rows give 37, 88 and 97). DEV-145(3) restated the bars as 112 and 89 in the total-growth count and
accepted A1 at 79 and 93. In the per-arena count, the same boots read breengel 86 against 125 and
gui-apps 98 against 89: gui-apps is 9 pages over, of which blogd's extra growth is 8 (16 user pages
against 8). Its span side reads 39 to 40 pages against 36, because arena 2 freed 5 pages that the
total-growth count credited and the per-arena count does not (at 9737460cb no arena freed), and
`other` reads 36 against 39.

- processes passes. No span was mapped between its readings on any arena (each arena held one span
  at both); live span bytes grew 7 pages net.
- breengel improved on both counts. Its live span bytes grew 37 pages (arena 0 +27, arenas 2 and 3
  +7 and +10, arena 1 -7), which the free count could not see because those spans were mapped at
  both readings; `other` +37 is the slab pages left for A3. Its capture-across-destroy case still
  fails (A3).
- gui-apps is 4 to 5 pages worse on either count. Its kernel side improved (`other` +36 against +39,
  span bytes 35 against 36) and smbfsd grew 1 page each against 3 and 1, but blogd grew 16 user pages
  (34 to 50) against 8. blogd is item A4's; this boot does not show why its high-water mark grew
  more. Its 74 cases pass; its `ERROR runner exited code 1` is the runner's exit status after the
  failed memory case, as at 9737460cb.
- The bar in DEV-144(2)(b) is in free pages at 9737460cb; DEV-145(3) restated it in the total-growth
  count and accepted. The per-arena credit changes the figures above, so whether gui-apps' 98 against
  89 (blogd's 8 pages and 1 more) still meets that acceptance is the coordinator's ruling.

Deviations (DEV-39(2)):
- The slack is taken at op 6's release, not when `/proc/breenix/kmem` is read, because the reader's
  buffer is itself a span block (above); op 6's interface is unchanged and no op is added.
- The MEMORY verdict line keeps its format, because a dozen scorers anchor on it; the slack travels on
  the MEMORY before and after lines (`span_slack=`, which their field pattern already admits) and in
  the detail lines.
- The credit is per arena, its slack growth but no more than the span pages it newly mapped, not the
  growth in total slack DEV-144(2)(a) wrote, because a free inside a span that stays mapped gives back
  no frame and the total let it offset a 49-page leak elsewhere (the review of e2542277f), against the
  same ruling's requirement that a real leak of the same size still fails.
- The reading's free count is MemFree's figure as op 6's release recorded it with the stamps, not
  `/proc/meminfo` read after the release, because a span mapped after one release and given back by
  the next moved MemFree without moving either stamp and hid a 49-page leak (the review of
  03982e437). The figure is the same (`MemoryStats::free_kb` serves both), op 6's interface is
  unchanged, and the frame owners are still read from `/proc/breenix/frames` after the release, as
  they were read after MemFree before.
- A release's completeness counts span operations begun and ended (`SpanOp`) instead of comparing
  `SPANS_MAPPED` and `SPANS_UNMAPPED`, because those counters move at one point inside a map or unmap
  while its frames and the arena move at others (the review of f498c4d71); the two counters stay as
  `/proc/breenix/kmem` rows.
- A second reading release that finds one running returns EAGAIN at once (`ReleaseTurn`, one
  compare-exchange and no wait, so it adds no lock-order edge), because two releases interleaving
  their stores could publish one's free count under the other's epoch (the review of f498c4d71); op
  6's interface is unchanged and the runner already retries EAGAIN.
- The settle's stillness compares the free count and each arena's spans, not its bytes or slack,
  and the reading takes the closing release's stamps rather than its own release's (DEV-149(2)),
  because bytes inside a mapped span move no frame, and live kernel allocators kept the console
  suite's readings from ever holding still; the kernel, op 6, the record format and the verdict are
  unchanged.
- The verdict counts the before reading at each arena's fewest block bytes among the releases it
  held still across, and the after reading at its closing release (the review of dbb163603),
  because a live allocator's block held at the before reading's closing release offset a leak in
  its own arena; the record format, the host scorer, op 6 and the kernel are unchanged.

#### #3369: a published deadline needs no allocation (DEV-110(2); DEV-39(2))

Issue #3369 was filed at 8faaf018e. There, `Completion::sleep` published `BlockedOnIO` with a
deadline, and both block paths pushed it into a growable `BinaryHeap` with an infallible push. E1-13
(#3371, DEV-94(2)) has since put the deadline's storage in room reserved before the command exists:

- `Scheduler::reserve_admission_capacity` reserves one entry per listed or reserved thread in each
  of the MAX_CPUS `DeadlineHeap`s, under the whole scheduler. `reserve_admission` returns its refusal
  as `ENOMEM` or `EAGAIN` at fork, clone and spawn, before the thread is published.
- A thread has at most one live deadline. A push into a full heap first drops, in place, the entries
  that no longer time out a wait, and any repeats (`DeadlineHeap::compact`). Room for the new entry is
  then left, so a push into a full heap does not allocate.

The 5 producers that push into these heaps, each through `push_deadline` on its path:

- the whole-scheduler path (`scheduler.rs`): `block_current_for_timer`, `block_current_for_io_publish`
  (ARM64's waitqueue waits, and through `block_current_for_io_with_timeout` an I/O wait taken when
  `with_current` has no run-queue lock) and `block_current_for_compositor`;
- a CPU's run-queue lock (`rq::block_current`): `Block::Timer` and `Block::Io`, which take the
  `with_current` waits once the run-queue locks are live. That covers `Completion::sleep` for AHCI,
  VirtIO block and NVMe, nanosleep, sigtimedwait and the kernel threads' timed sleeps.

Interval and POSIX timers keep their own reserved list and fixed table. The fine-deadline tables
(`request_wakeup`, `ClockEvent::request`) are fixed arrays that report a full table.

Reading those producers found one defect in E1-13's mechanism. A compaction drops the entry of a wait
a wake ended, and the thread's `timer_pop` record still says that entry is armed. A sleep stopped and
continued at the same deadline skips its push when the record says armed.
`rq::block_current` also checks that this CPU's heap holds the entry, but
`Scheduler::block_current_for_timer` did not, so after a compaction its sleep had no entry and its
deadline did not expire. The fix adds `DeadlineHeap::holds`, which both deciders and
`DeadlineHeap::push` use, and the whole-scheduler path checks this CPU's heap as the run-queue path
does. That path takes timed sleeps before the run-queue locks are live, and from callers that hold the
whole scheduler (the `boot_tests` and `coreproof` drivers), so the defect was latent. Timeout, wake and
DMA custody are unchanged, and no lock is added.

Deviations, one sentence of reason each:

- The mechanism is E1-13's admission reservation, DEV-110(2)'s first option, and no new structure is
  added, because that reservation is made before the thread exists, which is before any of its
  commands are submitted, and it covers the 5 producers above, not only block completion.
- The check for growth under refusal is green on the parent, because E1-13 already closed that path;
  the check that is red on the parent is the re-arm defect above.
- The inventory rows for `push_deadline` in `scheduler.rs` and `rq.rs`, and for `DeadlineHeap::push`,
  were already converted by E1-13. They stay converted, and `DeadlineHeap::holds` does not allocate.
- The review of PR #3386 found a hole in E1-13's x86_64 mechanism, also present on the parent. It is
  closed here in the existing structure because it needs only a different order, not a new lock or
  interface. The boot form `scheduler::spawn` published into `SPAWNED` with no reserved room (init
  takes this form from console start). `rq::reclaim`, the idle loop's pass, then spliced the thread
  holding the scheduler-wide lock alone, and `reserve_admission_capacity` grew the MAX_CPUS ready
  queues and timer heaps without those CPUs' run-queue locks, while another CPU could be pushing a
  block wait's deadline into its own heap. A refusal there also stopped the kernel. Now the boot form
  reserves its room under the whole scheduler before it publishes (`reserve_room`, which
  `reserve_admission` also uses). The splice admits only counted room (`Scheduler::admit_reserved`),
  so the inventory's `converted` status for `push_deadline` holds on x86_64 as well. The boot form
  still stops the kernel on a refusal, now under the whole scheduler before publication (plan 7.4).

Checks:

- `kmem-host-tests deadline_heap a_command_in_flight_publishes_its_deadline_with_memory_refused` is
  #3369's acceptance check. It drives the production `DeadlineHeap` with the test thread's allocator
  returning null. It fills a heap reserved for 8 threads with entries of ended waits, so that a push
  would have to grow it. A block waiter then publishes its deadline with its command in flight, while
  64 other waits compact the heap around it. With the completion arriving, the command retires and is
  not timed out. With no completion, the expiry pass at its deadline times it out. In both cases the
  allocator counts 0 attempts, and the heap's capacity and buffer do not change. It passes on the
  parent. Made to allocate in its compaction, it aborts.
  claim-lint:ok: the abort is a scratch edit of deadline_heap.rs's compact run once and reverted, recorded in this PR's body.
- Red on the parent: `e1_13_lifecycle a_rearmed_timed_wait_counts_its_entry_only_while_the_heap_holds_it`
  (fails on `scheduler.rs`'s `block_current_for_timer`), and `deadline_heap
  a_rearmed_sleep_keeps_its_deadline_after_a_compaction`, which does not compile without
  `DeadlineHeap::holds`. The model test stops a sleep and lets another thread's push compact the full
  heap, which drops the sleep's entry. The re-armed sleep then pushes again, and the expiry ends it at
  its deadline.
- Red on 158e10458: `e1_13_lifecycle x86_spawned_threads_are_published_with_reserved_room`. It fails
  on the boot form's `spawn_x86(thread, AdmissionRoom::unreserved(), ...)`. It also requires that the
  boot form reserve before it publishes, and that `splice_spawned` admit only through
  `admit_reserved`, which refuses uncounted room and does not reserve.

No boot (DEV-30). The workflow's boot gate boots the head before merge (DEV-101(3)).

### E1-21: the compile-time end state

- Change:
  - replace or wrap `crossbeam-queue`, `futures-util` and `gpu-abi`'s infallible `alloc` uses;
  - pass `--cfg no_global_oom_handling` to the kernel's `alloc` build on both architectures;
  - delete the textual guards.
- Tests:
  - Check first: the kernel build with the cfg fails while any infallible use remains, which is red; it
    passes once no such use is left.
  - No runtime change, so no boot.
- Rows: no row expected to move.

## 12. Tests

- The allocator algorithms are pure modules, tested in one new crate, `tools/kmem-host-tests`. It includes
  them by `#[path]`, as `tools/heap-host-tests` includes `heap_index.rs`. The crate gets a line in
  `docs/host-tests.md`.
- Determinism:
  - random workloads use fixed seeds printed in the test name;
  - multi-CPU tests simulate CPUs as explicit parameters under a fixed schedule;
  - there are no threads, no timing and no retries.
- Each test checks behaviour that could plausibly break: lease refusal, conservation, coalescing,
  fragmentation, drain, flush before free, the OOM path and region limits. There is no test of a constant
  or of a struct's size.
- Check first: each PR's first commit is its tests, failing on the old code as named in section 11. The
  change follows. Where the old code has no pure form to test against, the first commit also extracts it
  unchanged, so the red result is the old behaviour's and not a stub's.
- Boots: E1-1 uses one Parallels boot (DEV-39). E1-2, E1-3, E1-5, E1-8, E1-9 and E1-10 each need one ARM64 QEMU boot of the standard boot script,
  for the reason given in each PR, and only for the cases named. The other PRs need no boot. No PR runs an
  effort's suites (DEV-30).
- The ARM64 QEMU boot script does not run `parallels-loader` (1.5). So the loader-to-kernel boundary is
  tested on the host: the loader's post-exit sequence runs over a fake firmware table, and the kernel's
  decoder reads the bytes it produced (E1-1).
  A QEMU boot is not evidence for it.
- Kernel `boot_tests` that assume the old allocator are rewritten in the PR that removes what they test:
  `frame_allocator_tests.rs`, `retire_with_free_list_contended` and `free_list_len_for_gate`. They are
  not weakened to pass. Each rewrite tests the same property of the new structure, or is removed with the
  structure when the property no longer exists. `LostContended` is one; it cannot happen any more.

## 13. bbench rows (DEV-31)

- The kernel rows E1 can move are `memory.anonymous-touch`, `memory.driver-mmap`, `memory.driver-touch`,
  `memory.driver-map-touch` and `process.fork-exec`.
- Two rows are controls that E1 should not move:
  - `memory.copy-bytes` (already at parity on QEMU);
  - `process.getpid` (no allocation).
- The `memory.malloc-*` rows measure libc (E7).

The QEMU rig's last pair of series, 731f1d00, recorded 2026-11-27 22:49 UTC (5:49 PM ET), 4 vCPUs and
512 MiB, with medians from 5 samples each:

| Row | Breenix | Linux | Breenix/Linux | Expected to move in |
|---|---|---|---|---|
| `memory.anonymous-touch` | 0.0795 s | 0.0309 s | 2.57 | E1-3, E1-8 |
| `memory.driver-mmap` | 0.171 s | 1.09 µs | about 158,000 | E1-3, E1-8, E1-9 (a small part; the rest is E2 and E3) |
| `memory.driver-touch` | 5.17 ms | 1.34 ms | 3.87 | E1-8 |
| `memory.driver-map-touch` | 0.176 s | 1.34 ms | about 132 | as driver-mmap |
| `process.fork-exec` | 2.53 ms | 0.218 ms | 11.6 | E1-3, E1-6, E1-8, E1-9, E1-10 |
| `memory.copy-bytes` | 18.8 ms | 18.3 ms | 1.03 | control |
| `process.getpid` | 455 ms | 109 ms | 4.19 | control |

The predictions are directions, not numbers. The coordinator records a QEMU series before and after each
PR (DEV-31(3)), and the ratio is the judgement.

- E1 removes allocator work from these rows. It does not remove the larger parts:
  - the anonymous fault's two PROCESS_MANAGER acquisitions and `find_process_by_cr3` (E2 and E8);
  - driver-mmap's eager whole-file populate (E2 and E3);
  - fork's full address-space copy (E8).
- So E1 is not expected to reach parity on any row. A row named here that does not move after its PR is a
  finding: it means the allocator was not the cost this design assumes, and it is reported with the
  series, not explained away.

On the R240, the batched flash after E1-9 is followed by one R240 series (DEV-31(2)). The 8 GiB box is
where metadata leaving the heap matters most (section 1.1).

## 14. Risks and questions for the coordinator

1. x86 early boot is checked only on the R240. E1-3, E1-8, E1-9 and E1-10 change x86 boot memory order, and
   lanes have no x86 QEMU. Recommendation: batch those PRs' x86 check into one coordinator flash after
   E1-9. That is DEV-31(2)'s rule. Once DEV-32 and DEV-33's one-reboot flash with try-once rollback is in
   service (#3247), a bad kernel falls back by itself.
2. x86 kernel unmaps use the NMI shootdown until E9. Section 6.5 batches them, and spans shrink with
   hysteresis, so they are rare. A workload that frees large vmap buffers at a high rate pays an NMI round
   per 16 MiB, which is the cost to watch in E1-9's series.
3. No interim DMA source. Heap retirement (E1-9) waits for the buddy and `dma::alloc` with address limits
   (E1-8), because the frontier's contiguous runs have no address limit. The cost is that the largest
   PR, E1-8, lands before the fixed heap is retired. E1-6's slab caches still take most allocations by
   count off the heap's global lock first.
4. `BTreeMap` has no fallible insert in `alloc`. The 67 `BTreeMap::new` sites move to a slab-backed ordered
   map with `try_insert`. That map is new code, and gets its own host tests in the first conversion PR that
   needs it.
5. The scale of E1-11..E1-20. The pattern counts in 7.4 include tests and boot code. The real runtime count
   is known once E1-4's inventory (`docs/plans/e1-oom-inventory.json`) lists each site with its owner. If
   one subsystem's PR would be too large to review, it splits by module with the same guard. The
   inventory's converted rows say which part is done.
6. The 32-byte `FrameMeta` costs 0.78% of RAM, against today's 12 bytes plus 8 bytes of free-list
   capacity. That buys O(1) buddy links, the slab back-pointer, and no heap dependency. E3 may grow it to
   64 bytes (5.7).
7. No step in this plan changes BreenFS's on-disk format, or anything under `compiler/` or
   `src/llvm-project`.
8. The UEFI handoff runs only on Parallels and VMware. E1-1's host tests settle the byte boundary: layout,
   stride, validation, versions and release order. They cannot settle two firmware effects: that real
   firmware describes the pool buffer with its own type, and that the MMU walks the loader's buffer
   entries as the host walker does.
   - DEV-39(3) resolves the earlier testing question with one final-head Parallels boot. The VMware
     firmware and MMU remain covered by the program's final run.
9. Version skew. `scripts/parallels/build-efi.sh` builds the loader with the kernel from one tree, so a
   fresh image pairs matching versions. Skew comes only from an older disk image, or a loader
   built from another tree.
   - A v7 loader with a newer kernel boots with at most 32 ranges, and the boot line says so (4.5.3).
   - A v8 loader with an older kernel is refused by the loader, before it exits boot services.
   - v7 acceptance in the kernel stays until the coordinator retires it.
10. Reclaiming boot-services and loader memory after device reset (2.2) is not in E1, and no effort owns
    it. The complete map makes it possible. On a VM whose firmware keeps large boot-services ranges, it is
    RAM the kernel does not use. Recommendation: record it for E3's reclaim work rather than open anything
    now.
