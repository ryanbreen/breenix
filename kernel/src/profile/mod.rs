//! The ARM64 profiling instrument (cargo feature `profile`, ruling DEV-121(3a)).
//!
//! This module and its call sites are compiled only with the feature
//! (`cfg(feature = "profile")` on each), so the production kernel and its
//! timing do not change. With the feature the instrument is idle until
//! userspace starts it (`SYSCALL`), and while idle a hook costs one relaxed load.
//!
//! While started it keeps:
//!
//! - **PC samples.** Each CPU's virtual timer is armed at `SAMPLE_HZ` instead of
//!   the scheduler's 1 kHz (`clamp_interval`). A timer interrupt records the
//!   interrupted PC, EL0 or EL1, tid and pid, and for an EL1 sample the kernel
//!   context the thread was in (a syscall number, a fault, or neither), into this
//!   CPU's ring. The rings are allocated once at boot (`init`); the interrupt only
//!   stores into them, and a full ring counts the sample as dropped. A sample
//!   taken while the CPU runs its idle thread is counted as idle and not stored.
//!   The timer interrupts between two scheduler ticks only sample (`subtick`),
//!   so the scheduler, quantum and lockup bookkeeping keep their 1 ms rhythm.
//!   Code that runs with IRQs masked cannot be sampled; its time lands on the
//!   instruction that unmasks them.
//! - **Accounting** in CNTVCT ticks: per syscall number its count and its time
//!   from entry to exit (blocked time included); page faults by kind with count
//!   and time; time each CPU spent in its idle thread; time in IRQ handlers;
//!   virtio-blk requests, bytes and time waiting on them. Context switches and
//!   IRQs are the deltas of the tracing counters over the window.
//! - **User images.** Which file each EL0 PC belongs to is resolved on the Mac
//!   from two tables: executable file mappings (`Image`), and the path of each
//!   file opened or exec'd while started (`note_name`). The two kinds of image
//!   record are described in `images`: a mapping in place at a time (each
//!   process's at exit and exit_group, and each running process's at stop, after
//!   the last sample), and a change's window around each executable mapping a
//!   munmap, mprotect, mremap, fixed mmap or execve can remove (`MappingChange`).
//!
//! Each start opens a new capture (`gate`): it clears the previous one, and
//! work that began in an earlier capture does not count into it. Stop waits until
//! no CPU is still writing the capture, then records the images still in place,
//! and one control operation runs at a time, so a dump reads a quiet capture.
//!
//! The control syscall (`sys_profile`) starts, stops, resets and dumps it. This
//! is a diagnostic kernel: the syscall checks no credentials, so the rig's
//! unprivileged SSH account can drive it. The dump format is documented on
//! `dump_into` and parsed by `scripts/profile/bprof_report.py`.
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::arch_impl::aarch64::constants::MAX_CPUS;
use crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame;
use crate::syscall::SyscallResult;

pub(crate) mod calltrace;
pub(crate) mod futex;
mod gate;
mod images;

use images::Image;

/// The control syscall's number (Breenix-specific; unused by Linux's table).
pub const SYSCALL: u64 = 520;
/// The PC sampling rate.
pub const SAMPLE_HZ: u64 = 4000;
/// Non-idle samples each CPU's ring holds: 16 s of one busy CPU at 4 kHz.
pub const RING_SAMPLES: usize = 1 << 16;
/// Syscall numbers counted individually; larger numbers share the last slot.
pub const SYSCALL_SLOTS: usize = 1024;
/// Per-thread words, indexed by tid modulo this.
const TID_SLOTS: usize = 4096;
/// Executable mappings the image table holds.
const IMAGE_CAPACITY: usize = 16384;
/// Paths the name table holds, and the bytes kept of each.
const NAME_CAPACITY: usize = 2048;
const NAME_BYTES: usize = 200;

/// Fault kinds, in dump order.
pub const FAULT_ANON: u32 = 0;
pub const FAULT_FILE_CACHE: u32 = 1;
pub const FAULT_FILE_IO: u32 = 2;
pub const FAULT_COW: u32 = 3;
pub const FAULT_OTHER: u32 = 4;
const FAULT_KINDS: usize = 5;
/// A fault's context until its resolution names the kind; a fault that ends
/// without one is counted as `FAULT_OTHER`.
const FAULT_PENDING: u32 = 5;

/// Block request kinds, in dump order.
pub const BLOCK_READ: usize = 0;
pub const BLOCK_WRITE: usize = 1;
pub const BLOCK_FLUSH: usize = 2;

/// A sample's kernel context (`Sample::ctx`): 0, or one of these tags with a
/// syscall number or a fault kind in the low 16 bits.
const CTX_SYSCALL: u32 = 1 << 16;
const CTX_FAULT: u32 = 2 << 16;
/// An IRQ handler that interrupted EL0 (only in `LAST`).
const CTX_IRQ: u32 = 3 << 16;

/// `Sample::flags`.
const FLAG_EL1: u32 = 1;
const FLAG_KTHREAD: u32 = 2;
/// An EL0 sample at the PC this CPU just returned to, whose timer was pending
/// at that return (`gate::masked_return`): it fired while the kernel's exit
/// path ran with IRQs masked and was taken at the first user instruction.
/// `ctx` is then the kernel work the thread returned from (`LAST`).
const FLAG_MASKED_RETURN: u32 = 4;

const DUMP_MAGIC: &[u8; 8] = b"BXPROF1\0";
/// Version 2: 64-byte image records with a change window (`images`).
/// Version 3: the named work counters (`WORK_NAMES`) after the block table.
/// Version 4: futex syscall entries and outcomes after the PC samples.
/// Version 5: the whole-call trace (`calltrace`) after the futex entries.
const DUMP_VERSION: u32 = 5;

