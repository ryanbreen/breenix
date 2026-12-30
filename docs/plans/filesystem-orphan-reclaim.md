# Filesystem suite orphan reclaim and memory accounting

DEV-213(3), #3496.

## Orphan reuse

The old fixture fsynced a clean directory twice after closing an orphan and
remounting. POSIX.1-2024 `unlink()` delays space release until the last reference
is gone. `fsync()` synchronizes the selected descriptor. BreenFS design §2.5
quarantines blocks released by generation G until checkpoint G+2. The existing
`fsync_seen` fast path returns for a durable, clean vnode without requesting a
checkpoint.

Under DEV-39(2), the fixture replaces the two clean fsyncs with two fsyncs of
deliberately changed directory permissions because each edit gives its fsync a
generation to publish. It drives the same metadata checkpoints before the
baseline, while the open descriptor still pins the orphan. Without that
step the host's newly formatted volume published both reuse checkpoints but
charged eight extra blocks to copy-on-write metadata in the net FREE comparison.
The measured generation must advance twice and the same 256 data blocks must
become available. The case still checks the unlinked name, the open descriptor's
contents and the name's absence after remount.

## Memory attribution

The origin/main capture from ledger line 729 showed +22 page-table frames,
+32 kernel-stack frames and +29 other frames in the MEMORY rows. The 89
counted pages include the existing signed span and slab corrections.
File-cache frames stayed at 419.

- `write/remount-reads-back` is the first case to mount a writable BreenFS
  volume. It starts the page daemon through `BreenFs::init_service`. The ext2
  root and the earlier read-only BreenFS mounts do not start it. `kthread_run`
  allocates one 128 KiB stack on ARM64. Closing the scratch volume stops the
  per-mount commit thread. The global daemon remains available to all mounts.
  The readahead worker has the same one-stack lifetime when a native cache
  read queues its first async window. Both start at boot since then, and the
  stamp counts the stacks of the services that start at their first use
  (`kthread::service`).
- Kernel window mappings in the writable cases, including the peak heap work
  in the ENOSPC cases, can allocate additional tables. `kva_map::map_range`
  shares each directory and leaf table by address. Unmap and its flush return
  mapped frames and virtual addresses, and retain intermediate tables for
  reuse. On a 512 MiB guest, the span, vmap and stack windows cover 1 GiB,
  2 GiB and 1 GiB respectively (`kva_window::WindowId::bytes`). A leaf table
  covers 2 MiB of virtual space, so the combined capacity is about 2,048
  leaf tables plus directories, or about 8 MiB of table memory. Retention
  tracks the virtual address ranges used over the boot. The main capture's
  final census shows 38 pages from the kernel window allocator. Its
  user-root receipt census reports `outstanding=0`. The saved capture has no
  before-side table-site breakdown, so the acceptance stamp measures both
  sides directly.
- The main capture shows slab pages moving from 85 to 107, the heap's frame
  count rising by 28, and unchanged vmap live bytes. Slab and span growth
  already have their own signed rules. The new credit excludes all backing
  frames, slab live bytes and other allocations.

The same settled release records free pages and cache residency. The runner
and the scorer cap positive KVA table credit at the net growth in `page_tables`
and combined worker credit at the net growth in `kernel_stacks`. Each worker
stamp must be 0 pages or one `KERNEL_STACK_PAGES` stack (32 pages in ARM64 and
x86-64 production suite boots). Under DEV-39(2), the stack cap rounds the
shared owner's growth down to whole stacks because each worker starts with
one complete stack. The allowance stays at 48 pages. The host oracle covers
the original 89-page reading shape, a separate 49-page leak beside the same
cache growth, and the owner-growth and single-stack bounds from DEV-215(3).
