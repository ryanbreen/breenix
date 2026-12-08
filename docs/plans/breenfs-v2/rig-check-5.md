# BreenFS v2 rig check 5 (DEV-307(4))

The rig measurement of fix 1 (671f52a20: setattr and a regular file's rename go through the front
end) and fix 2 (below: a tree edit is not charged the frozen generation's front-end debt), against
main. Rig check 4 (`rig-check-4.md`) left create at "no change" because of a tail of 4 samples in 24
at 18-27 us with a checkpoint writing during the creates. This check attributes that tail, fixes
it, and measures both fixes with 5 pairs.

## Attribution of the tail

Code first, then the simulator, which reproduces the tail (2-5 of 24 samples per sitting at 20-25
us, each with 120-170 ms of create wait).

1. **A simulator fault came first.** The overlapped engine handed the turn back to a foreground
   parked on the mount lock only at the worker's next device call, not at the worker's release.
   The worker's checkpoint preparation (apply-touches, drain-dirty, prepare-reap: about 126 ms
   with no device call) then counted as lock wait. The release is also observed before the
   unlock (`MountGuard::drop` runs before its `SleepGuard` field drops), so the hand-off is made
   at the worker's next event after the release. With that fixed (`tools/breenfs-sim` engine,
   its own commit), the tail stays and its wait moves out of the lock into
   `front_await_freeze`.
2. **What a tail create waits on.** The open generation's deferred list is at FRONT_MAX (16,384
   live changes and 0 cancelled at each of the 248 full-list waits of one sitting) while a small frozen generation (837-6,148 changes, 1.7-12.6 MB
   of dirty pages) is still publishing. Each file is two deferred changes (the create and the
   write's inode edit), so a sample's 10,000 files pass the list's bound unless a freeze moves
   it mid-sample. The create waits for publication events, about 248 times per tail sample,
   until the small generation installs and the full list freezes.
3. **Why a small generation was in flight.** Each small-files sample ends with bbench's `rmdir` of its
   directory, a tree-path edit, while the sample's second checkpoint N (about 16,000 changes,
   most of them unlinks) is frozen. The rmdir settles the front end first, which applies N's
   list to the open generation's scratch fork (`front_settled`, unrecorded: N's next view holds
   it already). `finish_metadata` then charges the rmdir with the fork's whole metadata debt,
   and the fork prices each of N's orphans at the per-orphan estimate (12 nodes per level), so
   the rmdir kept 591,000-1,575,000 blocks of grant: 72 blocks for each of N's changes. That debt
   is N's: N's publication does the work and N's grants carry it. Past about 13,500 changes it
   lifts the open generation's grants above half of free space (`open_grants_due`, about
   970,000 blocks on the rig image), which raises the publication request, and N's install is
   followed at once by a freeze of whatever the next sample has made so far. That small
   generation is the one in flight when the creates pass FRONT_REQUEST, and the list reaches
   FRONT_MAX behind it. A diagnostic that records which site raised the request showed
   `finish_metadata`'s (`open_grants_due`) on each small freeze, and the front end's
   FRONT_REQUEST on the others; a backtrace on each grant above 100,000 blocks showed the rmdir
   in 48 of 48 such grants (two sittings, one per sample).
4. **On the rig.** Rig check 4's tail samples (4, 21, 22 and 23) each have 93-677 device writes
   and 0-2 flushes during the create phase, the shape of a checkpoint that started at the turn of
   the sample; its fast samples with device writes (5, 10, 14, 24) have them in the unlink phase,
   the sample's own second checkpoint. The mount lock, journal space and the allocator are not
   the cause: the simulator's tail creates' mount-lock waits are those of the fast samples (9.6
   against 6.2 ms per sample), no journal-space request (`journal.wants_checkpoint`, `fits`) was
   raised, and no create was refused space. No profile sitting was taken: the simulator
   reproduces the tail and names the site.

## Fix 2

