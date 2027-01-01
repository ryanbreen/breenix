//! Process Filesystem (procfs)
//!
//! Provides a virtual filesystem mounted at /proc containing kernel and process
//! information. Unlike ext2, procfs doesn't use disk storage - all nodes are
//! virtual and generated on-demand.
//!
//! # Supported Entries
//!
//! ## Top-level files
//! - `/proc/uptime` - System uptime
//! - `/proc/version` - Kernel version
//! - `/proc/meminfo` - Memory statistics
//! - `/proc/cpuinfo` - CPU information
//!
//! ## Per-process entries (/proc/[pid]/)
//! - `/proc/[pid]/status` - Process name, state, parent, children, memory usage
//! - `/proc/[pid]/stat` - The same facts in Linux's one-line field layout
//! - `/proc/[pid]/cmdline` - The arguments the program was executed with
//! - `/proc/[pid]/exe` - Link to the executable
//! - `/proc/[pid]/ns/` - Links to the process's namespaces (`docs/users/namespaces.md`)
//!
//! ## Tracing entries (/proc/trace/)
//! - `/proc/trace/enable` - Tracing enable state (0/1)
//! - `/proc/trace/events` - List of available trace points
//! - `/proc/trace/buffer` - Trace buffer contents
//! - `/proc/trace/counters` - Trace counter values
//! - `/proc/trace/rx_counters` - Network receive counters for wheel
//! - `/proc/trace/providers` - Registered trace providers
//!
//! # Architecture
//!
//! ```text
//! sys_open("/proc/uptime")
//!         |
//!         v
//!     procfs_open()
//!         |
//!         v
//!     lookup_entry("/proc/uptime")
//!         |
//!         v
//!     Generate content dynamically
//! ```

mod net;
mod socket_tables;
pub mod bus;
pub mod sysfs;
mod sysfs_layout;
mod pid_stat;
mod reports;
pub mod report;
pub mod oom_score_adj;
mod pid_path;
mod holds;
pub(crate) mod memory;
pub(crate) use holds::{
    authorize, fd_target, follow_dir, follow_fd, held_node, list_held, may_open_to_write, memfd_link, mounted_object, rendered, write_user_ns, HeldFd,
};
pub(crate) use pid_path::number;
mod maps;
pub use pid_path::Hold;
mod system;
pub mod sysctl;
mod sysctl_values;
use sysctl::Sys;
pub use pid_path::TaskFile;
mod receive_counters;
pub(crate) mod status_memory;
mod text;

use crate::fs::attrs::{Kgid, Kuid};
use crate::process::pid_ns::PidNs;
use crate::process::{ProcessId, StartArea};
use crate::task::scheduler::pressure;
use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;
use text::{oom, render, Text, OUT_OF_MEMORY};

mod trace;
mod xhci;

pub use receive_counters::receive_counters_attrs;
pub use report::Content;

/// Breenix permissions for the P3 K4 catalog. Root owns the tree.
pub fn sysctl_attrs(path: &str) -> Option<crate::fs::attrs::InodeAttrs> {
    if !path.starts_with("/proc/sys") {
        return None;
    }
    let node = Sys::ALL.iter().find(|node| node.path() == path)?;
    Some(node.attrs())
}

/// Procfs entry types
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcEntryType {
    Sysctl(Sys),
    Bus(bus::Node),
    /// A node of the sysfs tree at /sys (K69, K70).
    Sysfs(sysfs::Node),
    /// /proc/uptime - system uptime
    Uptime,
    /// /proc/version - kernel version
    Version,
    /// /proc/meminfo - memory information
    MemInfo,
    /// /proc/cpuinfo - CPU information
    CpuInfo,
    /// /proc/trace - trace directory (virtual)
    TraceDir,
    /// /proc/trace/enable - tracing enable state
    TraceEnable,
    /// /proc/trace/events - available trace events
    TraceEvents,
    /// /proc/trace/buffer - trace buffer contents
    TraceBuffer,
    /// /proc/trace/counters - trace counter values
    TraceCounters,
    /// /proc/trace/rx_counters - TCP and NIC receive diagnostics, readable by wheel
    TraceReceiveCounters,
    /// /proc/trace/providers - registered providers
    TraceProviders,
    /// /proc/trace/teardown - per-PID teardown evidence directory
    TraceTeardownDir,
    /// /proc/trace/teardown/[pid] - per-PID teardown evidence
    TraceTeardownPid(u64),
    /// /proc/slabinfo - slab allocator statistics
    SlabInfo,
    Locks,
    Partitions,
    Swaps,
    DiskStats,
    /// /proc/stat - kernel activity counters
    Stat,
    BreenixStat,
    LoadAvg,
    VmStat,
    /// /proc/interrupts - interrupts per CPU per source, in proc(5)'s layout
    Interrupts,
    /// /proc/softirqs - deferred work per CPU per kind, in proc(5)'s layout
    SoftIrqs,
    /// /proc/cowinfo - copy-on-write statistics
    CowInfo,
    /// /proc/mounts - mounted filesystems
    Mounts,
    /// /proc/breenix - breenix info directory
    BreenixDir,
    /// /proc/breenix/testing - whether testing mode is active
    BreenixTesting,
    /// /proc/filesystems (proc_filesystems(5))
    FilesystemTypes,
    /// Durable clean/dirty state of the mounted disk filesystems.
    Filesystems,
    /// Read-only mutation counter transport for failure observations.
    FsMutationCosts,
    /// /proc/breenix/mapping-cache - largest root mapping caches
    MappingCache,
    /// /proc/breenix/pagecache - page-cache counters (`absent_bound`)
    PageCache,
    /// Suite-only stage fault handoff to the userspace renderer.
    StageControl,
    /// Actual producer markers reached in boot-path order.
    BootRibbon,
    // claim-lint:ok: Normative endpoint contract for #2824.
    // Normative ranges (#2824): boot-serial is the frozen head before the first
    // accepted suite START (exclusive), or the current prefix before any START.
    // boot-serial-timed reads the ring from the latest accepted START (inclusive)
    // to snapshot tail (exclusive), or the current prefix before any START.
    // After copying, start + RING < TAIL_after + 9 or sticky LAPPED returns -75.
    // Either endpoint refuses an unretained range with -75, never truncation.
    BootSerial,
    BootSerialTimed,
    StageComposites,
    CompositorStatus,
    Composites,
    ShowcasePace,
    ScreenCheckpoints,
    ScreenProof,
    DisplayCrc,
    /// /proc/breenix/ext2 - mounted ext2 allocation counters
    Ext2,
    /// /proc/breenix/frames - allocated physical frames by allocation site
    Frames,
    Kmem,
    /// /proc/breenix/reclaim - retirement receipts not yet settled, without
    /// the frame census `frames` takes
    Reclaim,
    /// /proc/breenix/dhcp - the kernel DHCP client's state and lease
    Dhcp,
    /// /proc/breenix/dhcp6 - the DHCPv6 client's
    Dhcp6,
    /// /proc/breenix/waits - the profiling kernel's wait census
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    Waits,
    WindowPipeline,
    WindowPipelineFull,
    InputLedger,
    InputReplay,
    /// /proc/pids - list of all process IDs
    Pids,
    /// /proc/kmsg - kernel log messages
    Kmsg,
    /// /proc/kmsg-sequence - snapshot with absolute byte offsets
    KmsgSequence,
    /// /proc/xhci - xHCI directory
    XhciDir,
    /// /proc/xhci/trace - xHCI trace buffer
    XhciTrace,
    /// /proc/xhci/counters - xHCI trace counters
    XhciCounters,
    /// /proc/xhci/pointers - attached USB HID pointer interfaces
    XhciPointers,
    /// /proc/pressure - how long threads waited for a resource
    PressureDir,
    PressureCpu,
    PressureMemory,
    PressureIo,
    /// /proc/driver - what drivers tell in files of their own
    DriverDir,
    /// /proc/driver/rtc - the hardware clock and its alarm
    DriverRtc,
    /// /proc/tty/driver/serial - what the serial lines have sent and received
    TtyDir,
    TtyDriverDir,
    TtySerial,
    /// /proc/block - block statistics directory
    BlockDir,
    /// /proc/block/cache - buffer cache counters
    BlockCache,
    /// /proc/net - network directory
    NetDir,
    /// /proc/net/bonding, and the file of the bond in it, which are there with it
    NetBondingDir,
    NetBonding,
    /// /proc/net/pnp - boot-time autoconfiguration, in Linux ipconfig's format
    NetPnp,
    /// /proc/net/arp - the ARP cache, proc_pid_net(5)
    NetArp,
    /// /proc/net/dev - interface counters
    NetDev,
    /// /proc/net/dev_mcast - each interface's link-layer multicast list
    NetDevMcast,
    /// /proc/net/if_inet6 - the interfaces' IPv6 addresses
    NetIfInet6,
    /// /proc/net/igmp - IPv4 multicast groups joined, proc_pid_net(5)
    NetIgmp,
    /// /proc/net/igmp6 - the IPv6 groups that the interfaces receive
    NetIgmp6,
    /// /proc/net/route - the routing table
    NetRoute,
    /// /proc/net/snmp - IP, ICMP, TCP, and UDP counters
    NetSnmp,
    /// /proc/net/ipv6_route - IPv6's routes
    NetIpv6Route,
    /// /proc/net/snmp6 - IPv6, ICMPv6, and UDP over IPv6 counters
    NetSnmp6,
    /// /proc/net/sockstat and sockstat6 - how many sockets there are, proc_pid_net(5)
    NetSockstat,
    NetSockstat6,
    /// /proc/net/softnet_stat - what each processor has received
    NetSoftnet,
    /// /proc/net/tcp - TCP listeners and connections, proc_pid_net(5)
    NetTcp,
    NetTcp6,
    NetUdp,
    NetUdp6,
    NetRaw,
    NetRaw6,
    NetPacket,
    NetUnix,
    NetNetlink,
    /// /proc/net/tcp_stats - TCP transmit counters (retransmission timeouts)
    NetTcpStats,
    /// /proc/console - screen console directory
    #[cfg(target_arch="x86_64")]
    Gt710Pixels,
    #[cfg(target_arch="x86_64")]
    Gt710Clocks,
    #[cfg(target_arch="x86_64")]
    Gt710CaseHeap,
    #[cfg(target_arch="x86_64")]
    Gt710Vblank,
    ConsoleDir,
    /// /proc/console/check - the screen read back against the console's shadow
    /// and font, where it was read, and the text rows it shows
    ConsoleCheck,
    #[cfg(target_arch="x86_64")]
    Gt710Ce,
    #[cfg(all(target_arch="x86_64",feature="gt710_clock_probe"))]
    Gt710Clock,
    #[cfg(target_arch="x86_64")]
    Gt710Wait,
    #[cfg(target_arch="x86_64")]
    Gt710Drain,
    #[cfg(target_arch="x86_64")]
    Gt710Recovery,
    /// /proc/fbcon - the screen console directory shared by x86-64 and ARM64
    FbconDir,
    /// /proc/fbcon/check - the screen read back against the console's shadow
    /// and font, and the text rows it shows
    FbconCheck,
    /// /proc/[pid] - per-process directory (dynamic, not registered)
    PidDir(u64),
    /// /proc/[pid]/status - per-process status (dynamic, not registered)
    PidStatus(u64),
    /// /proc/[pid]/exe - executable pathname symlink
    PidExe(u64),
    Holds(u64, Hold),
    /// /proc/[pid]/stat - per-process status in Linux's field layout
    PidStat(u64),
    /// /proc/[pid]/cmdline - the arguments of the program's exec
    PidCmdline(u64),
    /// /proc/[pid]/oom_score_adj (proc_pid_oom_score_adj(5)), read and write
    PidOomScoreAdj(u64),
    /// /proc/[pid]/oom_score (proc_pid_oom_score(5))
    PidOomScore(u64),
    /// /proc/self - symlink to the caller's process directory
    SelfLink,
    /// /proc/thread-self - symlink to the calling thread's directory
    ThreadSelfLink,
    /// /proc/[pid]/task - a directory per thread of the process
    PidTasks(u64),
    /// /proc/[pid]/task/[tid] - one thread's directory
    PidTask(u64, u64),
    /// /proc/[pid]/task/[tid]/kernel_output - the thread's kernel output bytes
    /// (docs/gui/breengel.md section 22)
    PidTaskKernelOutput(u64, u64),
    TaskFile(u64, u64, pid_path::TaskFile),
}

impl ProcEntryType {
    /// proc_pid_mounts(5) and proc_swaps(5), which poll for reading only.
    pub(crate) fn is_table_of_mounts_or_swaps(&self) -> bool {
        matches!(self, Self::Mounts | Self::Swaps | Self::Holds(_, Hold::Mounts | Hold::Mountinfo))
    }

    /// The size stat(2) tells of a file here. Linux gives an attribute of /sys
    /// the page that it may fill, and a PCI function its configuration space.
    /// The other texts have none until they are read.
    pub(crate) fn size(&self) -> Option<u64> {
        match self {
            Self::Sysfs(_) => Some(4096),
            Self::Bus(bus::Node::Config(..)) => Some(256),
            _ => None,
        }
    }

    /// Where the bytes end that a reader may have. A configuration fd opened
    /// with privilege can survive its drop or cross a Unix socket, so each read
    /// checks the PCI header boundary again.
    pub(crate) fn readable_end(&self, administrator: bool) -> usize {
        match self {
            Self::Bus(bus::Node::Config(..)) if !administrator => 64,
            _ => usize::MAX,
        }
    }