/// Named work counters, in dump order: a count and a time in counter ticks
/// each (`Lap`, `work_count`). The copy-on-write fault's stages
/// (docs/plans/phase3-gap-plan-20261201.md section 19) come first.
pub const WORK_COW_ENTER: usize = 0;
pub const WORK_COW_LOOKUP: usize = 1;
pub const WORK_COW_ALLOC: usize = 2;
pub const WORK_COW_COPY: usize = 3;
pub const WORK_COW_UNMAP: usize = 4;
pub const WORK_COW_TLB: usize = 5;
pub const WORK_COW_MAP: usize = 6;
pub const WORK_COW_RELEASE: usize = 7;
pub const WORK_COW_EXIT: usize = 8;
pub const WORK_COW_SOLE: usize = 9;
pub const WORK_COW_NEXT_PAGE: usize = 10;
pub const WORK_FILE_WRITE_ABSENT: usize = 11;
pub const WORK_FILE_AROUND_COW: usize = 12;
pub const WORK_FILE_STORE_COPY: usize = 13;
/// A cache-only newfstatat's stages (`stat_mark`), charged for clean calls
/// only (`SyscallScope`): dispatch to the handler, the pathname copy-in, the
/// credential snapshot, the cache-only resolve, the stat encode and copy-out,
/// and the return to the dispatcher.
pub const WORK_STAT_DISPATCH: usize = 14;
pub const WORK_STAT_COPY_IN: usize = 15;
pub const WORK_STAT_CREDS: usize = 16;
pub const WORK_STAT_RESOLVE: usize = 17;
pub const WORK_STAT_COPY_OUT: usize = 18;
pub const WORK_STAT_RETURN: usize = 19;
/// Clean newfstatat calls that did not end on the cache-only answer.
pub const WORK_STAT_WALKED: usize = 20;
/// Per-call tallies (`TALLY_*`) summed over clean newfstatat calls, then the
/// clean calls themselves with their entry-to-exit time.
const WORK_NFS: usize = 21;
/// The same for getpid, the fixed syscall path S1 compares against.
const WORK_GETPID: usize = WORK_NFS + TALLIES + 1;
/// The same for getdents64 and openat, the calls disk.walk's timed loop makes
/// (DEV-215(2a)).
const WORK_DENTS: usize = WORK_GETPID + TALLIES + 1;
const WORK_OPEN: usize = WORK_DENTS + TALLIES + 1;
/// Unit costs timed when a capture starts (`calibrate`): the fastest of
/// several rounds of `CAL_ROUND` repetitions each.
const WORK_CAL_PREEMPT: usize = WORK_OPEN + TALLIES + 1;
const WORK_CAL_IRQ_MASK: usize = WORK_CAL_PREEMPT + 1;
const WORK_CAL_LOCK: usize = WORK_CAL_PREEMPT + 2;
const WORK_CAL_CLOCK: usize = WORK_CAL_PREEMPT + 3;
const WORK_CAL_MOUNT_COVER: usize = WORK_CAL_PREEMPT + 4;
const WORK_CAL_MOUNT_ENTER: usize = WORK_CAL_PREEMPT + 5;
const WORK_CAL_MOUNT_ROOT: usize = WORK_CAL_PREEMPT + 6;
/// ARM64 slab magazine work (plan section 24.9): hits taken and given in the
/// unmasked windows, misses that took the owner's masked slow path, drain
/// interrupts sent and served, and requester waits that reached their
/// deadline.
pub const WORK_SLAB_TAKE_HIT: usize = WORK_CAL_PREEMPT + 7;
pub const WORK_SLAB_TAKE_SLOW: usize = WORK_CAL_PREEMPT + 8;
pub const WORK_SLAB_GIVE_HIT: usize = WORK_CAL_PREEMPT + 9;
pub const WORK_SLAB_GIVE_SLOW: usize = WORK_CAL_PREEMPT + 10;
pub const WORK_SLAB_DRAIN_ASK: usize = WORK_CAL_PREEMPT + 11;
pub const WORK_SLAB_DRAIN_SERVE: usize = WORK_CAL_PREEMPT + 12;
pub const WORK_SLAB_DRAIN_TIMEOUT: usize = WORK_CAL_PREEMPT + 13;
/// A cache-only stat resolve's pieces (`fs::stages::Lap`): the start
/// directory, the namespace view, the cached prefix, the leaf parent's search
/// check, the leaf's cached step, and the closing checks.
pub const WORK_STAT_R_START: usize = WORK_CAL_PREEMPT + 14;
pub const WORK_STAT_R_VIEW: usize = WORK_CAL_PREEMPT + 15;
pub const WORK_STAT_R_PREFIX: usize = WORK_CAL_PREEMPT + 16;
pub const WORK_STAT_R_SEARCH: usize = WORK_CAL_PREEMPT + 17;
pub const WORK_STAT_R_STEP: usize = WORK_CAL_PREEMPT + 18;
pub const WORK_STAT_R_TAIL: usize = WORK_CAL_PREEMPT + 19;
/// getdents64's pieces: the descriptor lookup, the dot entries, the
/// backend's readdir, the copy-out and the position update; and inside a
/// BreenFS readdir, the namespace view, the directory checks, the base
/// tree's entries (with the sink) and the overlay's records.
pub const WORK_DENTS_FD: usize = WORK_CAL_PREEMPT + 20;
pub const WORK_DENTS_DOTS: usize = WORK_CAL_PREEMPT + 21;
pub const WORK_DENTS_BACKEND: usize = WORK_CAL_PREEMPT + 22;
pub const WORK_DENTS_COPY: usize = WORK_CAL_PREEMPT + 23;
pub const WORK_DENTS_POSITION: usize = WORK_CAL_PREEMPT + 24;
pub const WORK_DENTS_VIEW: usize = WORK_CAL_PREEMPT + 25;
pub const WORK_DENTS_DIRECTORY: usize = WORK_CAL_PREEMPT + 26;
pub const WORK_DENTS_VISIT: usize = WORK_CAL_PREEMPT + 27;
pub const WORK_DENTS_RECORDS: usize = WORK_CAL_PREEMPT + 28;
/// An open with O_DIRECTORY and without O_CREAT, whole.
pub const WORK_OPEN_DIRECTORY: usize = WORK_CAL_PREEMPT + 29;
/// A cached step's name probe (to its binding, under the name set's lock)
/// and the rest: the child's attribute probe and the closing checks.
pub const WORK_STEP_NAME: usize = WORK_CAL_PREEMPT + 30;
pub const WORK_STEP_ATTRS: usize = WORK_CAL_PREEMPT + 31;
/// A directory open by absolute pathname (the walk's; a relative one is
/// `rm -r`'s), whole, and its pieces: the pathname copy-in and credentials,
/// the resolve, the mount and target checks, the open description, and the
/// descriptor install.
pub const WORK_OPEN_DIR_ABS: usize = WORK_CAL_PREEMPT + 32;
pub const WORK_OD_COPY: usize = WORK_CAL_PREEMPT + 33;
pub const WORK_OD_RESOLVE: usize = WORK_CAL_PREEMPT + 34;
pub const WORK_OD_CHECK: usize = WORK_CAL_PREEMPT + 35;
pub const WORK_OD_PREPARE: usize = WORK_CAL_PREEMPT + 36;
pub const WORK_OD_INSTALL: usize = WORK_CAL_PREEMPT + 37;
/// Inside an absolute directory open's full walk: the start frames, each
/// component's search check and its lookup, and the closing frame and path.
pub const WORK_ODW_START: usize = WORK_CAL_PREEMPT + 38;
pub const WORK_ODW_SEARCH: usize = WORK_CAL_PREEMPT + 39;
pub const WORK_ODW_LOOKUP: usize = WORK_CAL_PREEMPT + 40;
pub const WORK_ODW_TAIL: usize = WORK_CAL_PREEMPT + 41;
/// A stat resolve the cache did not answer: the full walk's time.
pub const WORK_STAT_R_WALK: usize = WORK_CAL_PREEMPT + 42;
/// Name fills (counts): a file's fill that replaced another binding of its
/// own bucket, one that replaced another bucket's binding in a full set, and
/// a fill dropped (revision or view moved, no page, or a pinned bucket).
pub const WORK_NAME_EVICT_BUCKET: usize = WORK_CAL_PREEMPT + 43;
pub const WORK_NAME_EVICT_SET: usize = WORK_CAL_PREEMPT + 44;
pub const WORK_NAME_FILL_SKIP: usize = WORK_CAL_PREEMPT + 45;
/// A writable BreenFS readdir's passes: entering the pass, the directory
/// walk into the batch, leaving the pass, and the sink's copies.
pub const WORK_DENTS_W_ENTER: usize = WORK_CAL_PREEMPT + 46;
pub const WORK_DENTS_W_WALK: usize = WORK_CAL_PREEMPT + 47;
pub const WORK_DENTS_W_LEAVE: usize = WORK_CAL_PREEMPT + 48;
pub const WORK_DENTS_W_SINK: usize = WORK_CAL_PREEMPT + 49;
/// unlinkat without AT_REMOVEDIR, by stage (DEV-314(3)): the syscall's own
/// steps, then its walk's, then the backend's.
pub const WORK_UNL_COPY_IN: usize = WORK_CAL_PREEMPT + 50;
pub const WORK_UNL_DIRFD: usize = WORK_CAL_PREEMPT + 51;
pub const WORK_UNL_CREDS: usize = WORK_CAL_PREEMPT + 52;
pub const WORK_UNL_WALK: usize = WORK_CAL_PREEMPT + 53;
pub const WORK_UNL_TAIL: usize = WORK_CAL_PREEMPT + 54;
/// unlinkat with AT_REMOVEDIR, by stage.
pub const WORK_RMD_RESOLVE: usize = WORK_CAL_PREEMPT + 55;
pub const WORK_RMD_CHECKS: usize = WORK_CAL_PREEMPT + 56;
pub const WORK_RMD_REMOVE: usize = WORK_CAL_PREEMPT + 57;
pub const WORK_RMD_TAIL: usize = WORK_CAL_PREEMPT + 58;
/// An unlink walk (`uw`) and a plain entry walk (`ew`): the namespace
/// view, the start's frames, the search of each directory, the terminal
/// step, and for unlink the frames' release after the edit.
pub const WORK_UW_VIEW: usize = WORK_CAL_PREEMPT + 59;
pub const WORK_UW_FRAMES: usize = WORK_CAL_PREEMPT + 60;
pub const WORK_UW_SEARCH: usize = WORK_CAL_PREEMPT + 61;
pub const WORK_UW_LENGTH: usize = WORK_CAL_PREEMPT + 62;
pub const WORK_UW_BACKEND: usize = WORK_CAL_PREEMPT + 63;
pub const WORK_UW_RELEASE: usize = WORK_CAL_PREEMPT + 64;
pub const WORK_EW_FRAMES: usize = WORK_CAL_PREEMPT + 65;
pub const WORK_EW_SEARCH: usize = WORK_CAL_PREEMPT + 66;
pub const WORK_EW_LOOKUP: usize = WORK_CAL_PREEMPT + 67;
/// Directory ancestry (any walk from a held directory): each parent's number
/// and open, the name scan in the parent, the parent recheck, the frame push,
/// and a mount's attachment. Slot 68 retains the former bind scan's name.
pub const WORK_ANC_PARENT: usize = WORK_CAL_PREEMPT + 69;
pub const WORK_ANC_OPEN: usize = WORK_CAL_PREEMPT + 70;
pub const WORK_ANC_SCAN: usize = WORK_CAL_PREEMPT + 71;
pub const WORK_ANC_RECHECK: usize = WORK_CAL_PREEMPT + 72;
pub const WORK_ANC_FRAME: usize = WORK_CAL_PREEMPT + 73;
pub const WORK_ANC_ATTACH: usize = WORK_CAL_PREEMPT + 74;
/// BreenFS remove_entry: the mount lock (for rmdir, with the front end's
/// settlement), the front-end unlink, rmdir's reservation, edit and release.
pub const WORK_RE_LOCK: usize = WORK_CAL_PREEMPT + 75;
pub const WORK_RE_FRONT: usize = WORK_CAL_PREEMPT + 76;
pub const WORK_RE_RESERVE: usize = WORK_CAL_PREEMPT + 77;
pub const WORK_RE_EDIT: usize = WORK_CAL_PREEMPT + 78;
pub const WORK_RE_RELEASE: usize = WORK_CAL_PREEMPT + 79;
/// A fork's stages in `sys_fork_aarch64`, in order (`process::stage`).
pub const WORK_FORK_LOOKUP: usize = WORK_CAL_PREEMPT + 80;
pub const WORK_FORK_DRAIN: usize = WORK_CAL_PREEMPT + 81;
pub const WORK_FORK_TABLE: usize = WORK_CAL_PREEMPT + 82;
pub const WORK_FORK_ADMIT: usize = WORK_CAL_PREEMPT + 83;
pub const WORK_FORK_BEGIN: usize = WORK_CAL_PREEMPT + 84;
pub const WORK_FORK_COPY: usize = WORK_CAL_PREEMPT + 85;
pub const WORK_FORK_FINISH: usize = WORK_CAL_PREEMPT + 86;
pub const WORK_FORK_SPAWN: usize = WORK_CAL_PREEMPT + 87;
/// An exec's stages in `sys_exec_aarch64`: path and argument copies, the
/// image read, the new image's preparation, the commit, and the rest.
pub const WORK_EXEC_ARGS: usize = WORK_CAL_PREEMPT + 88;
pub const WORK_EXEC_IMAGE: usize = WORK_CAL_PREEMPT + 89;
pub const WORK_EXEC_PREPARE: usize = WORK_CAL_PREEMPT + 90;
pub const WORK_EXEC_COMMIT: usize = WORK_CAL_PREEMPT + 91;
pub const WORK_EXEC_TAIL: usize = WORK_CAL_PREEMPT + 92;
/// An exit's stages in `sys_exit_aarch64` up to its switch away.
pub const WORK_EXIT_ROW: usize = WORK_CAL_PREEMPT + 93;
pub const WORK_EXIT_ROOT: usize = WORK_CAL_PREEMPT + 94;
pub const WORK_EXIT_THREAD: usize = WORK_CAL_PREEMPT + 95;
pub const WORK_EXIT_LAST: usize = WORK_CAL_PREEMPT + 96;
/// Process reclamation: proofs blocked by each root blocker (counts).
pub const WORK_RECLAIM_EPOCH: usize = WORK_CAL_PREEMPT + 97;
pub const WORK_RECLAIM_HARDWARE: usize = WORK_CAL_PREEMPT + 98;
pub const WORK_RECLAIM_SHADOW: usize = WORK_CAL_PREEMPT + 99;
pub const WORK_RECLAIM_CACHED: usize = WORK_CAL_PREEMPT + 100;
pub const WORK_RECLAIM_LIVE_ROW: usize = WORK_CAL_PREEMPT + 101;
/// Inside a reclaim step: the leaf audit's time, and the descriptors it read
/// and the leaves it released (counts).
pub const WORK_RETIRE_LEAVES: usize = WORK_CAL_PREEMPT + 102;
pub const WORK_RETIRE_ENTRIES: usize = WORK_CAL_PREEMPT + 103;
pub const WORK_RETIRE_LEAF: usize = WORK_CAL_PREEMPT + 104;
/// A fork's copy: the pages it shared and the child's table frames (counts).
pub const WORK_FORK_PAGES: usize = WORK_CAL_PREEMPT + 105;
/// Inside the leaf audit: the descriptor scan, then the custody tree's drain.
pub const WORK_RETIRE_SCAN: usize = WORK_CAL_PREEMPT + 106;
pub const WORK_RETIRE_CLEAR: usize = WORK_CAL_PREEMPT + 107;
/// Inside a fork's copy: the VMA and file-binding copy, then the page share
/// with its flush.
pub const WORK_COPY_VMAS: usize = WORK_CAL_PREEMPT + 108;
pub const WORK_COPY_PAGES: usize = WORK_CAL_PREEMPT + 109;
/// Inside a fork's publication (`complete_fork_aarch64`): up to the private
/// descriptor table, the kernel stack, the thread, and the process state,
/// scheduler copy and insertion.
pub const WORK_FIN_FDS: usize = WORK_CAL_PREEMPT + 110;
pub const WORK_FIN_KSTACK: usize = WORK_CAL_PREEMPT + 111;
pub const WORK_FIN_THREAD: usize = WORK_CAL_PREEMPT + 112;
pub const WORK_FIN_PUBLISH: usize = WORK_CAL_PREEMPT + 113;
/// BreenFS deferred-change replay (DEV-316(3)), by the change's kind (file
/// unlink, rmdir, create, other: `TAG_REPLAY_*`) and stage (`DR_*`): the
/// operation's staged pass, its planning, its reservation, the applied edits
/// and the replay record. Nested inside those: planning's spare and shell
/// growth, the node copies planning makes, the space frees the edits make,
/// and the copies an applied edit makes of a node it does not own. `DR_EDITS`
/// counts the tree edits planned, with no time.
pub const WORK_DR: usize = WORK_CAL_PREEMPT + 114;
pub const DR_OP: usize = 0;
pub const DR_PLAN: usize = 1;
pub const DR_RESERVE: usize = 2;
pub const DR_APPLY: usize = 3;
pub const DR_LOG: usize = 4;
pub const DR_SPARES: usize = 5;
pub const DR_COPY: usize = 6;
pub const DR_FREE: usize = 7;
pub const DR_EDITS: usize = 8;
pub const DR_CLONES: usize = 9;
pub const DR_STAGES: usize = 10;
const REPLAY_KINDS: usize = 4;
/// A foreground settlement of the front end (`front_materialize`), and the
/// checkpoint's replay of a frozen generation's deferred changes, whole.
pub const WORK_FM_TOTAL: usize = WORK_DR + REPLAY_KINDS * DR_STAGES;
pub const WORK_CK_REPLAY: usize = WORK_FM_TOTAL + 1;
/// A checkpoint's steps (DEV-318(2)), each a wall-time slot (`Step`): the
/// freeze section, the touch list, the dirty drain, the reap and fence, orphan
/// reclaim, file preparation whole and, inside it, the space fixpoint (block
/// allocation), the data checksum check, node encoding and the range check;
/// then the next view, retiring overwritten decodings, the wait for the
/// device's publication slot, staging node images, submitting data, the
/// waits for the node and data writes to complete, the data FLUSH, the
/// superblock writes and their FLUSH, and the install. `CK_CHECKSUM` times
/// the CRC32C calls the checkpoint makes, nested in the step that makes them.
/// DEV-319(3) splits two steps, nested in them: orphan reclaim's checks of
/// the ORPHAN record and inode, its read of the inode's items, and its
/// edits; and the space fixpoint's promotion, ROOT records, FREE claims, REF
/// reads, REF and DEAD edits and quarantine runs. `CK_COUNT` is each
/// reference count read from the space tree, nested in the step that reads it.
pub const WORK_CK_STEP: usize = WORK_CK_REPLAY + 1;
pub const CK_FREEZE: usize = 0;
pub const CK_TOUCHES: usize = 1;
pub const CK_DRAIN: usize = 2;
pub const CK_REAP: usize = 3;
pub const CK_ORPHANS: usize = 4;
pub const CK_FILES: usize = 5;
pub const CK_SETTLE: usize = 6;
pub const CK_DATA_CHECK: usize = 7;
pub const CK_ENCODE: usize = 8;
pub const CK_RANGES: usize = 9;
pub const CK_NEXT_VIEW: usize = 10;
pub const CK_RETIRE: usize = 11;
pub const CK_PUBLISH: usize = 12;
pub const CK_NODES: usize = 13;
pub const CK_DATA: usize = 14;
pub const CK_NODE_WAIT: usize = 15;
pub const CK_DATA_WAIT: usize = 16;
pub const CK_DATA_FLUSH: usize = 17;
pub const CK_SB_WRITE: usize = 18;
pub const CK_SB_FLUSH: usize = 19;
pub const CK_INSTALL: usize = 20;
pub const CK_CHECKSUM: usize = 21;
pub const CK_OR_CHECK: usize = 22;
pub const CK_OR_ITEMS: usize = 23;
pub const CK_OR_EDIT: usize = 24;
pub const CK_COUNT: usize = 25;
pub const CK_SET_PROMOTE: usize = 26;
pub const CK_SET_ROOTS: usize = 27;
pub const CK_SET_CLAIM: usize = 28;
pub const CK_SET_READ: usize = 29;
pub const CK_SET_REF: usize = 30;
pub const CK_SET_RUNS: usize = 31;
const CK_STEPS: usize = 32;
/// A private anonymous zero-fill fault's stages (DEV-323(3)), each the time
/// from the previous mark on the faulting CPU to this one (`anon_mark`),
/// charged only when the fault resolves as `FAULT_ANON` on the CPU it entered
/// on (`FaultScope`): the handler from the scope's entry to the mapping
/// resolution (`ANON_ENTRY`); taking the mapping lock; the VMA lookups; the
/// first page-table pass and the run's plan (`ANON_CHECK`); frame allocation;
/// zeroing; the second pass's lock, walks and custody (`ANON_INSTALL`); the
/// walk to the leaf table, allocating any table missing (`ANON_TABLE`,
/// `prepare_user_range`); TLB maintenance; the page-table release and the
/// run's record (`ANON_RELEASE`); and the handler's rest to the scope's exit.
/// A stage marked twice in a fault counts twice. `ANON_PAGES` counts the pages
/// the faults mapped, and `ANON_MIGRATED` the anonymous faults not charged
/// because they ended on another CPU.
pub const WORK_ANON: usize = WORK_CK_STEP + CK_STEPS;
pub const ANON_ENTRY: usize = 0;
pub const ANON_LOCK: usize = 1;
pub const ANON_LOOKUP: usize = 2;
pub const ANON_CHECK: usize = 3;
pub const ANON_ALLOC: usize = 4;
pub const ANON_ZERO: usize = 5;
pub const ANON_INSTALL: usize = 6;
pub const ANON_TABLE: usize = 7;
pub const ANON_TLB: usize = 8;
pub const ANON_RELEASE: usize = 9;
pub const ANON_EXIT: usize = 10;
pub const ANON_PAGES: usize = 11;
pub const ANON_MIGRATED: usize = 12;
const ANON_STAGES: usize = 13;
/// A foreground settle's application of a frozen generation's front-end
/// list to the scratch fork (design 6.1, land once), count and time: before
/// N's install (`FM_EARLY`) or after it with N+1's replay pending
/// (`FM_LANDING`, a second application of a list N's next view holds); and a
/// settle's wait for the replay's swap instead (`FM_WAIT`).
pub const WORK_FM: usize = WORK_ANON + ANON_STAGES;
pub const FM_EARLY: usize = 0;
pub const FM_LANDING: usize = 1;
pub const FM_WAIT: usize = 2;
const FM_SLOTS: usize = 3;
/// Why a checkpoint was asked for and what a front-end unlink could not
/// cancel (DEV-330(2) attribution), counts only. The `RQ_*` slots count each
/// store of the worker's request flag by site: an fsync's entry left the
/// journal at its checkpoint threshold (`RQ_RING`) or did not fit
/// (`RQ_FULL`), the front end's deferred changes or the open generation's
/// grants reached their trigger, a last close of an unlinked file, trims and
/// reaps, a foreground or worker publication, and a sync receipt. `FSYNC_GEN`
/// counts fsyncs the journal did not serve (a generation sync instead),
/// `ENTRY` the fsync entries written with the records and blocks they took,
/// `ORPHANS` the orphan-backlog asks, `CANCEL` unlinks that cancelled their
/// create, `TAKEN` unlinks of a file whose create an entry had taken, and
/// `FB_*` the journal's fallback reasons (`journal::fallback`).
pub const WORK_SF: usize = WORK_FM + FM_SLOTS;
pub const SF_RQ_RING: usize = 0;
pub const SF_RQ_FULL: usize = 1;
pub const SF_RQ_FRONT: usize = 2;
pub const SF_RQ_GRANTS: usize = 3;
pub const SF_RQ_CLOSE: usize = 4;
pub const SF_RQ_TRIM: usize = 5;
pub const SF_RQ_PUBLISH: usize = 6;
pub const SF_RQ_SYNC: usize = 7;
pub const SF_FSYNC_GEN: usize = 8;
pub const SF_ENTRY: usize = 9;
pub const SF_ENTRY_RECORDS: usize = 10;
pub const SF_ENTRY_BLOCKS: usize = 11;
pub const SF_ORPHANS: usize = 12;
pub const SF_CANCEL: usize = 13;
pub const SF_TAKEN: usize = 14;
pub const SF_FB: usize = 15;
const SF_SLOTS: usize = SF_FB + 12;
const WORK_SLOTS: usize = WORK_SF + SF_SLOTS;

