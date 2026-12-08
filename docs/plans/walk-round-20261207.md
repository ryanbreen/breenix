# disk.walk in the headline round (DEV-304(3))

#3613's paired run moved Breenix disk.walk from 2.146 to 1.723 (paired ratio). The all-rows
headline hl-main-6070a2b14-20261207-c then measured 2.482, close to the 2.511 of
hl-main-e7a5fbbc3-20261207-b. This round asked what the headline's earlier rows leave behind
that #3613's three-row run did not reproduce.

## Attribution

Sittings 1 to 4 booted the profile kernel alone (the profile rig, in the paired rig's round
order) and read its per-syscall tallies and its per-operation BreenFS tallies (node reads per
getdents64 call, inode-edit time per unlink). Sittings 5 and 6 ran the rig's paired mode with
the headline's settings (round size 12, Linux leading odd pairs), one pair each.

1. **The round's order does not reproduce the headline's walk.** At the headline's own stamped
   tree (6070a2b14), one paired full round in headline order measured walk 2.382 ms (paired
   ratio 1.961). The headline's own first pair measured 3.353 ms (2.704) on that build. In the
   same sitting, the headline's create (267.6 against 217.7 ms) and stat (8.43 against 6.47 ms)
   were also slower than tonight's, while its compute rows matched (aes-gcm-o3 6.16 against
   6.10 ms). At a0e9ae9c6, the full round's walk (2.367 ms, 1.890) was no slower than #3613's
   three-row order (2.786 ms, 2.233). The headline's walk figure belongs to that sitting, not
   to the rows before walk.
2. **What the round does leave behind: a deeper tree.** The compile and self-host rows write
   their target directories to `<sample>-artifacts` in the run data directory. bbench does not
   remove those with the sample directory, so they persist for the whole run. A prefill of
   40,000 files in 400 directories before the metadata rows, in #3613's order, reproduced the
   round's B-tree depth. Node reads per getdents64 call rose from 4.7 to 7.0 (the round's
   figure), and unlink inode-edit time from 10.8 to 15.0 us. Getdents64 time did not rise
   measurably: across 12 profile boots the walk median tracked the boot's own speed, read from
   close() time (0.24 us gave 2.5-3.1 ms, 0.29-0.31 us gave 3.5-3.9 ms). Unlink is the row
   the round raises: paired ratio 6.83 and 7.01 in round pairs, against 5.59 in tonight's
   three-row run and 5.62 in #3613's.
3. **Checkpoints are not involved.** The timed walk saw 0-1 commits per sample in both orders.
   Per-sample block counts matched between the headline and #3613's run (two flushes, about
   115 writes, about 5 misses), and no other thread ran inside the walk's timed windows.
4. **A cost the round's larger data directory adds: ancestry scans.** A dirfd- or
   cwd-relative pathname walk names each ancestor of its start directory
   (`namespace_walk::ancestry` calls `vfs::names::parent_name`), and `parent_name` found each
   name by reading the parent directory until it reached the child. bbench's cleanup removes
   each sample's tree with `unlinkat(dirfd, name)`, so each call reads the run data directory,
   which holds 62 artifact directories per pair in the round. Toggling 62 extra directories
   in the data directory raised cleanup unlinkat from 35.7 and 37.5 us to 39.7 and 42.4 us
   (two runs): about 70 ns per entry per relative call. bbench times the workload before it
   removes the directory, so this cost lands outside the walk's wall time.

## Change

`parent_name` keeps the name each scan found in a 64-slot hint table keyed by mount and inode.
A later call takes the hint only after a lookup of that name in the parent finds the same inode.
A directory has one name, so a lookup that finds it confirms the hint, and a rename or removal
that made it stale costs one scan, as before. Slots are taken with `try_lock`, so a contended
slot counts as no hint and callers do not wait on the table. The name is copied out under the slot's lock and allocated outside
it. Names over 255 bytes are not kept.

The change makes relative pathname walks independent of the size of each ancestor's parent
directory. It does not touch the timed loops of the four rows the brief measures (walk,
create, unlink, stat), which use absolute paths, so those rows are not expected to move.

Also on this branch:
- `tools/breenfs` check-cfg lists the `profile` feature (three unexpected-cfg warnings);
- the profile rig takes bcc's single sample, as the paired rig's first round does;
- the profile kernel's per-operation node-read tallies that the attribution used.

## Test

`parent_name_scans_a_parent_once_and_rescans_when_the_name_moves` (tools/vfs-host-tests)
counts the readdir calls `parent_name` makes on an ext2 fixture directory with 41 entries
over four calls. It expects 1, 0, 1 and 0. Between the second and third calls the directory
is renamed and another takes its old name, and the third call must return the new name.

Mutation: with the hint disabled, the second count is 1 and the test fails.

## Paired run

One sitting on 2026-12-08, 06:00-06:25 ET, at a 1-minute load of 3.4-4.0. It ran the full
default round in headline order: paired mode, 3 pairs of 12, each half with its own Linux run.
- Before: origin/main 71da810d7, in a detached worktree (run walkround-before-20261207).
- After: this branch at 7cf3bab6a (run walkround-after-20261207). The commits after it
  change only this document and doc comments in `kernel/src/fs/vfs/names.rs`.

Both trees were built on the PGO K5 pin RIG.md names. Each cell is the rig's paired median
(Breenix over Linux), with the exact 95% percentile-bootstrap interval of the median of the
3 per-pair round ratios. With 3 pairs, that interval is the range of the three ratios.

| Row | Before (3 of 3 pairs) | After (3 of 3 pairs) | Verdict |
|-----|-----------------------|----------------------|---------|
| disk.walk | 2.035 [1.832, 2.157] | 1.835 [1.690, 1.965] | no change |
| disk.create | 2.239 [2.197, 2.406] | 2.492 [2.315, 2.556] | no change |
| disk.unlink | 1.390 [1.368, 1.478] | 1.561 [1.398, 1.638] | no change |
| disk.stat | 1.364 [1.321, 1.397] | 1.314 [1.271, 1.475] | no change |

The intervals overlap in 4 of 4 rows, so no row moved. That matches the prediction written
before the sitting: the change does not touch these rows' timed loops. Main's #3618 (the
BreenFS front end), merged during this round, is in both halves. Both halves' unlink ratios
(1.37-1.64) sit far below the 6.83 and 7.01 that the round pairs of sittings 5 and 6 measured
(at a0e9ae9c6 and 6070a2b14). The next headline therefore measures a different filesystem from the one this
attribution profiled.

## Decision needed

The headline's walk (2.482) is not explained by its row order: the same order at the same
build measured 1.961 tonight. Re-running the headline is the operator's call.