    /// Get the entry name (without path prefix)
    ///
    /// Note: For dynamic entries (PidDir, PidStatus) this returns a static
    /// placeholder. Use `name_string()` for a dynamic name.
    pub fn name(&self) -> &'static str {
        match self {
            ProcEntryType::Bus(_) => "bus",
            ProcEntryType::Sysfs(_) => "sys",
            ProcEntryType::Sysctl(node) => node.name(),
            ProcEntryType::Uptime => "uptime",
            ProcEntryType::Version => "version",
            ProcEntryType::MemInfo => "meminfo",
            ProcEntryType::CpuInfo => "cpuinfo",
            ProcEntryType::TraceDir => "trace",
            ProcEntryType::TraceEnable => "enable",
            ProcEntryType::TraceEvents => "events",
            ProcEntryType::TraceBuffer => "buffer",
            ProcEntryType::TraceCounters => "counters",
            ProcEntryType::TraceReceiveCounters => "rx_counters",
            ProcEntryType::TraceProviders => "providers",
            ProcEntryType::TraceTeardownDir => "teardown",
            ProcEntryType::TraceTeardownPid(_) => "pid",
            ProcEntryType::SlabInfo => "slabinfo",
            ProcEntryType::Locks => "locks",
            ProcEntryType::Partitions => "partitions",
            ProcEntryType::Swaps => "swaps",
            ProcEntryType::DiskStats => "diskstats",
            ProcEntryType::Stat => "stat",
            ProcEntryType::BreenixStat => "stat",
            ProcEntryType::LoadAvg => "loadavg",
            ProcEntryType::VmStat => "vmstat",
            ProcEntryType::Interrupts => "interrupts",
            ProcEntryType::SoftIrqs => "softirqs",
            ProcEntryType::CowInfo => "cowinfo",
            ProcEntryType::Mounts => "mounts",
            ProcEntryType::BreenixDir => "breenix",
            ProcEntryType::BreenixTesting => "testing",
            ProcEntryType::StageControl => "stage-control",
            ProcEntryType::ShowcasePace => "pace",
            ProcEntryType::ScreenCheckpoints => "screen-checkpoints",
            ProcEntryType::ScreenProof => "screen-proof",
            ProcEntryType::DisplayCrc => "display-crc",
            ProcEntryType::BootRibbon => "boot-ribbon",
            ProcEntryType::BootSerial => "boot-serial",
            ProcEntryType::BootSerialTimed => "boot-serial-timed",
            ProcEntryType::StageComposites => "stage-composites",
            ProcEntryType::CompositorStatus => "compositor",
            ProcEntryType::Composites => "composites",
            ProcEntryType::Ext2 => "ext2",
            ProcEntryType::FilesystemTypes | ProcEntryType::Filesystems => "filesystems",
            ProcEntryType::FsMutationCosts => "fs-mutation-costs",
            ProcEntryType::MappingCache => "mapping-cache",
            ProcEntryType::Dhcp => "dhcp",
            ProcEntryType::Dhcp6 => "dhcp6",
            ProcEntryType::PageCache => "pagecache",
            ProcEntryType::Frames => "frames",
            ProcEntryType::Kmem => "kmem",
            ProcEntryType::Reclaim => "reclaim",
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            ProcEntryType::Waits => "waits",
            ProcEntryType::WindowPipeline => "window-pipeline",
            ProcEntryType::WindowPipelineFull => "window-pipeline-full",
            ProcEntryType::InputLedger => "input-ledger",
            ProcEntryType::InputReplay => "input-replay",
            ProcEntryType::Pids => "pids",
            ProcEntryType::Kmsg => "kmsg",
            ProcEntryType::KmsgSequence => "kmsg-sequence",
            ProcEntryType::XhciDir => "xhci",
            ProcEntryType::XhciTrace => "trace",
            ProcEntryType::XhciCounters => "counters",
            ProcEntryType::XhciPointers => "pointers",
            ProcEntryType::PressureDir => "pressure",
            ProcEntryType::PressureCpu => "cpu",
            ProcEntryType::PressureMemory => "memory",
            ProcEntryType::PressureIo => "io",
            ProcEntryType::DriverDir => "driver",
            ProcEntryType::DriverRtc => "rtc",
            ProcEntryType::TtyDir => "tty",
            ProcEntryType::TtyDriverDir => "driver",
            ProcEntryType::TtySerial => "serial",
            ProcEntryType::BlockDir => "block",
            ProcEntryType::BlockCache => "cache",
            ProcEntryType::NetDir => "net",
            ProcEntryType::NetBondingDir => "bonding",
            ProcEntryType::NetBonding => "bond",
            ProcEntryType::NetPnp => "pnp",
            ProcEntryType::NetArp => "arp",
            ProcEntryType::NetDev => "dev",
            ProcEntryType::NetDevMcast => "dev_mcast",
            ProcEntryType::NetIfInet6 => "if_inet6",
            ProcEntryType::NetIgmp => "igmp",
            ProcEntryType::NetIgmp6 => "igmp6",
            ProcEntryType::NetRoute => "route",
            ProcEntryType::NetSnmp => "snmp",
            ProcEntryType::NetIpv6Route => "ipv6_route",
            ProcEntryType::NetSnmp6 => "snmp6",
            ProcEntryType::NetSockstat => "sockstat",
            ProcEntryType::NetSockstat6 => "sockstat6",
            ProcEntryType::NetSoftnet => "softnet_stat",
            ProcEntryType::NetTcp => "tcp",
            ProcEntryType::NetTcp6 => "tcp6",
            ProcEntryType::NetUdp => "udp",
            ProcEntryType::NetUdp6 => "udp6",
            ProcEntryType::NetRaw => "raw",
            ProcEntryType::NetRaw6 => "raw6",
            ProcEntryType::NetPacket => "packet",
            ProcEntryType::NetUnix => "unix",
            ProcEntryType::NetNetlink => "netlink",
            ProcEntryType::NetTcpStats => "tcp_stats",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Pixels => "gt710-pixels",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Clocks => "gt710-clocks",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710CaseHeap => "gt710-case-heap",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Vblank => "gt710-vblank",
            ProcEntryType::ConsoleDir => "console",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Ce => "gt710-ce",
            #[cfg(all(target_arch="x86_64",feature="gt710_clock_probe"))]
            ProcEntryType::Gt710Clock => "gt710-clock",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Wait => "gt710-wait",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Drain => "gt710-drain",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Recovery => "gt710-recovery",
            ProcEntryType::ConsoleCheck => "check",
            ProcEntryType::FbconDir => "fbcon",
            ProcEntryType::FbconCheck => "check",
            ProcEntryType::PidDir(_) => "pid",
            ProcEntryType::PidStatus(_) => "status",
            ProcEntryType::Holds(_, h) => Hold::NAMES.get(h.slot()).copied().unwrap_or("descriptor"),
            ProcEntryType::PidExe(_) => "exe",
            ProcEntryType::PidStat(_) => "stat",
            ProcEntryType::PidCmdline(_) => "cmdline",
            ProcEntryType::PidOomScoreAdj(_) => "oom_score_adj",
            ProcEntryType::PidOomScore(_) => "oom_score",
            ProcEntryType::SelfLink => "self",
            ProcEntryType::ThreadSelfLink => "thread-self",
            ProcEntryType::PidTasks(_) => "task",
            ProcEntryType::PidTask(_, _) => "tid",
            ProcEntryType::PidTaskKernelOutput(_, _) => "kernel_output",
            ProcEntryType::TaskFile(_, _, file) => match file {
                TaskFile::Stat => "stat",
                TaskFile::Status => "status",
                TaskFile::Comm => "comm",
                TaskFile::Cmdline => "cmdline",
                TaskFile::Children => "children",
                TaskFile::Mem => "mem",
            },
        }
    }

    /// Get the full path
    ///
    /// Note: For dynamic entries (PidDir, PidStatus) this returns a
    /// placeholder since the real path depends on the PID.
    pub fn path(&self) -> &'static str {
        match self {
            ProcEntryType::Bus(_) => "/proc/bus",
            ProcEntryType::Sysfs(_) => "/sys",
            ProcEntryType::Sysctl(node) => node.path(),
            ProcEntryType::Uptime => "/proc/uptime",
            ProcEntryType::Version => "/proc/version",
            ProcEntryType::MemInfo => "/proc/meminfo",
            ProcEntryType::CpuInfo => "/proc/cpuinfo",
            ProcEntryType::TraceDir => "/proc/trace",
            ProcEntryType::TraceEnable => "/proc/trace/enable",
            ProcEntryType::TraceEvents => "/proc/trace/events",
            ProcEntryType::TraceBuffer => "/proc/trace/buffer",
            ProcEntryType::TraceCounters => "/proc/trace/counters",
            ProcEntryType::TraceReceiveCounters => receive_counters::RECEIVE_COUNTERS_PATH,
            ProcEntryType::TraceProviders => "/proc/trace/providers",
            ProcEntryType::TraceTeardownDir => "/proc/trace/teardown",
            ProcEntryType::TraceTeardownPid(_) => "/proc/trace/teardown/<pid>",
            ProcEntryType::SlabInfo => "/proc/slabinfo",
            ProcEntryType::Locks => "/proc/locks",
            ProcEntryType::Partitions => "/proc/partitions",
            ProcEntryType::Swaps => "/proc/swaps",
            ProcEntryType::DiskStats => "/proc/diskstats",
            ProcEntryType::Stat => "/proc/stat",
            ProcEntryType::BreenixStat => "/proc/breenix/stat",
            ProcEntryType::LoadAvg => "/proc/loadavg",
            ProcEntryType::VmStat => "/proc/vmstat",
            ProcEntryType::Interrupts => "/proc/interrupts",
            ProcEntryType::SoftIrqs => "/proc/softirqs",
            ProcEntryType::CowInfo => "/proc/cowinfo",
            ProcEntryType::Mounts => "/proc/mounts",
            ProcEntryType::BreenixDir => "/proc/breenix",
            ProcEntryType::BreenixTesting => "/proc/breenix/testing",
            ProcEntryType::StageControl => "/proc/breenix/stage-control",
            ProcEntryType::ShowcasePace => "/proc/breenix/pace",
            ProcEntryType::ScreenCheckpoints => "/proc/breenix/screen-checkpoints",
            ProcEntryType::ScreenProof => "/proc/breenix/screen-proof",
            ProcEntryType::DisplayCrc => "/proc/breenix/display-crc",
            ProcEntryType::BootRibbon => "/proc/breenix/boot-ribbon",
            ProcEntryType::BootSerial => "/proc/breenix/boot-serial",
            ProcEntryType::BootSerialTimed => "/proc/breenix/boot-serial-timed",
            ProcEntryType::StageComposites => "/proc/breenix/stage-composites",
            ProcEntryType::CompositorStatus => "/proc/breenix/compositor",
            ProcEntryType::Composites => "/proc/breenix/composites",
            ProcEntryType::Ext2 => "/proc/breenix/ext2",
            ProcEntryType::FilesystemTypes => "/proc/filesystems",
            ProcEntryType::Filesystems => "/proc/breenix/filesystems",
            ProcEntryType::FsMutationCosts => "/proc/breenix/fs-mutation-costs",
            ProcEntryType::MappingCache => "/proc/breenix/mapping-cache",
            ProcEntryType::Dhcp => "/proc/breenix/dhcp",
            ProcEntryType::Dhcp6 => "/proc/breenix/dhcp6",
            ProcEntryType::PageCache => "/proc/breenix/pagecache",
            ProcEntryType::Frames => "/proc/breenix/frames",
            ProcEntryType::Kmem => "/proc/breenix/kmem",
            ProcEntryType::Reclaim => "/proc/breenix/reclaim",
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            ProcEntryType::Waits => "/proc/breenix/waits",
            ProcEntryType::WindowPipeline => "/proc/breenix/window-pipeline",
            ProcEntryType::WindowPipelineFull => "/proc/breenix/window-pipeline-full",
            ProcEntryType::InputLedger => "/proc/breenix/input-ledger",
            ProcEntryType::InputReplay => "/proc/breenix/input-replay",
            ProcEntryType::Pids => "/proc/pids",
            ProcEntryType::Kmsg => "/proc/kmsg",
            ProcEntryType::KmsgSequence => "/proc/kmsg-sequence",
            ProcEntryType::XhciDir => "/proc/xhci",
            ProcEntryType::XhciTrace => "/proc/xhci/trace",
            ProcEntryType::XhciCounters => "/proc/xhci/counters",
            ProcEntryType::XhciPointers => "/proc/xhci/pointers",
            ProcEntryType::PressureDir => "/proc/pressure",
            ProcEntryType::PressureCpu => "/proc/pressure/cpu",
            ProcEntryType::PressureMemory => "/proc/pressure/memory",
            ProcEntryType::PressureIo => "/proc/pressure/io",
            ProcEntryType::DriverDir => "/proc/driver",
            ProcEntryType::DriverRtc => "/proc/driver/rtc",
            ProcEntryType::TtyDir => "/proc/tty",
            ProcEntryType::TtyDriverDir => "/proc/tty/driver",
            ProcEntryType::TtySerial => receive_counters::TTY_SERIAL_PATH,
            ProcEntryType::BlockDir => "/proc/block",
            ProcEntryType::BlockCache => "/proc/block/cache",
            ProcEntryType::NetDir => "/proc/net",
            ProcEntryType::NetBondingDir => "/proc/net/bonding",
            ProcEntryType::NetBonding => "/proc/net/bonding/<name>",
            ProcEntryType::NetPnp => "/proc/net/pnp",
            ProcEntryType::NetArp => "/proc/net/arp",
            ProcEntryType::NetDev => "/proc/net/dev",
            ProcEntryType::NetDevMcast => "/proc/net/dev_mcast",
            ProcEntryType::NetIfInet6 => "/proc/net/if_inet6",
            ProcEntryType::NetIgmp => "/proc/net/igmp",
            ProcEntryType::NetIgmp6 => "/proc/net/igmp6",
            ProcEntryType::NetRoute => "/proc/net/route",
            ProcEntryType::NetSnmp => "/proc/net/snmp",
            ProcEntryType::NetIpv6Route => "/proc/net/ipv6_route",
            ProcEntryType::NetSnmp6 => "/proc/net/snmp6",
            ProcEntryType::NetSockstat => "/proc/net/sockstat",
            ProcEntryType::NetSockstat6 => "/proc/net/sockstat6",
            ProcEntryType::NetSoftnet => "/proc/net/softnet_stat",
            ProcEntryType::NetTcp => "/proc/net/tcp",
            ProcEntryType::NetTcp6 => "/proc/net/tcp6",
            ProcEntryType::NetUdp => "/proc/net/udp",
            ProcEntryType::NetUdp6 => "/proc/net/udp6",
            ProcEntryType::NetRaw => "/proc/net/raw",
            ProcEntryType::NetRaw6 => "/proc/net/raw6",
            ProcEntryType::NetPacket => "/proc/net/packet",
            ProcEntryType::NetUnix => "/proc/net/unix",
            ProcEntryType::NetNetlink => "/proc/net/netlink",
            ProcEntryType::NetTcpStats => "/proc/net/tcp_stats",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Pixels => "/proc/gt710-pixels",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Clocks => "/proc/gt710-clocks",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710CaseHeap => "/proc/gt710-case-heap",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Vblank => "/proc/gt710-vblank",
            ProcEntryType::ConsoleDir => "/proc/console",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Ce => "/proc/gt710-ce",
            #[cfg(all(target_arch="x86_64",feature="gt710_clock_probe"))]
            ProcEntryType::Gt710Clock => "/proc/gt710-clock",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Wait => "/proc/gt710-wait",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Drain => "/proc/gt710-drain",
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Recovery => "/proc/gt710-recovery",
            ProcEntryType::ConsoleCheck => "/proc/console/check",
            ProcEntryType::FbconDir => "/proc/fbcon",
            ProcEntryType::FbconCheck => "/proc/fbcon/check",
            // Dynamic entries don't have static paths
            ProcEntryType::PidDir(_) => "/proc/<pid>",
            ProcEntryType::PidStatus(_) => "/proc/<pid>/status",
            ProcEntryType::Holds(_, _) => "/proc/<pid>/<entry>",
            ProcEntryType::PidExe(_) => "/proc/<pid>/exe",
            ProcEntryType::PidStat(_) => "/proc/<pid>/stat",
            ProcEntryType::PidCmdline(_) => "/proc/<pid>/cmdline",
            ProcEntryType::PidOomScoreAdj(_) => "/proc/<pid>/oom_score_adj",
            ProcEntryType::PidOomScore(_) => "/proc/<pid>/oom_score",
            ProcEntryType::SelfLink => "/proc/self",
            ProcEntryType::ThreadSelfLink => "/proc/thread-self",
            ProcEntryType::PidTasks(_) => "/proc/<pid>/task",
            ProcEntryType::PidTask(_, _) => "/proc/<pid>/task/<tid>",
            ProcEntryType::PidTaskKernelOutput(_, _) => "/proc/<pid>/task/<tid>/kernel_output",
            ProcEntryType::TaskFile(_, _, file) => match file {
                TaskFile::Stat => "/proc/<pid>/task/<tid>/stat",
                TaskFile::Status => "/proc/<pid>/task/<tid>/status",
                TaskFile::Comm => "/proc/<pid>/task/<tid>/comm",
                TaskFile::Cmdline => "/proc/<pid>/task/<tid>/cmdline",
                TaskFile::Children => "/proc/<pid>/task/<tid>/children",
                TaskFile::Mem => "/proc/<pid>/task/<tid>/mem",
            },
        }
    }

    /// Get the inode number for this entry
    ///
    /// Dynamic PID entries use computed inodes above every static one, eight
    /// per PID, so no two entries share a number whatever the PID.
    pub fn inode(&self) -> u64 {
        match self {
            // Breenix static proc inode range following /proc/block (600).
            ProcEntryType::Bus(node) => node.inode(),
            // Unique within sysfs's own device number (`sysfs::DEVICE`).
            ProcEntryType::Sysfs(node) => node.inode(),
            ProcEntryType::Sysctl(node) => 700 + *node as u64,
            ProcEntryType::Uptime => 1,
            ProcEntryType::Version => 2,
            ProcEntryType::MemInfo => 3,
            ProcEntryType::CpuInfo => 4,
            ProcEntryType::TraceDir => 100,
            ProcEntryType::TraceEnable => 101,
            ProcEntryType::TraceEvents => 102,
            ProcEntryType::TraceBuffer => 103,
            ProcEntryType::TraceCounters => 104,
            ProcEntryType::TraceReceiveCounters => 107,
            ProcEntryType::TraceProviders => 105,
            ProcEntryType::TraceTeardownDir => 106,
            ProcEntryType::TraceTeardownPid(pid) => pid_inode(*pid, 3),
            ProcEntryType::SlabInfo => 5,
            ProcEntryType::Locks => 15,
            ProcEntryType::Partitions => 16,
            ProcEntryType::Swaps => 18,
            ProcEntryType::DiskStats => 17,
            ProcEntryType::Stat => 6,
            ProcEntryType::BreenixStat => 260,
            ProcEntryType::LoadAvg => 13,
            ProcEntryType::VmStat => 14,
            ProcEntryType::Interrupts => 12,
            ProcEntryType::SoftIrqs => 19,
            ProcEntryType::CowInfo => 7,
            ProcEntryType::Mounts => 8,
            ProcEntryType::BreenixDir => 200,
            ProcEntryType::BreenixTesting => 201,
            ProcEntryType::StageControl => 208,
            ProcEntryType::ScreenCheckpoints => 213,
            ProcEntryType::ScreenProof => 214,
            ProcEntryType::DisplayCrc => 222,
            ProcEntryType::ShowcasePace => 207,
            ProcEntryType::BootRibbon => 204,
            ProcEntryType::BootSerial => 205,
            ProcEntryType::BootSerialTimed => 215,
            ProcEntryType::StageComposites => 206,
            ProcEntryType::CompositorStatus => 216,
            ProcEntryType::Composites => 217,
            ProcEntryType::Ext2 => 202,
            ProcEntryType::FilesystemTypes => 20,
            ProcEntryType::Filesystems => 209,
            ProcEntryType::FsMutationCosts => 223,
            ProcEntryType::MappingCache => 225,
            ProcEntryType::Frames => 203,
            ProcEntryType::Kmem => 226,
            ProcEntryType::Reclaim => 229,
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            ProcEntryType::Waits => 228,
            ProcEntryType::PageCache => 227,
            ProcEntryType::WindowPipeline => 220,
            ProcEntryType::WindowPipelineFull => 221,
            ProcEntryType::InputLedger => 218,
            ProcEntryType::InputReplay => 219,
            ProcEntryType::Pids => 9,
            ProcEntryType::Kmsg => 10,
            ProcEntryType::KmsgSequence => 31,
            ProcEntryType::XhciDir => 300,
            ProcEntryType::XhciTrace => 301,
            ProcEntryType::XhciCounters => 302,
            ProcEntryType::XhciPointers => 303,
            ProcEntryType::PressureDir => 320,
            ProcEntryType::PressureCpu => 321,
            ProcEntryType::PressureMemory => 322,
            ProcEntryType::PressureIo => 323,
            ProcEntryType::DriverDir => 310,
            ProcEntryType::DriverRtc => 311,
            ProcEntryType::BlockDir => 600,
            ProcEntryType::BlockCache => 601,
            ProcEntryType::NetDir => 400,
            ProcEntryType::NetBondingDir => 421,
            ProcEntryType::NetBonding => 422,
            ProcEntryType::NetSockstat => 423,
            ProcEntryType::NetSockstat6 => 424,
            ProcEntryType::NetSoftnet => 425,
            ProcEntryType::TtyDir => 426,
            ProcEntryType::TtyDriverDir => 427,
            ProcEntryType::TtySerial => 428,
            ProcEntryType::NetPnp => 401,
            ProcEntryType::NetTcp => 402,
            ProcEntryType::NetUdp => 404,
            ProcEntryType::NetUnix => 405,
            ProcEntryType::NetNetlink => 420,
            ProcEntryType::NetArp => 406,
            ProcEntryType::NetDev => 407,
            ProcEntryType::NetRoute => 408,
            ProcEntryType::NetSnmp => 409,
            ProcEntryType::Dhcp => 410,
            ProcEntryType::Dhcp6 => 418,
            ProcEntryType::NetDevMcast => 411,
            ProcEntryType::NetIgmp => 412,
            ProcEntryType::NetIgmp6 => 419,
            ProcEntryType::NetIfInet6 => 413,
            ProcEntryType::NetTcp6 => 414,
            ProcEntryType::NetUdp6 => 415,
            ProcEntryType::NetRaw => 430,
            ProcEntryType::NetRaw6 => 431,
            ProcEntryType::NetPacket => 432,
            ProcEntryType::NetIpv6Route => 416,
            ProcEntryType::NetSnmp6 => 417,
            ProcEntryType::NetTcpStats => 403,
            ProcEntryType::FbconDir => 500,
            ProcEntryType::FbconCheck => 501,
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Pixels => 507,
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Clocks => 512,
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710CaseHeap => 509,
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Vblank => 511,
            ProcEntryType::ConsoleDir => 502,
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Ce => 504,
            #[cfg(all(target_arch="x86_64",feature="gt710_clock_probe"))]
            ProcEntryType::Gt710Clock => 510,
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Wait => 505,
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Drain => 506,
            #[cfg(target_arch="x86_64")]
            ProcEntryType::Gt710Recovery => 508,
            ProcEntryType::ConsoleCheck => 503,
            ProcEntryType::PidDir(pid) => pid_inode(*pid, 0),
            ProcEntryType::PidStatus(pid) => pid_inode(*pid, 1),
            ProcEntryType::Holds(pid, h) => (1 << 63) | (*pid << 32) | h.slot() as u64,
            ProcEntryType::PidExe(pid) => pid_inode(*pid, 2),
            ProcEntryType::PidStat(pid) => pid_inode(*pid, 4),
            ProcEntryType::PidCmdline(pid) => pid_inode(*pid, 5),
            ProcEntryType::PidOomScoreAdj(pid) => pid_inode(*pid, 7),
            // `pid_inode` has no slot left, so it has one among the holds'.
            ProcEntryType::PidOomScore(pid) => (1 << 63) | (*pid << 32) | Hold::OOM_SCORE as u64,
            ProcEntryType::SelfLink => 11,
            ProcEntryType::ThreadSelfLink => 21,
            ProcEntryType::PidTasks(pid) => pid_inode(*pid, 6),
            ProcEntryType::PidTask(_, tid) => task_inode(*tid, 0),
            ProcEntryType::PidTaskKernelOutput(_, tid) => task_inode(*tid, 1),
            ProcEntryType::TaskFile(_, tid, file) => task_inode(*tid, *file as u64),
        }
    }

    /// Check if this is a symbolic link
    pub fn is_link(&self) -> bool {
        matches!(self, ProcEntryType::Holds(_, h) if h.link())
            || matches!(self, ProcEntryType::SelfLink | ProcEntryType::ThreadSelfLink | ProcEntryType::PidExe(_))
            || matches!(self, ProcEntryType::Sysfs(node) if node.link())
    }

    /// Whether the entry is a USB device's node, below /dev/bus.
    pub fn is_device(&self) -> bool {
        matches!(self, Self::Bus(bus::Node::Descriptors(_)))
    }

    /// Check if this is a directory
    pub fn is_directory(&self) -> bool {
        if let Self::Bus(node) = self { return node.directory(); }
        if let Self::Sysfs(node) = self { return node.directory(); }
        if let Self::Sysctl(node) = self {
            return node.directory();
        }
        if matches!(self, ProcEntryType::ConsoleDir) {
            return true;
        }
        if matches!(self, ProcEntryType::FbconDir) {
            return true;
        }
        matches!(
            self,
            ProcEntryType::TraceDir
                | ProcEntryType::TraceTeardownDir
                | ProcEntryType::BreenixDir
                | ProcEntryType::XhciDir
                | ProcEntryType::PressureDir
                | ProcEntryType::DriverDir
                | ProcEntryType::TtyDir
                | ProcEntryType::TtyDriverDir
                | ProcEntryType::BlockDir
                | ProcEntryType::NetDir
                | ProcEntryType::NetBondingDir
                | ProcEntryType::Holds(_, Hold::Fd | Hold::FdInfo | Hold::Ns)
                | ProcEntryType::PidDir(_)
                | ProcEntryType::PidTasks(_)
                | ProcEntryType::PidTask(_, _)
        )
    }
}