/// Per-CPU tallies of fixed-cost work, kept only in this diagnostic kernel and
/// read around a syscall (`SyscallScope`): preemption_hold calls, IRQ-mask
/// stretches opened, user copies and their bytes, mount-table and
/// process-manager lock acquisitions, name and attribute cache probes, heap
/// allocations, and kernel lock acquisitions (`sync`).
pub const TALLY_PREEMPT: usize = 0;
pub const TALLY_IRQ_MASK: usize = 1;
pub const TALLY_UACCESS: usize = 2;
pub const TALLY_UACCESS_BYTES: usize = 3;
pub const TALLY_MOUNT_LOCK: usize = 4;
pub const TALLY_PM_LOCK: usize = 5;
pub const TALLY_NAME_PROBE: usize = 6;
pub const TALLY_ATTR_PROBE: usize = 7;
pub const TALLY_ALLOC: usize = 8;
pub const TALLY_LOCK: usize = 9;
const TALLIES: usize = 10;
/// The ARM64 syscall numbers whose clean calls are tallied.
const NR_NEWFSTATAT: u64 = 79;
const NR_GETPID: u64 = 172;
const NR_GETDENTS64: u64 = 61;
const NR_OPENAT: u64 = 56;
/// Stage marks a newfstatat records (`stat_mark`), in order.
pub const STAT_MARKS: usize = 5;
const CAL_ROUND: u64 = 256;
/// Bytes of each counter's name in the dump, NUL-padded.
const WORK_NAME_BYTES: usize = 24;
const WORK_NAMES: [&str; WORK_SLOTS] = [
    "cow.enter",
    "cow.lookup",
    "cow.alloc",
    "cow.copy",
    "cow.unmap",
    "cow.tlb",
    "cow.map",
    "cow.release",
    "cow.exit",
    "cow.sole-owner",
    "cow.next-page",
    "file.write-absent",
    "file.around-cow",
    "file.store-copy",
    "stat.dispatch",
    "stat.copy-in",
    "stat.creds",
    "stat.resolve",
    "stat.copy-out",
    "stat.return",
    "stat.walked",
    "nfs.preempt",
    "nfs.irq-mask",
    "nfs.uaccess",
    "nfs.uaccess-bytes",
    "nfs.mount-lock",
    "nfs.pm-lock",
    "nfs.name-probe",
    "nfs.attr-probe",
    "nfs.alloc",
    "nfs.lock",
    "nfs.calls",
    "getpid.preempt",
    "getpid.irq-mask",
    "getpid.uaccess",
    "getpid.uaccess-bytes",
    "getpid.mount-lock",
    "getpid.pm-lock",
    "getpid.name-probe",
    "getpid.attr-probe",
    "getpid.alloc",
    "getpid.lock",
    "getpid.calls",
    "dents.preempt",
    "dents.irq-mask",
    "dents.uaccess",
    "dents.uaccess-bytes",
    "dents.mount-lock",
    "dents.pm-lock",
    "dents.name-probe",
    "dents.attr-probe",
    "dents.alloc",
    "dents.lock",
    "dents.calls",
    "open.preempt",
    "open.irq-mask",
    "open.uaccess",
    "open.uaccess-bytes",
    "open.mount-lock",
    "open.pm-lock",
    "open.name-probe",
    "open.attr-probe",
    "open.alloc",
    "open.lock",
    "open.calls",
    "cal.preempt-pair",
    "cal.irq-mask-pair",
    "cal.lock-pair",
    "cal.clock-read",
    "cal.mount-cover",
    "cal.mount-enter",
    "cal.mount-root",
    "slab.take-hit",
    "slab.take-slow",
    "slab.give-hit",
    "slab.give-slow",
    "slab.drain-ask",
    "slab.drain-serve",
    "slab.drain-timeout",
    "stat.r.start",
    "stat.r.view",
    "stat.r.prefix",
    "stat.r.search",
    "stat.r.step",
    "stat.r.tail",
    "dents.fd",
    "dents.dots",
    "dents.backend",
    "dents.copy",
    "dents.position",
    "dents.b.view",
    "dents.b.directory",
    "dents.b.visit",
    "dents.b.records",
    "open.directory",
    "step.name",
    "step.attrs",
    "open.dir-abs",
    "od.copy",
    "od.resolve",
    "od.check",
    "od.prepare",
    "od.install",
    "odw.start",
    "odw.search",
    "odw.lookup",
    "odw.tail",
    "stat.r.walk",
    "name.evict-bucket",
    "name.evict-set",
    "name.fill-skip",
    "dents.w.enter",
    "dents.w.walk",
    "dents.w.leave",
    "dents.w.sink",
    "unl.copy-in",
    "unl.dirfd",
    "unl.creds",
    "unl.walk",
    "unl.tail",
    "rmd.resolve",
    "rmd.checks",
    "rmd.remove",
    "rmd.tail",
    "uw.view",
    "uw.frames",
    "uw.search",
    "uw.length",
    "uw.backend",
    "uw.release",
    "ew.frames",
    "ew.search",
    "ew.lookup",
    "anc.cover",
    "anc.parent",
    "anc.open",
    "anc.scan",
    "anc.recheck",
    "anc.frame",
    "anc.attach",
    "re.lock",
    "re.front",
    "re.reserve",
    "re.edit",
    "re.release",
    "fork.lookup",
    "fork.drain",
    "fork.table",
    "fork.admit",
    "fork.begin",
    "fork.copy",
    "fork.finish",
    "fork.spawn",
    "exec.args",
    "exec.image",
    "exec.prepare",
    "exec.commit",
    "exec.tail",
    "exit.row",
    "exit.root",
    "exit.thread",
    "exit.last",
    "reclaim.epoch",
    "reclaim.hardware",
    "reclaim.shadow",
    "reclaim.cached",
    "reclaim.live-row",
    "retire.leaves",
    "retire.entries",
    "retire.leaf",
    "fork.pages",
    "retire.scan",
    "retire.clear",
    "copy.vmas",
    "copy.pages",
    "fin.fds",
    "fin.kstack",
    "fin.thread",
    "fin.publish",
    "dr.unl.op",
    "dr.unl.plan",
    "dr.unl.reserve",
    "dr.unl.apply",
    "dr.unl.log",
    "dr.unl.spares",
    "dr.unl.copy",
    "dr.unl.free",
    "dr.unl.edits",
    "dr.unl.clones",
    "dr.rmd.op",
    "dr.rmd.plan",
    "dr.rmd.reserve",
    "dr.rmd.apply",
    "dr.rmd.log",
    "dr.rmd.spares",
    "dr.rmd.copy",
    "dr.rmd.free",
    "dr.rmd.edits",
    "dr.rmd.clones",
    "dr.cre.op",
    "dr.cre.plan",
    "dr.cre.reserve",
    "dr.cre.apply",
    "dr.cre.log",
    "dr.cre.spares",
    "dr.cre.copy",
    "dr.cre.free",
    "dr.cre.edits",
    "dr.cre.clones",
    "dr.oth.op",
    "dr.oth.plan",
    "dr.oth.reserve",
    "dr.oth.apply",
    "dr.oth.log",
    "dr.oth.spares",
    "dr.oth.copy",
    "dr.oth.free",
    "dr.oth.edits",
    "dr.oth.clones",
    "fm.total",
    "ck.replay",
    "ck.freeze",
    "ck.touches",
    "ck.drain",
    "ck.reap",
    "ck.orphans",
    "ck.files",
    "ck.settle",
    "ck.data_check",
    "ck.encode",
    "ck.ranges",
    "ck.next_view",
    "ck.retire",
    "ck.publish",
    "ck.nodes",
    "ck.data",
    "ck.node_wait",
    "ck.data_wait",
    "ck.data_flush",
    "ck.sb_write",
    "ck.sb_flush",
    "ck.install",
    "ck.checksum",
    "ck.or.check",
    "ck.or.items",
    "ck.or.edit",
    "ck.count",
    "ck.set.promote",
    "ck.set.roots",
    "ck.set.claim",
    "ck.set.read",
    "ck.set.ref",
    "ck.set.runs",
    "anon.entry",
    "anon.lock",
    "anon.lookup",
    "anon.check",
    "anon.alloc",
    "anon.zero",
    "anon.install",
    "anon.table",
    "anon.tlb",
    "anon.release",
    "anon.exit",
    "anon.pages",
    "anon.migrated",
    "fm.frozen.early",
    "fm.frozen.landing",
    "fm.landing.wait",
    "sf.rq.ring",
    "sf.rq.full",
    "sf.rq.front",
    "sf.rq.grants",
    "sf.rq.close",
    "sf.rq.trim",
    "sf.rq.publish",
    "sf.rq.sync",
    "sf.fsync.gen",
    "sf.entry",
    "sf.entry.records",
    "sf.entry.blocks",
    "sf.orphans",
    "sf.cancel",
    "sf.taken",
    "sf.fb.mapped-dirty",
    "sf.fb.failed",
    "sf.fb.frozen",
    "sf.fb.overlay",
    "sf.fb.stale-base",
    "sf.fb.pending-times",
    "sf.fb.committer",
    "sf.fb.records",
    "sf.fb.too-large",
    "sf.fb.region-full",
    "sf.fb.allocation",
    "sf.fb.readers",
];
const _: () = {
    let mut slot = 0;
    while slot < WORK_SLOTS {
        assert!(WORK_NAMES[slot].len() < WORK_NAME_BYTES);
        slot += 1;
    }
};
const CPU_FIELDS: usize = 12;

