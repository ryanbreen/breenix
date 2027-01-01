//! The sysfs tree at `/sys` (needs K69 and K70): its names, file modes, and
//! file contents, from facts the caller supplies, apart from kernel state so
//! host tests can check them.
//!
//! Sources (interface facts):
//! - statfs(2) and the rust-lang libc crate (`SYSFS_MAGIC`, 0x62656572).
//! - The kernel's CPU topology administration guide (cputopology): `online`,
//!   `possible`, `present`, `offline`, and `kernel_max` under
//!   `/sys/devices/system/cpu`, in the list format cpuset(7) gives ("0-3,5").
//! - The kernel's memory-hotplug administration guide: `block_size_bytes` and
//!   each `memoryN` directory's `state`, `online`, `phys_index`,
//!   `phys_device`, `removable`, and `valid_zones`, where N is the block's
//!   start address divided by the block size, and `removable` is 1 only
//!   when the kernel can take memory offline.
//! - The kernel's hugetlbpage administration guide: the
//!   `/sys/kernel/mm/hugepages/hugepages-<size>kB` directory and its six
//!   files, and the meminfo lines.
//! - The kernel's transparent-huge-page administration guide: `enabled`,
//!   `defrag`, and `hpage_pmd_size` (in bytes) under
//!   `/sys/kernel/mm/transparent_hugepage`, with the setting in force in
//!   brackets. Breenix has no such pages, and the setting is fixed.
//! - The kernel's timekeeping documents: `available_clocksource` and
//!   `current_clocksource` under
//!   `/sys/devices/system/clocksource/clocksource0`.
//! - proc(5): `HugetlbPages` in `/proc/<pid>/status`.
//! - The kernel's sysfs-class-watchdog ABI document (need K63):
//!   `/sys/class/watchdog/watchdogN/` with read-only `identity`, `state`
//!   ("active" or "inactive"), `status` and `bootstatus` (GETSTATUS's and
//!   GETBOOTSTATUS's flags), `timeout`, and `timeleft`, in seconds. Breenix
//!   writes `status` in hexadecimal with a 0x prefix and the rest in decimal.
//! - The kernel's sysfs-class-rtc ABI document (need K62):
//!   `/sys/class/rtc/rtcN/` with `name`, `date` (YYYY-MM-DD), `time`
//!   (hh:mm:ss, 24-hour), `since_epoch`, `hctosys` (1 when the clock gave the
//!   system its time at boot), and `wakealarm` (the alarm's time in seconds
//!   since the epoch); the sysfs-dev document's `dev`, `MAJOR:MINOR`. By the
//!   sysfs-devices-power document, a device that cannot wake the system from
//!   a sleep state has no `power/wakeup` file; Breenix has no sleep states.
//! - The block devices: `sysfs_block.rs`. The network interfaces: `sysfs_net.rs`.
//!   The HID devices that programs read themselves: `sysfs_hid.rs`.
//!   The devices on the USB: `sysfs_usb.rs`. The memory nodes: `sysfs_node.rs`.
//! - Black-box reads of a Linux 6.8 x86_64 host's `/sys` (read-only cat and
//!   ls): `block_size_bytes` is bare lowercase hexadecimal, `phys_index` is
//!   eight hexadecimal digits, an empty CPU list is an empty line, cpu0 has
//!   no `online` file, the writable files are mode 0644, and `wakealarm` is
//!   an empty file with no alarm set.
//!
//! Breenix has no CPU or memory hotplug and no huge-page pool, so the tree
//! reports that truthfully: the possible CPUs are the present ones, each
//! memory block reads online and not removable, and the pool is empty. Writes to a
//! CPU's `online`, a block's `state` and `online`, and the pool files fail
//! with EOPNOTSUPP (`writable` names them); the file modes still say 0644,
//! as on a kernel that has those interfaces.
use super::text::render;
use alloc::{string::String, vec::Vec};
use core::fmt::{self, Write};

#[path = "sysfs_block.rs"]
mod block;
pub use block::{About as BlockAbout, Attached, Device as BlockDevice, Number as BlockNumber, Storage};
#[path = "sysfs_net.rs"]
mod net;
pub use net::{Bond, Interface, Net, Tunnel};
#[path = "sysfs_hid.rs"]
mod hid;
pub use hid::{Device as HidDevice, Hid};
#[path = "sysfs_usb.rs"]
mod usb;
pub use usb::{root_descriptors, Device as UsbDevice, Usb, ROOT};
#[path = "sysfs_node.rs"]
mod node;
pub use node::Numa;
#[path = "sysfs_cpu.rs"]
mod cpu;
#[path = "sysfs_dmi.rs"]
mod dmi;
pub use dmi::{Dmi, Table as DmiTable};
#[path = "sysfs_topology.rs"]
pub mod topology;
pub use cpu::Cpu as Processor;