/// The inode of a per-process entry: `slot` 0 is the directory, 1 status, 2
/// exe, 3 the teardown trace, 4 stat and 5 cmdline.
pub fn pid_inode(pid: u64, slot: u64) -> u64 {
    (1u64 << 32).wrapping_add(pid.wrapping_mul(8)).wrapping_add(slot)
}

/// The inode of a per-thread entry: `slot` 0 is `/proc/<pid>/task/<tid>`, 1 its
/// `kernel_output` and 2 through 5 the proc_pid_task(5) files.
pub fn task_inode(tid: u64, slot: u64) -> u64 {
    (1u64 << 62).wrapping_add(tid.wrapping_mul(8)).wrapping_add(slot)
}

/// The names in a process directory, in listing order.
pub const PID_DIR_ENTRIES: &[&str] = &[
    "status", "stat", "cmdline", "exe", "task", "fd", "fdinfo", "cwd", "root", "environ", "auxv", "mem", "comm",
    "limits", "statm", "io", "maps", "smaps", "mountinfo", "oom_score", "oom_score_adj", "personality", "ns",
    "mounts", "uid_map", "gid_map", "projid_map", "setgroups",
    #[cfg(target_arch = "aarch64")]
    "syscall",
];

/// The names in /proc/xhci.
pub const XHCI_DIR_ENTRIES: [&str; 3] = ["trace", "counters", "pointers"];
/// The names in /proc/pressure.
pub const PRESSURE_DIR_ENTRIES: [&str; 3] = ["cpu", "io", "memory"];
/// The names in /proc/driver.
pub const DRIVER_DIR_ENTRIES: [&str; 1] = ["rtc"];

/// A procfs entry node
#[derive(Debug, Clone)]
pub struct ProcEntry {
    /// Entry type
    pub entry_type: ProcEntryType,
}

impl ProcEntry {
    /// Create a new proc entry
    pub fn new(entry_type: ProcEntryType) -> Self {
        Self { entry_type }
    }
}

/// Global procfs state
struct ProcfsState {
    /// Registered entries
    entries: Vec<ProcEntry>,
    /// Whether procfs is initialized
    initialized: bool,
}

impl ProcfsState {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
            initialized: false,
        }
    }
}

static PROCFS: Mutex<ProcfsState> = Mutex::new(ProcfsState::new());

/// Initialize procfs with standard entries
pub fn init() {
    let mut procfs = PROCFS.lock();
    if procfs.initialized {
        log::warn!("procfs already initialized");
        return;
    }

    use ProcEntryType::*;
    let entries = [
        // Register standard /proc entries
        Uptime,
        Version,
        MemInfo,
        CpuInfo,
        SlabInfo,
        Locks,
        Partitions,
        Swaps,
        DiskStats,
        Stat,
        BreenixStat,
        LoadAvg,
        VmStat,
        Interrupts,
        SoftIrqs,
        CowInfo,
        Mounts,
        // Before `Filesystems`, which has the same last name.
        FilesystemTypes,

        // Register /proc/breenix directory and entries
        BreenixDir,
        BreenixTesting,

        ScreenCheckpoints,
        ScreenProof,
        DisplayCrc,
        StageControl,
        ShowcasePace,
        BootRibbon,
        BootSerial,
        BootSerialTimed,
        StageComposites,
        CompositorStatus,
        Composites,
        Ext2,
        Frames,
        Kmem,
        Reclaim,
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        Waits,
        PageCache,
        Filesystems,
        FsMutationCosts,
        MappingCache,
        WindowPipeline,
        WindowPipelineFull,
        InputLedger,
        InputReplay,
        Pids,
        Kmsg,
        KmsgSequence,
        SelfLink,
        ThreadSelfLink,

        // Register /proc/xhci directory and entries
        XhciDir,
        XhciTrace,
        XhciCounters,
        XhciPointers,

        PressureDir,
        PressureCpu,
        PressureMemory,
        PressureIo,

        DriverDir,
        DriverRtc,
        TtyDir,
        TtyDriverDir,
        TtySerial,

        BlockDir,
        BlockCache,

        // Register /proc/net directory and entries
        NetDir,
        NetPnp,
        NetArp,
        NetDev,
        NetDevMcast,
        NetIfInet6,
        NetIgmp,
        NetIgmp6,
        NetRoute,
        NetSnmp,
        NetIpv6Route,
        NetSnmp6,
        NetSockstat,
        NetSockstat6,
        NetSoftnet,
        Dhcp,
        Dhcp6,
        NetTcp,
        NetTcp6,
        NetUdp,
        NetUdp6,
        NetRaw,
        NetRaw6,
        NetPacket,
        NetUnix,
        NetNetlink,
        NetTcpStats,
        #[cfg(target_arch="x86_64")]
        Gt710Pixels,
        #[cfg(target_arch="x86_64")]
        Gt710Clocks,
        #[cfg(all(target_arch="x86_64",feature="gt710_clock_probe"))]
        Gt710Clock,
        #[cfg(target_arch="x86_64")]
        Gt710CaseHeap,
        #[cfg(target_arch="x86_64")]
        Gt710Vblank,

        // Register the screen console's directories and entries
        ConsoleDir,
        ConsoleCheck,
        FbconDir,
        FbconCheck,
        #[cfg(target_arch = "x86_64")]
        Gt710Ce,
        #[cfg(target_arch = "x86_64")]
        Gt710Wait,
        #[cfg(target_arch = "x86_64")]
        Gt710Drain,
        #[cfg(target_arch = "x86_64")]
        Gt710Recovery,


        // Register /proc/trace directory and entries
        TraceDir,
        TraceEnable,
        TraceEvents,
        TraceBuffer,
        TraceCounters,
        TraceReceiveCounters,
        TraceProviders,
        TraceTeardownDir,
    ];
    procfs.entries.try_reserve_exact(entries.len() + Sys::ALL.len()).expect("boot: procfs entries");
    procfs.entries.extend(entries.into_iter().map(ProcEntry::new));
    procfs.entries.extend(Sys::ALL.iter().map(|&node| ProcEntry::new(Sysctl(node))));

    procfs.initialized = true;
    log::info!("procfs: initialized with {} entries", procfs.entries.len());

    // Register mount point
    crate::fs::vfs::mount::mount("/proc", "proc");
    // sysfs is served through the same machinery (K69).
    crate::fs::vfs::mount::mount("/sys", "sysfs");
}

/// proc_filesystems(5): the types that a mount can have, `nodev` for one that no
/// block device holds. mount(8) tries those that a device holds in this order.
const FILESYSTEM_TYPES: &str = "\
    nodev\tsysfs\nnodev\ttmpfs\nnodev\tproc\nnodev\tdevfs\nnodev\tdevpts\nnodev\tufs\n\
    \text2\n\text3\n\text4\n\tvfat\n\tbreenfs\n";

/// The names alone, in that order (sysfs(2)).
#[cfg(target_arch = "x86_64")]
pub(crate) fn filesystem_kinds() -> impl Iterator<Item = &'static str> {
    FILESYSTEM_TYPES.lines().filter_map(|line| line.split('\t').nth(1))
}

/// Look up an entry by path (without /proc prefix)
pub fn lookup(name: &str) -> Option<ProcEntry> {
    // Try static entries first (under PROCFS lock)
    {
        let procfs = PROCFS.lock();

        // Handle paths like "trace/enable" or just "uptime"
        let normalized = name.trim_start_matches('/');

        for entry in &procfs.entries {
            let entry_path = entry.entry_type.path();
            let relative = entry_path.trim_start_matches("/proc/");
            // The receive counters' open permissions apply at their registered path.
            if relative == normalized
                || (entry.entry_type != ProcEntryType::TraceReceiveCounters
                    && !matches!(entry.entry_type, ProcEntryType::Sysctl(_))
                    && entry.entry_type.name() == normalized)
            {
                return Some(entry.clone());
            }
        }
    }
    // PROCFS lock is released here before we try dynamic PID lookup

    // Try dynamic per-PID paths (e.g., "123/status", "123")
    let normalized = name.trim_start_matches('/');
    if let Some(entry) = lookup_trace_teardown_path(normalized).or_else(|| lookup_bond_path(normalized)) {
        return Some(entry);
    }
    lookup_pid_relative(normalized)
}

/// Look up an entry by full path
pub fn lookup_by_path(path: &str) -> Option<ProcEntry> {
    if let Some(node) = bus::lookup(path) {
        return Some(ProcEntry::new(ProcEntryType::Bus(node)));
    }
    if let Some(node) = sysfs::lookup(path) {
        return Some(ProcEntry::new(ProcEntryType::Sysfs(node)));
    }
    // Try static entries first (under PROCFS lock)
    {
        let procfs = PROCFS.lock();
        for entry in &procfs.entries {
            if entry.entry_type.path() == path {
                return Some(entry.clone());
            }
        }
    }
    // PROCFS lock is released here before we try dynamic PID lookup

    // Try dynamic per-PID paths (e.g., /proc/123/status, /proc/123)
    let relative = path.trim_start_matches("/proc/");
    lookup_trace_teardown_path(relative).or_else(|| lookup_bond_path(relative)).or_else(|| lookup_pid_path(path))
}

/// Look up an entry by inode number
pub fn lookup_by_inode(inode: u64) -> Option<ProcEntry> {
    let procfs = PROCFS.lock();

    for entry in &procfs.entries {
        if entry.entry_type.inode() == inode {
            return Some(entry.clone());
        }
    }
    None
}

/// List all entries (for /proc directory listing)
///
/// Returns static entries plus a directory per process: one per thread
/// group, named by the PID getpid reports, as Linux lists /proc. ENOMEM when
/// the listing cannot be allocated.
pub fn list_entries(pids: &PidNs) -> Result<Vec<String>, i32> {
    use core::fmt::Write;
    const ENOMEM: i32 = 12;

    // Collect static entries under PROCFS lock
    let mut entries: Vec<String> = Vec::new();
    {
        let procfs = PROCFS.lock();
        for e in procfs.entries.iter().filter(|e| {
            if let ProcEntryType::Sysctl(node) = e.entry_type {
                return node == Sys::Root;
            }
            if breenix_counter_file(&e.entry_type) {
                return false;
            }
            !matches!(
                e.entry_type,
                ProcEntryType::TraceEnable
                    | ProcEntryType::TraceEvents
                    | ProcEntryType::TraceBuffer
                    | ProcEntryType::TraceCounters
                    | ProcEntryType::TraceReceiveCounters
                    | ProcEntryType::TraceProviders
                    | ProcEntryType::TraceTeardownDir
                    | ProcEntryType::BreenixTesting
                    | ProcEntryType::CompositorStatus
                    | ProcEntryType::Composites
                    | ProcEntryType::WindowPipeline
                    | ProcEntryType::WindowPipelineFull
                    | ProcEntryType::InputLedger
                    | ProcEntryType::InputReplay
                    | ProcEntryType::Filesystems
                    | ProcEntryType::FsMutationCosts
                    | ProcEntryType::MappingCache
                    | ProcEntryType::Frames
                    | ProcEntryType::XhciTrace
                    | ProcEntryType::XhciCounters
                    | ProcEntryType::XhciPointers
                    | ProcEntryType::PressureCpu
                    | ProcEntryType::PressureMemory
                    | ProcEntryType::PressureIo
                    | ProcEntryType::DriverRtc
                    | ProcEntryType::TtyDriverDir
                    | ProcEntryType::TtySerial
                    | ProcEntryType::BlockCache
                    | ProcEntryType::NetPnp
                    | ProcEntryType::NetArp
                    | ProcEntryType::NetDev
                    | ProcEntryType::NetDevMcast
                    | ProcEntryType::NetIfInet6
                    | ProcEntryType::NetIgmp
                    | ProcEntryType::NetIgmp6
                    | ProcEntryType::NetRoute
                    | ProcEntryType::NetSnmp
                    | ProcEntryType::NetIpv6Route
                    | ProcEntryType::NetSnmp6
                    | ProcEntryType::NetSockstat
                    | ProcEntryType::NetSockstat6
                    | ProcEntryType::NetSoftnet
                    | ProcEntryType::NetTcp
                    | ProcEntryType::NetTcp6
                    | ProcEntryType::NetUdp
                    | ProcEntryType::NetUdp6
                    | ProcEntryType::NetRaw
                    | ProcEntryType::NetRaw6
                    | ProcEntryType::NetPacket
                    | ProcEntryType::NetUnix
                    | ProcEntryType::NetNetlink
                    | ProcEntryType::NetTcpStats
            ) && !is_console_file(&e.entry_type)
        }) {
            let name = e.entry_type.name();
            let mut text = String::new();
            text.try_reserve_exact(name.len()).map_err(|_| ENOMEM)?;
            text.push_str(name);
            entries.try_reserve(1).map_err(|_| ENOMEM)?;
            entries.push(text);
        }
    }
    // PROCFS lock is released here before acquiring process manager lock

    entries.try_reserve(1).map_err(oom)?;
    entries.push(copy_text("bus")?);
    // A directory per thread group that `pids` shows, by its number there.
    let mut numbers = Vec::new();
    let manager_guard = crate::process::manager();
    if let Some(ref manager) = *manager_guard {
        for (pid, process) in manager.iter_processes() {
            if process.thread_group_id.is_some_and(|tgid| tgid != pid.as_u64()) {
                continue;
            }
            numbers.try_reserve(1).map_err(|_| ENOMEM)?;
            numbers.extend(pids.shows(pid));
        }
    }
    drop(manager_guard);
    numbers.sort_unstable();
    entries.try_reserve(numbers.len()).map_err(|_| ENOMEM)?;
    for number in numbers {
        let mut text = String::new();
        text.try_reserve_exact(20).map_err(|_| ENOMEM)?;
        write!(text, "{number}").map_err(|_| ENOMEM)?;
        entries.push(text);
    }
    Ok(entries)
}

/// The entry `name` in the procfs directory `dir`, found without allocating.
/// Per-process entries are not checked against the process table: a listing
/// names only what it found there. `name` is as `pids` numbers processes, and `dir` as
/// the kernel does.
pub fn directory_child(dir: &str, name: &str, pids: &PidNs) -> Option<ProcEntryType> {
    if let Some(node) = bus::child(dir, name) { return Some(ProcEntryType::Bus(node)); }
    if let Some(node) = sysfs::child(dir, name) { return Some(ProcEntryType::Sysfs(node)); }
    if let Some((pid_path::Pid::Number(pid), pid_path::Entry::Holds(h))) = pid_path::parse(dir) {
        return Some(ProcEntryType::Holds(
            pid,
            match h {
                Hold::Fd => Hold::Link(name.parse().ok()?),
                Hold::FdInfo => Hold::Info(name.parse().ok()?),
                Hold::Ns => Hold::NsLink(crate::process::namespace::Link::parse(name)?),
                _ => return None,
            },
        ));
    }
    if dir == "/proc" && !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
        return name.parse().ok().map(|number| ProcEntryType::PidDir(pids.process(number).as_u64()));
    }
    if let Some(pid) = dir.strip_prefix("/proc/").and_then(|tail| tail.parse::<u64>().ok()) {
        return match name {
            "status" => Some(ProcEntryType::PidStatus(pid)),
            "stat" => Some(ProcEntryType::PidStat(pid)),
            "cmdline" => Some(ProcEntryType::PidCmdline(pid)),
            "oom_score_adj" => Some(ProcEntryType::PidOomScoreAdj(pid)),
            "oom_score" => Some(ProcEntryType::PidOomScore(pid)),
            "exe" => Some(ProcEntryType::PidExe(pid)),
            "task" => Some(ProcEntryType::PidTasks(pid)),
            _ => Hold::parse(name).map(|h| ProcEntryType::Holds(pid, h)),
        };
    }
    if let Some((pid, rest)) = dir
        .strip_prefix("/proc/")
        .and_then(|tail| tail.split_once("/task"))
        .and_then(|(pid, rest)| Some((pid.parse::<u64>().ok()?, rest)))
    {
        return match rest {
            "" => name.parse().ok().map(|number| ProcEntryType::PidTask(pid, pids.process(number).as_u64())),
            _ => {
                let tid = rest.strip_prefix('/')?.parse().ok()?;
                (name == "kernel_output")
                    .then_some(ProcEntryType::PidTaskKernelOutput(pid, tid))
                    .or_else(|| TaskFile::parse(name).map(|f| ProcEntryType::TaskFile(pid, tid, f)))
            }
        };
    }
    if let Some(entry) = dir.strip_prefix("/proc/net").and_then(|dir| match (dir, name) {
        ("", "bonding") => lookup_bond_path("net/bonding"),
        ("/bonding", _) => Some(ProcEntry::new(ProcEntryType::NetBonding)),
        _ => None,
    }) {
        return Some(entry.entry_type);
    }
    let procfs = PROCFS.lock();
    procfs
        .entries
        .iter()
        .find(|e| {
            e.entry_type
                .path()
                .strip_prefix(dir)
                .and_then(|rest| rest.strip_prefix('/'))
                == Some(name)
        })
        .map(|e| e.entry_type)
}