/// One PC sample: 32 bytes, as dumped.
#[repr(C)]
#[derive(Clone, Copy)]
struct Sample {
    pc: u64,
    ts: u64,
    pid: u32,
    tid: u32,
    ctx: u32,
    flags: u32,
}
const _: () = assert!(core::mem::size_of::<Sample>() == 32);

/// A file's path, by its mount and inode: 224 bytes, as dumped.
#[repr(C)]
#[derive(Clone, Copy)]
struct Name {
    mount: u64,
    ino: u64,
    len: u32,
    _pad: u32,
    path: [u8; NAME_BYTES],
}
const _: () = assert!(core::mem::size_of::<Name>() == 224);

struct Cpu {
    ring: AtomicPtr<Sample>,
    /// Samples stored; written only by this CPU's timer interrupt.
    len: AtomicUsize,
    dropped: AtomicU64,
    idle_samples: AtomicU64,
    /// Sampler interrupts taken while started.
    ticks: AtomicU64,
    irq_time: AtomicU64,
    idle_time: AtomicU64,
    /// CNTVCT at which this CPU's open idle stretch began, or 0.
    idle_since: AtomicU64,
    /// CNTVCT of this CPU's last full scheduler tick (`subtick`).
    last_full: AtomicU64,
    ctxsw_start: AtomicU64,
    ctxsw: AtomicU64,
    irq_start: AtomicU64,
    irqs: AtomicU64,
    /// The PC and CNTVCT of this CPU's last return to EL0 (`note_return`).
    return_pc: AtomicU64,
    return_at: AtomicU64,
}

impl Cpu {
    const fn new() -> Self {
        Self {
            ring: AtomicPtr::new(core::ptr::null_mut()),
            len: AtomicUsize::new(0),
            dropped: AtomicU64::new(0),
            idle_samples: AtomicU64::new(0),
            ticks: AtomicU64::new(0),
            irq_time: AtomicU64::new(0),
            idle_time: AtomicU64::new(0),
            idle_since: AtomicU64::new(0),
            last_full: AtomicU64::new(0),
            ctxsw_start: AtomicU64::new(0),
            ctxsw: AtomicU64::new(0),
            irq_start: AtomicU64::new(0),
            irqs: AtomicU64::new(0),
            return_pc: AtomicU64::new(0),
            return_at: AtomicU64::new(0),
        }
    }
}

/// Which capture is live, who is writing it, and the one control operation.
static GATE: gate::Gate<MAX_CPUS> = gate::Gate::new();
/// The sampling interval in counter ticks, set at start.
static INTERVAL: AtomicU64 = AtomicU64::new(0);
static START: AtomicU64 = AtomicU64::new(0);
static STOP: AtomicU64 = AtomicU64::new(0);
static CPUS: [Cpu; MAX_CPUS] = [const { Cpu::new() }; MAX_CPUS];

static SYS_COUNT: [AtomicU64; SYSCALL_SLOTS] = [const { AtomicU64::new(0) }; SYSCALL_SLOTS];
static SYS_DONE: [AtomicU64; SYSCALL_SLOTS] = [const { AtomicU64::new(0) }; SYSCALL_SLOTS];
static SYS_TIME: [AtomicU64; SYSCALL_SLOTS] = [const { AtomicU64::new(0) }; SYSCALL_SLOTS];
static SYS_MAX: [AtomicU64; SYSCALL_SLOTS] = [const { AtomicU64::new(0) }; SYSCALL_SLOTS];

static FAULT_COUNT: [AtomicU64; FAULT_KINDS] = [const { AtomicU64::new(0) }; FAULT_KINDS];
static FAULT_TIME: [AtomicU64; FAULT_KINDS] = [const { AtomicU64::new(0) }; FAULT_KINDS];

static BLOCK_COUNT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static BLOCK_BYTES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static BLOCK_TIME: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

static WORK_COUNT: [AtomicU64; WORK_SLOTS] = [const { AtomicU64::new(0) }; WORK_SLOTS];
static WORK_TIME: [AtomicU64; WORK_SLOTS] = [const { AtomicU64::new(0) }; WORK_SLOTS];
/// The slab counters (`WORK_SLAB_*`), per CPU, added without masking
/// interrupts (`slab_count`): `work_count` masks for each event, which on
/// the slab hit would add the masked stretch the hit removed. Folded into
/// their `WORK_COUNT` slots when a capture is written.
const SLAB_SLOTS: usize = WORK_SLAB_DRAIN_TIMEOUT - WORK_SLAB_TAKE_HIT + 1;
static SLAB_WORK: [[AtomicU64; SLAB_SLOTS]; MAX_CPUS] =
    [const { [const { AtomicU64::new(0) }; SLAB_SLOTS] }; MAX_CPUS];
/// Each CPU's running tallies (`tally`). They count whether or not a capture
/// is live; a syscall reads its CPU's before and after.
static TALLY: [[AtomicU64; TALLIES]; MAX_CPUS] =
    [const { [const { AtomicU64::new(0) }; TALLIES] }; MAX_CPUS];
/// Each CPU's newfstatat stage marks (`stat_mark`): CNTVCT, 0 when unset.
static STAT_MARK: [[AtomicU64; STAT_MARKS]; MAX_CPUS] =
    [const { [const { AtomicU64::new(0) }; STAT_MARKS] }; MAX_CPUS];
/// Each CPU's last copy-on-write fault: its page number and its table root
/// (`note_cow_page`).
static LAST_COW_PAGE: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static LAST_COW_ROOT: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

/// Each CPU's open fault's anonymous stage marks (`anon_mark`): whether a
/// fault scope is open, the last mark's CNTVCT, and each stage's time and
/// count so far. Only the faulting CPU writes them, between its scope's entry
/// and exit, so relaxed loads and stores suffice.
struct AnonMarks {
    open: AtomicU64,
    last: AtomicU64,
    time: [AtomicU64; ANON_STAGES],
    count: [AtomicU64; ANON_STAGES],
}
static ANON_MARKS: [AnonMarks; MAX_CPUS] = [const {
    AnonMarks {
        open: AtomicU64::new(0),
        last: AtomicU64::new(0),
        time: [const { AtomicU64::new(0) }; ANON_STAGES],
        count: [const { AtomicU64::new(0) }; ANON_STAGES],
    }
}; MAX_CPUS];

/// Each thread's kernel context, `(tid << 32) | ctx`, by tid modulo `TID_SLOTS`.
/// A slot another tid holds reads as no context.
static CONTEXT: [AtomicU64; TID_SLOTS] = [const { AtomicU64::new(0) }; TID_SLOTS];
/// Block requests each thread issued, by tid modulo `TID_SLOTS`: a fault that
/// waited on one is a file fault needing I/O.
static IO_MARKS: [AtomicU32; TID_SLOTS] = [const { AtomicU32::new(0) }; TID_SLOTS];
/// The kernel work each thread last left, `(tid << 32) | ctx`, by tid modulo
/// `TID_SLOTS`: its last syscall or fault, or an IRQ that interrupted EL0.
static LAST: [AtomicU64; TID_SLOTS] = [const { AtomicU64::new(0) }; TID_SLOTS];

#[inline(always)]
fn note_last(tid: u64, ctx: u32) {
    LAST[(tid as usize) & (TID_SLOTS - 1)].store(context_word(tid, ctx), Ordering::Relaxed);
}

#[inline(always)]
fn last_of(tid: u64) -> u32 {
    let word = LAST[(tid as usize) & (TID_SLOTS - 1)].load(Ordering::Relaxed);
    if word >> 32 == tid & 0xFFFF_FFFF {
        word as u32
    } else {
        0
    }
}

struct Tables {
    images: Vec<Image>,
    images_dropped: u64,
    names: Vec<Name>,
    names_dropped: u64,
}

static TABLES: crate::sync::IrqSpinLock<Tables> = crate::sync::IrqSpinLock::new(Tables {
    images: Vec::new(),
    images_dropped: 0,
    names: Vec::new(),
    names_dropped: 0,
});

/// Run `f` on the tables. The lock masks local IRQs and raises the
/// preemption depth, so a holder cannot be preempted while another CPU spins
/// for it.
fn with_tables<R>(f: impl FnOnce(&mut Tables) -> R) -> R {
    f(&mut TABLES.lock())
}

#[inline(always)]
fn now() -> u64 {
    let value: u64;
    // SAFETY: reading the virtual counter has no side effects.
    unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) value, options(nomem, nostack)) };
    value
}

/// The compare value of this CPU's virtual timer. On VMware's dual-timer path
/// the physical timer can fire first; its deadline is not read, so a sample it
/// delivers is not flagged as a masked return.
#[inline(always)]
fn timer_deadline() -> u64 {
    let value: u64;
    // SAFETY: reading the compare value has no side effects.
    unsafe { core::arch::asm!("mrs {}, cntv_cval_el0", out(reg) value, options(nomem, nostack)) };
    value
}

#[inline(always)]
fn active() -> bool {
    GATE.active()
}

fn this_cpu() -> usize {
    crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize
}

/// Run `f` as a writer of capture `generation` on `cpu`, local IRQs masked so
/// stop does not wait on a preempted writer. `f` does not run once that capture
/// has closed.
#[inline(always)]
fn write_on(cpu: usize, generation: u64, f: impl FnOnce(&Cpu)) {
    if generation == 0 {
        return;
    }
    crate::arch_without_interrupts(|| {
        let Some(state) = CPUS.get(cpu) else {
            return;
        };
        if let Some(_writer) = GATE.enter(cpu, generation) {
            f(state);
        }
    });
}

/// `write_on` the current CPU. A migration between reading the CPU and
/// entering is harmless: the writer leaves the count it raised.
#[inline(always)]
fn write(generation: u64, f: impl FnOnce(&Cpu)) {
    if generation == 0 {
        return;
    }
    write_on(this_cpu(), generation, f);
}

/// The current thread's tid and owning pid (0 for a kernel thread).
#[inline(always)]
fn current_ids() -> (u64, u64) {
    // SAFETY: the installed thread stays live while it runs on this CPU.
    match unsafe { crate::task::thread::arm_current_thread_ptr().as_ref() } {
        Some(thread) => (thread.id(), thread.owner_pid.unwrap_or(0)),
        None => (0, 0),
    }
}

#[inline(always)]
fn context_slot(tid: u64) -> &'static AtomicU64 {
    &CONTEXT[(tid as usize) & (TID_SLOTS - 1)]
}

#[inline(always)]
fn context_word(tid: u64, ctx: u32) -> u64 {
    (tid << 32) | u64::from(ctx)
}

/// Stage tags (DEV-316(3)): a thread's samples carry its innermost tag in
/// `Sample::flags` bits 8 and up, so a capture splits kernel work by the
/// filesystem stage that ran it on any CPU.
pub const TAG_CHECKPOINT: u32 = 1;
pub const TAG_REPLAY_UNLINK: u32 = 2;
pub const TAG_REPLAY_RMDIR: u32 = 3;
pub const TAG_DEVICE: u32 = 4;
pub const TAG_REAP: u32 = 5;
pub const TAG_FRONT_GRANT: u32 = 6;
pub const TAG_ORPHANS: u32 = 7;
pub const TAG_REPLAY_CREATE: u32 = 8;
pub const TAG_PREPARE_FILES: u32 = 9;
pub const TAG_DRAIN: u32 = 10;
pub const TAG_REPLAY_OTHER: u32 = 11;
/// A checkpoint step without one of the tags above: `TAG_STEP + CK_*`.
pub const TAG_STEP: u32 = 12;

/// Each thread's stage tag, `(tid << 32) | tag`, by tid modulo `TID_SLOTS`.
static STAGE: [AtomicU64; TID_SLOTS] = [const { AtomicU64::new(0) }; TID_SLOTS];

/// `tid`'s stage tag, or 0 when its slot holds another thread's.
#[inline(always)]
fn stage_of(tid: u64) -> u32 {
    let word = STAGE[(tid as usize) & (TID_SLOTS - 1)].load(Ordering::Relaxed);
    if word >> 32 == tid & 0xFFFF_FFFF { word as u32 } else { 0 }
}

/// The current thread runs stage `tag` until this is dropped, which restores
/// the outer tag. Idle (no capture live), it costs one load.
pub struct Stage {
    slot: Option<&'static AtomicU64>,
    previous: u64,
}

impl Stage {
    #[inline(always)]
    pub fn enter(tag: u32) -> Self {
        if GATE.live() == 0 {
            return Self { slot: None, previous: 0 };
        }
        let (tid, _) = current_ids();
        let slot = &STAGE[(tid as usize) & (TID_SLOTS - 1)];
        let previous = slot.swap(context_word(tid, tag), Ordering::Relaxed);
        Self { slot: Some(slot), previous }
    }
}

impl Drop for Stage {
    #[inline(always)]
    fn drop(&mut self) {
        if let Some(slot) = self.slot {
            slot.store(self.previous, Ordering::Relaxed);
        }
    }
}

/// A stopwatch over the edit path's stages (`DR_*`) for the deferred-change
/// replay the current thread runs, charged to that change's kind. Outside a
/// replay, or with no capture live, it charges no stage.
pub struct ReplayLap {
    lap: Lap,
    base: usize,
}

