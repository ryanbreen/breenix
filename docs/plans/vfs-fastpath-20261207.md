# VFS fast paths

DEV-301 assigns the VFS portion of the BreenFS v2 attribution to this work. Use the
owner's quiet reference in iterations 65–67 and design section 12 to set the targets.
Measure the implementation against a baseline from the same simulator and workload.

| Piece | Owner's reference | Target |
| --- | ---: | ---: |
| Create namei | 2.75 µs per path | ≤1.375 µs per equivalent path and at most half the baseline per component |
| Cached stat path | 0.72 µs per hit | ≤0.36 µs and at most half the baseline |
| Open and creat descriptor and syscall work | 1.30 µs per create | ≤1.00 µs where the work is measurable |
| Stat syscall entry, copy-in and credentials | 0.28 µs modeled | Remove redundant real work on the syscall path and report the modeled charge separately |
| Total stat | 1.333 µs | 0.62 µs stretch target |

The filesystem owner's front create and following write references are 4.14 µs
and 3.73 µs. The simulator's fixed entry charges stay fixed unless a measurement
of the corresponding real work justifies a model change.

1. Capture the main-tree simulator baseline with `scripts/breenfs-sim.sh quick`.
   Isolate namei and cached stat on matching short paths, and track descriptor
   and syscall stages separately from backend create and write.
2. Read the normal resolver and stat path against POSIX pathname resolution.
   Reduce repeat parsing, cache probes and mount work where the same view can be
   reused. Preserve lookup permissions, mount traversal, symlink limits and the
   publication rules for mutations. Audit open, creat and stat for work repeated
   after resolution and descriptor installation for redundant table access.
3. Add focused host coverage for rename, unlink and permission invalidation,
   mounted-root `..`, `ENAMETOOLONG` and `ELOOP` where existing tests leave
   gaps. Use filtered runs during iteration, then the affected crates'
   default runs once. Check both kernel architectures for new warnings.
4. Capture the final simulator numbers and compare the four requested disk rows
   in one locked rig sitting. Use separate Linux series for detached main and
   the branch head, three paired rounds per half, and the paired median and
   bootstrap interval for each row. Record all four series in Vigil.

## Implementation and measurement

The path cache remembers ordinary absolute directory prefixes. Its records
hold weak references, name and attribute generations, and directory
search attributes. Every hit checks those generations and the caller's
search permission. The final parent and leaf still use the component cache.
The existing resolver handles mount crossings, relative or confined roots,
special components, symlinks and trailing slashes. See
[POSIX pathname resolution](https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap04.html#tag_04_16).

Short one-page path arguments use a caller-owned buffer in open and stat.
A modifying open keeps its original descriptor reservation across filesystem
work and uses its recorded thread ID at install. The descriptor table scans
the eligible slice and still chooses the lowest free slot. Those changes
live at the existing syscall and descriptor-table entry points.

Set `BREENFS_SIM_VFS_PIECES=1` for `scripts/breenfs-sim.sh quick --json OUT`.
The three samples report open namei per path and per component and cache-only
stat per successful hit. This measures the current main backend with its
journal enabled. The v2 owner's deferred front end is on a separate branch.
The simulator models the guest descriptor install and syscall boundary, so
those charges do not quantify the changes to guest-side descriptor and
pathname-copy work.
