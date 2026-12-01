# gui-apps memory/reclaimed: sockets, GPU core tables and blogd (DEV-144(2)(b), A4)

gui-apps' `memory/reclaimed` failed in phase 2's second pass, 583 pages short, 512 of them one span
arena's kept empty span, which #3426 (A1) handles. At #3426's acceptance boots the
remainder was 89 to 100 pages in the per-arena count (DEV-146(2)(c), DEV-147(2)). DEV-144(2)(b)
named three causes for this item, from #3426's census2 boot
(`~/Library/Caches/fastr-rollout/2026-12-01/heapmem/census2-boot`, diffed with `census_diff.py`):

- six accepted TCP connections still holding their stream buffers at the after-reading
  (`tcp_accept_socket`: 6 blocks of 2048 bytes and 6 of 1024);
- the GPU core's table growth: the backlog (40960 to 81920 bytes), the resources (59392 to
  118784), the contexts (20480 to 40960), the submissions (7168) and the processes (1408 to
  2816);
- blogd +8 user pages (34 to 42; 50 at fd30936b3), its high-water mark as the kernel log ring fills.

The allowance stays 48 pages. No process is excluded by name.

## 1. The accepted sockets

Who holds them: the TCP table, in TIME_WAIT. libcollab's host (`libs/libcollab/src/net.rs`)
accepts each peer's connection, and a Gus Kit case ends by stopping the apps. The host closes
first, so each of its accepted connections does the active close: FIN_WAIT1, FIN_WAIT2 once the
peer acknowledges the FIN, TIME_WAIT once the peer's FIN arrives. TIME_WAIT keeps the row for
`TIME_WAIT_MS` (60 s). The collaboration cases end about 20 s before gui-apps' after-reading
(the desktop cases take 755 + 10136 + 1277 + 4144 + 1396 + 2444 ms at 0a18839c5), so the rows are
still there. The suite sequence's reset waits for `/proc/net/tcp` to empty before the next suite;
the after-reading does not.

The row has to stay: RFC 9293 3.6.1 keeps a connection in TIME-WAIT for 2 MSL so that a late
segment of it cannot reach a new incarnation. Its stream buffers do not. accept reserves 64
send and 128 receive entries (`try_prepare_stream`); in FIN_WAIT2 and TIME_WAIT the peer has
acknowledged the FIN that follows the last byte sent, and once the owner has closed nobody reads
what was received.

Fix: `TcpConnection::release_finished_stream` drops both buffers when an orphan is in FIN_WAIT2 or
TIME_WAIT. It runs where an orphan reaches those states (FIN_WAIT1 to FIN_WAIT2,
`enter_time_wait`) and where the owner closes (`tcp_close_connection`). An owned connection keeps
its buffers, so unread data in TIME_WAIT stays readable until its owner closes. Both callers of
`Stream::push_reserved` reserve room first (`queue_tx`, and the receive path before
`publish_rx`), so an empty buffer takes any later segment as before.

Deviation (DEV-39(2)): the brief says to free the sockets at their owner. The rows stay for
TIME_WAIT as the RFC requires; what goes is the memory the owner's data needed.

Check: `tools/tcp-host-tests` `stream_release_checks`, 3 cases (owner closes first; owner shuts
down writing, reads the peer's last data in TIME_WAIT, then closes; simultaneous close through
CLOSING). Red at 69eafb0f0, each orphan holding (64, 128) entries.

## 2. The GPU core's tables

The core's tables (`gpu::rows::Rows`, a sorted `Vec`, and the backlog's `VecDeque`) grow to the
suite's peak and keep that capacity when their rows go. They are a bounded table held by design,
so DEV-141(3)'s choice is #3421's release rule: op 6 releases them before both readings, or
answers EAGAIN and the runner takes no reading.

Fix: `Core::release_spare`, called by op 6 through `gpu::release_table_spare` under the core
lock, before the slab release. Each of procs, contexts, resources, subs, syncs and done keeps
room for its rows (`Rows::release_spare`, an exact allocation and a move); the backlog keeps room
for its rows plus `retirement_slots`, the requests a resource's or context's retirement later
queues without reserving. A smaller allocation that fails leaves that table as it was and the
release incomplete.