impl ReplayLap {
    #[inline(always)]
    pub fn start() -> Self {
        let inactive = Self { lap: Lap { generation: 0, at: 0 }, base: 0 };
        let generation = GATE.live();
        if generation == 0 {
            return inactive;
        }
        let kind = match stage_of(current_ids().0) {
            TAG_REPLAY_UNLINK => 0,
            TAG_REPLAY_RMDIR => 1,
            TAG_REPLAY_CREATE => 2,
            TAG_REPLAY_OTHER => 3,
            _ => return inactive,
        };
        Self { lap: Lap { generation, at: ordered_now() }, base: WORK_DR + kind * DR_STAGES }
    }

    /// Charge the time since the last lap to `stage`, and count it.
    #[inline(always)]
    pub fn lap(&mut self, stage: usize) {
        self.lap.lap(self.base + stage.min(DR_STAGES - 1));
    }

    /// Restart the stopwatch without charging anything.
    #[inline(always)]
    pub fn skip(&mut self) {
        self.lap.skip();
    }

    /// Add `n` to `stage`'s count, with no time.
    #[inline(always)]
    pub fn add(&self, stage: usize, n: u64) {
        let slot = self.base + stage.min(DR_STAGES - 1);
        write(self.lap.generation, |_| {
            WORK_COUNT[slot].fetch_add(n, Ordering::Relaxed);
        });
    }
}

/// `tid`'s kernel context, or 0 when its slot holds another thread's.
#[inline(always)]
fn context_of(tid: u64) -> u32 {
    let word = context_slot(tid).load(Ordering::Relaxed);
    if word >> 32 == tid & 0xFFFF_FFFF {
        word as u32
    } else {
        0
    }
}

/// Reserve the sample rings and tables, once at boot, after the heap.
pub fn init() {
    for cpu in CPUS.iter() {
        let mut ring: Vec<Sample> = Vec::new();
        if ring.try_reserve_exact(RING_SAMPLES).is_err() {
            crate::serial_println!("[profile] could not reserve a sample ring");
            continue;
        }
        let ring = ring.leak();
        cpu.ring.store(ring.as_mut_ptr(), Ordering::Release);
    }
    let reserved = with_tables(|tables| {
        tables.images.try_reserve_exact(IMAGE_CAPACITY).is_ok()
            && tables.names.try_reserve_exact(NAME_CAPACITY).is_ok()
    });
    if !reserved {
        crate::serial_println!("[profile] could not reserve the image tables");
    }
    crate::serial_println!(
        "[profile] instrument ready: {} Hz, {} samples per CPU, syscall {}",
        SAMPLE_HZ,
        RING_SAMPLES,
        SYSCALL
    );
}

// ---------------------------------------------------------------- timer

/// The timer interval to arm: at most the sampling interval while started.
/// VMware's dual-timer path keeps its own interval and samples at 1 kHz.
#[inline(always)]
pub fn clamp_interval(ticks: u64) -> u64 {
    if !active() || crate::platform_config::is_vmware() {
        return ticks;
    }
    match INTERVAL.load(Ordering::Relaxed) {
        0 => ticks,
        interval => ticks.min(interval),
    }
}

/// Whether this timer interrupt only samples: started, and less than seven
/// eighths of a scheduler interval since this CPU's last full tick. A full tick
/// records its time.
#[inline(always)]
pub fn subtick(cpu: usize, period: u64) -> bool {
    let Some(state) = CPUS.get(cpu) else {
        return false;
    };
    let now = now();
    let last = state.last_full.load(Ordering::Relaxed);
    if active() && !crate::platform_config::is_vmware() && last != 0
        && now.wrapping_sub(last) < period - period / 8
    {
        return true;
    }
    state.last_full.store(now, Ordering::Relaxed);
    false
}

/// Record the PC sample of one timer interrupt on `cpu`, before the handler
/// re-arms the timer. IRQ context: it uses atomics and one store into the ring
/// reserved at boot; no lock, allocation or output.
#[inline(always)]
pub fn sample(frame: &Aarch64ExceptionFrame, cpu: usize) {
    let generation = GATE.live();
    if generation == 0 {
        return;
    }
    let Some(state) = CPUS.get(cpu) else {
        return;
    };
    // Stop waits for this writer to leave before anyone reads or resets the ring.
    let Some(_writer) = GATE.enter(cpu, generation) else {
        return;
    };
    state.ticks.fetch_add(1, Ordering::Relaxed);
    if crate::task::scheduler::is_cpu_idle(cpu) {
        state.idle_samples.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let len = state.len.load(Ordering::Relaxed);
    let ring = state.ring.load(Ordering::Relaxed);
    if len >= RING_SAMPLES || ring.is_null() {
        state.dropped.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let el1 = frame.spsr & 0xF != 0;
    let (tid, pid) = current_ids();
    let ts = now();
    let mut flags = if el1 { FLAG_EL1 } else { 0 };
    if pid == 0 {
        flags |= FLAG_KTHREAD;
    }
    if el1 {
        flags |= stage_of(tid) << 8;
    }
    let mut ctx = if el1 { context_of(tid) } else { 0 };
    if gate::masked_return(
        el1,
        frame.elr,
        state.return_pc.load(Ordering::Relaxed),
        state.return_at.load(Ordering::Relaxed),
        timer_deadline(),
    ) {
        flags |= FLAG_MASKED_RETURN;
        ctx = last_of(tid);
    }
    let value = Sample { pc: frame.elr, ts, pid: pid as u32, tid: tid as u32, ctx, flags };
    // SAFETY: `len < RING_SAMPLES` and the ring holds that many. Only this
    // CPU's timer interrupt writes this CPU's ring, and the timer interrupt
    // stays active until it ends, so it does not nest. Readers and resets run
    // only after stop has waited for this writer (`gate`).
    unsafe { ring.add(len).write(value) };
    state.len.store(len + 1, Ordering::Release);
}

// ---------------------------------------------------------------- accounting

/// Credit `cpu`'s idle time when its idle thread starts (`idle`) or stops.
#[inline]
pub fn idle_change(cpu: usize, idle: bool) {
    let generation = GATE.live();
    if generation == 0 {
        return;
    }
    let now = now();
    write_on(cpu, generation, |state| {
        if idle {
            state.idle_since.store(now, Ordering::Relaxed);
        } else {
            let since = state.idle_since.swap(0, Ordering::Relaxed);
            if since != 0 && now > since {
                state.idle_time.fetch_add(now - since, Ordering::Relaxed);
            }
        }
    });
}

/// Record a return to EL0 on this CPU: its PC and time (`FLAG_MASKED_RETURN`).
/// Called on each ERET path's last kernel work, IRQs masked.
#[inline(always)]
pub fn note_return(frame: &Aarch64ExceptionFrame) {
    if !active() || frame.spsr & 0xF != 0 {
        return;
    }
    if let Some(state) = CPUS.get(this_cpu()) {
        state.return_pc.store(frame.elr, Ordering::Relaxed);
        state.return_at.store(now(), Ordering::Relaxed);
    }
    calltrace::record(calltrace::RETURN, 0, frame.elr);
}

/// An IRQ handler's time, from entry to the end of `handle_irq`. One that
/// interrupted EL0 becomes its thread's last kernel work when it ends.
pub struct IrqScope {
    start: u64,
    generation: u64,
    from_el0: bool,
}

impl IrqScope {
    #[inline(always)]
    pub fn enter(frame: *const Aarch64ExceptionFrame) -> Self {
        let generation = GATE.live();
        if generation == 0 {
            return Self { start: 0, generation: 0, from_el0: false };
        }
        // SAFETY: the assembly entry passes the frame it just saved.
        let from_el0 = unsafe { frame.as_ref() }.is_some_and(|frame| frame.spsr & 0xF == 0);
        calltrace::record(calltrace::IRQ_ENTER, from_el0 as u32, 0);
        Self { start: now(), generation, from_el0 }
    }
}

impl Drop for IrqScope {
    #[inline(always)]
    fn drop(&mut self) {
        if self.generation == 0 {
            return;
        }
        let elapsed = now().wrapping_sub(self.start);
        calltrace::record(calltrace::IRQ_EXIT, self.from_el0 as u32, elapsed);
        write(self.generation, |state| {
            state.irq_time.fetch_add(elapsed, Ordering::Relaxed);
        });
        if self.from_el0 {
            note_last(current_ids().0, CTX_IRQ);
        }
    }
}

/// One syscall, from `handle_el0_syscall`'s entry to its result (both dispatch
/// paths): its count at entry, its time when it returns, both in the capture
/// that was live at entry. The thread's context reads as the syscall meanwhile.
pub struct SyscallScope {
    start: u64,
    generation: u64,
    slot: usize,
    tid: u64,
    previous: u64,
    ctx: u32,
    tally: Option<TallyBase>,
}

/// What a tallied syscall (`NR_NEWFSTATAT`, `NR_GETPID`, `NR_GETDENTS64`, `NR_OPENAT`) read at entry: its
/// work-counter block, its CPU, that CPU's switch and IRQ totals and tallies.
struct TallyBase {
    work: usize,
    cpu: usize,
    switches: u64,
    irqs: u64,
    base: [u64; TALLIES],
}

#[inline(always)]
fn tallies(cpu: usize) -> [u64; TALLIES] {
    core::array::from_fn(|kind| TALLY[cpu][kind].load(Ordering::Relaxed))
}

#[inline(always)]
fn tally_cpu() -> usize {
    this_cpu().min(MAX_CPUS - 1)
}

/// Count one unit of fixed-cost work `kind` (`TALLY_*`) on this CPU.
#[inline(always)]
pub fn tally(kind: usize) {
    tally_add(kind, 1);
}

/// Count `amount` units of `kind` on this CPU. The CPU read and the add run
/// with local IRQs masked: a migration between them would land the count on
/// the CPU left, inside a clean call another thread is measuring there.
#[inline(always)]
pub fn tally_add(kind: usize, amount: u64) {
    tally_without_interrupts(|| {
        TALLY[tally_cpu()][kind.min(TALLIES - 1)].fetch_add(amount, Ordering::Relaxed);
    });
}

/// Run `f` with local IRQs and FIQs masked, then write DAIF back as it was.
///
/// Unlike `arch_without_interrupts` this mask calls no IRQ-mask accounting
/// hook. `irq_mask_account::opened` tallies `TALLY_IRQ_MASK` through
/// `tally_add`, so a hooked mask here would re-enter the hook on its first
/// call; and `TALLY_IRQ_MASK` keeps counting the kernel's masks, not the
/// tally's own. The masked code is the tally's CPU read and add, straight-line
/// code, so a testing kernel's accounting misses at most that code's duration
/// (`irq_mask_account`'s module doc lists this mask).
#[inline(always)]
fn tally_without_interrupts(f: impl FnOnce()) {
    let daif: u64;
    // SAFETY: saves DAIF and masks IRQ and FIQ on this CPU. No `nomem`: the
    // asm orders the CPU read and the add inside the masked section.
    unsafe { core::arch::asm!("mrs {}, daif", "msr daifset, #3", out(reg) daif, options(nostack)) };
    f();
    // SAFETY: writes back the DAIF value saved above.
    unsafe { core::arch::asm!("msr daif, {}", in(reg) daif, options(nostack)) };
}

/// Record newfstatat's stage mark `index` (`STAT_MARKS`) on this CPU.
#[inline(always)]
pub fn stat_mark(index: usize) {
    if GATE.live() == 0 {
        return;
    }
    STAT_MARK[tally_cpu()][index.min(STAT_MARKS - 1)].store(ordered_now(), Ordering::Relaxed);
}

impl SyscallScope {
    #[inline(always)]
    pub fn enter(number: u64) -> Self {
        let generation = GATE.live();
        if generation == 0 {
            return Self { start: 0, generation: 0, slot: 0, tid: 0, previous: 0, ctx: 0, tally: None };
        }
        let slot = (number as usize).min(SYSCALL_SLOTS - 1);
        write(generation, |_| {
            SYS_COUNT[slot].fetch_add(1, Ordering::Relaxed);
        });
        let (tid, _) = current_ids();
        let ctx = CTX_SYSCALL | (number.min(0xFFFF) as u32);
        let previous = context_slot(tid).swap(context_word(tid, ctx), Ordering::Relaxed);
        let work = match number {
            NR_NEWFSTATAT => Some(WORK_NFS),
            NR_GETPID => Some(WORK_GETPID),
            NR_GETDENTS64 => Some(WORK_DENTS),
            NR_OPENAT => Some(WORK_OPEN),
            _ => None,
        };
        let tally = work.map(|work| {
            let cpu = tally_cpu();
            if work == WORK_NFS {
                for mark in STAT_MARK[cpu].iter() {
                    mark.store(0, Ordering::Relaxed);
                }
            }
            TallyBase {
                work,
                cpu,
                switches: crate::tracing::providers::counters::CTX_SWITCH_TOTAL.get_cpu(cpu),
                irqs: crate::tracing::providers::counters::IRQ_TOTAL.get_cpu(cpu),
                base: tallies(cpu),
            }
        });
        let start = now();
        calltrace::record(calltrace::SCOPE_ENTER, number as u32, 0);
        Self { start, generation, slot, tid, previous, ctx, tally }
    }
}

impl Drop for SyscallScope {
    #[inline(always)]
    fn drop(&mut self) {
        if self.generation == 0 {
            return;
        }
        let end = now();
        let elapsed = end.wrapping_sub(self.start);
        // A clean call ran on one CPU with no IRQ and no switch there between
        // entry and exit, so the CPU's tallies moved only for its own work.
        // These reads come before this scope's own writes.
        let clean = self.tally.as_ref().and_then(|entry| {
            let cpu = tally_cpu();
            let after = tallies(cpu);
            (cpu == entry.cpu
                && crate::tracing::providers::counters::CTX_SWITCH_TOTAL.get_cpu(cpu) == entry.switches
                && crate::tracing::providers::counters::IRQ_TOTAL.get_cpu(cpu) == entry.irqs)
                .then(|| {
                    let marks: [u64; STAT_MARKS] =
                        core::array::from_fn(|index| STAT_MARK[cpu][index].load(Ordering::Relaxed));
                    (entry.work, core::array::from_fn::<u64, TALLIES, _>(|kind| after[kind].wrapping_sub(entry.base[kind])), marks)
                })
        });
        let slot = self.slot;
        let start = self.start;
        write(self.generation, |_| {
            SYS_DONE[slot].fetch_add(1, Ordering::Relaxed);
            SYS_TIME[slot].fetch_add(elapsed, Ordering::Relaxed);
            SYS_MAX[slot].fetch_max(elapsed, Ordering::Relaxed);
            if let Some((work, deltas, marks)) = clean {
                for (kind, delta) in deltas.iter().enumerate() {
                    WORK_COUNT[work + kind].fetch_add(*delta, Ordering::Relaxed);
                }
                WORK_COUNT[work + TALLIES].fetch_add(1, Ordering::Relaxed);
                WORK_TIME[work + TALLIES].fetch_add(elapsed, Ordering::Relaxed);
                if work == WORK_NFS {
                    charge_stat_stages(start, &marks, end);
                }
            }
        });
        context_slot(self.tid).store(self.previous, Ordering::Relaxed);
        note_last(self.tid, self.ctx);
        calltrace::record(calltrace::SCOPE_EXIT, slot as u32, elapsed);
    }
}

/// Charge a clean newfstatat's stages from its marks: five of five set means it
/// answered from the cache; otherwise it is counted as walked.
#[inline(always)]
fn charge_stat_stages(start: u64, marks: &[u64; STAT_MARKS], end: u64) {
    if marks.iter().any(|&mark| mark == 0) {
        WORK_COUNT[WORK_STAT_WALKED].fetch_add(1, Ordering::Relaxed);
        return;
    }
    let points = [start, marks[0], marks[1], marks[2], marks[3], marks[4], end];
    for (stage, pair) in points.windows(2).enumerate() {
        WORK_COUNT[WORK_STAT_DISPATCH + stage].fetch_add(1, Ordering::Relaxed);
        WORK_TIME[WORK_STAT_DISPATCH + stage].fetch_add(pair[1].wrapping_sub(pair[0]), Ordering::Relaxed);
    }
}

/// One data or instruction abort, from its handler's entry to its return. The
/// resolution names its kind (`fault_kind`); a file fault whose thread issued a
/// block request meanwhile is `FAULT_FILE_IO`.
pub struct FaultScope {
    start: u64,
    generation: u64,
    tid: u64,
    previous: u64,
    io: u32,
    cpu: usize,
}

impl FaultScope {
    #[inline(always)]
    pub fn enter() -> Self {
        let generation = GATE.live();
        if generation == 0 {
            return Self { start: 0, generation: 0, tid: 0, previous: 0, io: 0, cpu: 0 };
        }
        calltrace::record(calltrace::FAULT_ENTER, 0, 0);
        let (tid, _) = current_ids();
        let previous = context_slot(tid).swap(context_word(tid, CTX_FAULT | FAULT_PENDING), Ordering::Relaxed);
        let io = IO_MARKS[(tid as usize) & (TID_SLOTS - 1)].load(Ordering::Relaxed);
        let start = now();
        let cpu = this_cpu().min(MAX_CPUS - 1);
        let marks = &ANON_MARKS[cpu];
        for stage in 0..ANON_STAGES {
            marks.time[stage].store(0, Ordering::Relaxed);
            marks.count[stage].store(0, Ordering::Relaxed);
        }
        marks.open.store(1, Ordering::Relaxed);
        marks.last.store(ordered_now(), Ordering::Relaxed);
        Self { start, generation, tid, previous, io, cpu }
    }
}

impl Drop for FaultScope {
    #[inline(always)]
    fn drop(&mut self) {
        if self.generation == 0 {
            return;
        }
        anon_mark(ANON_EXIT);
        let elapsed = now().wrapping_sub(self.start);
        let ctx = context_of(self.tid);
        let mut kind = if ctx & 0xFFFF_0000 == CTX_FAULT { ctx & 0xFFFF } else { FAULT_OTHER };
        let io = IO_MARKS[(self.tid as usize) & (TID_SLOTS - 1)].load(Ordering::Relaxed);
        if kind == FAULT_FILE_CACHE && io != self.io {
            kind = FAULT_FILE_IO;
        }
        let kind = (kind as usize).min(FAULT_KINDS - 1);
        let marks = &ANON_MARKS[self.cpu];
        marks.open.store(0, Ordering::Relaxed);
        let same_cpu = this_cpu() == self.cpu;
        write(self.generation, |_| {
            FAULT_COUNT[kind].fetch_add(1, Ordering::Relaxed);
            FAULT_TIME[kind].fetch_add(elapsed, Ordering::Relaxed);
            if kind == FAULT_ANON as usize && same_cpu {
                for stage in 0..ANON_STAGES {
                    WORK_COUNT[WORK_ANON + stage].fetch_add(marks.count[stage].load(Ordering::Relaxed), Ordering::Relaxed);
                    WORK_TIME[WORK_ANON + stage].fetch_add(marks.time[stage].load(Ordering::Relaxed), Ordering::Relaxed);
                }
            } else if kind == FAULT_ANON as usize {
                WORK_COUNT[WORK_ANON + ANON_MIGRATED].fetch_add(1, Ordering::Relaxed);
            }
        });
        context_slot(self.tid).store(self.previous, Ordering::Relaxed);
        // A fault inside a syscall returns to it, not to EL0.
        if self.previous as u32 == 0 || self.previous >> 32 != self.tid & 0xFFFF_FFFF {
            note_last(self.tid, CTX_FAULT | kind as u32);
        }
        calltrace::record(calltrace::FAULT_EXIT, kind as u32, elapsed);
    }
}

/// Charge the time since this CPU's last anonymous stage mark to `stage`
/// (`ANON_*`) while a fault scope is open here. The mark's own bookkeeping
/// lands in no stage: the clock is read again after recording.
#[inline(always)]
pub fn anon_mark(stage: usize) {
    if GATE.live() == 0 {
        return;
    }
    let marks = &ANON_MARKS[this_cpu().min(MAX_CPUS - 1)];
    if marks.open.load(Ordering::Relaxed) == 0 {
        return;
    }
    let elapsed = ordered_now().wrapping_sub(marks.last.load(Ordering::Relaxed));
    let stage = stage.min(ANON_STAGES - 1);
    marks.time[stage].fetch_add(elapsed, Ordering::Relaxed);
    marks.count[stage].fetch_add(1, Ordering::Relaxed);
    marks.last.store(ordered_now(), Ordering::Relaxed);
}

/// Count `count` in anonymous stage `stage` of this CPU's open fault, with no time.
#[inline(always)]
pub fn anon_count(stage: usize, count: u64) {
    if GATE.live() == 0 {
        return;
    }
    let marks = &ANON_MARKS[this_cpu().min(MAX_CPUS - 1)];
    if marks.open.load(Ordering::Relaxed) != 0 {
        marks.count[stage.min(ANON_STAGES - 1)].fetch_add(count, Ordering::Relaxed);
    }
}

/// Name the kind of the fault the current thread is resolving.
#[inline(always)]
pub fn fault_kind(kind: u32) {
    if !active() {
        return;
    }
    let (tid, _) = current_ids();
    let slot = context_slot(tid);
    let word = slot.load(Ordering::Relaxed);
    if word >> 32 == tid & 0xFFFF_FFFF && (word as u32) & 0xFFFF_0000 == CTX_FAULT {
        slot.store(context_word(tid, CTX_FAULT | kind), Ordering::Relaxed);
    }
}

/// One block request: count, bytes and the time from issue to completion.
pub struct BlockScope {
    start: u64,
    generation: u64,
    kind: usize,
    bytes: u64,
    _stage: Stage,
}

impl BlockScope {
    #[inline(always)]
    pub fn enter(kind: usize, bytes: usize) -> Self {
        let _stage = Stage::enter(TAG_DEVICE);
        let generation = GATE.live();
        if generation == 0 {
            return Self { start: 0, generation: 0, kind, bytes: 0, _stage };
        }
        let (tid, _) = current_ids();
        IO_MARKS[(tid as usize) & (TID_SLOTS - 1)].fetch_add(1, Ordering::Relaxed);
        Self { start: now(), generation, kind: kind.min(2), bytes: bytes as u64, _stage }
    }
}

impl Drop for BlockScope {
    #[inline(always)]
    fn drop(&mut self) {
        if self.generation == 0 {
            return;
        }
        let elapsed = now().wrapping_sub(self.start);
        let (kind, bytes) = (self.kind, self.bytes);
        write(self.generation, |_| {
            BLOCK_COUNT[kind].fetch_add(1, Ordering::Relaxed);
            BLOCK_BYTES[kind].fetch_add(bytes, Ordering::Relaxed);
            BLOCK_TIME[kind].fetch_add(elapsed, Ordering::Relaxed);
        });
    }
}

/// The counter read ordered after the instructions before it, so a stage's
/// end is not taken early.
#[inline(always)]
fn ordered_now() -> u64 {
    let value: u64;
    // SAFETY: an instruction barrier and a counter read have no side effects.
    unsafe { core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) value, options(nomem, nostack)) };
    value
}

