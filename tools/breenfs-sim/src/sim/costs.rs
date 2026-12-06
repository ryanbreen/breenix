//! The modeled constants. Each one has a single physical meaning and a
//! source; they are not fitted to rows. The host executes the filesystem code
//! itself (timed natively); these stand in only for what the host does not
//! execute: the guest's syscall entry and exit, descriptor installation,
//! cross-CPU wakes, the wakee's resume and the virtio-blk device.

/// One syscall's entry and exit on the ARM64 guest: the mean of
/// clock_gettime, the cheapest syscall, in profile fsprof-42b5f29-20261206-a
/// (0.126 us).
pub const SYSCALL_NS: u64 = 126;

/// Installing a prepared descriptor in the process's table under the process
/// manager (lane J's openat split: "descriptor" 0.39 us).
pub const FD_INSTALL_NS: u64 = 390;

/// Removing a descriptor from the table and dropping its description at
/// close, apart from what the filesystem's release does (timed natively):
/// close's mean in the profile's small-files case (0.23 us) less one syscall.
pub const FD_CLOSE_NS: u64 = 230 - SYSCALL_NS;

/// A cross-CPU wake: the SGI the waker sends under HVF (lane H, about 2.3 us).
pub const WAKE_IPI_NS: u64 = 2_300;

/// The woken thread's resume on its CPU: the same HVF exit on the receiving
/// side as the sender's (assumed equal to `WAKE_IPI_NS`; no separate
/// measurement exists).
pub const WAKE_RESUME_NS: u64 = 2_300;

/// A contended mount-lock hand-off: the releaser's wake of the parked
/// waiter and the waiter's resume.
pub const LOCK_HANDOFF_NS: u64 = WAKE_IPI_NS + WAKE_RESUME_NS;

/// Guest memory in the rig (userland/bbench/rig.py: the toolchain suites'
/// minimum guest memory, 2048 MiB).
pub const GUEST_MEMORY: u64 = 2048 << 20;

/// Frames that could hold dirty data in the rig guest at the rows' start:
/// the 1951 MiB the guest kernel manages (its boot line) less the kernel
/// image, heap, buffer cache and user processes (assumed 160 MiB in total;
/// the boot heap is about 12 MiB and the buffer cache bound 61 MiB; the
/// profile does not record the rest).
pub const DIRTYABLE_FRAMES: u64 = ((1951 - 160) << 20) / 4096;

/// BreenFS mounts that share the guest's dirty pool and hold dirty pages
/// while the rows run: the root, and the volatile /tmp and /run volume the
/// boot formats (vfs/boot.rs), where the rig's services write. The
/// background threshold is split between them (dirty_limit.rs
/// mount_background). Assumed: the rig does not record it.
pub const WRITER_MOUNTS: usize = 2;

/// The device-write chain the virtio-blk driver uses with 2 GiB of guest
/// memory: a pool of ram/256 = 8 MiB over 16 chains (block_mmio.rs init and
/// blk_queue.rs pool_plan) gives 512 KiB chains and an 8 MiB window.
pub const CHAIN_BYTES: usize = 512 << 10;
pub const WINDOW_BYTES: usize = 16 * CHAIN_BYTES;

/// The device model, per block-layer call (the profile's Block I/O
/// "requests": one write_blocks, read_blocks or flush call each, of up to
/// one window, whose chains are in flight together).
#[derive(Clone, Copy, Debug)]
pub struct Device {
    /// Fixed cost of one write call.
    pub write_base_ns: f64,
    /// Transfer cost per MiB written.
    pub write_ns_per_mib: f64,
    /// Fixed cost of one read call.
    pub read_base_ns: f64,
    /// Transfer cost per MiB read.
    pub read_ns_per_mib: f64,
    /// Fixed cost of one flush.
    pub flush_base_ns: f64,
    /// Flush cost per MiB written since the previous flush.
    pub flush_ns_per_mib: f64,
    /// Flush cost per write call since the previous flush.
    pub flush_ns_per_request: f64,
}

/// From profile fsprof-42b5f29-20261206-a's Block I/O tables: write and
/// read waits per call against their bytes, and flush waits against the
/// bytes and calls since the previous flush, fitted by hand while the
/// simulator was built. Check: a 4 KiB append's fsync issues about 4.2 write
/// calls of about 19 KiB (model 32 us each; the profile's 134 us over 4.2
/// requests) and a flush after small writes (model about 125 us; the
/// profile's 137 us).
pub const DEVICE: Device = Device {
    write_base_ns: 28_100.0,
    write_ns_per_mib: 209_100.0,
    read_base_ns: 28_100.0,
    read_ns_per_mib: 209_100.0,
    flush_base_ns: 37_600.0,
    flush_ns_per_mib: 61_300.0,
    flush_ns_per_request: 33_100.0,
};
