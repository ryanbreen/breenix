//! Host tests for the sysfs tree of kernel wave 2 lane 3: CPU and memory
//! block reporting (K69) and the empty huge-page pool (K70), from the pure
//! layout in `kernel/src/fs/procfs/sysfs_layout.rs`.
#![cfg(test)]

extern crate alloc;

#[allow(dead_code)] // The layout uses only `render`.
#[path = "../../../kernel/src/fs/procfs/text.rs"]
mod text;
#[allow(dead_code)] // SYSFS_MAGIC is the kernel's statfs answer; vfs-host-tests checks it.
#[path = "../../../kernel/src/fs/procfs/sysfs_layout.rs"]
mod sysfs_layout;
mod block;
mod dmi;
mod hid;
mod net;
mod usb;

use sysfs_layout::topology::{Cache, Kind, Place, Shape};
use sysfs_layout::{
    huge_page_refusal, lookup, meminfo_hugepages, BlockFile, Facts, Node, RtcFacts, WatchdogFacts, BLOCK_SIZE,
    HUGETLB_SHM_GROUP, ZONE_DMA32, ZONE_NORMAL,
};

struct Fixture {
    online: Vec<u32>,
    reported: u32,
    max: u32,
    ram: Vec<(u64, u64, usize)>,
    watchdog: WatchdogFacts,
    rtc: Option<RtcFacts>,
    /// The clock's time, as Unix seconds and struct rtc_time.
    rtc_time: Result<(u64, [i32; 9]), i32>,
    rtc_wake: Result<Option<u64>, i32>,
    dmi: Option<sysfs_layout::DmiTable>,
}

