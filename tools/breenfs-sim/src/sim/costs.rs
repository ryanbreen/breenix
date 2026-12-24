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

/// Guest memory in the rig (userspace/commands/bbench/rig.py: the toolchain suites'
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

/// The guest kernel's memcpy per MiB: rig check 8's sample 4 CPU profile
/// (profile kernel of 00e8d0eaa) put 546 samples at 4000 Hz in
/// `breenix_kmem_memcpy` while three kernel copies of the 1,027 MiB stream
/// ran (the drain's two and the virtio driver's copy into its DMA chains).
/// A started write (`device_start`) pays the driver's copy on the CPU that
/// submits it; the device's own time is the rest of the write's cost.
pub const GUEST_MEMCPY_NS_PER_MIB: u64 = 546 * 250_000 / (3 * 1_027);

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

/// Inputs from the single fresh sequential sample at 71da810d7. Keep this
/// capture's flush latency out of the older, mixed-workload device model.
pub fn sequential_profile() -> bool {
    std::env::var_os("BREENFS_SIM_SEQUENTIAL_PROFILE").is_some_and(|value| value == "1")
}

pub const SEQUENTIAL_DIRTYABLE_FRAMES: u64 = 1_905_428 / 4;

// Guest page-cache writes use the kernel's frame allocator and direct map.
// The simulator uses the host-test frame stand-ins. Their inode-edit span
// took 261 ms against 156 ms for the same 1 GiB of new pages in the guest.
pub const GUEST_PAGE_EDIT_FACTOR: f64 = 156.0 / 261.0;

// In the guest the write syscalls took 605.8 ms, including 505.7 ms inside
// BreenFS. Price the syscall's staging copy and allocation per MiB, less
// syscall entry/exit, which is already charged separately.
pub const GUEST_WRITE_STAGING_NS_PER_MIB: u64 = 97_600;

/// Guest VA work for a full checkpoint run. Of the 4 kHz worker samples,
/// 173 landed in `map_fresh` and 176 in `kva::release`. The host's copy
/// runs in both models. The direct-map control drops this charge for eligible runs.
pub const SEQUENTIAL_CHECKPOINT_VA_NS: u64 = (173 + 176) * 250_000 / 1024;

pub const SEQUENTIAL_DEVICE: Device = Device {
    // The profile counted 1,114 requests over 1,077,538,816 bytes in 273.43 ms.
    // Retain the standing per-request cost and price the rest per MiB.
    write_ns_per_mib: (273_430_750.0 - 1_114.0 * DEVICE.write_base_ns) / SEQUENTIAL_WRITE_MIB,
    // Root checkpoint flushes took 20.180 ms over 16 barriers. Seven other
    // flushes took 1.019 ms, an estimate of one small flush's fixed cost.
    // Their difference prices the bytes the root flushed. That charges its
    // final checkpoint for the data it drained instead of the mean charge
    // of every publication and superblock flush in the capture.
    flush_base_ns: SEQUENTIAL_FLUSH_BASE_NS,
    flush_ns_per_mib: (20_179_708.0 - 16.0 * SEQUENTIAL_FLUSH_BASE_NS) / SEQUENTIAL_WRITE_MIB,
    flush_ns_per_request: 0.0,
    ..DEVICE
};

const SEQUENTIAL_WRITE_MIB: f64 = 1_077_538_816.0 / (1 << 20) as f64;
const SEQUENTIAL_FLUSH_BASE_NS: f64 = 1_019_000.0 / 7.0;

/// Guest work the host build does not execute, from profile
/// bfs2-rc1-prof-221f5a8-20261206 (rig check 1's sitting; design 9.3). A
/// profile tally (an IRQ mask pair and an atomic add) costs 4.1-6.2 ns there
/// (between cal.irq-mask-pair and cal.preempt-pair), taken as 5 ns, and a
/// stage mark is one counter read (cal.clock-read, 9 ns); both are removed
/// from the stage times below.
///
/// The credential snapshot a path syscall takes under the process manager
/// (stat.creds, 113 ns less its pm-lock and lock tallies and its mark). The
/// simulator's syscalls use fixed credentials.
pub const CREDS_SNAPSHOT_NS: u64 = 113 - 2 * 5 - 9;

/// The kernel's pathname copy from user memory, with its user-pointer checks
/// (stat.copy-in, 77 ns less its uaccess tally and its mark). It replaces
/// the host's native run of the same copy, which runs no pointer checks.
pub const PATH_COPY_IN_NS: u64 = 77 - 5 - 9;

/// read's copy of each 4 KiB page into the user buffer, timed by PC samples
/// in the read syscall's context of the profile's sequential case (the
/// uaccess store blocks: 101 samples at 4000 Hz over 1 GiB = 262,144 pages,
/// 96 ns a page). It replaces the host's native run of the same copy. The
/// copy out of the cached page into the chunk buffer (`breenix_kmem_memcpy`,
/// 174 samples, 166 ns a page) is page-cache code and runs natively on the
/// host's stand-in. write's copy from user has no usable attribution: its
/// IRQ-masked stretches move samples to the unmask (`kva::release` holds 41%
/// of write's samples), so it stays native.
pub const READ_TO_USER_PAGE_NS: u64 = 101 * 250_000 / 262_144;

/// The rig's idle time between two samples of a paired round: the next
/// sample's dispatch less this one's dispatch and wall time, median over
/// the fsync case of rig check 1's journal half (16.4 ms; ssh dispatch,
/// bbench's start and its receipt's /proc reads). The sitting mode
/// (`sitting.rs`) idles the guest this long between samples.
pub const RIG_DISPATCH_GAP_NS: u64 = 16_400_000;