/// The listing of `/proc/<pid>/task` (its threads) or `/proc/<pid>/task/<tid>`; other
/// directories are not listed here.
pub fn list_task_entries(dir: &str, pids: &PidNs) -> Option<Result<Vec<String>, i32>> {
    let (pid, rest) = dir.strip_prefix("/proc/")?.split_once("/task")?;
    let pid: u64 = pid.parse().ok()?;
    if rest.is_empty() {
        return Some(thread_ids(pid, pids).and_then(|ids| list_names(ids, |tid| render(format_args!("{tid}")))));
    }
    rest.strip_prefix('/')?.parse::<u64>().ok()?;
    Some(list_names(
        ["kernel_output", "stat", "status", "comm", "cmdline", "children", "mem"],
        copy_text,
    ))
}

/// List entries in the /proc/trace directory
pub fn list_trace_entries() -> Result<Vec<&'static str>, i32> {
    let procfs = PROCFS.lock();
    let registered = procfs
        .entries
        .iter()
        .filter(|e| {
            matches!(
                e.entry_type,
                ProcEntryType::TraceEnable
                    | ProcEntryType::TraceEvents
                    | ProcEntryType::TraceBuffer
                    | ProcEntryType::TraceCounters
                    | ProcEntryType::TraceReceiveCounters
                    | ProcEntryType::TraceProviders
                    | ProcEntryType::TraceTeardownDir
            )
        });
    let mut names = Vec::new();
    for entry in registered {
        names.try_reserve(1).map_err(|_| 12)?;
        names.push(entry.entry_type.name());
    }
    Ok(names)
}

/// The /proc/breenix counter files listed only in that directory.
fn breenix_counter_file(entry: &ProcEntryType) -> bool {
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    if matches!(entry, ProcEntryType::Waits) {
        return true;
    }
    matches!(
        entry,
        ProcEntryType::BreenixStat | ProcEntryType::Dhcp | ProcEntryType::Dhcp6 | ProcEntryType::Kmem | ProcEntryType::PageCache | ProcEntryType::Reclaim
    )
}

/// Whether `entry` lives inside a screen console directory rather than in
/// /proc itself.
fn is_console_file(entry: &ProcEntryType) -> bool {
    if matches!(entry, ProcEntryType::FbconCheck) {
        return true;
    }
    matches!(entry, ProcEntryType::ConsoleCheck)
}

/// List entries in the /proc/net directory
pub fn list_net_entries() -> Result<Vec<String>, i32> {
    let mut entries = net::list_entries()?;
    entries.try_reserve_exact(7).map_err(oom)?;
    entries.push(copy_text("netlink")?);
    entries.push(copy_text("packet")?);
    entries.push(copy_text("raw")?);
    entries.push(copy_text("raw6")?);
    entries.push(copy_text("udp")?);
    entries.push(copy_text("udp6")?);
    entries.push(copy_text("unix")?);
    if crate::net::bond::name().is_some() {
        entries.try_reserve(1).map_err(oom)?;
        entries.push(copy_text("bonding")?);
    }
    Ok(entries)
}

/// What /proc/net/bonding lists.
pub fn list_bonds() -> Result<Vec<String>, i32> {
    let name = crate::net::bond::name();
    let name = name.as_ref().and_then(|name| core::str::from_utf8(crate::net::interface::text(name)).ok());
    list_names(name, copy_text)
}

fn lookup_bond_path(relative: &str) -> Option<ProcEntry> {
    let rest = relative.strip_prefix("net/bonding")?;
    let name = crate::net::bond::name()?;
    let kind = match rest.strip_prefix('/') {
        None if rest.is_empty() => ProcEntryType::NetBondingDir,
        Some(file) if file.as_bytes() == crate::net::interface::text(&name) => ProcEntryType::NetBonding,
        _ => return None,
    };
    Some(ProcEntry::new(kind))
}

/// List entries in the /proc/breenix directory
pub fn list_breenix_entries() -> Result<Vec<String>, i32> {
    let procfs = PROCFS.lock();
    let entries = procfs
        .entries
        .iter()
        .filter(|e| {
            if breenix_counter_file(&e.entry_type) {
                return true;
            }
            matches!(e.entry_type, ProcEntryType::BreenixTesting|ProcEntryType::DisplayCrc|ProcEntryType::ScreenProof|ProcEntryType::ScreenCheckpoints|ProcEntryType::ShowcasePace|ProcEntryType::StageControl|ProcEntryType::BootRibbon|ProcEntryType::BootSerial|ProcEntryType::BootSerialTimed|ProcEntryType::StageComposites|ProcEntryType::CompositorStatus|ProcEntryType::Composites|ProcEntryType::WindowPipeline|ProcEntryType::WindowPipelineFull|ProcEntryType::InputLedger|ProcEntryType::InputReplay)
        })
        .map(|e| e.entry_type.name());
    list_names(entries, copy_text)
}

fn list_names<T>(
    items: impl IntoIterator<Item = T>,
    name: impl Fn(T) -> Result<String, i32>,
) -> Result<Vec<String>, i32> {
    let mut names = Vec::new();
    for item in items {
        names.try_reserve(1).map_err(oom)?;
        names.push(name(item)?);
    }
    Ok(names)
}

fn listing(names: impl IntoIterator<Item = impl AsRef<str>>) -> Result<Vec<u8>, i32> {
    let mut output = Text::default();
    let mut names = names.into_iter().peekable();
    // Keep the final newline even for an empty listing.
    while let Some(name) = names.next() {
        output.append(name.as_ref())?;
        if names.peek().is_some() {
            output.append("\n")?;
        }
    }
    output.append("\n")?;
    Ok(output.finish().into_bytes())
}

fn copy_text(part: &str) -> Result<String, i32> {
    render(format_args!("{part}"))
}

/// Read a bounded fw_cfg setting without allocating or hiding allocation failure.
fn firmware_setting<'a>(name: &str, bytes: &'a mut [u8]) -> (&'a str, bool) {
    let size = crate::drivers::fw_cfg::read_file(name, bytes);
    let prefix = &bytes[..size.min(bytes.len())];
    match core::str::from_utf8(prefix) {
        Ok(setting) => (setting.trim_end_matches('\0').trim(), size > bytes.len()),
        Err(_) => ("", false),
    }
}

/// Check if procfs is initialized
pub fn is_initialized() -> bool {
    PROCFS.lock().initialized
}