/// A stopwatch over a sequence of stages, each charged to a work counter
/// (`lap`). The counter's own bookkeeping lands in no stage: each lap reads
/// the clock again after recording. Idle (no capture live), it costs one load.
pub struct Lap {
    generation: u64,
    at: u64,
}

impl Lap {
    #[inline(always)]
    pub fn start() -> Self {
        let generation = GATE.live();
        Self { generation, at: if generation == 0 { 0 } else { ordered_now() } }
    }

    /// Charge the time since the last lap (or the start) to `slot`, and count it.
    #[inline(always)]
    pub fn lap(&mut self, slot: usize) {
        if self.generation == 0 {
            return;
        }
        let elapsed = ordered_now().wrapping_sub(self.at);
        let slot = slot.min(WORK_SLOTS - 1);
        write(self.generation, |_| {
            WORK_COUNT[slot].fetch_add(1, Ordering::Relaxed);
            WORK_TIME[slot].fetch_add(elapsed, Ordering::Relaxed);
        });
        self.at = ordered_now();
    }

    /// Restart the stopwatch without charging anything.
    #[inline(always)]
    pub fn skip(&mut self) {
        if self.generation != 0 {
            self.at = ordered_now();
        }
    }
}

/// A checkpoint step (`CK_*`): its samples carry `tag`, and its wall time
/// from entry to drop is charged to the step's work slot. Idle (no capture
/// live), it costs two loads.
pub struct Step {
    _stage: Stage,
    lap: Lap,
    slot: usize,
}

impl Step {
    /// A step with its own tag, `TAG_STEP + step`.
    #[inline(always)]
    pub fn enter(step: usize) -> Self {
        Self::tagged(TAG_STEP + step as u32, step)
    }

    /// A step whose samples carry an existing tag.
    #[inline(always)]
    pub fn tagged(tag: u32, step: usize) -> Self {
        Self { _stage: Stage::enter(tag), lap: Lap::start(), slot: WORK_CK_STEP + step.min(CK_STEPS - 1) }
    }
}

impl Drop for Step {
    #[inline(always)]
    fn drop(&mut self) {
        self.lap.lap(self.slot);
    }
}

/// Count one slab event (`WORK_SLAB_*`) on this CPU while a capture is
/// live, without masking interrupts. A migration between reading the CPU
/// and the add lands the count on the CPU left, where it is still summed.
#[inline(always)]
pub fn slab_count(slot: usize) {
    if GATE.live() == 0 {
        return;
    }
    let index = slot.saturating_sub(WORK_SLAB_TAKE_HIT).min(SLAB_SLOTS - 1);
    SLAB_WORK[tally_cpu()][index].fetch_add(1, Ordering::Relaxed);
}

/// `slot`'s count for a capture: `WORK_COUNT`, plus the per-CPU slab
/// counts for a `WORK_SLAB_*` slot.
fn work_total(slot: usize) -> u64 {
    let mut total = WORK_COUNT[slot].load(Ordering::Relaxed);
    if (WORK_SLAB_TAKE_HIT..=WORK_SLAB_DRAIN_TIMEOUT).contains(&slot) {
        for cpu in SLAB_WORK.iter() {
            total += cpu[slot - WORK_SLAB_TAKE_HIT].load(Ordering::Relaxed);
        }
    }
    total
}

/// Count one event in `slot`, with no time.
#[inline(always)]
pub fn work_count(slot: usize) {
    let generation = GATE.live();
    let slot = slot.min(WORK_SLOTS - 1);
    write(generation, |_| {
        WORK_COUNT[slot].fetch_add(1, Ordering::Relaxed);
    });
}

/// Count `count` events in `slot`, with no time.
#[inline(always)]
pub fn work_add(slot: usize, count: u64) {
    let generation = GATE.live();
    let slot = slot.min(WORK_SLOTS - 1);
    write(generation, |_| {
        WORK_COUNT[slot].fetch_add(count, Ordering::Relaxed);
    });
}