`MountState::front_materialize` measures the scratch fork's settled metadata debt before and
after applying N's frozen list, and counts the difference as reserved (`metadata_reserved`) and
as N's (`front_frozen_reserved`). When N's changes land (`front_landed`, after the install's
replay or with no replay), that share leaves the reserved count, so from then on the open
generation's own edits are charged what they owe on N's installed trees. A tree edit made while
N is frozen is charged its own debt only.

- Host test `a_tree_edit_is_not_charged_the_frozen_front_lists_debt`: 1,025 front-end unlinks
  frozen in N, an rmdir during N's preparation; the rmdir's grant must stay below one level of
  the per-orphan estimate for N's orphans, and N's share must be 0 once N lands. It fails on the
  old code (the rmdir kept the whole fork debt).
- Simulator, 4 alternating pairs of rig-shaped sittings (3 rounds of 8, host load 10.5-11):
  tail samples (create above 15 us) 13 of 96 before and 0 of 96 after; checkpoints per sample
  1.52 and 1.07; median create 9.36 and 8.80 us, unlink 4.38 and 4.09 us, stat 0.94 and 0.91 us.

## Method

- One sitting under the `breenix-bench-sitting` deploy lock, on the ARM64 QEMU rig
  (`userland/bbench/RIG.md`), after headline e releases it. It starts at a 1-minute load at or
  below 9, with no backup running, outside 2:00-2:20 AM ET, and between 11 PM and 6 AM ET only
  with the podcasts marker present.
- Before: origin/main in a detached worktree. After: this branch's head in a detached worktree.
  Both are built as rig check 4's halves were, with the toolchain inputs RIG.md names
  (`~/.local/share/breenix/toolchain`: the K5 PGO build, the K7 stage and the E6 toolchain), the
  K5 compiler, driver and `libc.so` checked against the K5 record's digests.
- Each half is one paired run with its own Linux guest: `--paired --count 5 --round-size 8
  --cases fsync,small-files` (DEV-307(4) asks for 5 pairs; RIG.md's default is also five).
- Rows: disk.create, disk.unlink and disk.stat (case `small-files`), and disk.fsync (case
  `fsync`). Each half reports the rig's paired median (Breenix over Linux per round, the median
  over the 5 rounds) and a 95% two-level bootstrap interval. A row moved only if the two halves'
  intervals do not overlap; otherwise it is "no change".
- Each series is recorded with `vigil-cli breenix bench record`.

## Predictions (written before the sitting)

The before half is main, which has neither fix: it carries rig check 4's slow group (another
process's setattr settling the deferred list under the mount lock, 19 of 24 samples at 7.2-16.8 us
in rig check 4's before half) and the checkpoint-overlap tail. The after half carries both fixes.
Rig check 4's after half (fix 1 only) read create 1.383 [1.328, 2.941], with 16 of 24 samples at
5.2-6.6 us, 4 at 7.5-9.0 us and the 4-sample tail at 18-27 us.

- **disk.create.** After half: no sample above 15 us in its 40 (the tail's mechanism is gone, and
  the simulator showed 0 of 96); at least 32 of 40 at or below 6.8 us; the remainder in the
  7.5-9 us group rig check 4 also showed, whose cause is not attributed. Paired median 1.25-1.50
  with the interval's upper end at or below 1.65. Before half: like rig check 4's before half,
  5-13 of 40 samples fast, paired median 2.0-2.9, the interval's low end 1.55-1.9. Predicted
  verdict: **moved down**, unless the before half draws more than about a third of its samples
  fast, which lowers its interval's low end into the after half's (rig check 3's before half
  reached 1.34-1.40 that way).
- **disk.unlink.** Fix 2 removes the stale checkpoint at the turn of the sample, not work in the
  unlink itself; fix 1 removes the setattr settles that landed in the unlink phase (4-6 of 24
  samples at 10-16 us, profile kernel). After half's paired median 0.80-0.95, before half's like
  rig check 4's (0.970 [0.800, 1.037]). Predicted verdict: no change.
- **disk.stat.** Unchanged path. Predicted: no change.
- **disk.fsync.** The fsync case makes no tree edit while a front-end list is frozen. Predicted:
  no change.

No row is predicted to move up.