/// Read a procfs entry and return its content as a string
///
/// # Arguments
/// * `entry_type` - The type of entry to read
/// * `pids` - Whose processes the `/proc` it is read in shows
///
/// # Returns
/// The content as a String, or an error code
pub fn read_entry(entry_type: ProcEntryType, pids: &PidNs) -> Result<Vec<u8>, i32> {
    match entry_type {
        ProcEntryType::Bus(node) => {
            let root = matches!(node, bus::Node::Config(..))
                && require(Operation::Administer).is_ok();
            node.read(root)
        }
        ProcEntryType::Sysctl(node) => sysctl_values::read(node),
        ProcEntryType::Sysfs(node) => sysfs::read(node),
        ProcEntryType::CompositorStatus => {
            let caller = crate::window::Caller::current().map_err(|e| -e)?;
            crate::window::status::text(&caller).map(|s| s.into_bytes()).map_err(|e| -e)
        }
        ProcEntryType::WindowPipelineFull => {
            let caller = crate::window::Caller::current().map_err(|e| -e)?;
            if !caller.is_root() { return Err(-1); }
            text(crate::window::pipeline::try_full_text().map_err(|e| -e.abs()))
        }
        ProcEntryType::WindowPipeline => {
            let caller = crate::window::Caller::current().map_err(|e| -e)?;
            if !caller.is_root() { return Err(-1); }
            text(crate::window::pipeline::try_text().map_err(|e| -e.abs()))
        }
        ProcEntryType::Composites => {
            let caller = crate::window::Caller::current().map_err(|e| -e)?;
            if !caller.is_root() { return Err(-1); }
            text(crate::window::scene::try_history_text().map_err(|e| -e.abs()))
        }
        ProcEntryType::DisplayCrc => {
            if !crate::test_control::enabled() { return Err(-38); }
            let caller = crate::window::Caller::current().map_err(|e|-e)?;
            if !caller.is_root() { return Err(-1); }
            crate::gpu::display_crc_summary().map(|s|s.into_bytes()).map_err(|e|-(e as i32))
        }
        ProcEntryType::ScreenProof => {
            #[cfg(target_arch="aarch64")]
            if !crate::platform_config::is_qemu() { return text(copy_text("off\n")); }
            let mut bytes = [0; 256];
            let (setting, truncated) = firmware_setting("opt/breenix/screen-proof", &mut bytes);
            text(copy_text(if !truncated && setting == "on" { "on\n" } else { "off\n" }))
        }
        ProcEntryType::ScreenCheckpoints => {
            #[cfg(target_arch="aarch64")]
            if !crate::platform_config::is_qemu() { return text(copy_text("on\n")); }
            let mut bytes = [0; 256];
            let (setting, truncated) = firmware_setting("opt/breenix/screen-checkpoints", &mut bytes);
            text(copy_text(if !truncated && setting == "off" { "off\n" } else { "on\n" }))
        }
        ProcEntryType::ShowcasePace => {
            #[cfg(target_arch="aarch64")]
            if !crate::platform_config::is_qemu() { return text(copy_text("\n")); }
            let mut bytes = [0; 256];
            let (pace, truncated) = firmware_setting("opt/breenix/pace", &mut bytes);
            let suffix = if truncated { "..." } else { "" };
            text(render(format_args!("{pace}{suffix}\n")))
        }
        ProcEntryType::StageControl => {
            if !crate::test_control::enabled() {return Err(-38);}
            let caller=crate::window::Caller::current().map_err(|e|-e)?;
            if !caller.is_root(){return Err(-1);}
            // The largest mask is ten decimal digits; reserve before firing points.
            let mut output = String::new();
            output.try_reserve_exact(11).map_err(oom)?;
            let mut bits=0u32;
            for point in [breengel_abi::tc_point::PANEL_CURSOR_NO_RESTORE,12,13,14] {if crate::test_control::take(point,caller.tgid).is_some(){bits|=1<<point;}}
            use core::fmt::Write;
            writeln!(output, "{bits}").map_err(oom)?;
            Ok(output.into_bytes())
        }
        ProcEntryType::BootRibbon => {
            #[cfg(target_arch="aarch64")]
            {text(crate::graphics::boot_ribbon::records())}
            #[cfg(target_arch="x86_64")]
            {text(crate::boot_ribbon::records())}
        }
        ProcEntryType::BootSerial => {
            #[cfg(target_arch="aarch64")]
            { crate::graphics::boot_ribbon::serial().map(|s| s.into_bytes()) }
            #[cfg(target_arch="x86_64")]
            { crate::boot_ribbon::serial().map(|s| s.into_bytes()) }
        }
        ProcEntryType::BootSerialTimed => {
            #[cfg(target_arch="aarch64")]
            { crate::graphics::boot_ribbon::serial_timed().map(|s| s.into_bytes()) }
            #[cfg(target_arch="x86_64")]
            { crate::boot_ribbon::serial_timed().map(|s| s.into_bytes()) }
        }
        // The display owners' completed GPU presents (the run stage's screen changes).
        ProcEntryType::StageComposites => {
            text(crate::gpu::present_records().map_err(|e| -(e as i32)))
        }
        ProcEntryType::Uptime => text(system::uptime()),
        ProcEntryType::Version => text(generate_version()),
        ProcEntryType::MemInfo => text(generate_meminfo()),
        ProcEntryType::CpuInfo => text(generate_cpuinfo()),
        // The tracing framework sees other users' processes: root only.
        ProcEntryType::TraceDir => {
            require(Operation::Trace)?;
            // Directory listing
            listing(list_trace_entries().map_err(|errno| -errno)?)
        }
        ProcEntryType::TraceEnable => require(Operation::Trace).and_then(|()| text(trace::generate_enable())),
        ProcEntryType::TraceEvents => require(Operation::Trace).and_then(|()| text(trace::generate_events())),
        ProcEntryType::TraceBuffer => require(Operation::Trace).and_then(|()| text(trace::generate_buffer())),
        ProcEntryType::TraceCounters => require(Operation::Trace).and_then(|()| text(trace::generate_counters())),
        ProcEntryType::TraceReceiveCounters => receive_counters::generate_receive_counters().map(String::into_bytes),
        ProcEntryType::TraceProviders => require(Operation::Trace).and_then(|()| text(trace::generate_providers())),
        ProcEntryType::TraceTeardownDir => require(Operation::Trace).and_then(|()| text(copy_text("<pid>\n"))),
        ProcEntryType::TraceTeardownPid(pid) => {
            require(Operation::Trace).and_then(|()| text(trace::generate_teardown_pid(pid)))
        }
        ProcEntryType::SlabInfo => text(generate_slabinfo()),
        ProcEntryType::Locks => text(generate_locks(pids)),
        ProcEntryType::Partitions => text(generate_partitions()),
        ProcEntryType::Swaps => text(generate_swaps()),
        ProcEntryType::DiskStats => text(generate_diskstats()),
        ProcEntryType::Stat => text(system::stat()),
        ProcEntryType::BreenixStat => text(generate_stat()),
        ProcEntryType::LoadAvg => text(system::loadavg(pids)),
        ProcEntryType::VmStat => text(system::vmstat()),
        ProcEntryType::Interrupts => text(generate_interrupts()),
        ProcEntryType::SoftIrqs => text(system::softirqs()),
        ProcEntryType::CowInfo => text(generate_cowinfo()),
        ProcEntryType::Pids => text(generate_pids(pids)),
        ProcEntryType::KmsgSequence => {
            require(Operation::KernelLog)?;
            #[cfg(target_arch = "aarch64")]
            crate::serial_line::capture_pending_exit_lines();
            text(crate::log_buffer::sequenced_snapshot().map_err(oom))
        },
        ProcEntryType::Kmsg => {
            // The serial ring can contain privileged TTY output. Authorize
            // before generating the open-time snapshot, as for console/check.
            require(Operation::KernelLog)?;
            // Exit lines still waiting for the kernel log go in first (F4).
            #[cfg(target_arch = "aarch64")]
            crate::serial_line::capture_pending_exit_lines();
            text(crate::log_buffer::read_all().map_err(oom))
        },
        ProcEntryType::Mounts => holds::own_mounts().map_err(|e| -(e as i32)),
        ProcEntryType::XhciDir => listing(list_names(XHCI_DIR_ENTRIES, copy_text)?),
        ProcEntryType::PressureDir => listing(list_names(PRESSURE_DIR_ENTRIES, copy_text)?),
        ProcEntryType::PressureCpu => text(system::pressure(pressure::processor())),
        ProcEntryType::PressureMemory => text(system::pressure(pressure::resource(pressure::Resource::Memory))),
        ProcEntryType::PressureIo => text(system::pressure(pressure::resource(pressure::Resource::Disk))),
        ProcEntryType::DriverDir => listing(list_names(DRIVER_DIR_ENTRIES, copy_text)?),
        ProcEntryType::DriverRtc => text(generate_driver_rtc()),
        ProcEntryType::TtyDir => listing(list_names(["driver"], copy_text)?),
        ProcEntryType::TtyDriverDir => listing(list_names(["serial"], copy_text)?),
        ProcEntryType::TtySerial => {
            let mut out = Text::default();
            crate::serial::lines(|lines| crate::serial_counts::report(&mut out, lines)).map_err(oom)?;
            Ok(out.finish().into_bytes())
        }
        ProcEntryType::XhciTrace => text(xhci::generate_xhci_trace()),
        ProcEntryType::XhciCounters => text(xhci::generate_xhci_counters()),
        ProcEntryType::XhciPointers => xhci::generate_xhci_pointers().map(String::into_bytes),
        ProcEntryType::Ext2 => generate_ext2().map(String::into_bytes),
        ProcEntryType::FilesystemTypes => text(copy_text(FILESYSTEM_TYPES)),
        ProcEntryType::Filesystems => crate::fs::vfs::report(crate::fs::vfs::Report::State).map(String::into_bytes).map_err(report_errno),
        ProcEntryType::FsMutationCosts => crate::fs::vfs::mutation_costs().map(String::into_bytes).map_err(report_errno),
        ProcEntryType::MappingCache => {
            require(Operation::Trace)?;
            let mut report = String::new();
            let fs = crate::fs::vfs::root_filesystem().map_err(|error| -error.0)?;
            fs.report_mapping_cache(&mut report).map_err(|error| -error.0)?;
            Ok(report.into_bytes())
        }
        // One atomic load: a waiter can poll it without PM or the frame
        // census (bbench fork-exec, RIG.md).
        ProcEntryType::Reclaim => render(format_args!(
            "outstanding {}\n",
            crate::process::process::retirement_receipts_outstanding()
        ))
        .map(String::into_bytes),
        ProcEntryType::PageCache => {
            use core::fmt::Write;
            let mut report = Text::with_capacity(32 * 40)?;
            writeln!(report, "absent_bound {}", crate::memory::file_map::absent_bound()).map_err(oom)?;
            writeln!(report, "exec_copy_fallbacks {}", crate::memory::file_map::exec_copy_fallbacks()).map_err(oom)?;
            writeln!(report, "etxtbsy_refusals {}", crate::memory::file_map::etxtbsy_refusals()).map_err(oom)?;
            let [fills, pages, errors, discarded] = crate::memory::file_map::fill_counts();
            writeln!(report, "fills {}", fills).map_err(oom)?;
            writeln!(report, "fill_pages {}", pages).map_err(oom)?;
            writeln!(report, "fill_errors {}", errors).map_err(oom)?;
            writeln!(report, "fill_discarded {}", discarded).map_err(oom)?;
            writeln!(report, "read_hits {}", crate::memory::file_map::read_hits()).map_err(oom)?;
            let [issued, filled, dropped, waits] = crate::memory::file_map::readahead_counts();
            writeln!(report, "readahead_issued {}", issued).map_err(oom)?;
            writeln!(report, "readahead_filled {}", filled).map_err(oom)?;
            writeln!(report, "readahead_dropped {}", dropped).map_err(oom)?;
            writeln!(report, "readahead_waits {}", waits).map_err(oom)?;
            let charged = crate::memory::file_map::readahead_charged();
            writeln!(report, "readahead_charged_frames {}", charged.frames).map_err(oom)?;
            writeln!(report, "readahead_charged_bytes {}", charged.bytes).map_err(oom)?;
            // The filled windows not yet retired, which their nodes' drops
            // also end (DEV-357(4)(c)).
            let kept = crate::memory::file_map::readahead_resident();
            writeln!(report, "readahead_resident_frames {}", kept.frames).map_err(oom)?;
            writeln!(report, "readahead_resident_bytes {}", kept.bytes).map_err(oom)?;
            // The FileCache and reclaim (docs/plans/e3-page-cache.md 16).
            let [resident, scanned, isolated, freed, busy] = crate::memory::file_map::cache_counts();
            writeln!(report, "resident_pages {}", resident).map_err(oom)?;
            for (zone, [inactive, active]) in crate::memory::file_map::lru_lengths().iter().enumerate() {
                let name = crate::memory::zone::name(zone);
                writeln!(report, "lru_{}_inactive {}", name, inactive).map_err(oom)?;
                writeln!(report, "lru_{}_active {}", name, active).map_err(oom)?;
            }
            writeln!(report, "reclaim_scanned {}", scanned).map_err(oom)?;
            writeln!(report, "reclaim_isolated {}", isolated).map_err(oom)?;
            writeln!(report, "reclaim_freed {}", freed).map_err(oom)?;
            writeln!(report, "reclaim_busy {}", busy).map_err(oom)?;
            writeln!(report, "daemon_passes {}", crate::memory::file_map::page_daemon_passes()).map_err(oom)?;
            // The dirty limit (docs/plans/e3-page-cache.md 11.4, 11.5, 16).
            let [charged, limit, background, waits] = crate::fs::breenfs::vfs::dirty_limit_counts();
            writeln!(report, "dirty_charged_frames {}", charged).map_err(oom)?;
            writeln!(report, "dirty_limit_frames {}", limit).map_err(oom)?;
            writeln!(report, "dirty_background_frames {}", background).map_err(oom)?;
            writeln!(report, "throttle_waits {}", waits).map_err(oom)?;
            Ok(report.finish().into_bytes())
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        ProcEntryType::Waits => {
            // Kernel addresses and other processes' wait rows: root only,
            // as for the tracing framework.
            require(Operation::Trace)?;
            // Diagnostic kernel: also on serial, so the census survives a
            // reader that cannot return it.
            let report = crate::task::lockup::render_waits().map_err(oom)?;
            for line in report.lines() {
                crate::serial_println!("[waits] {}", line);
            }
            Ok(report.into_bytes())
        }
        // Rendered into the reports' room by `open_entry`.
        ProcEntryType::Frames | ProcEntryType::Kmem => Err(-22),
        ProcEntryType::InputLedger => text(crate::input::stream::try_ledger().map_err(|e| -e.abs())),
        // syscall/fs.rs opens the live input::control descriptor for I/O.
        ProcEntryType::InputReplay => Err(-38),
        ProcEntryType::BlockDir => text(copy_text("cache\n")),
        ProcEntryType::BlockCache => text(crate::block::cache_report::try_render(&crate::block::cache_kernel::system_cache().counters()).map_err(oom)),
        ProcEntryType::NetDir => listing(list_net_entries()?),
        ProcEntryType::NetBondingDir => listing(list_bonds()?),
        ProcEntryType::NetBonding => crate::net::bond::proc_net_bonding().map(String::into_bytes),
        ProcEntryType::NetArp => crate::net::control::proc_net_arp().map(String::into_bytes),
        ProcEntryType::NetDev => crate::net::control::proc_net_dev().map(String::into_bytes),
        ProcEntryType::NetDevMcast => crate::net::control::proc_net_dev_mcast().map(String::into_bytes),
        ProcEntryType::NetIfInet6 => crate::net::control::proc_net_if_inet6().map(String::into_bytes),
        ProcEntryType::NetIgmp => crate::net::control::proc_net_igmp().map(String::into_bytes),
        ProcEntryType::NetIgmp6 => crate::net::control::proc_net_igmp6().map(String::into_bytes),
        ProcEntryType::NetRoute => crate::net::control::proc_net_route().map(String::into_bytes),
        ProcEntryType::NetSnmp => crate::net::control::proc_net_snmp().map(String::into_bytes),
        ProcEntryType::Dhcp => crate::net::dhcp::proc_dhcp().map(String::into_bytes),
        ProcEntryType::Dhcp6 => crate::net::inet6::proc_dhcp6().map(String::into_bytes),
        ProcEntryType::NetPnp => net::generate_pnp().map(String::into_bytes),
        ProcEntryType::NetIpv6Route => crate::net::control::proc_net_ipv6_route().map(String::into_bytes),
        ProcEntryType::NetSnmp6 => crate::net::control::proc_net_snmp6().map(String::into_bytes),
        ProcEntryType::NetSockstat => net::sockstat(false),
        ProcEntryType::NetSockstat6 => net::sockstat(true),
        ProcEntryType::NetSoftnet => net::softnet(),
        ProcEntryType::NetTcp => crate::net::tcp::proc_net_tcp(false).map(String::into_bytes),
        ProcEntryType::NetTcp6 => crate::net::tcp::proc_net_tcp(true).map(String::into_bytes),
        ProcEntryType::NetUdp => socket_tables::udp(false),
        ProcEntryType::NetUdp6 => socket_tables::udp(true),
        ProcEntryType::NetRaw => socket_tables::raw(false),
        ProcEntryType::NetRaw6 => socket_tables::raw(true),
        ProcEntryType::NetPacket => socket_tables::packet(),
        ProcEntryType::NetUnix => socket_tables::unix(),
        ProcEntryType::NetNetlink => socket_tables::netlink(),
        ProcEntryType::NetTcpStats => crate::net::tcp::proc_net_tcp_stats().map(String::into_bytes),
        #[cfg(target_arch="x86_64")]
        ProcEntryType::Gt710Pixels => require(Operation::Trace).and_then(|()| crate::gk208::proc_pixels()),
        #[cfg(target_arch="x86_64")]
        ProcEntryType::Gt710Clocks => require(Operation::Trace).and_then(|()| crate::gk208::proc_clocks()),
        #[cfg(target_arch="x86_64")]
        ProcEntryType::Gt710CaseHeap => require(Operation::Trace).and_then(|()|crate::gpu::heap::record()),
        #[cfg(target_arch="x86_64")]
        ProcEntryType::Gt710Vblank => require(Operation::Trace).and_then(|()|crate::gk208::proc_vblank()),
        ProcEntryType::ConsoleDir => text(copy_text("check\n")),
        #[cfg(target_arch="x86_64")]
        ProcEntryType::Gt710Ce => require(Operation::Trace).and_then(|()|crate::gk208::proc_ce(0)),
        #[cfg(all(target_arch="x86_64",feature="gt710_clock_probe"))]
        ProcEntryType::Gt710Clock => require(Operation::Trace).and_then(|()|crate::gk208::c2::read_status()),
        #[cfg(target_arch="x86_64")]
        ProcEntryType::Gt710Wait => require(Operation::Trace).and_then(|()|crate::gk208::proc_ce(1)),
        #[cfg(target_arch="x86_64")]
        ProcEntryType::Gt710Drain => require(Operation::Trace).and_then(|()|crate::gk208::proc_ce(2)),
        #[cfg(target_arch="x86_64")]
        ProcEntryType::Gt710Recovery => require(Operation::Trace).and_then(|()|crate::gk208::proc_ce(3)),
        ProcEntryType::ConsoleCheck => crate::console::proc_console_check().map(String::into_bytes),
        ProcEntryType::FbconDir => text(copy_text("check\n")),
        ProcEntryType::FbconCheck => crate::console::proc_fbcon_check().map(String::into_bytes),
        ProcEntryType::BreenixDir => {
            // Directory listing
            let base = "testing\next2\nframes\nfilesystems\nfs-mutation-costs\nmapping-cache\n";
            let kmem = if cfg!(target_arch = "aarch64") { "kmem\n" } else { "" };
            text(render(format_args!("{base}{kmem}")))
        }
        ProcEntryType::BreenixTesting => {
            #[cfg(feature = "testing")]
            {
                text(copy_text("1\n"))
            }
            #[cfg(not(feature = "testing"))]
            {
                text(copy_text("0\n"))
            }
        }
        ProcEntryType::PidDir(pid) => text(generate_pid_dir(pid)),
        ProcEntryType::PidStatus(pid) => generate_pid_status(pid, None, pids),
        ProcEntryType::PidStat(pid) => generate_pid_stat(pid, None, pids),
        ProcEntryType::PidCmdline(pid) => generate_pid_cmdline(pid),
        ProcEntryType::PidOomScoreAdj(pid) => text(generate_oom_score_adj(pid)),
        ProcEntryType::PidOomScore(pid) => {
            let score = crate::memory::oom::score(pid).ok_or(crate::syscall::errno::ENOENT)?;
            text(render(format_args!("{score}\n")))
        }
        ProcEntryType::PidTasks(pid) => {
            let mut listing = Text::default();
            for tid in thread_ids(pid, pids)? {
                listing.append_fmt(format_args!("{tid}\n"))?;
            }
            Ok(listing.finish().into_bytes())
        }
        ProcEntryType::PidTask(_, _) => text(copy_text("kernel_output\nstat\nstatus\ncomm\ncmdline\nchildren\nmem\n")),
        ProcEntryType::TaskFile(pid, tid, file) => {
            let row = {
                let guard = crate::process::manager();
                let (_, p) = guard
                    .as_ref()
                    .and_then(|m| m.find_thread_numbered(ProcessId::new(tid)))
                    .ok_or(-2)?;
                if p.is_terminated() || p.thread_group_id.unwrap_or(tid) != pid {
                    return Err(-2);
                }
                if file == TaskFile::Comm {
                    return comm_line(&p.comm);
                }
                if file == TaskFile::Children {
                    let mut line = Text::default();
                    for child in p.children.iter().filter_map(|child| pids.shows(*child)) {
                        line.append_fmt(format_args!("{child} "))?;
                    }
                    return Ok(line.finish().into_bytes());
                }
                tid
            };
            match file {
                TaskFile::Stat => generate_pid_stat(row, Some(tid), pids),
                TaskFile::Status => generate_pid_status(row, Some(tid), pids),
                TaskFile::Cmdline => generate_pid_cmdline(pid),
                TaskFile::Comm | TaskFile::Children | TaskFile::Mem => Err(-2),
            }
        }
        ProcEntryType::PidTaskKernelOutput(pid, tid) => {
            crate::process::privilege::require_inspect(pid).map_err(|errno| -(errno as i32))?;
            text(render(format_args!("{}\n", thread_kernel_output(pid, tid).ok_or(-2)?)))
        }
        // Opening a link without following it (O_NOFOLLOW), as on Linux.
        ProcEntryType::Holds(pid, h) => holds::read(pid, h, pids).map_err(|e| -(e as i32)),
        ProcEntryType::PidExe(_) | ProcEntryType::SelfLink | ProcEntryType::ThreadSelfLink => Err(-40),
    }
}

use crate::process::privilege::Operation;

/// `privilege::require`, with procfs's negative errno.
fn require(operation: Operation) -> Result<(), i32> {
    crate::process::privilege::require(operation).map_err(|errno| -(errno as i32))
}

/// A text entry's content as bytes.
fn text(content: Result<String, i32>) -> Result<Vec<u8>, i32> {
    content.map(String::into_bytes)
}

/// What a `comm` file holds: the name's bytes, whatever they are, and a newline.
fn comm_line(comm: &crate::process::comm::Comm) -> Result<Vec<u8>, i32> {
    let name = comm.as_bytes();
    let mut line = Vec::new();
    line.try_reserve_exact(name.len() + 1).map_err(oom)?;
    line.extend_from_slice(name);
    line.push(b'\n');
    Ok(line)
}

fn report_errno(error: crate::fs::errno::Errno) -> i32 {
    if error.0 == crate::syscall::errno::ENOMEM { OUT_OF_MEMORY } else { -5 }
}

/// Resolve the same name for metadata and content. The root listing also
/// exposes short names for some reports registered under /proc/breenix.
pub fn file_entry(path: &str) -> Option<ProcEntry> {
    lookup_by_path(path).or_else(|| {
        // Short report names are files. Directories exist only at their
        // registered paths, just as in the directory walk.
        lookup(path.strip_prefix("/proc/")?).filter(|entry| !entry.entry_type.is_directory())
    })
}

/// An entry's content as an open descriptor reads it. The frames and kmem
/// reports render into the reports' room (`report.rs`); the others are their
/// bytes. `pids` is the PID namespace of the `/proc` it is opened in.
pub fn open_entry(entry_type: ProcEntryType, read: bool, pids: &PidNs) -> Result<Content, i32> {
    match entry_type {
        // A setting with no value yet cannot be read, and must open for its first.
        ProcEntryType::Sysctl(_) if !read => Content::bytes(Vec::new()),
        ProcEntryType::Frames => REPORTS.open(report::Report::Frames, require(Operation::ReportSlot).is_ok(), generate_frames),
        ProcEntryType::Kmem => REPORTS.open(report::Report::Kmem, require(Operation::ReportSlot).is_ok(), generate_kmem),
        other => Content::bytes(read_entry(other, pids)?),
    }
}

// =============================================================================
// Content Generators for Standard Entries
// =============================================================================

/// Settle queued orphan reclamation before snapshotting allocation counters
/// and their persisted counterparts. Failures reach the reader.
fn generate_ext2() -> Result<String, i32> {
    crate::fs::vfs::report(crate::fs::vfs::Report::Allocation).map_err(|error| -report_errno(error))
}

/// Generate /proc/version content
fn generate_version() -> Result<String, i32> {
    render(format_args!("{}\n", env!("BREENIX_PROC_VERSION")))
}

/// Generate /proc/breenix/frames: the frame census, then what became of process
/// page tables (`teardown` counters), the reclaim receipts still queued, and
/// whether boot's own work is over (`boot::settled`). Each part writes into
/// the report's slot and copies its rows into `scratch`: the report takes no
/// block from the heap it counts (#3714).
fn generate_frames(text: &mut dyn core::fmt::Write, scratch: &mut report::Scratch<'_>) -> Result<(), report::Fail> {
    use crate::tracing::providers::teardown;

    crate::memory::frame_allocator::write_frame_census(text, scratch)?;
    crate::gpu::write_ownership_census(text, scratch)?;
    crate::window::write_ownership_census(text, scratch)?;
    #[cfg(target_arch = "x86_64")]
    {
        crate::gpu::dma_owner::write_census(text, scratch)?;
        crate::gk208::resource::write_ownership_census(text)?;
    }
    let (pending, parked) = crate::task::process_task::reclaim_queue_lengths();
    let outstanding = crate::process::with_process_manager(|manager| {
        manager.outstanding_retirement_receipts()
    }).ok_or(report::Fail::Errno(-3))?;
    write!(
        text,
        "tables recorded={} returned={} lost={}\n\
         roots retired={} no_proof={} no_arch={} terminated={} undecided={} mid_retire={}\n\
         receipts pending={} parked={}\n\
         reclaim outstanding={}\n\
         boot settled={}\n",
        teardown::PT_TABLE_FRAMES_RECORDED.aggregate(),
        teardown::PT_TABLE_FRAMES_RETURNED.aggregate(),
        teardown::PT_RETIRE_FRAMES_LOST.aggregate(),
        teardown::PT_ROOTS_RETIRED.aggregate(),
        teardown::PT_ROOT_ABANDONED_NO_PROOF.aggregate(),
        teardown::PT_ROOT_ABANDONED_NO_ARCH.aggregate(),
        teardown::PT_ROOT_ABANDONED_TERMINATED.aggregate(),
        teardown::PT_ROOT_DROPPED_UNDECIDED.aggregate(),
        teardown::PT_ROOT_DROPPED_MID_RETIRE.aggregate(),
        pending,
        parked,
        outstanding,
        crate::boot::settled::settled() as u8
    )?;
    // Each queued or parked receipt, with the retirement leg that holds it: a
    // failing suite reading copies these rows into its detail (DEV-141(2)(4)).
    crate::task::process_task::reclaim_receipt_census(text, scratch)?;
    Ok(())
}

/// Generate /proc/breenix/kmem: on ARM64 the frame pool's exclusions and the
/// frames above the boot direct map, then the allocator's lines, written into
/// the report's slot (#3714).
fn generate_kmem(text: &mut dyn core::fmt::Write, _scratch: &mut report::Scratch<'_>) -> Result<(), report::Fail> {
    #[cfg(target_arch = "aarch64")]
    {
        let pool = crate::platform_config::frame_pool();
        writeln!(text, "excluded_pa_bytes {}", pool.stats.excluded_pa_bytes)?;
        writeln!(text, "excluded_va_bytes {}", pool.stats.excluded_va_bytes)?;
        writeln!(text, "allocated_high_frames {}", crate::memory::frame_allocator::allocated_high_frames())?;
    }
    crate::memory::kmem::write_stats(&mut &mut *text)?;
    Ok(())
}

/// The frames and kmem reports' slots, whose room `reserve_reports` reserves.
static REPORTS: report::Reports = report::Reports::new();

/// Reserve the frames and kmem reports' room (#3714), once, at boot, after
/// the slab layer's per-CPU table and the span arenas are installed
/// (`kmem::init_cpu_slots`): a kmem slot holds the rows of each arena.
pub fn reserve_reports() {
    let kmem_text = report::KMEM_TEXT + crate::memory::large::report_row_bytes();
    if !REPORTS.reserve_room(kmem_text) {
        log::warn!("procfs: no room for the frames and kmem reports; reading them fails with ENOMEM");
    }
}

/// Generate /proc/meminfo content
fn generate_meminfo() -> Result<String, i32> {
    use core::fmt::Write;

    let stats = crate::memory::frame_allocator::memory_stats();

    let total_kb = stats.total_bytes / 1024;
    // Used frames = allocated minus those returned to the free list
    let used_frames = if stats.managed_frames > stats.free_frames {
        stats.managed_frames - stats.free_frames
    } else {
        0
    };
    let used_kb = (used_frames as u64) * 4096 / 1024;
    // The figure op 6's reading release records with its span stamps.
    let free_kb = stats.free_kb();

    // Slab memory: the pages the slab layer holds, the size classes', the
    // named caches' and its descriptors' and magazines'. The block cache
    // keeps its small blocks in slabs too, and those are Buffers' alone, so
    // that no page is counted twice.
    let [small, framed] = crate::block::cache_kernel::held_bytes();
    let slab_kb = (crate::memory::kmem::slab_pages() as u64 * 4).saturating_sub(small as u64 / 1024);

    // What the caches hold (DEV-275(3)): Cached is the page cache's resident
    // pages, Buffers the blocks in the block cache (metadata since E3).
    // MemAvailable adds the page cache less its charged dirty frames to
    // MemFree: an estimate, as mapped pages are not reclaimed yet (E3 12.2).
    let cached_pages = crate::memory::file_map::cache_counts()[0];
    let cached_kb = cached_pages * 4;
    let buffers_kb = (small + framed) as u64 / 1024;
    let dirty_frames = crate::fs::breenfs::vfs::dirty_limit_counts()[0];
    let available_kb = free_kb + cached_pages.saturating_sub(dirty_frames) * 4;

    // The heap has no fixed size (E1-9): it grows from the frames the zones
    // manage. KernelHeapFree is those frames' bytes less the bytes the
    // heap's live blocks hold, so it falls by what the heap gives out and
    // rises by what is freed back to it, as it did on the fixed heap, without
    // counting memory other users hold. KernelHeapPeak is the most memory the
    // heap's layers have held at once, free space inside them included.
    let heap = crate::memory::kmem::heap_stats();
    let heap_free_kb = ((stats.managed_frames * 4096).saturating_sub(heap.live_bytes) / 1024) as u64;
    let heap_peak_kb = heap.peak_frames as u64 * 4;

    // The kernel stacks held now (DEV-274(2)): stacks given less stacks
    // returned. This line read a fixed 32 MiB before.
    let kernel_stack_kb = crate::memory::kernel_stack::kernel_stack_bytes() / 1024;

    let swap = crate::memory::swap::totals();

    let mut output = Text::default();
    write!(output,
        "MemTotal:       {:>8} kB\n\
         MemFree:        {:>8} kB\n\
         MemAvailable:   {:>8} kB\n\
         Buffers:        {:>8} kB\n\
         Cached:         {:>8} kB\n\
         SwapCached:     {:>8} kB\n\
         SwapTotal:      {:>8} kB\n\
         SwapFree:       {:>8} kB\n\
         Slab:           {:>8} kB\n\
         KernelStack:    {:>8} kB\n\
         PageTables:     {:>8} kB\n\
         CommitLimit:    {:>8} kB\n\
         Committed_AS:   {:>8} kB\n\
         VmallocTotal:   {:>8} kB\n\
         VmallocUsed:    {:>8} kB\n\
         KernelHeapFree: {:>8} kB\n\
         KernelHeapPeak: {:>8} kB\n",
        total_kb,
        free_kb,
        available_kb,
        buffers_kb,
        cached_kb,
        swap.cached * 4,
        swap.total * 4,
        swap.free * 4,
        slab_kb,
        kernel_stack_kb,
        crate::tracing::providers::teardown::page_table_frames() * 4,
        total_kb, // CommitLimit = total (no overcommit)
        used_kb,  // Committed_AS = used memory
        0u64,     // No vmalloc tracking
        0u64,     // No vmalloc tracking
        heap_free_kb,
        heap_peak_kb,
    ).map_err(oom)?;
    system::meminfo(&mut output, slab_kb)?;
    sysfs::meminfo(&mut output)?;
    append_zone_meminfo(&mut output)?;
    Ok(output.finish())
}

/// `/proc/meminfo`'s per-zone lines (E1 plan 5.2): each zone's managed and
/// free memory, the free counting frames on the buddy's lists and in the
/// per-CPU page caches. A zone with no frames has no lines.
fn append_zone_meminfo(text: &mut Text) -> Result<(), i32> {
    use core::fmt::Write;
    for (zone, stats) in crate::memory::frame_allocator::zone_stats().iter().enumerate() {
        if stats.present == 0 {
            continue;
        }
        let name = if zone == crate::memory::zone::DMA32 { "DMA32" } else { "Normal" };
        write!(
            text,
            "Zone{name}Total: {:>8} kB\nZone{name}Free:  {:>8} kB\n",
            stats.present * 4,
            (stats.free + stats.cached) * 4
        ).map_err(oom)?;
    }
    Ok(())
}

/// Generate /proc/cpuinfo content
fn generate_cpuinfo() -> Result<String, i32> {
    #[cfg(target_arch = "x86_64")]
    {
        if let Some(info) = crate::arch_impl::x86_64::cpuinfo::get() {
            // Get real TSC frequency for cpu MHz and bogomips
            let freq_hz = crate::arch_impl::x86_64::timer::frequency_hz();
            let mhz = freq_hz / 1_000_000;
            let mhz_frac = (freq_hz % 1_000_000) / 1_000; // 3 decimal places
                                                          // Linux computes bogomips as 2 * (tsc_freq / 1_000_000)
            let bogomips_int = (freq_hz * 2) / 1_000_000;
            let bogomips_frac = ((freq_hz * 2) % 1_000_000) / 10_000; // 2 decimal places

            let cache_kb = info.cache_size_kb();
            let online = crate::arch_impl::x86_64::smp::cpus_online().max(1) as usize;

            let places: [_; crate::task::scheduler::MAX_CPUS] = core::array::from_fn(|cpu| sysfs::place(cpu as u32));
            let mut output = Text::default();
            for cpu in 0..online {
                use core::fmt::Write;
                let place = places[cpu].unwrap_or(sysfs::Place { package: 0, core: cpu as u32, cluster: 0, hardware: 0 });
                let package = || places.iter().flatten().filter(|other| other.package == place.package);
                let first = |other: &&sysfs::Place| {
                    places.iter().flatten().find(|one| (one.package, one.core) == (other.package, other.core)) == Some(*other)
                };
                write!(
                    output,
                    "processor\t: {}\n\
                     vendor_id\t: {}\n\
                     cpu family\t: {}\n\
                     model\t\t: {}\n\
                     model name\t: {}\n\
                     stepping\t: {}\n\
                     cpu MHz\t\t: {}.{:03}\n\
                     cache size\t: {} KB\n\
                     physical id\t: {}\n\
                     siblings\t: {}\n\
                     core id\t\t: {}\n\
                     apicid\t\t: {}\n\
                     cpu cores\t: {}\n\
                     fpu\t\t: {}\n\
                     fpu_exception\t: {}\n\
                     cpuid level\t: {}\n\
                     clflush size\t: {}\n\
                     flags\t\t: {}\n\
                     bogomips\t: {}.{:02}\n\n",
                    cpu,
                    info.vendor_str(),
                    info.family,
                    info.model,
                    info.brand_str(),
                    info.stepping,
                    mhz,
                    mhz_frac,
                    cache_kb,
                    place.package,
                    package().count(),
                    place.core,
                    place.hardware,
                    package().filter(first).count(),
                    if info.features_edx & 1 != 0 {
                        "yes"
                    } else {
                        "no"
                    },
                    if info.features_edx & 1 != 0 {
                        "yes"
                    } else {
                        "no"
                    },
                    info.max_leaf,
                    info.clflush_size,
                    info.flags(),
                    bogomips_int,
                    bogomips_frac,
                ).map_err(oom)?;
            }
            Ok(output.finish())
        } else {
            render(format_args!("processor\t: 0\nmodel name\t: Unknown (CPUID not initialized)\n\n"))
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        if let Some(info) = crate::arch_impl::aarch64::cpuinfo::get() {
            let part_name = info.part_name();
            let impl_name = info.implementer_name();
            let model_name = if part_name != "Unknown" {
                render(format_args!("{impl_name} {part_name}"))?
            } else {
                render(format_args!("{impl_name} (part 0x{:03x})", info.part_number()))?
            };

            // Get counter frequency for BogoMIPS (Linux ARM64: counter_freq * 2 / 1_000_000)
            let counter_freq = crate::arch_impl::aarch64::timer::frequency_hz();
            let bogomips_int = (counter_freq * 2) / 1_000_000;
            let bogomips_frac = ((counter_freq * 2) % 1_000_000) / 10_000;

            let num_cpus = crate::arch_impl::aarch64::smp::cpus_online() as usize;
            let num_cpus = if num_cpus == 0 { 1 } else { num_cpus };

            let mut output = Text::default();
            for cpu_id in 0..num_cpus {
                use core::fmt::Write;
                write!(
                    output,
                    "processor\t: {}\n\
                     BogoMIPS\t: {}.{:02}\n\
                     Features\t: {}\n\
                     CPU implementer\t: 0x{:02x}\n\
                     CPU architecture\t: 8\n\
                     CPU variant\t: 0x{:x}\n\
                     CPU part\t: 0x{:03x}\n\
                     CPU revision\t: {}\n\
                     Model name\t: {}\n\
                     Address sizes\t: {} bits physical\n\n",
                    cpu_id,
                    bogomips_int,
                    bogomips_frac,
                    info.features(),
                    info.implementer(),
                    info.variant(),
                    info.part_number(),
                    info.revision(),
                    model_name,
                    info.pa_bits(),
                ).map_err(oom)?;
            }
            Ok(output.finish())
        } else {
            render(format_args!("processor\t: 0\nmodel name\t: Unknown (CPU detection not initialized)\n\n"))
        }
    }
}

/// proc_locks(5), without those of processes that `pids` does not show.
fn generate_locks(pids: &PidNs) -> Result<String, i32> {
    use crate::fs::{flock, locks};
    let mut out = Text::default();
    let mut id = 0;
    let mut shown = false;
    // The pid to show for a row, and the number of its lock, or of the one before it that it waits for.
    let mut place = |pid, waits: bool| {
        let pid = pids.shows(ProcessId::new(pid));
        if !waits {
            shown = pid.is_some();
            id += usize::from(shown);
        }
        pid.filter(|_| shown).map(|pid| (pid, id))
    };
    for (key, row, waits) in locks::snapshot().map_err(oom)? {
        let Some((pid, id)) = place(row.owner, waits) else { continue };
        reports::lock(&mut out, id, waits, "POSIX", row.kind == locks::LockKind::Write, pid,
            crate::fs::vfs::device_number(key.mount_id, key.inode), key.inode, row.range.start, row.range.end).map_err(oom)?;
    }
    for lock in flock::snapshot().map_err(oom)? {
        let Some((pid, id)) = place(lock.pid, lock.waits) else { continue };
        reports::lock(&mut out, id, lock.waits, "FLOCK", lock.exclusive, pid, lock.dev, lock.ino, 0, locks::OFFSET_MAX).map_err(oom)?;
    }
    Ok(out.finish())
}

fn generate_partitions() -> Result<String, i32> {
    let mut out = Text::default();
    out.append(reports::PARTITIONS_HEADER)?;
    for disk in crate::fs::devfs::disks::list().map_err(|errno| -(errno as i32))? {
        reports::partition(&mut out, disk.node.major, disk.node.minor, disk.bytes,
            disk.node.device_type.name()).map_err(oom)?;
    }
    Ok(out.finish())
}

/// The clock and its alarm as rtc(4)'s requests give them (`time::rtc_alarm::report`).
fn generate_driver_rtc() -> Result<String, i32> {
    use crate::time::{rtc, rtc_alarm};
    const EIO: i32 = -5;
    let mut out = Text::default();
    if rtc::alarm_kind().is_some() {
        let (now, alarm, at) = crate::syscall::ioctl::rtc_alarm_state(true).map_err(|_| EIO)?;
        rtc_alarm::report(&mut out, &rtc_alarm::tm(now), Some((&at, alarm.enabled, alarm.pending)))
    } else {
        let now = rtc::read_rtc_time().map_err(|_| EIO)?;
        rtc_alarm::report(&mut out, &rtc_alarm::tm(now), None)
    }
    .map_err(oom)?;
    Ok(out.finish())
}

/// proc_swaps(5).
fn generate_swaps() -> Result<String, i32> {
    use crate::memory::swap;
    let mut out = Text::default();
    swap::report::heading(&mut out).map_err(oom)?;
    for (place, usage) in swap::list().map_err(|errno| -(errno as i32))? {
        let mut path = Vec::new();
        let file = match &place {
            swap::Place::Device(name) => {
                path.try_reserve(5 + name.len()).map_err(|_| oom(core::fmt::Error))?;
                path.extend_from_slice(b"/dev/");
                path.extend_from_slice(name.as_bytes());
                false
            }
            swap::Place::File { name, .. } => {
                let name = name.as_ref().map(|name| name.whole()).transpose().map_err(|_| oom(core::fmt::Error))?;
                crate::fs::vfs::mountinfo::escaped(&mut path, &name.unwrap_or_default()).map_err(|_| oom(core::fmt::Error))?;
                true
            }
        };
        let path = core::str::from_utf8(&path).unwrap_or("?");
        swap::report::line(&mut out, path, file, usage.total, usage.used, usage.priority).map_err(oom)?;
    }
    Ok(out.finish())
}

fn generate_diskstats() -> Result<String, i32> {
    let mut out = Text::default();
    for disk in crate::fs::devfs::disks::list().map_err(|errno| -(errno as i32))? {
        if let Some(stats) = disk.stats {
            reports::disk(&mut out, disk.node.major, disk.node.minor, disk.node.device_type.name(),
                &stats.fields()).map_err(oom)?;
        }
    }
    Ok(out.finish())
}

fn generate_slabinfo() -> Result<String, i32> {
    use crate::memory::{kmem, magazine, slab, slab_cache};
    let mut out = Text::default();
    out.append(reports::HEADER)?;
    for (class, size) in slab_cache::CLASSES.iter().enumerate() {
        let stats = kmem::class_stats(class);
        let s = stats.slabs;
        let live = s.objects.saturating_sub(stats.cpu_rounds + stats.depot_rounds);
        reports::slab(&mut out, format_args!("kmalloc-{size}"), s.size, s.per_slab,
            1, s.slabs, s.empty, live).map_err(oom)?;
    }
    let (d, magazines) = kmem::auxiliary_stats();
    // Each descriptor page holds its own descriptor outside the handed-out count.
    reports::slab(&mut out, "slab_descriptors", d.size, d.per_slab, 1,
        d.slabs, 0, d.objects + d.slabs).map_err(oom)?;
    for (rounds, s) in magazine::ROUNDS.into_iter().zip(magazines) {
        reports::slab(&mut out, format_args!("magazine-{rounds}"), s.size, s.per_slab,
            1, s.slabs, s.empty, s.objects).map_err(oom)?;
    }
    for cache in slab::named() {
        let s = cache.stats();
        let (per, pages, slabs, empty) = cache.geometry();
        reports::slab(&mut out, s.name, s.obj_size, per, pages, slabs, empty, s.allocated).map_err(oom)?;
    }
    Ok(out.finish())
}

/// Generate /proc/breenix/stat content (kernel activity counters)
fn generate_stat() -> Result<String, i32> {
    use crate::tracing::providers::counters::{
        COW_FAULT_TOTAL, CTX_SWITCH_TOTAL, MAPPING_FAULT_TOTAL, EXEC_TOTAL, FORK_TOTAL, GPU_BYTES_UPLOADED,
        GPU_FULL_UPLOADS, GPU_PARTIAL_UPLOADS, IRQ_TOTAL, SYSCALL_TOTAL,
        TIMER_TICK_TOTAL,
    };
    use core::fmt::Write;

    let mut out = Text::default();

    // Per-CPU lines: "cpuN <timer_ticks> <idle_ticks>"
    let num_cpus = procfs_online_cpus();

    for cpu in 0..num_cpus {
        let ticks = procfs_cpu_ticks(cpu);
        #[cfg(target_arch = "aarch64")]
        let idle = crate::arch_impl::aarch64::timer_interrupt::cpu_idle_ticks(cpu);
        #[cfg(not(target_arch = "aarch64"))]
        let idle = crate::tracing::providers::counters::IDLE_TICK_TOTAL.get_cpu(cpu);
        write!(out, "cpu{} {} {}\n", cpu, ticks, idle).map_err(oom)?;
    }

    let (cpu_online, cpu_sample_ticks, cpu_capacity_ticks) = procfs_cpu_accounting_ticks();

    // Aggregate counters (existing format, backwards compatible)
    write!(
        out,
        "syscalls {}\n\
         interrupts {}\n\
         context_switches {}\n\
         timer_ticks {}\n\
         global_ticks {}\n\
         ms_per_tick {}\n\
         cpu_online {}\n\
         cpu_sample_ticks {}\n\
         cpu_capacity_ticks {}\n\
         forks {}\n\
         execs {}\n\
         cow_faults {}\n\
         mapping_faults {}\n\
         gpu_bytes {}\n\
         gpu_full {}\n\
         gpu_partial {}\n\
         reclaim_queued {}\n",
        SYSCALL_TOTAL.aggregate(),
        IRQ_TOTAL.aggregate(),
        CTX_SWITCH_TOTAL.aggregate(),
        TIMER_TICK_TOTAL.aggregate(),
        crate::time::get_ticks(),
        crate::time::timer::MS_PER_TICK,
        cpu_online,
        cpu_sample_ticks,
        cpu_capacity_ticks,
        FORK_TOTAL.aggregate(),
        EXEC_TOTAL.aggregate(),
        COW_FAULT_TOTAL.aggregate(),
        MAPPING_FAULT_TOTAL.aggregate(),
        GPU_BYTES_UPLOADED.aggregate(),
        GPU_FULL_UPLOADS.aggregate(),
        GPU_PARTIAL_UPLOADS.aggregate(),
        crate::task::process_task::reclaim_queued_total(),
    ).map_err(oom)?;
    crate::task::process_task::write_retire_outcomes(&mut out).map_err(oom)?;
    // x86_64 reschedule requests: interrupts sent through the reschedule
    // vector (and where their target was), requests to an awake idle CPU not
    // sent, and idle polls, under aarch64's names.
    #[cfg(target_arch = "x86_64")]
    for (name, value) in crate::task::scheduler::resched_sgi_counts() {
        writeln!(out, "{} {}", name, value).map_err(oom)?;
    }
    #[cfg(target_arch = "aarch64")]
    {
        write!(
            out,
            "net_msi_irqs {}\n",
            crate::drivers::virtio::net_pci::msi_interrupt_count()
        ).map_err(oom)?;
        // Reschedule requests: SGIs sent (and where their target was),
        // requests to an awake idle CPU not sent, and idle polls.
        for (name, value) in crate::task::scheduler::resched_sgi_counts() {
            writeln!(out, "{} {}", name, value).map_err(oom)?;
        }
        // proc(5): the total, which also counts spurious acknowledges, then
        // each numbered source (the GIC INTID) summed over the online CPUs.
        crate::arch_impl::aarch64::exception::IRQ_SOURCES.write_intr_line(
            &mut out,
            num_cpus,
            IRQ_TOTAL.aggregate(),
        ).map_err(oom)?;
    }
    Ok(out.finish())
}

/// Generate /proc/interrupts: a column per online CPU and a row per interrupt
/// taken, with its controller and device.
fn generate_interrupts() -> Result<String, i32> {
    let mut out = Text::default();
    #[cfg(target_arch = "x86_64")]
    crate::arch_impl::x86_64::irq::write_interrupts(&mut out, procfs_online_cpus()).map_err(oom)?;
    #[cfg(target_arch = "aarch64")]
    crate::arch_impl::aarch64::exception::IRQ_SOURCES.write_table(
        &mut out,
        procfs_online_cpus(),
        crate::arch_impl::aarch64::exception::irq_source_label,
    ).map_err(oom)?;
    Ok(out.finish())
}

fn procfs_online_cpus() -> usize {
    #[cfg(target_arch = "aarch64")]
    let num_cpus = crate::arch_impl::aarch64::smp::cpus_online() as usize;
    #[cfg(target_arch = "x86_64")]
    let num_cpus = crate::arch_impl::x86_64::smp::cpus_online() as usize;

    if num_cpus == 0 {
        1
    } else {
        num_cpus
    }
}

/// Ticks `cpu` has run for, the total its idle ticks are part of. On aarch64
/// they are the global ticks since its first timer interrupt. On x86_64 each CPU
/// is credited on each interrupt return through the scheduler with the ticks
/// since its previous credit, so the count keeps up with the global tick when
/// interrupts are late.
fn procfs_cpu_ticks(cpu: usize) -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch_impl::aarch64::timer_interrupt::cpu_elapsed_ticks(cpu)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        crate::arch_impl::x86_64::smp::cpu_elapsed_ticks(cpu)
    }
}