impl Facts for Fixture {
    fn rtc(&self) -> Option<RtcFacts> {
        self.rtc
    }
    fn rtc_time(&self) -> Result<(u64, [i32; 9]), i32> {
        self.rtc_time
    }
    fn rtc_wake(&self) -> Result<Option<u64>, i32> {
        self.rtc_wake
    }
    fn dmi(&self) -> Option<&sysfs_layout::DmiTable> {
        self.dmi.as_ref()
    }
    fn watchdog(&self) -> WatchdogFacts {
        self.watchdog
    }
    fn cpu_online(&self, cpu: u32) -> bool {
        self.online.contains(&cpu)
    }
    /// Two packages of two processors, each a core.
    fn place(&self, cpu: u32) -> Option<Place> {
        self.online.contains(&cpu).then_some(Place { package: cpu / 2, core: cpu % 2, cluster: cpu & !1, hardware: cpu })
    }
    fn cache(&self, index: u8) -> Option<Cache> {
        let shape = Shape { line: 64, partitions: 1, ways: 8, sets: 64 };
        let data = Cache { level: 1, kind: Kind::Data, shared: Some(1), shape: Some(shape) };
        [data, Cache { level: 2, kind: Kind::Unified, shared: None, shape: None }].get(usize::from(index)).copied()
    }
    fn cpus_reported(&self) -> u32 {
        self.reported
    }
    fn cpu_max(&self) -> u32 {
        self.max
    }
    fn block_devices(&self, each: &mut dyn FnMut(&sysfs_layout::BlockDevice<'_>)) -> Result<(), i32> {
        block::devices(each);
        Ok(())
    }
    fn interfaces(&self, each: &mut dyn FnMut(&sysfs_layout::Interface<'_>)) {
        net::interfaces().iter().for_each(each);
    }
    fn hid_devices(&self, each: &mut dyn FnMut(&sysfs_layout::HidDevice<'_>)) -> Result<(), i32> {
        hid::devices().iter().for_each(each);
        Ok(())
    }
    fn usb_devices(&self, each: &mut dyn FnMut(&sysfs_layout::UsbDevice<'_>)) -> Result<(), i32> {
        usb::devices().iter().for_each(each);
        Ok(())
    }
    fn meminfo(&self) -> Result<String, i32> {
        Ok("MemTotal:           4000 kB\nMemFree:            1000 kB\nSwapTotal:             0 kB\nSlab:               7 kB\n".into())
    }
    fn ram(&self, each: &mut dyn FnMut(u64, u64, usize)) {
        for &(start, end, zone) in &self.ram {
            each(start, end, zone);
        }
    }
}

const GIB: u64 = 1 << 30;

/// An x86-like map: low memory, RAM to 3 GiB, a hole to 4 GiB, and RAM
/// above it, cut at 4 GiB as the frame allocator cuts zones.
fn machine() -> Fixture {
    Fixture {
        online: vec![0, 1, 3],
        reported: 4,
        max: 16,
        ram: vec![
            (0x1000, 0x9f000, ZONE_DMA32),
            (0x10_0000, 3 * GIB, ZONE_DMA32),
            (4 * GIB, 5 * GIB + BLOCK_SIZE / 2, ZONE_NORMAL),
        ],
        watchdog: WatchdogFacts {
            identity: "Breenix software timer",
            active: false,
            timeout: 120,
            timeleft: 0,
            status: 0,
            bootstatus: 0,
        },
        rtc: Some(RtcFacts { name: "rtc_cmos", major: 254, minor: 0, set_system_clock: true, alarm: true }),
        // 2026-03-02 04:05:06 UTC, a Monday, day 60.
        rtc_time: Ok((1_772_424_306, [6, 5, 4, 2, 2, 126, 1, 60, 0])),
        rtc_wake: Ok(None),
        dmi: dmi::table(),
    }
}

/// K62: sysfs-class-rtc's seven files for the one clock, mode 0444 here;
/// `wakealarm` is empty with no alarm set.
#[test]
fn k62_rtc_class_files() {
    let mut facts = machine();
    assert_eq!(list("/sys/class/rtc", &facts), ["rtc0"]);
    assert_eq!(lookup("/sys/class/rtc/rtc1", &facts), None);
    let dir = "/sys/class/rtc/rtc0";
    assert_eq!(list(dir, &facts), ["name", "dev", "date", "time", "since_epoch", "hctosys", "wakealarm"]);
    let file = |name: &str, facts: &Fixture| read(&format!("{dir}/{name}"), facts);
    assert_eq!(file("name", &facts), "rtc_cmos\n");
    assert_eq!(file("dev", &facts), "254:0\n");
    assert_eq!(file("date", &facts), "2026-03-02\n");
    assert_eq!(file("time", &facts), "04:05:06\n");
    assert_eq!(file("since_epoch", &facts), "1772424306\n");
    assert_eq!(file("hctosys", &facts), "1\n");
    assert_eq!(file("wakealarm", &facts), "");
    facts.rtc_wake = Ok(Some(1_772_424_366));
    assert_eq!(file("wakealarm", &facts), "1772424366\n");
    for name in list(dir, &facts) {
        assert_eq!(lookup(&format!("{dir}/{name}"), &facts).unwrap().mode(), 0o100444, "{name}");
    }
    // The device cannot wake a sleeping system, so by sysfs-devices-power
    // it has no power/wakeup file.
    assert_eq!(lookup(&format!("{dir}/device"), &facts), None);
}

/// A clock that fails to read is an error, not a made-up time; a clock
/// with no alarm has no wakealarm; and with no clock the class is empty.
#[test]
fn k62_rtc_class_without_a_time_an_alarm_or_a_clock() {
    let mut facts = machine();
    facts.rtc_time = Err(-5);
    facts.rtc_wake = Err(-5);
    for name in ["date", "time", "since_epoch", "wakealarm"] {
        let node = lookup(&format!("/sys/class/rtc/rtc0/{name}"), &facts).unwrap();
        assert_eq!(node.read(&facts, &mut String::new()), Err(-5), "{name}");
    }
    facts.rtc = facts.rtc.map(|rtc| RtcFacts { set_system_clock: false, alarm: false, ..rtc });
    assert_eq!(read("/sys/class/rtc/rtc0/hctosys", &facts), "0\n");
    assert_eq!(lookup("/sys/class/rtc/rtc0/wakealarm", &facts), None);
    assert!(!list("/sys/class/rtc/rtc0", &facts).iter().any(|name| name == "wakealarm"));
    facts.rtc = None;
    assert!(list("/sys/class/rtc", &facts).is_empty());
    assert_eq!(lookup("/sys/class/rtc/rtc0", &facts), None);
}

/// K63: sysfs-class-watchdog's read-only files for the one watchdog, with
/// the same values the device's GET requests return; `status` in hex.
#[test]
fn k63_watchdog_class_files() {
    let mut facts = machine();
    assert_eq!(list("/sys", &facts), ["devices", "kernel", "class", "block", "dev", "bus"]);
    assert_eq!(list("/sys/class", &facts), ["watchdog", "rtc", "block", "net", "hidraw", "dmi"]);
    assert_eq!(list("/sys/class/watchdog", &facts), ["watchdog0"]);
    let dir = "/sys/class/watchdog/watchdog0";
    assert_eq!(list(dir, &facts), ["identity", "state", "status", "bootstatus", "timeout", "timeleft"]);
    assert_eq!(lookup("/sys/class/watchdog/watchdog1", &facts), None);
    assert_eq!(read(&format!("{dir}/identity"), &facts), "Breenix software timer\n");
    assert_eq!(read(&format!("{dir}/state"), &facts), "inactive\n");
    assert_eq!(read(&format!("{dir}/status"), &facts), "0x0\n");
    assert_eq!(read(&format!("{dir}/bootstatus"), &facts), "0\n");
    assert_eq!(read(&format!("{dir}/timeout"), &facts), "120\n");
    assert_eq!(read(&format!("{dir}/timeleft"), &facts), "0\n");
    facts.watchdog = WatchdogFacts {
        identity: "Intel 6300ESB timer",
        active: true,
        timeout: 30,
        timeleft: 29,
        status: 0x8000,
        bootstatus: 0x20,
    };
    assert_eq!(read(&format!("{dir}/identity"), &facts), "Intel 6300ESB timer\n");
    assert_eq!(read(&format!("{dir}/state"), &facts), "active\n");
    assert_eq!(read(&format!("{dir}/status"), &facts), "0x8000\n");
    assert_eq!(read(&format!("{dir}/bootstatus"), &facts), "32\n");
    assert_eq!(read(&format!("{dir}/timeout"), &facts), "30\n");
    assert_eq!(read(&format!("{dir}/timeleft"), &facts), "29\n");
    for name in ["identity", "state", "status", "bootstatus", "timeout", "timeleft"] {
        let node = lookup(&format!("{dir}/{name}"), &facts).unwrap();
        assert!(!node.writable(), "{name}");
        assert_eq!(node.mode(), 0o100444, "{name}");
    }
    assert_eq!(lookup(dir, &facts).unwrap().mode(), 0o040755);
}

fn read(path: &str, facts: &Fixture) -> String {
    let node = lookup(path, facts).unwrap_or_else(|| panic!("{path} missing"));
    let mut out = String::new();
    node.read(facts, &mut out).unwrap_or_else(|e| panic!("{path}: {e}"));
    out
}

fn list(path: &str, facts: &Fixture) -> Vec<String> {
    lookup(path, facts).unwrap().list(facts).unwrap()
}

/// cputopology's lists in cpuset(7)'s format: a CPU the firmware reported
/// that did not come online is present, possible, and offline.
#[test]
fn k69_cpu_lists_follow_the_online_and_present_cpus() {
    let mut facts = machine();
    let cpu = |name: &str, facts: &Fixture| read(&format!("/sys/devices/system/cpu/{name}"), facts);
    assert_eq!(cpu("online", &facts), "0-1,3\n");
    assert_eq!(cpu("present", &facts), "0-3\n");
    assert_eq!(cpu("possible", &facts), "0-3\n");
    assert_eq!(cpu("offline", &facts), "2\n");
    assert_eq!(cpu("kernel_max", &facts), "15\n");
    facts.online = vec![0, 1, 2, 3];
    assert_eq!(cpu("offline", &facts), "\n", "an empty list is an empty line");
    // Firmware that reported 0 CPUs: the online CPUs are the present ones.
    facts.reported = 0;
    facts.online = vec![0, 1];
    assert_eq!(cpu("present", &facts), "0-1\n");
}

/// One directory per present CPU; cpu0 has no online file, the others have
/// a 0644 file reporting their state.
#[test]
fn k69_cpu_directories_and_online_files() {
    let facts = machine();
    let names = list("/sys/devices/system/cpu", &facts);
    assert_eq!(names, ["online", "possible", "present", "offline", "kernel_max", "cpu0", "cpu1", "cpu2", "cpu3"]);
    for missing in ["cpu4", "cpu01", "cpu", "cpu-1", "cpu0/online"] {
        assert_eq!(lookup(&format!("/sys/devices/system/cpu/{missing}"), &facts), None, "{missing}");
    }
    let online = lookup("/sys/devices/system/cpu/cpu1/online", &facts).unwrap();
    assert!(online.writable());
    assert_eq!(online.mode(), 0o100644);
    assert_eq!(read("/sys/devices/system/cpu/cpu1/online", &facts), "1\n");
    assert_eq!(read("/sys/devices/system/cpu/cpu2/online", &facts), "0\n");
    let list_file = lookup("/sys/devices/system/cpu/online", &facts).unwrap();
    assert!(!list_file.writable());
    assert_eq!(list_file.mode(), 0o100444);
}

/// memory-hotplug's blocks: one per block-sized window holding RAM, named
/// by start address over block size, each listed once.
#[test]
fn k69_memory_blocks_cover_ram_and_skip_holes() {
    let facts = machine();
    let per_gib = GIB / BLOCK_SIZE;
    let blocks: Vec<u64> = list("/sys/devices/system/memory", &facts)
        .iter()
        .filter_map(|name| name.strip_prefix("memory")?.parse().ok())
        .collect();
    let expected: Vec<u64> = (0..3 * per_gib).chain(4 * per_gib..=5 * per_gib).collect();
    assert_eq!(blocks, expected, "two ranges in block 0 name it once; the hole has none");
    assert_eq!(list("/sys/devices/system/memory", &facts)[0], "block_size_bytes");
    assert_eq!(lookup(&format!("/sys/devices/system/memory/memory{}", 3 * per_gib), &facts), None);
    assert_eq!(read("/sys/devices/system/memory/block_size_bytes", &facts), "8000000\n");
    let high = 4 * per_gib;
    let dir = format!("/sys/devices/system/memory/memory{high}");
    assert_eq!(read(&format!("{dir}/phys_index"), &facts), format!("{high:08x}\n"));
    assert_eq!(read(&format!("{dir}/state"), &facts), "online\n");
    assert_eq!(read(&format!("{dir}/online"), &facts), "1\n");
    assert_eq!(read(&format!("{dir}/removable"), &facts), "0\n");
    assert_eq!(read(&format!("{dir}/valid_zones"), &facts), "Normal\n");
    assert_eq!(read("/sys/devices/system/memory/memory0/valid_zones", &facts), "DMA32\n");
    for file in [BlockFile::State, BlockFile::Online] {
        assert!(Node::BlockFile(0, file).writable());
    }
    assert!(!Node::BlockFile(0, BlockFile::PhysIndex).writable());
}

/// Node 0 has each processor, by a link, a list, and a mask with a word for each 32 that there can
/// be, and the memory of /proc/meminfo, without what is no memory of a node.
#[test]
fn the_one_node_has_every_processor_and_all_memory() {
    let mut facts = machine();
    (facts.online, facts.reported, facts.max) = (vec![0, 1, 35], 36, 64);
    let dir = "/sys/devices/system/node";
    assert_eq!(list(dir, &facts)[0], "node0");
    for file in &list(dir, &facts)[1..] {
        assert_eq!(read(&format!("{dir}/{file}"), &facts), "0\n");
    }
    let node = format!("{dir}/node0");
    assert_eq!(read(&format!("{node}/cpulist"), &facts), "0-1,35\n");
    assert_eq!(read(&format!("{node}/cpumap"), &facts), "00000008,00000003\n");
    assert_eq!(lookup(&format!("{node}/cpu35"), &facts).unwrap().target(&facts).unwrap(), "../../cpu/cpu35");
    assert_eq!(lookup(&format!("{node}/cpu36"), &facts), None);
    assert_eq!(
        read(&format!("{node}/meminfo"), &facts),
        "Node 0 MemTotal:           4000 kB\nNode 0 MemFree:            1000 kB\n\
         Node 0 MemUsed:            3000 kB\nNode 0 Slab:               7 kB\n"
    );
    let pool = lookup(&format!("{node}/hugepages/hugepages-2048kB/nr_hugepages"), &facts).unwrap();
    assert!(pool.writable());
}

/// Processors 0 and 1 are one package, 2 never came, and 3 is another. What a cache does not say of
/// itself has no file.
#[test]
fn a_processor_tells_its_group_and_its_caches() {
    let facts = machine();
    let file = |name: &str| read(&format!("/sys/devices/system/cpu/{name}"), &facts);
    for (name, text) in [
        ("cpu1/topology/physical_package_id", "0\n"),
        ("cpu3/topology/physical_package_id", "1\n"),
        ("cpu3/topology/core_id", "1\n"),
        ("cpu1/topology/cluster_id", "0\n"),
        ("cpu1/topology/cluster_cpus_list", "0-1\n"),
        ("cpu3/topology/cluster_id", "2\n"),
        ("cpu1/topology/package_cpus", "3\n"),
        ("cpu1/topology/core_siblings_list", "0-1\n"),
        ("cpu3/topology/core_cpus", "8\n"),
        ("cpu3/topology/thread_siblings_list", "3\n"),
        ("cpu1/cache/index0/shared_cpu_list", "0-1\n"),
        ("cpu3/cache/index0/shared_cpu_map", "8\n"),
        ("cpu3/cache/index0/id", "1\n"),
        ("cpu3/cache/index0/size", "32K\n"),
        ("cpu3/cache/index0/type", "Data\n"),
        ("cpu3/cache/index1/type", "Unified\n"),
    ] {
        assert_eq!(file(name), text, "{name}");
    }
    assert_eq!(list("/sys/devices/system/cpu/cpu0", &facts), ["topology", "cache"]);
    assert_eq!(list("/sys/devices/system/cpu/cpu2", &facts), ["online"]);
    assert_eq!(list("/sys/devices/system/cpu/cpu0/cache", &facts), ["index0", "index1"]);
    assert_eq!(list("/sys/devices/system/cpu/cpu0/cache/index1", &facts), ["level", "type"]);
    for missing in ["cpu2/topology", "cpu0/cache/index2", "cpu0/cache/index1/size", "cpu0/cache/index00"] {
        assert_eq!(lookup(&format!("/sys/devices/system/cpu/{missing}"), &facts), None, "{missing}");
    }
    let mut many = machine();
    (many.online, many.reported, many.max) = ((0..34).filter(|cpu| cpu / 2 != 3).collect(), 34, 64);
    assert_eq!(read("/sys/devices/system/cpu/cpu33/topology/package_cpus", &many), "3,00000000\n");
}

/// A block whose RAM is in two zones gets the guide's value for a block
/// managed by multiple zones.
#[test]
fn k69_a_block_in_two_zones_reports_none() {
    let mut facts = machine();
    facts.ram = vec![(0, BLOCK_SIZE / 2, ZONE_DMA32), (BLOCK_SIZE / 2, BLOCK_SIZE, ZONE_NORMAL)];
    assert_eq!(read("/sys/devices/system/memory/memory0/valid_zones", &facts), "none\n");
    assert_eq!(list("/sys/devices/system/memory", &facts), ["block_size_bytes", "memory0"]);
}

/// hugetlbpage's directory for the one size reported, its six files at 0,
/// the three pool settings writable (refused by the kernel), and meminfo's
/// lines with values ending at column 24.
#[test]
fn k70_the_pool_is_empty() {
    let facts = machine();
    assert_eq!(list("/sys/kernel/mm/hugepages", &facts), ["hugepages-2048kB"]);
    let dir = "/sys/kernel/mm/hugepages/hugepages-2048kB";
    let files = list(dir, &facts);
    assert_eq!(files.len(), 6);
    for file in &files {
        let path = format!("{dir}/{file}");
        assert_eq!(read(&path, &facts), "0\n", "{path}");
        let node = lookup(&path, &facts).unwrap();
        assert_eq!(node.writable(), file.starts_with("nr_"), "{path}");
    }
    let mut meminfo = String::new();
    meminfo_hugepages(&mut meminfo).unwrap();
    assert_eq!(
        meminfo,
        "HugePages_Total:       0\nHugePages_Free:        0\nHugePages_Rsvd:        0\n\
         HugePages_Surp:        0\nHugepagesize:       2048 kB\nHugetlb:               0 kB\n"
    );
}

/// What Redis reads before it serves: no page is made huge by itself, and the
/// name of the one clock.
#[test]
fn a_server_reads_the_huge_page_setting_and_the_clock() {
    let facts = machine();
    let pages = "/sys/kernel/mm/transparent_hugepage";
    assert_eq!(list(pages, &facts), ["enabled", "defrag", "hpage_pmd_size"]);
    assert_eq!(read(&format!("{pages}/enabled"), &facts), "always madvise [never]\n");
    assert_eq!(read(&format!("{pages}/hpage_pmd_size"), &facts), "2097152\n");
    let clock = "/sys/devices/system/clocksource/clocksource0";
    let name = read(&format!("{clock}/current_clocksource"), &facts);
    assert_eq!(read(&format!("{clock}/available_clocksource"), &facts), name);
    assert_eq!(name, if cfg!(target_arch = "x86_64") { "tsc\n" } else { "arch_sys_counter\n" });
}

/// mmap(2) and shmget(2): a huge-page request from a caller with the
/// privilege (euid 0 in Breenix's model) or in the exempt group gets the
/// empty pool's ENOMEM; any other caller gets EPERM.
#[test]
fn k70_huge_requests_refuse_by_privilege() {
    assert_eq!(HUGETLB_SHM_GROUP, 0);
    assert_eq!(huge_page_refusal(true, false), 12);
    assert_eq!(huge_page_refusal(true, true), 12);
    assert_eq!(huge_page_refusal(false, true), 12);
    assert_eq!(huge_page_refusal(false, false), 1);
}

/// Paths outside /sys, a file's children, and the errors for reading a
/// directory and listing a file; inodes are distinct.
#[test]
fn k69_lookup_edges_and_inodes() {
    let facts = machine();
    assert_eq!(lookup("/sys", &facts), Some(Node::Root));
    assert_eq!(lookup("/sys/", &facts), Some(Node::Root));
    assert_eq!(Node::Root.mode(), 0o040555);
    assert_eq!(lookup("/system", &facts), None);
    assert_eq!(lookup("/sys/devices/system/cpu/online/x", &facts), None);
    let mut out = String::new();
    assert_eq!(Node::Cpu.read(&facts, &mut out), Err(-21));
    assert_eq!(lookup("/sys/devices/system/cpu/online", &facts).unwrap().list(&facts), Err(-20));
    let mut seen = std::collections::BTreeSet::new();
    let mut private = std::collections::BTreeSet::new();
    let mut walk = vec![String::from("/sys")];
    while let Some(path) = walk.pop() {
        let node = lookup(&path, &facts).unwrap();
        assert!(seen.insert(node.inode()), "{path} repeats inode {}", node.inode());
        if node.mode() & 0o444 != 0o444 {
            assert_eq!(node.mode(), 0o100400, "{path}");
            private.insert(path.trim_start_matches("/sys/devices/").to_string());
        }
        if node.directory() {
            walk.extend(node.list(&facts).unwrap().into_iter().map(|name| format!("{path}/{name}")));
        }
    }
    // Everybody reads all the others.
    let root_alone = [
        "block/disk0/serial",
        "virtual/dmi/id/chassis_serial",
        "virtual/dmi/id/product_serial",
        "virtual/dmi/id/product_uuid",
    ];
    assert!(private.iter().eq(root_alone.iter()), "{private:?}");
}
