# fork/kill-heap: kills land in a held exec (DEV-141(2)(2))

Phase 2's second pass found `processes fork/kill-heap` failing on main cf1496f15 with "exec 1: the exec
finished before the kill in all 4 tries" (`~/Library/Caches/fastr-rollout/2026-12-01/phase2-report-2.md`,
failure 2). DEV-141(2)(2) accepted it as class T, provisionally, on the condition that the rewrite is
stricter than the old case. claim-lint:ok: the case's own message, from 1 of 1 phase 2 boots (Vigil 20261201T092616Z-qemu-69838).

## The three DEV-124(2) items

1. The commit that changed the observation: 2f446d125 ("Map exec images through the file cache", E3-3,
   #3304), with 89d4c651b and b7f144e8e (E3-6, file pages kept in a FileCache that outlives unmap and
   close). An exec of a resident image maps the cache's frames instead of copying each PT_LOAD through
   64 KiB reads.
2. The code showing the new behavior is correct: `exec_elf.rs` `load_image` takes the cache plan, then
   `populate` and `map_file`; `file_map.rs` `ExecImage::populate` says a second exec of a resident image
   finds its pages resident and does not read them. execve fixes the new image, not when or how its bytes
   are read. A kill that lands inside exec is not lost: exec keeps pending signals.
3. Why the old assertion no longer measures it: the case lengthened exec by padding its helper to 8 MiB
   and killed a child seen blocked, or still running 5 ms after its last byte before execve. The padded
   helper is written, read back and synced before any exec, and the first, unmeasured exec populates it,
   so later execs read 0 of its 2048 pages from the disk and end before the 5 ms mark. `kill_execs` returned at
   round 1 and its 256 KiB heap check did not run on main.

## The rewrite

- Test control op 7 `STALL_EXEC` (`docs/gui/breengel.md` section 21), root only, suite boots only, the
  new `test_control::LAST`. Its slot (`kernel/src/test_control/exec_stall.rs`) names one process. `ARM`
  arms a process ID; that process's next exec stalls in `ExecImage::populate`, after the run it populated
  is held, until a kill or a `RELEASE`. A kill fails the exec with EINTR, and `STATE` reports how the hold
  ended: 3 for a kill, 4 for a release, 5 when the process could not park. No other process stalls, and
  the point is one-shot.
- The breengel isolation probe and init's absence sweep already read `test_control::LAST` (#3421), so
  both now cover op 7. Section 21 lists op 7, and init's sweep text says 0 through 7.
- The case: for each child the parent arms op 7 for the child's process ID, then lets the child exec the
  helper. Once the kernel reports the exec held, the parent SIGKILLs the child, reaps it, and requires
  the kernel to report that the kill ended the hold. It keeps 16 kills, 4 tries and the 256 KiB heap slack.
  It also checks that the page-table frame count does not grow after deferred retirement drains, that
  a writer can open the private helper, and that its pages can be evicted with DONTNEED.
- The 8 MiB padding goes. `git grep` at 4368ed171 finds `padded_helper` only in the case, and
  `padded_elf` only in the case and in the host test that checked the padded copy
  (`tests/exec_segments.rs` `padded_exec_helper_reads_its_padding`), so `padded_elf.rs` and that test go
  with it. claim-lint:ok: git grep padded_helper and git grep padded_elf at 4368ed171.

## Why it is at least as strict as the old case

- The old case counted a kill as inside exec from /proc timing. The new one counts it only when the kernel
  reports that the kill ended the exec's hold, and fails otherwise.
- The old case's kills landed wherever the timing put them. The new one lands each kill while the exec
  holds its new page table, its admission and the claim on the image's populated pages, before it maps
  them.
- The count, the tries and the heap allowance are unchanged.

## Check

`tools/vfs-host-tests/tests/exec_stall.rs`, its own commit first, runs the production loader, the
production `ExecImage` population and the stall slot over the production BreenFS, with the kill
delivered while the exec is held (a fixed interleaving).

- A kill while held fails the exec with EINTR, is reported as ending the hold, and leaves the thread's
  kernel heap bytes and host frames where they were.
- A seeded leak, the population forgotten on the kill path, fails that check.
- Only the armed process is held, and a release lets its exec go on.
- The host image target substitutes the new page table and its ownership. The guest case drives
  `MappedElf::load` and `KernelImage`, and its frame check rejects even one extra page-table frame
  with heap usage inside the 256 KiB allowance. The comparison is covered by the focused host
  test in `exec_kill_recovery.rs`.

## Deviations (DEV-39(2))

- The deterministic host test shares `Headers::load_image`, `ExecImage` and BreenFS because the VFS
  host tests already compile them, and supplies the process ID, park, image target and page table
  used to force the interleaving.
- `STALL_EXEC`'s action and state constants are in `gpu_abi::stall_exec`, not inside `test_control`,
  because `tests/test_control_abi_test.py` reads each `u32` constant in `test_control` as an op.
- The point is in the cached path (`ExecImage::populate`), the path E3-3 made the case miss. An exec that
  copies its image (a file open for writing, or a layout the cache cannot map) is not held. The case then
  sees the helper exit 77 and tries again, within the 4 tries. The helper's PT_LOADs are page-congruent
  and it has no writer, so its exec takes the cached path.
- A held exec waits with no time bound, as the brief asks: a kill or a `RELEASE` ends it. `DISARM_ALL`
  does not release it, so its existing harness is unchanged. A child the case abandons is killed by
  `Child`'s drop, which ends the hold.
- The slot packs the process ID and state in one atomic word, so arming, holding and releasing are each
  one compare-and-swap, with no lock on the exec path.
- The review uses the page-table owner's count from `/proc/breenix/frames` because cache and slab
  movement can obscure changes to overall free memory, and uses a synced private helper so it can
  test write admission and the eviction of clean pages on the same inode the exec held.