/// Count a copy-on-write fault on the page right after this CPU's previous
/// one in the same table (`WORK_COW_NEXT_PAGE`): a forward run of writes.
#[inline(always)]
pub fn note_cow_page(root: u64, page: u64) {
    let generation = GATE.live();
    if generation == 0 {
        return;
    }
    write(generation, |_| {
        let cpu = this_cpu().min(MAX_CPUS - 1);
        let last = LAST_COW_PAGE[cpu].swap(page, Ordering::Relaxed);
        let last_root = LAST_COW_ROOT[cpu].swap(root, Ordering::Relaxed);
        if last_root == root && last.wrapping_add(1) == page {
            WORK_COUNT[WORK_COW_NEXT_PAGE].fetch_add(1, Ordering::Relaxed);
        }
    });
}

// ---------------------------------------------------------------- images

/// The capture whose image records may be added (`gate::Gate::images`): it
/// stays open after the capture closes to samples, until stop's snapshot.
#[inline(always)]
fn image_generation() -> u64 {
    GATE.images()
}

/// Record the path a file was opened or exec'd by, while started. Process
/// context only.
pub fn note_name(mount: usize, ino: u64, path: &[u8]) {
    let generation = image_generation();
    if generation == 0 {
        return;
    }
    let mount = mount as u64;
    let mut name = Name { mount, ino, len: 0, _pad: 0, path: [0; NAME_BYTES] };
    // Keep the end of a long path: the file name is what identifies an image.
    let kept = &path[path.len().saturating_sub(NAME_BYTES)..];
    name.path[..kept.len()].copy_from_slice(kept);
    name.len = kept.len() as u32;
    with_tables(|tables| {
        // A start since the check cleared the tables for its own capture.
        if image_generation() != generation
            || tables.names.iter().any(|seen| seen.mount == mount && seen.ino == ino)
        {
            return;
        }
        if tables.names.len() >= tables.names.capacity().min(NAME_CAPACITY) {
            tables.names_dropped += 1;
            return;
        }
        tables.names.push(name);
    });
}

/// The whole address space: the range of an exit's, an exec's or stop's records.
const ALL: (u64, u64) = (0, u64::MAX);

/// The executable file mappings of `space`, process `pid`'s, that cover any
/// address of `[start, end)`, as in-place records stamped while the mapping
/// lock is held: each was in place at that time.
fn images_of(
    space: &crate::memory::address_space::AddressSpace,
    pid: u64,
    (start, end): (u64, u64),
) -> Option<Vec<Image>> {
    let mapping = space.read();
    let ts = now();
    let wanted = |vma: &crate::memory::vma::Vma| {
        vma.prot.contains(crate::memory::vma::Protection::EXEC)
            && vma.backing.is_some()
            && vma.start.as_u64() < end
            && start < vma.end.as_u64()
    };
    let mut found: Vec<Image> = Vec::new();
    found.try_reserve_exact(mapping.vmas.iter().filter(|vma| wanted(vma)).count()).ok()?;
    for vma in mapping.vmas.iter().filter(|vma| wanted(vma)) {
        let Some(backing) = vma.backing.as_ref() else {
            continue;
        };
        let (mount, ino, pgoff) = backing.profile_identity(vma.start.as_u64());
        found.push(Image {
            ts,
            begin: ts,
            pid: pid as u32,
            prot: vma.prot.bits() as u32,
            start: vma.start.as_u64(),
            end: vma.end.as_u64(),
            pgoff,
            mount: mount as u64,
            ino,
        });
    }
    Some(found)
}

/// Add in-place records to capture `generation`. A mapping recorded again
/// while it is still its process's latest record at that address (each thread
/// of a process exits, say) keeps one record at its latest time
/// (`images::merge_slot`).
fn record_images(generation: u64, found: Vec<Image>) {
    if found.is_empty() {
        return;
    }
    with_tables(|tables| {
        if image_generation() != generation {
            return;
        }
        for image in found {
            let recent = tables.images.len().saturating_sub(256);
            if let Some(index) = images::merge_slot(&tables.images[recent..], &image) {
                let seen = &mut tables.images[recent + index];
                seen.ts = seen.ts.max(image.ts);
                seen.begin = seen.ts;
                continue;
            }
            if tables.images.len() >= tables.images.capacity().min(IMAGE_CAPACITY) {
                tables.images_dropped += 1;
                continue;
            }
            tables.images.push(image);
        }
    });
}

/// Record the current process's executable file mappings at an exit or
/// exit_group, which take them away. Process context only, while started.
pub fn snapshot_current_images() {
    let generation = image_generation();
    if generation == 0 {
        return;
    }
    let (_, pid) = current_ids();
    let Some(space) = crate::memory::address_space::current() else {
        return;
    };
    if let Some(found) = images_of(&space, pid, ALL) {
        record_images(generation, found);
    }
}

/// Record each running process's executable file mappings: stop's record of
/// each mapping still in place, after the last sample. Process context only.
fn snapshot_all_images(generation: u64) {
    let spaces: Vec<(u64, Arc<crate::memory::address_space::AddressSpace>)> =
        crate::process::with_process_manager(|manager| {
            let mut spaces = Vec::new();
            for (pid, process) in manager.iter_processes() {
                if let Some(space) = process.address_space.as_ref() {
                    if spaces.try_reserve(1).is_err() {
                        break;
                    }
                    spaces.push((pid.as_u64(), space.clone()));
                }
            }
            spaces
        })
        .unwrap_or_default();
    for (pid, space) in spaces {
        if let Some(found) = images_of(&space, pid, ALL) {
            record_images(generation, found);
        }
    }
}

/// A syscall that can remove the executable mappings in a range (munmap,
/// mprotect or a fixed mmap: their range; execve: the whole space). Before it
/// runs, each executable mapping covering the range is recorded as a change:
/// in place at the read before (`begin`), end unknown (`ts` = `u64::MAX`).
/// When it returns, the read after closes each change: `ts` is that read's
/// time for a mapping it removed, and a mapping it left in place is marked
/// `KEPT`. A change still open when stop closes image recording keeps its
/// unknown end, and the report calls each sample after its `begin` at its
/// addresses ambiguous.
pub struct MappingChange {
    generation: u64,
    pid: u64,
    range: (u64, u64),
    /// The table index of each change record this syscall opened.
    slots: Vec<usize>,
}

impl MappingChange {
    /// Open the change records of a munmap, mprotect or fixed mmap of `len`
    /// bytes at `addr` (page-rounded out). Process context, before the syscall.
    pub fn enter(addr: u64, len: u64) -> Option<Self> {
        let page = crate::syscall::memory_common::PAGE_SIZE;
        let end = addr.saturating_add(len).saturating_add(page - 1) & !(page - 1);
        Self::open((addr & !(page - 1), end))
    }

    /// Open the change records of an execve: each executable mapping.
    pub fn exec() -> Option<Self> {
        Self::open(ALL)
    }

    fn open(range: (u64, u64)) -> Option<Self> {
        let generation = image_generation();
        if generation == 0 {
            return None;
        }
        let (_, pid) = current_ids();
        let space = crate::memory::address_space::current()?;
        let before = images_of(&space, pid, range)?;
        if before.is_empty() {
            return None;
        }
        let mut slots: Vec<usize> = Vec::new();
        slots.try_reserve_exact(before.len()).ok()?;
        with_tables(|tables| {
            if image_generation() != generation {
                return;
            }
            for mut image in before {
                if tables.images.len() >= tables.images.capacity().min(IMAGE_CAPACITY) {
                    tables.images_dropped += 1;
                    continue;
                }
                image.ts = u64::MAX;
                image.prot |= images::ENDED;
                slots.push(tables.images.len());
                tables.images.push(image);
            }
        });
        if slots.is_empty() {
            return None;
        }
        Some(Self { generation, pid, range, slots })
    }

    /// Close this syscall's change records. Process context, after it; after
    /// an execve that succeeded, in the new image.
    pub fn finish(self) {
        let Some(space) = crate::memory::address_space::current() else {
            return;
        };
        let Some(after) = images_of(&space, self.pid, self.range) else {
            return;
        };
        let ts = after.first().map_or_else(now, |image| image.ts);
        with_tables(|tables| {
            if image_generation() != self.generation {
                return;
            }
            for &slot in self.slots.iter() {
                let Some(record) = tables.images.get_mut(slot) else {
                    continue;
                };
                if after.iter().any(|kept| kept.same_mapping(record)) {
                    record.prot |= images::KEPT;
                } else {
                    record.ts = ts;
                }
            }
        });
    }
}

// ---------------------------------------------------------------- control

const OP_START: u64 = 0;
const OP_STOP: u64 = 1;
const OP_RESET: u64 = 2;
const OP_DUMP_SIZE: u64 = 3;
const OP_DUMP_READ: u64 = 4;
const OP_STATUS: u64 = 5;
const OP_DUMP_PIN: u64 = 6;
/// The most one dump read copies.
const DUMP_CHUNK: usize = 1 << 20;

const EINVAL: u64 = 22;
const EBUSY: u64 = 16;
const ENOMEM: u64 = 12;
const EFAULT: u64 = 14;
const ESTALE: u64 = 116;

type Control<'a> = gate::Control<'a, MAX_CPUS>;

/// `profile(op, a1, a2, a3, a4)`: start, stop, reset, the status (1 while
/// started), and the three steps of a dump: its pin (`OP_DUMP_PIN`), its size
/// (`a1` the pin) and a read (`a1` offset, `a2` buffer, `a3` length, `a4` the
/// pin). A dump step is EBUSY while a capture is live and ESTALE once the
/// contents it pinned have changed, so a dump spanning a reset or a new
/// capture fails rather than mixing the two.
/// One operation other than status runs at a time; another gets EBUSY.
pub fn sys_profile(args: [u64; 6]) -> SyscallResult {
    if args[0] == OP_STATUS {
        return SyscallResult::Ok(u64::from(active()));
    }
    let Some(control) = GATE.control() else {
        return SyscallResult::Err(EBUSY);
    };
    match args[0] {
        OP_START => start(&control),
        OP_STOP => stop(&control),
        OP_RESET => {
            if active() {
                return SyscallResult::Err(EBUSY);
            }
            reset_state();
            control.clear();
            SyscallResult::Ok(0)
        }
        OP_DUMP_PIN => {
            if active() {
                return SyscallResult::Err(EBUSY);
            }
            SyscallResult::Ok(control.contents())
        }
        OP_DUMP_SIZE => match control.dump(args[1]) {
            Ok(()) => SyscallResult::Ok(dump_size() as u64),
            Err(refusal) => SyscallResult::Err(refused(refusal)),
        },
        OP_DUMP_READ => match control.dump(args[4]) {
            Ok(()) => dump_read(args[1], args[2], args[3]),
            Err(refusal) => SyscallResult::Err(refused(refusal)),
        },
        _ => SyscallResult::Err(EINVAL),
    }
}

fn refused(refusal: gate::DumpRefusal) -> u64 {
    match refusal {
        gate::DumpRefusal::Live => EBUSY,
        gate::DumpRefusal::Stale => ESTALE,
    }
}

/// Clear the samples, counters and tables. No capture is live, and the caller
/// holds the control token, so no writer is inside.
fn reset_state() {
    futex::reset();
    calltrace::reset();
    for cpu in CPUS.iter() {
        for field in [
            &cpu.dropped, &cpu.idle_samples, &cpu.ticks, &cpu.irq_time, &cpu.idle_time,
            &cpu.idle_since, &cpu.ctxsw, &cpu.irqs, &cpu.return_pc, &cpu.return_at,
        ] {
            field.store(0, Ordering::Relaxed);
        }
        cpu.len.store(0, Ordering::Release);
    }
    for table in [&SYS_COUNT, &SYS_DONE, &SYS_TIME, &SYS_MAX] {
        for slot in table.iter() {
            slot.store(0, Ordering::Relaxed);
        }
    }
    for table in [&FAULT_COUNT, &FAULT_TIME] {
        for slot in table.iter() {
            slot.store(0, Ordering::Relaxed);
        }
    }
    for table in [&BLOCK_COUNT, &BLOCK_BYTES, &BLOCK_TIME] {
        for slot in table.iter() {
            slot.store(0, Ordering::Relaxed);
        }
    }
    for table in [&WORK_COUNT, &WORK_TIME] {
        for slot in table.iter() {
            slot.store(0, Ordering::Relaxed);
        }
    }
    for cpu in SLAB_WORK.iter() {
        for slot in cpu.iter() {
            slot.store(0, Ordering::Relaxed);
        }
    }
    for table in [&LAST_COW_PAGE, &LAST_COW_ROOT] {
        for slot in table.iter() {
            slot.store(0, Ordering::Relaxed);
        }
    }
    with_tables(|tables| {
        tables.images.clear();
        tables.names.clear();
        tables.images_dropped = 0;
        tables.names_dropped = 0;
    });
    START.store(0, Ordering::Relaxed);
    STOP.store(0, Ordering::Relaxed);
}