/// statfs(2) `f_type` for sysfs.
pub const SYSFS_MAGIC: u64 = 0x6265_6572;
/// The memory block size, a Breenix choice: the guide leaves it to the
/// architecture, and 128 MiB divides both architectures' 4 GiB zone limit.
pub const BLOCK_SIZE: u64 = 128 << 20;
/// The huge-page size reported: one second-level page-table block with a
/// 4 KiB granule, 2 MiB on both x86_64 and aarch64.
pub const HUGE_PAGE_KB: u64 = 2048;
const HUGE_DIR: &str = "hugepages-2048kB";

/// The counter that Breenix reads the time from, by the name Linux gives it.
#[cfg(target_arch = "x86_64")]
const CLOCK: &str = "tsc";
#[cfg(not(target_arch = "x86_64"))]
const CLOCK: &str = "arch_sys_counter";

/// The zone a piece of RAM is in, as `memory::zone` numbers them.
pub const ZONE_DMA32: usize = 0;
pub const ZONE_NORMAL: usize = 1;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CpuList {
    Online,
    Possible,
    Present,
    Offline,
    KernelMax,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlockFile {
    State,
    Online,
    PhysIndex,
    PhysDevice,
    Removable,
    ValidZones,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HugeFile {
    NrHugepages,
    NrHugepagesMempolicy,
    NrOvercommitHugepages,
    FreeHugepages,
    ResvHugepages,
    SurplusHugepages,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClockFile {
    Available,
    Current,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransparentFile {
    Enabled,
    Defrag,
    Size,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Node {
    Root,
    Devices,
    System,
    Cpu,
    CpuList(CpuList),
    CpuDir(u32),
    CpuOnline(u32),
    Processor(Processor),
    Memory,
    BlockSize,
    Block(u64),
    BlockFile(u64, BlockFile),
    Kernel,
    Mm,
    Hugepages,
    HugeSize,
    Huge(HugeFile),
    Transparent,
    TransparentFile(TransparentFile),
    ClockSource,
    ClockSource0,
    Clock(ClockFile),
    Class,
    WatchdogClass,
    Watchdog,
    WatchdogFile(WatchdogFile),
    RtcClass,
    Rtc,
    RtcFile(RtcFile),
    Storage(Storage),
    Net(Net),
    Hid(Hid),
    Usb(Usb),
    Numa(Numa),
    Dmi(Dmi),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RtcFile {
    Name,
    Dev,
    Date,
    Time,
    SinceEpoch,
    HcToSys,
    WakeAlarm,
}

/// What is fixed about the clock behind `/dev/rtc0`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RtcFacts {
    pub name: &'static str,
    /// The device node's numbers.
    pub major: u32,
    pub minor: u32,
    /// Whether the system clock was set from this clock at boot.
    pub set_system_clock: bool,
    /// Whether it has an alarm Breenix drives.
    pub alarm: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WatchdogFile {
    Identity,
    State,
    Status,
    BootStatus,
    Timeout,
    TimeLeft,
}

/// The watchdog's state, as `/dev/watchdog`'s status requests report it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WatchdogFacts {
    pub identity: &'static str,
    /// Whether the /dev/watchdog deadline is running.
    pub active: bool,
    pub timeout: i32,
    pub timeleft: i32,
    pub status: u32,
    pub bootstatus: u32,
}

/// What the tree reports, read from the kernel at each call.
pub trait Facts {
    /// Whether logical CPU `cpu` is online.
    fn cpu_online(&self, cpu: u32) -> bool;
    /// The CPUs the firmware reported, clamped to `cpu_max`.
    fn cpus_reported(&self) -> u32;
    /// The CPUs this kernel can address.
    fn cpu_max(&self) -> u32;
    /// The place of logical CPU `cpu`, once it has run.
    fn place(&self, cpu: u32) -> Option<topology::Place>;
    /// Cache `index` of every processor.
    fn cache(&self, index: u8) -> Option<topology::Cache>;
    /// Each usable RAM range, `[start, end)` in bytes, with its zone.
    fn ram(&self, each: &mut dyn FnMut(u64, u64, usize));
    /// The text of `/proc/meminfo`.
    fn meminfo(&self) -> Result<String, i32>;
    /// The one watchdog, `/dev/watchdog`.
    fn watchdog(&self) -> WatchdogFacts;
    /// The one real-time clock, `/dev/rtc0`, when the machine has one.
    fn rtc(&self) -> Option<RtcFacts>;
    /// The clock's time: seconds since the epoch, and struct rtc_time.
    fn rtc_time(&self) -> Result<(u64, [i32; 9]), i32>;
    /// When the clock's alarm will next match; absent while it is off.
    fn rtc_wake(&self) -> Result<Option<u64>, i32>;
    /// Each block device, a disk before its partitions.
    fn block_devices(&self, each: &mut dyn FnMut(&BlockDevice<'_>)) -> Result<(), i32>;
    /// Each network interface.
    fn interfaces(&self, each: &mut dyn FnMut(&Interface<'_>));
    /// Each HID device that has a `/dev/hidrawN`.
    fn hid_devices(&self, each: &mut dyn FnMut(&HidDevice<'_>)) -> Result<(), i32>;
    /// What the firmware says of the machine.
    fn dmi(&self) -> Option<&DmiTable>;
    /// Each device on the USB.
    fn usb_devices(&self, each: &mut dyn FnMut(&UsbDevice<'_>)) -> Result<(), i32>;
}

const CPU_LISTS: [(&str, CpuList); 5] = [
    ("online", CpuList::Online),
    ("possible", CpuList::Possible),
    ("present", CpuList::Present),
    ("offline", CpuList::Offline),
    ("kernel_max", CpuList::KernelMax),
];
const BLOCK_FILES: [(&str, BlockFile); 6] = [
    ("state", BlockFile::State),
    ("online", BlockFile::Online),
    ("phys_index", BlockFile::PhysIndex),
    ("phys_device", BlockFile::PhysDevice),
    ("removable", BlockFile::Removable),
    ("valid_zones", BlockFile::ValidZones),
];
const WATCHDOG_FILES: [(&str, WatchdogFile); 6] = [
    ("identity", WatchdogFile::Identity),
    ("state", WatchdogFile::State),
    ("status", WatchdogFile::Status),
    ("bootstatus", WatchdogFile::BootStatus),
    ("timeout", WatchdogFile::Timeout),
    ("timeleft", WatchdogFile::TimeLeft),
];
const RTC_FILES: [(&str, RtcFile); 7] = [
    ("name", RtcFile::Name),
    ("dev", RtcFile::Dev),
    ("date", RtcFile::Date),
    ("time", RtcFile::Time),
    ("since_epoch", RtcFile::SinceEpoch),
    ("hctosys", RtcFile::HcToSys),
    ("wakealarm", RtcFile::WakeAlarm),
];
const CLOCK_FILES: [(&str, ClockFile); 2] =
    [("available_clocksource", ClockFile::Available), ("current_clocksource", ClockFile::Current)];
const TRANSPARENT_FILES: [(&str, TransparentFile); 3] = [
    ("enabled", TransparentFile::Enabled),
    ("defrag", TransparentFile::Defrag),
    ("hpage_pmd_size", TransparentFile::Size),
];
const HUGE_FILES: [(&str, HugeFile); 6] = [
    ("nr_hugepages", HugeFile::NrHugepages),
    ("nr_hugepages_mempolicy", HugeFile::NrHugepagesMempolicy),
    ("nr_overcommit_hugepages", HugeFile::NrOvercommitHugepages),
    ("free_hugepages", HugeFile::FreeHugepages),
    ("resv_hugepages", HugeFile::ResvHugepages),
    ("surplus_hugepages", HugeFile::SurplusHugepages),
];

/// The CPUs present: those the firmware reported, and at least each online
/// one. With no hotplug, no other CPU can come online, so these are also
/// the possible CPUs.
fn present(facts: &dyn Facts) -> u32 {
    let online = (0..facts.cpu_max()).rev().find(|&cpu| facts.cpu_online(cpu)).map_or(1, |cpu| cpu + 1);
    facts.cpus_reported().min(facts.cpu_max()).max(online)
}

/// A bit per zone (`1 << zone`) that the block at `index` holds RAM in;
/// 0 for a block without RAM.
fn block_zones(facts: &dyn Facts, index: u64) -> u8 {
    let start = index.saturating_mul(BLOCK_SIZE);
    let end = start.saturating_add(BLOCK_SIZE);
    let mut zones = 0u8;
    facts.ram(&mut |from, to, zone| {
        if from < end && to > start && zone < 8 {
            zones |= 1 << zone;
        }
    });
    zones
}

fn number(text: &str) -> Option<u64> {
    // A canonical decimal, without a sign or a leading 0 digit, so each name is unique.
    if text.is_empty() || text.len() > 19 || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    text.bytes().all(|b| b.is_ascii_digit()).then(|| text.parse().ok()).flatten()
}

impl Node {
    pub fn directory(self) -> bool {
        matches!(
            self,
            Self::Root
                | Self::Devices
                | Self::System
                | Self::Cpu
                | Self::CpuDir(_)
                | Self::Memory
                | Self::Block(_)
                | Self::Kernel
                | Self::Mm
                | Self::Hugepages
                | Self::HugeSize
                | Self::Transparent
                | Self::ClockSource
                | Self::ClockSource0
                | Self::Class
                | Self::WatchdogClass
                | Self::Watchdog
                | Self::RtcClass
                | Self::Rtc
        ) || matches!(self, Self::Storage(storage) if storage.directory())
            || matches!(self, Self::Net(net) if net.directory())
            || matches!(self, Self::Hid(hid) if hid.directory())
            || matches!(self, Self::Usb(usb) if usb.directory())
            || matches!(self, Self::Numa(node) if node.directory())
            || matches!(self, Self::Processor(cpu) if cpu.directory())
            || matches!(self, Self::Dmi(dmi) if dmi.directory())
    }

    pub fn link(self) -> bool {
        matches!(self, Self::Storage(storage) if storage.link())
            || matches!(self, Self::Net(net) if net.link())
            || matches!(self, Self::Hid(hid) if hid.link())
            || matches!(self, Self::Usb(usb) if usb.link())
            || matches!(self, Self::Numa(node) if node.link())
            || matches!(self, Self::Dmi(dmi) if dmi.link())
    }

    /// Where a link leads, from the directory it is in.
    pub fn target(self, facts: &dyn Facts) -> Result<String, i32> {
        match self {
            Self::Storage(storage) => storage.target(facts),
            Self::Net(net) => net.target(facts),
            Self::Hid(hid) => hid.target(facts),
            Self::Usb(usb) => usb.target(facts),
            Self::Numa(node) => node.target(),
            Self::Dmi(dmi) => dmi.target(),
            _ => Err(ENOENT),
        }
    }

    /// The files a write to would change hotplug or pool state; each such
    /// write fails with EOPNOTSUPP.
    pub fn writable(self) -> bool {
        matches!(
            self,
            Self::CpuOnline(_)
                | Self::BlockFile(_, BlockFile::State | BlockFile::Online)
                | Self::Huge(HugeFile::NrHugepages | HugeFile::NrHugepagesMempolicy | HugeFile::NrOvercommitHugepages)
        ) || matches!(self, Self::Numa(node) if node.writable())
    }

    /// The mode bits, type included: `/sys` 0555, its directories 0755, the
    /// writable files 0644, what is root's alone 0400, and the rest 0444. Root owns the tree.
    pub fn mode(self) -> u32 {
        match self {
            Self::Root => 0o040555,
            node if node.link() => 0o120777,
            node if node.directory() => 0o040755,
            node if node.writable() => 0o100644,
            Self::Dmi(dmi) if dmi.private() => 0o100400,
            Self::Storage(storage) if storage.private() => 0o100400,
            _ => 0o100444,
        }
    }

    /// Inode numbers, unique within sysfs's own device number.
    pub fn inode(self) -> u64 {
        match self {
            Self::Root => 1,
            Self::Devices => 2,
            Self::System => 3,
            Self::Cpu => 4,
            Self::Memory => 5,
            Self::BlockSize => 6,
            Self::Kernel => 7,
            Self::Mm => 8,
            Self::Hugepages => 9,
            Self::HugeSize => 10,
            Self::Class => 11,
            Self::WatchdogClass => 12,
            Self::Watchdog => 13,
            Self::RtcClass => 14,
            Self::Rtc => 15,
            Self::Transparent => 16,
            Self::ClockSource => 17,
            Self::ClockSource0 => 18,
            Self::Clock(file) => 0x600 + file as u64,
            Self::TransparentFile(file) => 0x700 + file as u64,
            Self::Storage(storage) => storage.inode(),
            Self::Net(net) => net.inode(),
            Self::Hid(hid) => hid.inode(),
            Self::Usb(usb) => usb.inode(),
            Self::Numa(node) => node.inode(),
            Self::Processor(cpu) => cpu.inode(),
            Self::Dmi(dmi) => dmi.inode(),
            Self::WatchdogFile(file) => 0x300 + file as u64,
            Self::RtcFile(file) => 0x400 + file as u64,
            Self::CpuList(list) => 0x100 + list as u64,
            Self::Huge(file) => 0x200 + file as u64,
            Self::CpuDir(cpu) => 0x1_0000 + u64::from(cpu) * 2,
            Self::CpuOnline(cpu) => 0x1_0000 + u64::from(cpu) * 2 + 1,
            Self::Block(index) => (1 << 32) + index * 8,
            Self::BlockFile(index, file) => (1 << 32) + index * 8 + 1 + file as u64,
        }
    }

    /// The entry `name` in this directory, when it exists now.
    pub fn child(self, name: &str, facts: &dyn Facts) -> Option<Node> {
        use Node::*;
        match (self, name) {
            (Root, "devices") => Some(Devices),
            (Root, "kernel") => Some(Kernel),
            (Root, "class") => Some(Class),
            (Root, "block") => Some(Storage(block::Storage::Index(block::Index::Disks))),
            (Root, "dev") => Some(Storage(block::Storage::Dev)),
            (Devices, "block") => Some(Storage(block::Storage::Home)),
            (Class, "block") => Some(Storage(block::Storage::Index(block::Index::Class))),
            (Storage(storage), _) => storage.child(name, facts).map(Storage),
            (Class, "net") => Some(Net(net::Net::Class)),
            (Devices, "net") => Some(Net(net::Net::Cards)),
            (Devices, "virtual") => Some(Net(net::Net::Virtual)),
            (Class, "dmi") => facts.dmi().map(|_| Dmi(dmi::Dmi::Class)),
            (Net(net::Net::Virtual), "dmi") => facts.dmi().map(|_| Dmi(dmi::Dmi::Home)),
            (Dmi(dmi), _) => dmi.child(name, facts).map(Dmi),
            (Net(net), _) => net.child(name, facts).map(Net),
            (Class, "hidraw") => Some(Hid(hid::Hid::Class)),
            (Devices, "hid") => Some(Hid(hid::Hid::Devices)),
            (Hid(hid), _) => hid.child(name, facts).map(Hid),
            (Root, "bus") => Some(Usb(usb::Usb::Buses)),
            (Devices, "usb") => Some(Usb(usb::Usb::Devices)),
            (Usb(usb), _) => match usb.child(name, facts) {
                None if usb == usb::Usb::Buses => block::bus(name, facts).map(Storage),
                found => found.map(Usb),
            },
            (Class, "watchdog") => Some(WatchdogClass),
            (WatchdogClass, "watchdog0") => Some(Watchdog),
            (Watchdog, _) => WATCHDOG_FILES.iter().find(|(n, _)| *n == name).map(|&(_, f)| WatchdogFile(f)),
            (Class, "rtc") => Some(RtcClass),
            (RtcClass, "rtc0") => facts.rtc().map(|_| Rtc),
            (Rtc, _) => rtc_files(facts).find(|(n, _)| *n == name).map(|(_, f)| RtcFile(f)),
            (Devices, "system") => Some(System),
            (System, "cpu") => Some(Cpu),
            (System, "memory") => Some(Memory),
            (System, "node") => Some(Numa(node::Numa::Nodes)),
            (Numa(node), _) => node.child(name, facts).map(Numa),
            (System, "clocksource") => Some(ClockSource),
            (ClockSource, "clocksource0") => Some(ClockSource0),
            (ClockSource0, _) => CLOCK_FILES.iter().find(|(n, _)| *n == name).map(|&(_, f)| Clock(f)),
            (Kernel, "mm") => Some(Mm),
            (Mm, "hugepages") => Some(Hugepages),
            (Mm, "transparent_hugepage") => Some(Transparent),
            (Transparent, _) => TRANSPARENT_FILES.iter().find(|(n, _)| *n == name).map(|&(_, f)| TransparentFile(f)),
            (Hugepages, HUGE_DIR) => Some(HugeSize),
            (HugeSize, _) => HUGE_FILES.iter().find(|(n, _)| *n == name).map(|&(_, f)| Huge(f)),
            (Cpu, _) => {
                if let Some(&(_, list)) = CPU_LISTS.iter().find(|(n, _)| *n == name) {
                    return Some(CpuList(list));
                }
                let cpu = number(name.strip_prefix("cpu")?)?;
                (cpu < u64::from(present(facts))).then_some(CpuDir(cpu as u32))
            }
            // cpu0 has no online file: it cannot be taken offline.
            (CpuDir(cpu), "online") if cpu > 0 => Some(CpuOnline(cpu)),
            (CpuDir(cpu), _) => cpu::Cpu::of(cpu, name, facts).map(Processor),
            (Processor(cpu), _) => cpu.child(name, facts).map(Processor),
            (Memory, "block_size_bytes") => Some(BlockSize),
            (Memory, _) => {
                let index = number(name.strip_prefix("memory")?)?;
                (index < u64::MAX / BLOCK_SIZE && block_zones(facts, index) != 0).then_some(Block(index))
            }
            (Block(index), _) => BLOCK_FILES.iter().find(|(n, _)| *n == name).map(|&(_, f)| BlockFile(index, f)),
            _ => None,
        }
    }

    /// The names in this directory, in a fixed order; ENOTDIR for a file.
    pub fn list(self, facts: &dyn Facts) -> Result<Vec<String>, i32> {
        let mut names = Vec::new();
        // Each name renders fallibly (`text::render`), and its slot is
        // reserved before the push.
        let mut push = |args: fmt::Arguments<'_>| -> Result<(), i32> {
            let name = render(args)?;
            names.try_reserve(1).map_err(|_| ENOMEM)?;
            names.push(name);
            Ok(())
        };
        match self {
            Node::Root => {
                for name in ["devices", "kernel", "class", "block", "dev", "bus"] {
                    push(format_args!("{name}"))?;
                }
            }
            Node::Class => {
                push(format_args!("watchdog"))?;
                push(format_args!("rtc"))?;
                push(format_args!("block"))?;
                push(format_args!("net"))?;
                push(format_args!("hidraw"))?;
                if facts.dmi().is_some() {
                    push(format_args!("dmi"))?;
                }
            }
            Node::RtcClass => {
                if facts.rtc().is_some() {
                    push(format_args!("rtc0"))?;
                }
            }
            Node::Rtc => {
                for (name, _) in rtc_files(facts) {
                    push(format_args!("{name}"))?;
                }
            }
            Node::WatchdogClass => push(format_args!("watchdog0"))?,
            Node::Watchdog => {
                for (name, _) in WATCHDOG_FILES {
                    push(format_args!("{name}"))?;
                }
            }
            Node::Devices => {
                push(format_args!("system"))?;
                push(format_args!("block"))?;
                push(format_args!("net"))?;
                push(format_args!("virtual"))?;
                push(format_args!("hid"))?;
                push(format_args!("usb"))?;
            }
            Node::Storage(storage) => storage.list(facts, &mut push)?,
            Node::Net(net) => {
                net.list(facts, &mut push)?;
                if net == net::Net::Virtual && facts.dmi().is_some() {
                    push(format_args!("dmi"))?;
                }
            }
            Node::Dmi(dmi) => dmi.list(facts, &mut push)?,
            Node::Hid(hid) => hid.list(facts, &mut push)?,
            Node::Usb(usb) => {
                usb.list(facts, &mut push)?;
                if usb == usb::Usb::Buses {
                    block::buses(facts, &mut |bus| push(format_args!("{bus}")))?;
                }
            }
            Node::Numa(node) => node.list(facts, &mut push)?,
            Node::Processor(cpu) => cpu.list(facts, &mut push)?,
            Node::System => {
                push(format_args!("cpu"))?;
                push(format_args!("memory"))?;
                push(format_args!("node"))?;
                push(format_args!("clocksource"))?;
            }
            Node::ClockSource => push(format_args!("clocksource0"))?,
            Node::ClockSource0 => {
                for (name, _) in CLOCK_FILES {
                    push(format_args!("{name}"))?;
                }
            }
            Node::Transparent => {
                for (name, _) in TRANSPARENT_FILES {
                    push(format_args!("{name}"))?;
                }
            }
            Node::Kernel => push(format_args!("mm"))?,
            Node::Mm => {
                push(format_args!("hugepages"))?;
                push(format_args!("transparent_hugepage"))?;
            }
            Node::Hugepages => push(format_args!("{HUGE_DIR}"))?,
            Node::HugeSize => {
                for (name, _) in HUGE_FILES {
                    push(format_args!("{name}"))?;
                }
            }
            Node::Cpu => {
                for (name, _) in CPU_LISTS {
                    push(format_args!("{name}"))?;
                }
                for cpu in 0..present(facts) {
                    push(format_args!("cpu{cpu}"))?;
                }
            }
            Node::CpuDir(cpu) => {
                if cpu > 0 {
                    push(format_args!("online"))?;
                }
                for name in ["topology", "cache"] {
                    if cpu::Cpu::of(cpu, name, facts).is_some() {
                        push(format_args!("{name}"))?;
                    }
                }
            }
            Node::Memory => {
                push(format_args!("block_size_bytes"))?;
                // The ranges come in ascending order; a block two ranges
                // share is named once.
                let mut next = 0u64;
                let mut failed = Ok(());
                facts.ram(&mut |from, to, _| {
                    if to <= from || failed.is_err() {
                        return;
                    }
                    for index in (from / BLOCK_SIZE).max(next)..=(to - 1) / BLOCK_SIZE {
                        if let Err(error) = push(format_args!("memory{index}")) {
                            failed = Err(error);
                            return;
                        }
                        next = index + 1;
                    }
                });
                failed?;
            }
            Node::Block(_) => {
                for (name, _) in BLOCK_FILES {
                    push(format_args!("{name}"))?;
                }
            }
            _ => return Err(ENOTDIR),
        }
        Ok(names)
    }

    /// The contents of a file that is no text. The others have `read`.
    pub fn bytes(self, facts: &dyn Facts) -> Option<Result<Vec<u8>, i32>> {
        match self {
            Self::Hid(hid) => hid.bytes(facts),
            Self::Usb(usb) => usb.bytes(facts),
            _ => None,
        }
    }

    /// A file's contents; EISDIR for a directory.
    pub fn read(self, facts: &dyn Facts, out: &mut dyn Write) -> Result<(), i32> {
        let line = |out: &mut dyn Write, args: fmt::Arguments<'_>| -> Result<(), i32> {
            out.write_fmt(args).and_then(|()| out.write_char('\n')).map_err(|_| ENOMEM)
        };
        match self {
            Node::CpuList(CpuList::KernelMax) => line(out, format_args!("{}", facts.cpu_max().saturating_sub(1))),
            Node::CpuList(list) => {
                let present = present(facts);
                let member = |cpu: u32| match list {
                    CpuList::Online => facts.cpu_online(cpu),
                    CpuList::Offline => cpu < present && !facts.cpu_online(cpu),
                    _ => cpu < present,
                };
                cpu_list(out, facts.cpu_max(), member)?;
                line(out, format_args!(""))
            }
            Node::CpuOnline(cpu) => line(out, format_args!("{}", u8::from(facts.cpu_online(cpu)))),
            Node::BlockSize => line(out, format_args!("{BLOCK_SIZE:x}")),
            Node::BlockFile(index, file) => match file {
                BlockFile::State => line(out, format_args!("online")),
                BlockFile::Online => line(out, format_args!("1")),
                BlockFile::PhysIndex => line(out, format_args!("{index:08x}")),
                BlockFile::PhysDevice | BlockFile::Removable => line(out, format_args!("0")),
                BlockFile::ValidZones => {
                    let zone = match block_zones(facts, index) {
                        z if z == 1 << ZONE_DMA32 => "DMA32",
                        z if z == 1 << ZONE_NORMAL => "Normal",
                        _ => "none",
                    };
                    line(out, format_args!("{zone}"))
                }
            },
            Node::Storage(storage) => storage.read(facts, out),
            Node::Net(net) => net.read(facts, out),
            Node::Hid(hid) => hid.read(facts, out),
            Node::Usb(usb) => usb.read(facts, out),
            Node::Numa(node) => node.read(facts, out),
            Node::Processor(cpu) => cpu.read(facts, out),
            Node::Dmi(dmi) => dmi.read(facts, out),
            Node::Huge(_) => line(out, format_args!("0")),
            // The one clock that the time of day and the monotonic time are read from.
            Node::Clock(_) => line(out, format_args!("{CLOCK}")),
            // No mapping of memory gets huge pages by itself, asked for or not.
            Node::TransparentFile(TransparentFile::Enabled) => line(out, format_args!("always madvise [never]")),
            Node::TransparentFile(TransparentFile::Defrag) => {
                line(out, format_args!("always defer defer+madvise madvise [never]"))
            }
            Node::TransparentFile(TransparentFile::Size) => line(out, format_args!("{}", HUGE_PAGE_KB * 1024)),
            Node::WatchdogFile(file) => {
                let dog = facts.watchdog();
                match file {
                    WatchdogFile::Identity => line(out, format_args!("{}", dog.identity)),
                    WatchdogFile::State => line(out, format_args!("{}", if dog.active { "active" } else { "inactive" })),
                    WatchdogFile::Status => line(out, format_args!("{:#x}", dog.status)),
                    WatchdogFile::BootStatus => line(out, format_args!("{}", dog.bootstatus)),
                    WatchdogFile::Timeout => line(out, format_args!("{}", dog.timeout)),
                    WatchdogFile::TimeLeft => line(out, format_args!("{}", dog.timeleft)),
                }
            }
            Node::RtcFile(file) => {
                let rtc = facts.rtc().ok_or(ENOENT)?;
                match file {
                    RtcFile::Name => line(out, format_args!("{}", rtc.name)),
                    RtcFile::Dev => line(out, format_args!("{}:{}", rtc.major, rtc.minor)),
                    RtcFile::HcToSys => line(out, format_args!("{}", u8::from(rtc.set_system_clock))),
                    RtcFile::SinceEpoch => line(out, format_args!("{}", facts.rtc_time()?.0)),
                    // struct rtc_time: tm_mon counts from 0 and tm_year from 1900.
                    RtcFile::Date => {
                        let [_, _, _, day, month, year, ..] = facts.rtc_time()?.1;
                        line(out, format_args!("{:04}-{:02}-{day:02}", year + 1900, month + 1))
                    }
                    RtcFile::Time => {
                        let [second, minute, hour, ..] = facts.rtc_time()?.1;
                        line(out, format_args!("{hour:02}:{minute:02}:{second:02}"))
                    }
                    RtcFile::WakeAlarm => match facts.rtc_wake()? {
                        Some(at) => line(out, format_args!("{at}")),
                        None => Ok(()),
                    },
                }
            }
            _ => Err(EISDIR),
        }
    }
}

/// The clock's files: `wakealarm` only when it has an alarm.
fn rtc_files(facts: &dyn Facts) -> impl Iterator<Item = (&'static str, RtcFile)> {
    let alarm = facts.rtc().is_some_and(|rtc| rtc.alarm);
    RTC_FILES.into_iter().filter(move |&(_, file)| alarm || file != RtcFile::WakeAlarm)
}

/// `cpus` in the list format: ascending ranges joined by commas, a range of
/// one CPU written alone.
fn cpu_list(out: &mut dyn Write, max: u32, member: impl Fn(u32) -> bool) -> Result<(), i32> {
    let mut first = true;
    let mut cpu = 0;
    while cpu < max {
        if !member(cpu) {
            cpu += 1;
            continue;
        }
        let start = cpu;
        while cpu + 1 < max && member(cpu + 1) {
            cpu += 1;
        }
        let comma = if first { "" } else { "," };
        let written = if start == cpu {
            write!(out, "{comma}{start}")
        } else {
            write!(out, "{comma}{start}-{cpu}")
        };
        written.map_err(|_| ENOMEM)?;
        first = false;
        cpu += 1;
    }
    Ok(())
}

/// The node `path` names, an absolute path with no `.` or `..` components.
pub fn lookup(path: &str, facts: &dyn Facts) -> Option<Node> {
    let rest = path.strip_prefix("/sys")?;
    if !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    let mut node = Node::Root;
    for name in rest.split('/').filter(|name| !name.is_empty()) {
        node = node.child(name, facts)?;
    }
    Some(node)
}

/// The hugetlbpage guide's meminfo lines for an empty pool, each value
/// ending at column 24 as the other meminfo lines do.
pub fn meminfo_hugepages(out: &mut dyn Write) -> fmt::Result {
    for label in ["HugePages_Total:", "HugePages_Free:", "HugePages_Rsvd:", "HugePages_Surp:"] {
        writeln!(out, "{label:<16}{:>8}", 0)?;
    }
    writeln!(out, "{:<16}{HUGE_PAGE_KB:>8} kB", "Hugepagesize:")?;
    writeln!(out, "{:<16}{:>8} kB", "Hugetlb:", 0)
}

/// The group whose members may ask for huge pages without the privilege.
/// Breenix has no `hugetlb_shm_group` setting to change it, so it is fixed
/// at group 0.
pub const HUGETLB_SHM_GROUP: u32 = 0;

/// The errno for a MAP_HUGETLB mapping or a new SHM_HUGETLB segment, which
/// fails since the pool is empty. mmap(2) and shmget(2): EPERM for a
/// caller without the privilege (CAP_IPC_LOCK) and outside `HUGETLB_SHM_GROUP`;
/// otherwise ENOMEM, no huge page being free.
pub fn huge_page_refusal(privileged: bool, in_shm_group: bool) -> u64 {
    if privileged || in_shm_group {
        12 // ENOMEM
    } else {
        1 // EPERM
    }
}

// errno(3) values, negated as procfs readers return them.
const ENOENT: i32 = -2;
const ENOMEM: i32 = -12;
const ENOTDIR: i32 = -20;
const EISDIR: i32 = -21;
const EINVAL: i32 = -22;