Only these 7 tables: each of their 16 reservation sites (a `try_reserve` on one of them or a
`reserve_backlog` call, in kernel/src/gpu/mod.rs and display.rs) is used in the core-lock hold that
made it (`insert_resources`, `queue_sync`, the context creation, submission and display paths,
`background`), so with the lock held no reservation of them is outstanding. The 3 sync receipts a
retirement reserves are inserted in their reserving hold (`background_receipt`); the retirement
later uses only its backlog slot, which `retirement_slots` counts. claim-lint:ok: 16 of 16 sites
read at 08bece2ce. A process's handle tables
(`Proc::resources`, `Proc::contexts`) are reserved in one hold (`reserve_handle`, context
creation) and filled in a later one, and a context's fence tables likewise, so they keep their
capacity; shrinking them could take back a reserved slot.

A3 (#3433) tried shrinking on removal with a quarter-full hysteresis (14fa41462) and reverted it:
on main a freed span block's pages stay mapped, so under free-page counting it returned no frame.
Under #3426's count of span bytes, the per-arena slack credit counts an arena's live bytes, and an
exact capacity at both readings makes those bytes equal when the rows are.

Recorded limit: the exact allocation lands in the span arena of the CPU op 6 runs on. When a
suite's two readings run their release on different CPUs, the tables' bytes move between arenas,
and #3426's per-arena count credits no arena for the bytes that left it. That is no more than the
tables' exact size. Without the release the same move happens at a peak's size, wherever the
growth reallocated them (at 0a18839c5 gui-apps' arena slack moved -37, -10 and +13 pages). Fixing
the arena a table is placed in would change the heap's allocation interface, which is not this
item's (DEV-39(2)).

Check: `tests/gpu_core_table_release_test.py` compiles `rows.rs` unchanged and the core's
`release_spare` against a stand-in core: exact capacity after a 256-row peak, equal capacity for
equal rows whatever the peak, retirement slots that fit with allocation refused, and an
incomplete release on a failed allocation with the rows intact; plus op 6's call and its EAGAIN.
Red at a0cf52a5c.

## 3. blogd

blogd read `/proc/kmsg-sequence` with `fs::read_to_string` four times a second and decoded the hex
into a new `Vec`. The snapshot is two hex digits for each byte the 32 KiB ring holds, so the
pass's allocations followed the ring's fill, through Breenix libc's size classes up to 32 KiB and
then a mapping of its own. Class pages stay resident once touched, so blogd's resident set rose
with the ring; a reading taken in the middle of a pass also counted that pass's 64 KiB of text.

Fix, as #3426 did for smbfsd's I/O buffers: `KmsgSnapshot` holds one buffer of the longest
snapshot (an 80-byte header, two digits for each of `KMSG_RING_BYTES`, a newline), made resident
when blogd makes it at start, one volatile write per page. Each pass reads into it and decodes in
place (byte i is written at i, before its digits at first + 2i). The header is parsed without
allocating.

Deviations (DEV-39(2)):
- A snapshot longer than the ring is refused as invalid data, which blogd reports once and retries
  each pass. The buffer is fixed; `tests/blogd_snapshot_memory.rs` ties `KMSG_RING_BYTES` to
  `kernel/src/log_buffer.rs`'s `LOG_BUFFER_SIZE` so the two cannot drift apart unnoticed.
- `Lines`' output buffer and per-line strings are left as they were: their size follows a 4096-byte
  chunk's line count, not the ring's fill, and blogd's first pass at start already writes full
  chunks.

Check: `tests/blogd_snapshot_memory.rs` drives the production `KmsgSnapshot` under an allocator that
maps each block above 32 KiB on its own and leaves a fresh mapping unwritten, and reads residency
with `mincore`. Red at 438d276da (the move of blogd's read into libbreenix, with its allocations
unchanged). With `make_resident`'s call removed, the start check fails with 0 of 5 host pages
resident.

## Acceptance

One ARM64 QEMU boot at the final head running gui-apps, scored with
`scripts/suite-sequence.py score gui-apps <serial> --arch aarch64`: PASS, 74 of 74, memory/reclaimed
included. The boot's evidence and result are in the PR body.