fn procfs_cpu_accounting_ticks() -> (usize, u64, u64) {
    let cpu_online = procfs_online_cpus();
    let capacity_ticks = (0..cpu_online).map(procfs_cpu_ticks).sum::<u64>();
    let sample_ticks = capacity_ticks / cpu_online as u64;

    (cpu_online, sample_ticks, capacity_ticks)
}

/// Generate /proc/cowinfo content (copy-on-write statistics)
fn generate_cowinfo() -> Result<String, i32> {
    let stats = crate::memory::cow_stats::get_stats();

    render(format_args!(
        "total_faults {}\n\
         pages_copied {}\n\
         sole_owner_optimizations {}\n\
         manager_path {}\n\
         direct_path {}\n",
        stats.total_faults,
        stats.pages_copied,
        stats.sole_owner_opt,
        stats.manager_path,
        stats.direct_path,
    ))
}


/// Generate /proc/pids content (newline-separated PID list)
fn generate_pids(pids: &PidNs) -> Result<String, i32> {
    let manager_guard = crate::process::manager();
    let mut out = Text::default();
    if let Some(ref manager) = *manager_guard {
        for number in manager.iter_processes().filter_map(|(pid, _)| pids.shows(pid)) {
            out.append_fmt(format_args!("{number}\n"))?;
        }
    }
    Ok(out.finish())
}

