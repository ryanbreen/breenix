# BreenFS v2 rig check 10 (DEV-314(3))

Teardown's front end, by function. Closed PR #3643 put the walk tree's teardown plus sync at
376 ms of guest CPU over four vCPUs. Of that, 242.6 ms (about 24 us per entry) was the front
end: unlinkat less the deferred unlink edits it applies. This round breaks those milliseconds
down by stage, removes the largest stage, and measures the result.

## Attribution

One profile boot, in one hold of the lock, of the walk case on the instrumented kernel
88c690bbb (main 2804b2498 plus profile-only stage timers). A probe built from main's bbench
starts the profiler just before the teardown phase (the shared getdents64 loop's
`unlinkat(dirfd, name)` for each file, then `AT_REMOVEDIR` for each directory) and stops it
just after the sync. `/proc/stat` measured 404 ms busy over the four vCPUs (25, 378, 0, 1 ms)
and the window took 409.1 ms, 32.0 ms of it in sync. The sampled split matched `/proc/stat`
within 0.2%. unlinkat ran 10,106 times for 371.7 ms entry to exit (370.0 ms sampled CPU). The
stage timers add their own cost, which is why this busy total exceeds #3643's 376 ms.

Each stage timer charges the wall time between two marks on the calling thread. unlinkat
did not block here: its 371.7 ms entry to exit matches its 370.0 ms of sampled CPU, so the
marks measure CPU.

| Stage, file unlink (10,000 calls) | ms | us per call |
|---|---:|---:|
| Copy the name in | 0.56 | 0.06 |
| Look up the directory descriptor | 2.00 | 0.20 |
| Read the credentials | 0.91 | 0.09 |
| Namespace view (mount table copy) | 0.56 | 0.06 |
| **Rebuild the held directory's ancestry** | **228.61** | **22.86** |
| Search permission on the directory | 0.79 | 0.08 |
| Path length and view checks | 0.15 | 0.02 |
| BreenFS unlink: mount lock, admission, name lookup, sticky and owner check, link count, deferred-edit queueing | 22.25 | 2.23 |
| Release the walk's frames (the ancestors' VNode pins) | 1.63 | 0.16 |
| Rest of the walk and the syscall's return | 2.69 | 0.27 |
| **Total** | **260.15** | **26.02** |

The BreenFS unlink splits as 20.15 ms for the front-end edit (`front_unlink`) and 2.10 ms
for the mount lock and the call around it. The ancestry rebuild walked 122,298 ancestor steps, 12.1 per walk. Its
timed parts, over the unlink and rmdir walks together:

| Ancestor step | ms | us per step |
|---|---:|---:|
| The parent's inode number (`fs.parent`) | 39.40 | 0.32 |
| Open the parent (`fs.open`) | 27.45 | 0.22 |
| Scan the parent's entries for this directory's name (`readdir`) | 96.95 | 0.79 |
| Recheck the parent after the scan | 39.37 | 0.32 |
| Bind-cover lookup and the frame push | 5.53 | 0.05 |

The other 22 ms of the rebuild is the directory's attribute read, the frame vector and the
timers' own cost on those 122,298 steps.

| Stage, rmdir (106 calls) | ms |
|---|---:|
| Resolve the name (walk, 2.26 ms of it the ancestry) | 2.41 |
| Name checks and credentials | 0.03 |
| Mount lock, which settles the front end: **the deferred unlink edits** | 102.65 |
| Reservation | 3.32 |
| B-tree edit | 1.21 |
| Release | 0.00 |
| Return | 0.01 |

With #3643's definition (unlinkat less the deferred unlink edits), the front end here is
371.7 - 102.65 = 269.0 ms. The stages above, less the settlement, sum to 267.1 ms (99.3%).

What Linux's 3 us per entry cannot be paying: the ancestry rebuild alone is 22.9 us per entry,
seven times Linux's whole per-entry cost, and the deferred-edit settlement (102.65 ms, about
10 us per file) is three times it. Of the front end, only the syscall steps and BreenFS's own
unlink (2.2 us) fit inside 3 us.

## The fix

`unlink_held_name` (kernel/src/fs/namei.rs): `unlinkat(dirfd, name, 0)` with one ordinary name
(not `.` or `..`, no slash, at most NAME_MAX) edits from the held directory as
`unlink_cached_prefix` does for an absolute path. It reads the directory's attributes once,
checks the directory is live and searchable, checks the view is current, and calls the
backend's unlink. A name in a directory where a virtual filesystem may be mounted, a mount
table the view did not copy, or an edit the backend declines goes through the full walk as
before. Deviation from the walk: a held directory whose physical path is PATH_MAX or longer no
longer refuses a one-name unlink with ENAMETOOLONG, because no pathname is built.

The host test `held_directory_unlink_does_not_walk_the_ancestry` (vfs-host-tests,
`name_cache.rs`) unlinks a name eight levels down. It took 33 mount passes before the fix and
at most 2 after. `held_directory_beyond_path_max_unlinks_a_name` failed with ENAMETOOLONG before
the fix and passes after it.

## Paired sitting: prediction (written before the sitting)

One hold of the lock. Before: origin/main in a detached worktree. After: the head. Each half
is one paired run with its own Linux guest, cases walk and small-files, 6 pairs (`--count 6`),
round size 4. That gives disk.walk, disk.walk-teardown, disk.small-files-sync, disk.create,
disk.stat and disk.unlink.

- disk.walk-teardown: moves down. Without the timers, the ancestry is about 180-230 ms of the
  teardown's roughly 310 ms of guest CPU on main (#3643: 313.5 ms). Breenix's teardown should
  fall to about 100-140 ms of guest CPU and of wall time, so the paired median should fall to
  about 0.35-0.45 of main's (#3643's main: 9.241 [8.839, 9.753]), with separated intervals.
- disk.small-files-sync: no change. Its unlinks use absolute paths, which already take the
  cached-prefix edit; its creates, stats and sync do not walk an ancestry.
- disk.unlink, disk.create, disk.stat: no change, for the same reason.
- disk.walk: no change. The walk opens 107 directories by dirfd, and only the unlink takes the
  new path.
- No row moves up.

Guest CPU summed over the four vCPUs for the teardown and small-files phases comes from the receipts'
`phases` (the sidecar's `receiptCounters`).