/// Time the unit costs the per-call tallies are read against, on this CPU in
/// this guest: a preemption_hold/preemption_release pair, an IRQ mask and restore
/// as `update_preempt_count` does it, a kernel `SpinLock` acquire and release,
/// a counter read, and the mount-table lookups a cache-only stat makes. Each
/// is the fastest of eight rounds of `CAL_ROUND`, so a round an interrupt
/// landed in does not count. No capture is live, so the slots are written
/// directly.
fn calibrate() {
    static CAL_LOCK: crate::sync::SpinLock<u64> = crate::sync::SpinLock::new(0);
    let fastest = |run: &dyn Fn()| {
        (0..8)
            .map(|_| {
                let begin = ordered_now();
                for _ in 0..CAL_ROUND {
                    run();
                }
                ordered_now().wrapping_sub(begin)
            })
            .min()
            .unwrap_or(0)
    };
    let preempt = fastest(&|| {
        crate::per_cpu::preemption_hold();
        crate::per_cpu::preemption_release();
    });
    let mask = fastest(&|| {
        let daif: u64;
        // SAFETY: masks IRQ and FIQ, then restores the saved DAIF, as
        // `update_preempt_count` does.
        unsafe {
            core::arch::asm!("mrs {}, daif", "msr daifset, #3", out(reg) daif, options(nostack));
            core::arch::asm!("msr daif, {}", in(reg) daif, options(nostack));
        }
    });
    let lock = fastest(&|| {
        *CAL_LOCK.lock() += 1;
    });
    let clock = fastest(&|| {
        core::hint::black_box(ordered_now());
    });
    // The mount-table lookups a cache-only stat makes: a virtual-cover probe
    // and a cover probe for a key no mount covers, and the namespace root.
    let cover = fastest(&|| {
        core::hint::black_box(crate::fs::vfs::mount::virtual_cover((usize::MAX, 0), b"profile"));
    });
    let enter = fastest(&|| {
        core::hint::black_box(crate::fs::vfs::mount::enter((usize::MAX, 0)));
    });
    let root = fastest(&|| {
        let id = crate::fs::vfs::mount::find_mount("/").unwrap_or(usize::MAX);
        core::hint::black_box(crate::fs::vfs::mount::root_inode(id));
    });
    for (slot, time) in [
        (WORK_CAL_MOUNT_COVER, cover),
        (WORK_CAL_MOUNT_ENTER, enter),
        (WORK_CAL_MOUNT_ROOT, root),
        (WORK_CAL_PREEMPT, preempt),
        (WORK_CAL_IRQ_MASK, mask),
        (WORK_CAL_LOCK, lock),
        (WORK_CAL_CLOCK, clock),
    ] {
        WORK_COUNT[slot].store(CAL_ROUND, Ordering::Relaxed);
        WORK_TIME[slot].store(time, Ordering::Relaxed);
    }
}

/// Open a new capture: the previous one's samples, counters and tables go.
fn start(control: &Control<'_>) -> SyscallResult {
    if active() {
        return SyscallResult::Err(EBUSY);
    }
    if CPUS.iter().any(|cpu| cpu.ring.load(Ordering::Acquire).is_null()) {
        return SyscallResult::Err(ENOMEM);
    }
    let frequency = crate::arch_impl::aarch64::timer::frequency_hz();
    if frequency == 0 {
        return SyscallResult::Err(EINVAL);
    }
    reset_state();
    calibrate();
    INTERVAL.store((frequency / SAMPLE_HZ).max(1), Ordering::Relaxed);
    let now = now();
    for (index, cpu) in CPUS.iter().enumerate() {
        cpu.ctxsw_start.store(
            crate::tracing::providers::counters::CTX_SWITCH_TOTAL.get_cpu(index),
            Ordering::Relaxed,
        );
        cpu.irq_start.store(
            crate::tracing::providers::counters::IRQ_TOTAL.get_cpu(index),
            Ordering::Relaxed,
        );
        let idle = crate::task::scheduler::is_cpu_idle(index);
        cpu.idle_since.store(if idle { now } else { 0 }, Ordering::Relaxed);
    }
    START.store(now, Ordering::Relaxed);
    STOP.store(0, Ordering::Relaxed);
    control.open();
    SyscallResult::Ok(0)
}

/// Close the capture and wait until no CPU is writing it, then record each
/// running process's mappings still in place, then close image recording
/// (`gate::Control::stop`), so the samples are older than those records
/// (claim-lint:ok: tests/profile_gate.rs drives the order).
fn stop(control: &Control<'_>) -> SyscallResult {
    let stopped = control.stop(core::hint::spin_loop, |generation| {
        let now = now();
        STOP.store(now, Ordering::Relaxed);
        for (index, cpu) in CPUS.iter().enumerate() {
            let since = cpu.idle_since.swap(0, Ordering::Relaxed);
            if since != 0 && now > since {
                cpu.idle_time.fetch_add(now - since, Ordering::Relaxed);
            }
            let switches = crate::tracing::providers::counters::CTX_SWITCH_TOTAL.get_cpu(index);
            cpu.ctxsw.store(switches.saturating_sub(cpu.ctxsw_start.load(Ordering::Relaxed)), Ordering::Relaxed);
            let irqs = crate::tracing::providers::counters::IRQ_TOTAL.get_cpu(index);
            cpu.irqs.store(irqs.saturating_sub(cpu.irq_start.load(Ordering::Relaxed)), Ordering::Relaxed);
        }
        snapshot_all_images(generation);
    });
    if !stopped {
        return SyscallResult::Err(EINVAL);
    }
    // An image writer checks that recording is open under the table lock, so
    // once this CPU has held the lock, no writer is still adding a record
    // (claim-lint:ok: `with_tables` is the only path that adds one).
    with_tables(|_| ());
    SyscallResult::Ok(0)
}

/// Writes the part of a byte stream that falls in `[offset, offset + out.len())`.
struct Window<'a> {
    position: u64,
    offset: u64,
    out: &'a mut [u8],
    written: usize,
}

impl Window<'_> {
    fn bytes(&mut self, bytes: &[u8]) {
        let start = self.position;
        let end = start + bytes.len() as u64;
        let window_end = self.offset + self.out.len() as u64;
        if end > self.offset && start < window_end {
            let from = self.offset.max(start);
            let to = window_end.min(end);
            let source = &bytes[(from - start) as usize..(to - start) as usize];
            let at = (from - self.offset) as usize;
            self.out[at..at + source.len()].copy_from_slice(source);
            self.written = self.written.max(at + source.len());
        }
        self.position = end;
    }

    fn u32(&mut self, value: u32) {
        self.bytes(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.bytes(&value.to_le_bytes());
    }

    /// A section of `len` bytes at `data`, skipped without reading when it
    /// does not reach the window.
    ///
    /// # Safety
    /// `data` is readable for `len` bytes, and no writer changes them meanwhile.
    unsafe fn raw(&mut self, data: *const u8, len: usize) {
        let window_end = self.offset + self.out.len() as u64;
        if self.position + len as u64 <= self.offset || self.position >= window_end {
            self.position += len as u64;
            return;
        }
        // SAFETY: the caller's contract.
        self.bytes(unsafe { core::slice::from_raw_parts(data, len) });
    }
}

/// The dump, in little-endian byte order:
///
/// ```text
/// header   magic "BXPROF1\0", u32 version, u32 cpus,
///          u64 counter Hz, u64 sample Hz, u64 start, u64 stop (CNTVCT),
///          u32 syscall slots, u32 fault kinds, u32 ring samples, u32 sample bytes,
///          u32 images, u32 names, u32 name bytes, u32 cpu fields,
///          u64 images dropped, u64 names dropped
/// cpus     per CPU, `CPU_FIELDS` u64: samples, dropped, idle samples, sampler
///          ticks, irq time, idle time, context switches, IRQs, then zeros
/// syscalls per slot: u64 count, completed, total time, longest
/// faults   per kind (anon, file-cache, file-io, cow, other): u64 count, time
/// block    read, write, flush: u64 requests, bytes, time
/// work     u32 counters, u32 name bytes, then per counter its NUL-padded
///          name, u64 count, time (`WORK_NAMES`; version 3)
/// images   `Image` records (64 bytes: `images::Image`)
/// names    `Name` records (224 bytes)
/// samples  each CPU's `Sample` records (32 bytes), CPU 0 first
/// futex    u64 records kept, u64 records dropped, then per record:
///          u64 entry time, u64 SVC PC, u64 LR call site, i64 result,
///          u32 pid, u32 raw op, u32 flags (bit 0 queued, bit 1 completed),
///          u32 reserved
/// calls    u64 records kept, u64 records dropped, then per record
///          (`calltrace`; version 5): u64 time, u64 value, u32 tid, u32 pid,
///          u16 point, u16 cpu, u32 syscall number or fault kind
/// ```
///
/// The caller holds the control token with no capture live, so the samples
/// and counters do not change while it runs (`gate`).
fn dump_into(window: &mut Window<'_>) {
    with_tables(|tables| {
        window.bytes(DUMP_MAGIC);
        window.u32(DUMP_VERSION);
        window.u32(MAX_CPUS as u32);
        window.u64(crate::arch_impl::aarch64::timer::frequency_hz());
        window.u64(SAMPLE_HZ);
        window.u64(START.load(Ordering::Relaxed));
        window.u64(STOP.load(Ordering::Relaxed));
        window.u32(SYSCALL_SLOTS as u32);
        window.u32(FAULT_KINDS as u32);
        window.u32(RING_SAMPLES as u32);
        window.u32(core::mem::size_of::<Sample>() as u32);
        window.u32(tables.images.len() as u32);
        window.u32(tables.names.len() as u32);
        window.u32(NAME_BYTES as u32);
        window.u32(CPU_FIELDS as u32);
        window.u64(tables.images_dropped);
        window.u64(tables.names_dropped);
        for cpu in CPUS.iter() {
            let fields = [
                cpu.len.load(Ordering::Acquire) as u64,
                cpu.dropped.load(Ordering::Relaxed),
                cpu.idle_samples.load(Ordering::Relaxed),
                cpu.ticks.load(Ordering::Relaxed),
                cpu.irq_time.load(Ordering::Relaxed),
                cpu.idle_time.load(Ordering::Relaxed),
                cpu.ctxsw.load(Ordering::Relaxed),
                cpu.irqs.load(Ordering::Relaxed),
            ];
            for field in fields {
                window.u64(field);
            }
            for _ in fields.len()..CPU_FIELDS {
                window.u64(0);
            }
        }
        for slot in 0..SYSCALL_SLOTS {
            window.u64(SYS_COUNT[slot].load(Ordering::Relaxed));
            window.u64(SYS_DONE[slot].load(Ordering::Relaxed));
            window.u64(SYS_TIME[slot].load(Ordering::Relaxed));
            window.u64(SYS_MAX[slot].load(Ordering::Relaxed));
        }
        for kind in 0..FAULT_KINDS {
            window.u64(FAULT_COUNT[kind].load(Ordering::Relaxed));
            window.u64(FAULT_TIME[kind].load(Ordering::Relaxed));
        }
        for kind in 0..3 {
            window.u64(BLOCK_COUNT[kind].load(Ordering::Relaxed));
            window.u64(BLOCK_BYTES[kind].load(Ordering::Relaxed));
            window.u64(BLOCK_TIME[kind].load(Ordering::Relaxed));
        }
        window.u32(WORK_SLOTS as u32);
        window.u32(WORK_NAME_BYTES as u32);
        for slot in 0..WORK_SLOTS {
            let mut name = [0u8; WORK_NAME_BYTES];
            name[..WORK_NAMES[slot].len()].copy_from_slice(WORK_NAMES[slot].as_bytes());
            window.bytes(&name);
            window.u64(work_total(slot));
            window.u64(WORK_TIME[slot].load(Ordering::Relaxed));
        }
        // SAFETY: each table's initialized elements, viewed as bytes, under
        // the table lock.
        unsafe {
            window.raw(
                tables.images.as_ptr().cast(),
                tables.images.len() * core::mem::size_of::<Image>(),
            );
            window.raw(
                tables.names.as_ptr().cast(),
                tables.names.len() * core::mem::size_of::<Name>(),
            );
        }
    });
    for cpu in CPUS.iter() {
        let len = cpu.len.load(Ordering::Acquire);
        let ring = cpu.ring.load(Ordering::Acquire);
        if ring.is_null() {
            continue;
        }
        // SAFETY: the first `len` samples are written, and with no capture
        // live and the control token held, no writer touches the ring.
        unsafe { window.raw(ring.cast(), len * core::mem::size_of::<Sample>()) };
    }
    futex::dump(window);
    calltrace::dump(window);
}

fn dump_size() -> usize {
    let mut empty: [u8; 0] = [];
    let mut window = Window { position: 0, offset: u64::MAX / 2, out: &mut empty, written: 0 };
    dump_into(&mut window);
    window.position as usize
}

/// The caller holds the control token, and the contents are the ones the
/// dump pinned (`gate::Control::dump`).
fn dump_read(offset: u64, buffer: u64, len: u64) -> SyscallResult {
    let len = (len as usize).min(DUMP_CHUNK);
    let mut out: Vec<u8> = Vec::new();
    if out.try_reserve_exact(len).is_err() {
        return SyscallResult::Err(ENOMEM);
    }
    out.resize(len, 0);
    let mut window = Window { position: 0, offset, out: &mut out, written: 0 };
    dump_into(&mut window);
    let written = window.written;
    if written == 0 {
        return SyscallResult::Ok(0);
    }
    match crate::syscall::userptr::write_user_bytes(buffer, out.as_ptr(), written) {
        Ok(()) => SyscallResult::Ok(written as u64),
        Err(_) => SyscallResult::Err(EFAULT),
    }
}