// =============================================================================
// Dynamic Per-PID Entries
// =============================================================================

/// Check if a PID exists in the process manager.
///
/// This acquires the process manager lock, so callers must NOT hold the PROCFS lock.
fn pid_exists(pid: u64) -> bool {
    use crate::process::ProcessId;

    let manager_guard = crate::process::manager();
    if let Some(ref manager) = *manager_guard {
        manager.get_process(ProcessId::new(pid)).is_some()
    } else {
        false
    }
}

/// Try to resolve a full /proc path as a dynamic per-PID entry.
///
/// Handles:
/// - `/proc/123` -> PidDir(123)
/// - `/proc/123/status` -> PidStatus(123)
///
/// Returns None if the path doesn't match a PID pattern or the PID doesn't exist.
/// This function acquires the process manager lock, so callers must NOT hold the
/// PROCFS lock (to avoid lock ordering issues).
fn lookup_pid_path(path: &str) -> Option<ProcEntry> {
    resolve_pid_entry(pid_path::parse(path)?)
}

fn lookup_pid_relative(relative: &str) -> Option<ProcEntry> {
    resolve_pid_entry(pid_path::parse_relative(relative)?)
}

fn resolve_pid_entry((pid, entry): (pid_path::Pid, pid_path::Entry)) -> Option<ProcEntry> {
    let pid = match pid {
        pid_path::Pid::Caller => current_pid()?,
        pid_path::Pid::Number(pid) => pid,
    };
    if !pid_exists(pid) {
        return None;
    }
    let in_group = |tid: u64| thread_kernel_output(pid, tid).is_some();
    match entry {
        pid_path::Entry::TaskFile(tid, _)
        | pid_path::Entry::Task(tid)
        | pid_path::Entry::KernelOutput(tid)
            if !in_group(tid) =>
        {
            return None
        }
        _ => {}
    }
    Some(ProcEntry::new(match entry {
        pid_path::Entry::TaskFile(tid, file) => ProcEntryType::TaskFile(pid, tid, file),
        pid_path::Entry::Tasks => ProcEntryType::PidTasks(pid),
        pid_path::Entry::Task(tid) => ProcEntryType::PidTask(pid, tid),
        pid_path::Entry::KernelOutput(tid) => ProcEntryType::PidTaskKernelOutput(pid, tid),
        pid_path::Entry::Directory => ProcEntryType::PidDir(pid),
        pid_path::Entry::Status => ProcEntryType::PidStatus(pid),
        pid_path::Entry::Holds(h) => ProcEntryType::Holds(pid, h),
        pid_path::Entry::Exe => ProcEntryType::PidExe(pid),
        pid_path::Entry::Stat => ProcEntryType::PidStat(pid),
        pid_path::Entry::Cmdline => ProcEntryType::PidCmdline(pid),
        pid_path::Entry::OomScoreAdj => ProcEntryType::PidOomScoreAdj(pid),
        pid_path::Entry::OomScore => ProcEntryType::PidOomScore(pid),
    }))
}

/// The thread ids of thread group `pid` as `pids` shows them, in increasing order.
pub fn thread_ids(pid: u64, pids: &PidNs) -> Result<Vec<u64>, i32> {
    let mut ids = Vec::new();
    let manager_guard = crate::process::manager();
    if let Some(ref manager) = *manager_guard {
        for (row, process) in manager.iter_processes() {
            if process.thread_group_id.unwrap_or(row.as_u64()) != pid || process.is_terminated() {
                continue;
            }
            if process.main_thread.is_some() {
                ids.try_reserve(1).map_err(|_| -12)?;
                ids.extend(pids.shows(row));
            }
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

/// The kernel output bytes of thread `tid` (docs/gui/breengel.md section 22), if it is a live
/// thread of thread group `pid`.
pub fn thread_kernel_output(pid: u64, tid: u64) -> Option<u64> {
    let manager_guard = crate::process::manager();
    let manager = manager_guard.as_ref()?;
    let (_, process) = manager.find_thread_numbered(ProcessId::new(tid))?;
    if process.thread_group_id.unwrap_or(tid) != pid || process.is_terminated() {
        return None;
    }
    let thread = process.main_thread.as_ref()?;
    Some(thread.signals.kernel_output_bytes.load(core::sync::atomic::Ordering::Relaxed))
}

fn lookup_trace_teardown_path(path: &str) -> Option<ProcEntry> {
    let relative = path.trim_start_matches('/');
    let pid_text = relative.strip_prefix("trace/teardown/")?;
    if pid_text.is_empty()
        || pid_text.contains('/')
        || (pid_text.len() > 1 && pid_text.starts_with('0'))
    {
        return None;
    }
    let pid = pid_text.parse().ok()?;
    Some(ProcEntry::new(ProcEntryType::TraceTeardownPid(pid)))
}

/// Generate directory listing for /proc/[pid]
///
/// Lists the available per-process files.
fn generate_pid_dir(pid: u64) -> Result<String, i32> {
    if !pid_exists(pid) {
        return render(format_args!("Process {pid} not found\n"));
    }

    let mut listing = Text::default();
    for name in PID_DIR_ENTRIES {
        listing.append_fmt(format_args!("{name}\n"))?;
    }
    Ok(listing.finish())
}

/// Generate /proc/[pid]/status content
///
/// Formatted similarly to Linux's /proc/[pid]/status:
/// ```text
/// Name:   init_shell
/// Pid:    3
/// PPid:   1
/// State:  Running
/// Uid:    0   0   0   0
/// Gid:    0   0   0   0
/// Children:   4 5
/// FdCount:    6
/// VmSize: 2048 kB
/// VmCode: 8 kB
/// VmHeap: 64 kB
/// VmStack:    16 kB
/// VmRSS:      120 kB
/// VmPTE:      16 kB
/// VmSwap:     0 kB
/// ```
fn generate_pid_status(pid: u64, tid: Option<u64>, pids: &PidNs) -> Result<Vec<u8>, i32> {
    use crate::process::ProcessState;

    // Charge in-flight time before acquiring PROCESS_MANAGER: scheduler is
    // Level 1 and process manager Level 2. The shared account retains exits.
    crate::task::scheduler::charge_process_cpu(pid);
    let (cpu_online, cpu_sample_ticks, cpu_capacity_ticks) = procfs_cpu_accounting_ticks();
    let scheduler_state = crate::task::scheduler::get_process_display_state(pid);

    // The memory lines come from the address space, read under its own
    // locks before PROCESS_MANAGER is taken (E2.8).
    let memory = crate::memory::address_space::MemorySnapshot::of_process(pid);
    let reader = crate::process::namespaces::user_ns();
    let manager_guard = crate::process::manager();
    let manager = match manager_guard.as_ref() {
        Some(m) => m,
        None => return text(copy_text("Process manager not available\n")),
    };

    let process = match manager.get_process(ProcessId::new(pid)) {
        Some(p) => p,
        None => return Err(-2),
    };

    let state = if process.is_terminated() {
        b'Z'
    } else if process.trace.as_ref().is_some_and(|trace| trace.held()) {
        b't'
    } else if process.held_by_stop() {
        b'T'
    } else {
        match scheduler_state {
            Some("Running" | "Ready") => b'R',
            Some("Disk sleep") => b'D',
            Some("Blocked") => b'S',
            _ if matches!(process.state, ProcessState::Blocked) => b'S',
            _ => b'R',
        }
    };
    let state_str = crate::task::accounting::state_text(state);
    let group = process.thread_group_id.unwrap_or(pid);
    let threads = manager
        .iter_processes()
        .filter(|(id, p)| !p.is_terminated() && p.thread_group_id.unwrap_or(id.as_u64()) == group)
        .count()
        .max(1);
    let mut groups = Text::default();
    for (i, g) in process.cred.groups.iter().enumerate() {
        if i != 0 {
            groups.append(" ")?;
        }
        groups.append_fmt(format_args!("{}", reader.gid(*g)))?;
    }
    let signals = &process.signals;
    let (mut ignored, mut caught) = (0u64, 0u64);
    for sig in 1..=crate::signal::constants::NSIG {
        let action = signals.get_handler(sig);
        if action.is_ignore() {
            ignored |= 1 << (sig - 1);
        } else if action.is_handler() {
            caught |= 1 << (sig - 1);
        }
    }
    let online = u64::MAX
        .checked_shr(64u32.saturating_sub(cpu_online as u32))
        .unwrap_or(0);
    let mask = process
        .main_thread
        .as_ref()
        .and_then(|t| t.cpu_affinity)
        .map_or(online, |pin| pin.allowed & online);
    let mut cpus = Text::default();
    crate::task::accounting::cpu_list(&mut cpus, mask).map_err(oom)?;
    let usage = crate::task::usage::thread(&signals.thread);
    let filters = signals.thread.entry.count();
    let caps = &process.cred.capabilities;
    let mut allowed = Text::default();
    if mask >> 32 != 0 {
        allowed.append_fmt(format_args!("{:08x},", mask >> 32))?;
    }
    allowed.append_fmt(format_args!("{:08x}", mask as u32))?;
    // NStgid, NSpid, NSpgid, and NSsid, the last two of which only the leader has a
    // number for where it is.
    let mut levels = Text::default();
    let own = ProcessId::new(tid.unwrap_or(pid));
    for (name, of) in [("NStgid", ProcessId::new(group)), ("NSpid", own), ("NSpgid", process.pgid), ("NSsid", process.sid)] {
        levels.append(name)?;
        levels.append(":")?;
        process.pid_ns.write_numbers(of, pids, &mut levels).map_err(oom)?;
        levels.append("\n")?;
    }
    let mut fields = Text::default();
    // proc_pid_status(5): context switches here are the selected thread's.
    fields.append_fmt(format_args!(
        "Tgid:\t{}\nThreads:\t{threads}\nGroups:\t{}\n{}VmPeak:\t{} kB\nVmHWM:\t{} kB\n\
         SigPnd:\t{:016x}\nShdPnd:\t{:016x}\nSigBlk:\t{:016x}\nSigIgn:\t{ignored:016x}\nSigCgt:\t{caught:016x}\n\
         CapInh:\t{:016x}\nCapPrm:\t{:016x}\nCapEff:\t{:016x}\nCapBnd:\t{:016x}\nCapAmb:\t{:016x}\nNoNewPrivs:\t{}\nSeccomp:\t{}\nSeccomp_filters:\t{filters}\n\
         Cpus_allowed:\t{}\nCpus_allowed_list:\t{}\nvoluntary_ctxt_switches:\t{}\nnonvoluntary_ctxt_switches:\t{}\n\
         LoginTag:\t{}\n",
        pids.number(ProcessId::new(group)), groups.as_str(), levels.as_str(), memory.peak_bytes.max(memory.mapped) / 1024, memory.peak_pages * 4,
        signals.pending_set() & !signals.process_pending | signals.thread_pending(), signals.process_pending, signals.blocked(),
        caps.sets().inheritable, caps.permitted(), caps.effective(), caps.bounding(), caps.ambient(),
        u8::from(process.cred.no_new_privs),
        // 2 is SECCOMP_MODE_FILTER.
        if filters == 0 { 0 } else { 2 },
        allowed.as_str(), cpus.as_str(), usage.voluntary, usage.forced,
        // Breenix's login-session tag (`process::login_tag`), 0 without one.
        process.login_tag,
    ))?;

    let ppid = match process.parent {
        Some(parent) => pids.number(parent),
        None => 0,
    };

    // Format children list
    let mut children = Text::default();
    for (i, child) in process.children.iter().enumerate() {
        if i != 0 {
            children.append(" ")?;
        }
        children.append_fmt(format_args!("{}", pids.number(*child)))?;
    }

    // Count open file descriptors
    let fd_count = process.fd_table.open_fd_count();

    // Memory sizes in kB, from the snapshot of the space the process runs on.
    let vm_code_kb = memory.code / 1024;
    let vm_heap_kb = memory.heap / 1024;
    let vm_stack_kb = memory.stack / 1024;
    // Resident user pages, counted from the page table the process runs on.
    // User mappings are 4 KiB leaves; kernel entries carry no user access.
    let vm_rss_kb = memory.resident_pages * 4;
    let vm_pte_frames = memory.table_frames;
    let (user_ns, system_ns) = if tid.is_some() {
        signals.thread.cpu_split_ns()
    } else {
        process.cpu.split_ns()
    };
    let cpu_time_us = user_ns / 1_000 + system_ns / 1_000;

    let rest = render(format_args!(
        "\n\
         Pid:\t{}\n\
         PPid:\t{}\n\
         TracerPid:\t{}\n\
         State:\t{}\n\
         Uid:\t{}\t{}\t{}\t{}\n\
         Gid:\t{}\t{}\t{}\t{}\n\
         Children:\t{}\n\
         FdCount:\t{}\n\
         VmSize:\t{} kB\n\
         VmCode:\t{} kB\n\
         VmHeap:\t{} kB\n\
         VmStack:\t{} kB\n\
         VmLck:\t{} kB\n\
         VmRSS:\t{} kB\n\
         {}\
         {}\
         HugetlbPages:\t0 kB\n\
         CpuTicks:\t{}\n\
         CpuTimeUs:\t{}\n\
         CpuSampleTicks:\t{}\n\
         CpuCapacityTicks:\t{}\n\
         CpuOnline:\t{}\n\
         CowCopies:\t{}\n{}",
        pids.number(own),
        ppid,
        process.trace.as_ref().filter(|trace| !trace.gone).map_or(0, |trace| pids.number(trace.tracer.thread)),
        state_str,
        // Real, effective, saved, and file-system IDs.
        reader.uid(process.cred.uid),
        reader.uid(process.cred.euid),
        reader.uid(process.cred.suid),
        reader.uid(process.cred.fsuid),
        reader.gid(process.cred.gid),
        reader.gid(process.cred.egid),
        reader.gid(process.cred.sgid),
        reader.gid(process.cred.fsgid),
        children.as_str(),
        fd_count,
        // The bytes mapped as RLIMIT_AS counts them, of the shared address space.
        memory.mapped / 1024,
        vm_code_kb,
        vm_heap_kb,
        vm_stack_kb,
        memory.locked / 1024,
        vm_rss_kb,
        status_memory::vm_pte(vm_pte_frames),
        status_memory::vm_swap(memory.swapped_pages),
        process.cpu.ticks(),
        cpu_time_us,
        cpu_sample_ticks,
        cpu_capacity_ticks,
        cpu_online,
        // Pages copy-on-write faults copied into the space since it was built.
        memory.cow_copies,
        fields.as_str(),
    ))?;
    // The name can hold any byte, so the lines join as bytes.
    let mut out = Vec::new();
    out.try_reserve_exact("Name:\t".len() + 2 * crate::process::comm::SIZE + rest.len()).map_err(oom)?;
    out.extend_from_slice(b"Name:\t");
    out.extend(process.comm.escaped());
    out.extend_from_slice(rest.as_bytes());
    Ok(out)
}

/// Generate /proc/[pid]/stat: the process in Linux's one-line layout
/// (proc_pid_stat(5)), which `ps` reads. ENOENT once the process is gone.
fn generate_pid_stat(pid: u64, tid: Option<u64>, pids: &PidNs) -> Result<Vec<u8>, i32> {
    use crate::process::ProcessState;
    const ENOENT: i32 = 2;
    const ENOMEM: i32 = 12;

    crate::task::scheduler::charge_process_cpu(pid);
    let scheduler_state = crate::task::scheduler::get_process_display_state(pid);

    // The memory fields come from the address space, read under its own
    // locks before PROCESS_MANAGER is taken, as /proc/[pid]/status does.
    let memory = crate::memory::address_space::MemorySnapshot::of_process(pid);
    let manager_guard = crate::process::manager();
    let manager = manager_guard.as_ref().ok_or(ENOENT)?;
    let process = manager.get_process(ProcessId::new(pid)).ok_or(ENOENT)?;
    let private = !process.is_terminated() && crate::process::privilege::may_look(manager, ProcessId::new(pid));

    let comm = process.comm;

    let state = if process.is_terminated() {
        b'Z'
    } else if process.trace.as_ref().is_some_and(|trace| trace.held()) {
        b't'
    } else if process.held_by_stop() {
        b'T'
    } else {
        match scheduler_state {
            Some("Running") | Some("Ready") => b'R',
            Some("Disk sleep") => b'D',
            Some("Blocked") => b'S',
            _ => match process.state {
                ProcessState::Blocked => b'S',
                _ => b'R',
            },
        }
    };
    let group = process.thread_group_id.unwrap_or(pid);
    let num_threads = manager
        .iter_processes()
        .filter(|(id, row)| !row.is_terminated() && row.thread_group_id.unwrap_or(id.as_u64()) == group)
        .count() as u64;
    let rss_pages = memory.resident_pages;
    let vsize = memory.virtual_size;
    let signals = &process.signals;
    let (mut ignored, mut caught) = (0u64, 0u64);
    for sig in 1..=crate::signal::constants::NSIG {
        let action = signals.get_handler(sig);
        if action.is_ignore() {
            ignored |= 1 << (sig - 1);
        } else if action.is_handler() {
            caught |= 1 << (sig - 1);
        }
    }
    let sched = process.main_thread.as_ref().map(|thread| thread.sched);
    let (utime_ns, stime_ns) = if tid.is_some() {
        signals.thread.cpu_split_ns()
    } else {
        process.cpu.split_ns()
    };
    let own = if tid.is_some() {
        crate::task::usage::thread(&signals.thread)
    } else {
        crate::task::usage::group(manager, &process.cpu)
    };
    let children = process.cpu.waited.read();
    let (cutime_ns, cstime_ns) = process.cpu.children_split_ns();
    let ctty = process.ctty;
    let sid = process.sid;
    let mut stat = pid_stat::PidStat {
        pid: pids.number(ProcessId::new(tid.unwrap_or(pid))),
        faults: [own.minor, children.minor, own.major, children.major],
        blkio_ns: crate::task::usage::nanos(own.delays[1][1]),
        processor: signals
            .thread
            .usage
            .processor
            .load(core::sync::atomic::Ordering::Relaxed),
        comm: comm.as_bytes(),
        state,
        ppid: process.parent.map_or(0, |parent| pids.number(parent)),
        pgrp: pids.number(process.pgid),
        session: pids.number(sid),
        tty_nr: match ctty {
            // tty1 is the console, which processes reach as /dev/console.
            Some(crate::tty::ctty::TtyId::Vt(1)) => pid_stat::tty_nr(5, 1),
            Some(crate::tty::ctty::TtyId::Vt(n)) => pid_stat::tty_nr(4, u32::from(n)),
            Some(crate::tty::ctty::TtyId::Pty(n)) => pid_stat::tty_nr(136, n),
            None => 0,
        },
        tpgid: -1,
        utime_ns,
        stime_ns,
        cutime_ns,
        cstime_ns,
        nice: process.nice,
        num_threads,
        start_ms: process.start_ms,
        vsize,
        rss_pages,
        pending: signals.pending_set(),
        blocked: signals.blocked(),
        ignored,
        caught,
        rt_priority: sched.map_or(0, |sched| sched.priority as u32),
        policy: sched
            .map(|sched| sched.policy)
            .filter(|&policy| policy != crate::task::thread::SchedPolicy::KERNEL)
            .map_or(0, u32::from),
        exit_signal: if process.is_non_leader_thread() { -1 } else { i32::from(process.exit_signal) },
        exit_code: process
            .exit_code
            .filter(|_| process.is_terminated())
            .map_or(0, pid_stat::exit_status),
        strings: process.cmdline_area.filter(|_| private).map_or([0; 4], |area| {
            let end = area.strings + area.args;
            [area.strings, end, end, end + area.env]
        }),
    };
    // proc_pid_stat(5), field 8. PM serializes terminal reassignment.
    // The terminal control locks are leaves below PM (tty::ctty).
    stat.tpgid = ctty
        .and_then(crate::tty::ctty::TtyRef::resolve)
        .filter(|tty| tty.session() == Some(sid))
        .and_then(|tty| tty.fg_pgrp())
        .map_or(-1, |pgid| pids.number(pgid) as i64);
    drop(manager_guard);

    let mut line = Vec::new();
    line.try_reserve_exact(pid_stat::MAX_LEN).map_err(|_| ENOMEM)?;
    pid_stat::write(&mut line, &stat).map_err(|_| ENOMEM)?;
    Ok(line)
}

/// proc_pid_oom_score_adj(5): the value, as a decimal line.
fn generate_oom_score_adj(pid: u64) -> Result<String, i32> {
    const ENOENT: i32 = 2;
    let value = {
        let guard = crate::process::manager();
        let manager = guard.as_ref().ok_or(ENOENT)?;
        manager.get_process(crate::process::ProcessId::new(pid)).ok_or(ENOENT)?.oom_score_adj.value
    };
    render(format_args!("{value}\n"))
}

/// The mode and owner of `/proc/<pid>/oom_score_adj`, of the `comm` files, and of the
/// files of the process's user namespace:
/// 0644, owned by the process's user, and 0600 for its memory. No attributes for
/// another path or a process that is gone.
pub fn pid_setting_attrs(path: &str) -> Option<crate::fs::attrs::InodeAttrs> {
    use pid_path::Entry::{Holds, OomScoreAdj, TaskFile as OfTask};
    let (pid, entry) = pid_path::parse(path)?;
    let mode = match entry {
        OomScoreAdj | Holds(Hold::Comm) | OfTask(_, TaskFile::Comm) => 0o100644,
        Holds(Hold::Mem) | OfTask(_, TaskFile::Mem) => 0o100600,
        Holds(held) if held.of_user_ns() => 0o100644,
        _ => return None,
    };
    let pid = match pid {
        pid_path::Pid::Caller => current_pid()?,
        pid_path::Pid::Number(pid) => pid,
    };
    if !pid_exists(pid) {
        return None;
    }
    let (uid, gid) = owner(path);
    Some(crate::fs::attrs::InodeAttrs::of(mode, uid, gid))
}

/// write(2) to a `comm` file: the name of task `tid` of process `pid`, or of
/// its first task. Any length is taken and the name is cut; the offset plays
/// no part. Only a thread of the same process may set one (EINVAL).
pub fn write_comm(pid: u64, tid: Option<u64>, bytes: &[u8]) -> Result<(), u64> {
    use crate::syscall::errno::{EINVAL, ESRCH};
    let caller = crate::task::scheduler::current_thread_id().ok_or(ESRCH as u64)?;
    let mut guard = crate::process::manager();
    let manager = guard.as_mut().ok_or(ESRCH as u64)?;
    let own = manager.find_process_by_thread(caller).and_then(|(id, _)| manager.thread_group_of(id));
    if own != Some(pid) {
        return Err(EINVAL as u64);
    }
    let named = crate::process::ProcessId::new(tid.unwrap_or(pid));
    let row = if manager.thread_group_of(named) == Some(pid) { manager.get_process_mut(named) } else { None };
    row.ok_or(ESRCH as u64)?.comm = crate::process::comm::Comm::new(bytes);
    Ok(())
}

/// write(2) to `/proc/<pid>/oom_score_adj`; the open checked the caller
/// may write it. The offset plays no part. A privileged writer also sets
/// the floor an unprivileged one may not go below (`oom_score_adj::apply`).
pub fn write_oom_score_adj(pid: u64, bytes: &[u8]) -> Result<(), u64> {
    use crate::syscall::errno::ESRCH;
    let value = oom_score_adj::parse(bytes).map_err(|errno| errno as u64)?;
    let privileged = crate::process::privilege::require(Operation::OomScoreFloor).is_ok();
    let id = crate::process::ProcessId::new(pid);
    let mut guard = crate::process::manager();
    let manager = guard.as_mut().ok_or(ESRCH as u64)?;
    let process = manager.get_process(id).ok_or(ESRCH as u64)?;
    let group = process.thread_group_id.unwrap_or(pid);
    let adj = oom_score_adj::apply(process.oom_score_adj, value, privileged).map_err(|errno| errno as u64)?;
    // One value per process: the addressed row and each live row of its group.
    if let Some(process) = manager.get_process_mut(id) {
        process.oom_score_adj = adj;
    }
    for row in manager.group_rows_mut(group) {
        row.oom_score_adj = adj;
    }
    Ok(())
}

/// Generate /proc/[pid]/cmdline: the bytes of the argument strings exec
/// wrote to the process's memory, each ending in a NUL byte, read from that
/// memory now, so a program that rewrites its arguments shows the new bytes.
/// When the last byte is no longer NUL, the program has written one title
/// over them (setproctitle), and the title ends after its first NUL, which may
/// be in the environment after them, as on
/// Linux. Empty for a process the kernel built without an exec, as for a
/// Linux kernel thread.
fn generate_pid_cmdline(pid: u64) -> Result<Vec<u8>, i32> {
    const ENOENT: i32 = 2;
    const ENOMEM: i32 = 12;
    let id = crate::process::ProcessId::new(pid);
    // Size the buffer before taking the lock to read into it.
    let (area, copy) = {
        let guard = crate::process::manager();
        let process = guard
            .as_ref()
            .and_then(|manager| manager.get_process(id))
            .ok_or(ENOENT)?;
        if process.is_terminated() {
            // Linux's zombie has no address space to read the arguments from.
            return Ok(Vec::new());
        }
        (process.cmdline_area, process.cmdline.clone())
    };
    let Some(copy) = copy else {
        return Ok(Vec::new());
    };
    let mut content = Vec::new();
    let args = area.map_or(copy.len() as u64, |area| area.args);
    content.try_reserve_exact(args as usize).map_err(|_| ENOMEM)?;
    if !read_strings(id, area, args, &mut content) {
        content.clear();
        content.extend_from_slice(&copy[..copy.len().min(content.capacity())]);
    }
    if content.last().is_some_and(|&byte| byte != 0) {
        if let (false, Some(StartArea { env, .. })) = (content.contains(&0), area) {
            // The title goes on into the environment. Without that memory,
            // as the arguments were before it.
            content.try_reserve_exact(env as usize).map_err(|_| ENOMEM)?;
            let shown = content.len();
            content.clear();
            if !read_strings(id, area, args + env, &mut content) {
                content.clear();
                content.extend_from_slice(&copy[..copy.len().min(shown)]);
            }
        }
        if let Some(end) = content.iter().position(|&byte| byte == 0) {
            content.truncate(end + 1);
        }
    }
    Ok(content)
}

/// Append the first `len` bytes of the strings exec wrote for process `id` at
/// `area`, read from its memory. False when the process or that memory is gone.
fn read_strings(id: crate::process::ProcessId, area: Option<StartArea>, len: u64, content: &mut Vec<u8>) -> bool {
    area.is_some_and(|area| {
        let guard = crate::process::manager();
        let Some(manager) = guard.as_ref() else {
            return false;
        };
        let Some(process) = manager.get_process(id) else {
            return false;
        };
        if process.cmdline_area != Some(area) {
            return false;
        }
        // The address space the row runs on, through its page-table lock,
        // which PROCESS_MANAGER may hold (E2.8).
        let Some(space) = process.address_space.clone() else {
            return false;
        };
        let tables = space.tables();
        let Some(table) = tables.table.as_deref() else {
            return false;
        };
        table.read_user_bytes(area.strings, len, content);
        true
    })
}

/// The owner of a procfs entry: a process's directory and the files in it
/// belong to the process's effective user and group, as on Linux, and every
/// other entry to root. While the process is not dumpable, only the
/// directories that anyone may list stay its own, and the rest are its user
/// namespace's root's (proc_pid(5)).
pub fn owner(path: &str) -> (Kuid, Kgid) {
    use pid_path::Entry;
    let (pid, entry) = match pid_path::parse(path) {
        Some((pid_path::Pid::Caller, entry)) => (current_pid(), entry),
        Some((pid_path::Pid::Number(pid), entry)) => (Some(pid), entry),
        None => return ROOT,
    };
    let Some(pid) = pid else {
        return ROOT;
    };
    let open = matches!(entry, Entry::Directory | Entry::Tasks | Entry::Task(_) | Entry::Holds(Hold::FdInfo));
    let guard = crate::process::manager();
    guard
        .as_ref()
        .and_then(|manager| manager.get_process(crate::process::ProcessId::new(pid)))
        .map_or(ROOT, |process| owned_by(process, open))
}

const ROOT: (Kuid, Kgid) = (Kuid::ROOT, Kgid::ROOT);

/// Whose the entries of `process` are: its effective user's and group's, or, unless
/// it is dumpable or the entry is `open` to all, those of its user namespace's root.
fn owned_by(process: &crate::process::Process, open: bool) -> (Kuid, Kgid) {
    let cred = &process.cred;
    if open || cred.dumpable() { (cred.euid, cred.egid) } else { cred.image_ns.root() }
}

/// The caller's PID, as getpid reports it: its thread group's. Resolved before
/// taking any procfs lock.
pub(crate) fn current_pid() -> Option<u64> {
    let tid = crate::task::scheduler::current_thread_id()?;
    let guard = crate::process::manager();
    guard
        .as_ref()?
        .find_process_by_thread(tid)
        .map(|(pid, process)| process.thread_group_id.unwrap_or(pid.as_u64()))
}

/// Whose processes a `/proc` shows: those of the PID namespace that `mount` is of, or of
/// the caller's own where the mount is not known. One that is mounted nowhere any more can have
/// been another namespace's, whose processes the caller may not see by their numbers: ENOENT.
pub(crate) fn pids_of(mount: Option<usize>) -> Result<PidNs, u64> {
    match mount.map(crate::fs::vfs::mount::pids_of) {
        Some(Some(pids)) => Ok(pids),
        Some(None) if crate::process::namespaces::any_created() => Err(crate::syscall::errno::ENOENT as u64),
        _ => Ok(crate::task::thread::current_pid_ns()),
    }
}

/// The name of a process's directory.
pub(crate) fn digits(process: ProcessId) -> Result<Vec<u8>, u64> {
    render(format_args!("{}", process.as_u64())).map(String::into_bytes).map_err(|_| crate::syscall::errno::ENOMEM as u64)
}

/// The caller's process directory, relative to /proc, as `/proc/self` names it: ENOENT in
/// a `/proc` that does not show the caller.
fn self_target(pids: &PidNs) -> Result<Vec<u8>, u64> {
    let own = current_pid().and_then(|pid| pids.shows(ProcessId::new(pid)));
    digits(ProcessId::new(own.ok_or(crate::syscall::errno::ENOENT as u64)?))
}

/// The calling thread's directory, as `/proc/thread-self` names it.
fn thread_self_target(pids: &PidNs) -> Result<Vec<u8>, u64> {
    use crate::syscall::errno::{ENOENT, ENOMEM};
    let row = crate::task::scheduler::current_thread_id().and_then(|tid| {
        let guard = crate::process::manager();
        guard.as_ref()?.find_process_by_thread(tid).map(|(row, process)| (process.thread_group(), row))
    });
    let shown = row.and_then(|(group, row)| Some((pids.shows(group)?, pids.shows(row)?)));
    let (group, own) = shown.ok_or(ENOENT as u64)?;
    render(format_args!("{group}/task/{own}")).map(String::into_bytes).map_err(|_| ENOMEM as u64)
}

/// The target of the procfs link at `path` for the calling process, or no
/// target when `path` is not a link. Pathname resolution follows these as symlinks.
/// `mount` is the `/proc` it is in.
pub fn link_target(path: &str, mount: Option<usize>) -> Option<Result<Vec<u8>, u64>> {
    match path {
        "/proc/self" => return Some(pids_of(mount).and_then(|pids| self_target(&pids))),
        "/proc/thread-self" => return Some(pids_of(mount).and_then(|pids| thread_self_target(&pids))),
        _ => {}
    }
    if sysfs::contains(path) {
        return sysfs::link_target(path);
    }
    match pid_path::parse(path)? {
        (pid, pid_path::Entry::Holds(h)) if h.link() => {
            let pid = match pid {
                pid_path::Pid::Caller => current_pid()?,
                pid_path::Pid::Number(n) => n,
            };
            Some(holds::target(pid, h))
        }
        (pid, pid_path::Entry::Exe) => {
            let pid = match pid {
                pid_path::Pid::Caller => current_pid(),
                pid_path::Pid::Number(pid) => Some(pid),
            };
            Some(pid.ok_or(crate::syscall::errno::ENOENT as u64).and_then(holds::program)
                .and_then(|exe| exe.shown()))
        }
        _ => None,
    }
}

/// readlink of a procfs pathname: EINVAL unless it names a link.
pub fn readlink(path: &str, mount: Option<usize>) -> Result<Vec<u8>, u64> {
    use crate::syscall::errno::{EINVAL, ENOENT};
    match link_target(path, mount) {
        Some(target) => target,
        None if lookup_by_path(path).is_some() => Err(EINVAL as u64),
        None => Err(ENOENT as u64),
    }
}

/// Ownership of a procfs link for lstat: the process's effective IDs, or root
/// while it is not dumpable (`owner`).
pub fn link_owner(path: &str) -> Option<(u64, Kuid, Kgid, Option<(bool, bool)>)> {
    let entry = lookup_by_path(path)?;
    let pid = match entry.entry_type {
        ProcEntryType::SelfLink | ProcEntryType::ThreadSelfLink => current_pid()?,
        ProcEntryType::Holds(pid, h) if h.link() => pid,
        ProcEntryType::PidExe(pid) => pid,
        _ => return None,
    };
    let guard = crate::process::manager();
    let process = guard.as_ref()?.get_process(crate::process::ProcessId::new(pid))?;
    // proc_pid_fd(5). Snapshot access with ownership under the same
    // process lock so fd reuse cannot mix two open descriptions.
    let access = if let ProcEntryType::Holds(_, Hold::Link(fd)) = entry.entry_type {
        let file = process.fd_table.get(fd)?;
        Some((file.readable(), file.writable()))
    } else {
        None
    };
    let (user, group) = owned_by(process, matches!(entry.entry_type, ProcEntryType::SelfLink | ProcEntryType::ThreadSelfLink));
    Some((entry.entry_type.inode(), user, group, access))
}
