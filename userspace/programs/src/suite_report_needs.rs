//! Reporting-file cases for the users suite (needs K69, K70, and K81's
//! documented absence): sysfs CPU and memory-block files, the empty
//! huge-page pool, and no /proc/profile. File layouts follow the kernel's
//! CPU topology, memory-hotplug, and hugetlbpage administration guides and
//! proc(5); constants are the rust-lang libc crate's. Each refused write is
//! an honest stub: Breenix has no CPU or memory hotplug and no huge-page
//! pool. No case changes machine state: each write it makes is refused.
use super::{
    as_account, become_account, close, cpath, open, refused, sc, want, write_fd, Checked, A, AT_FDCWD, EACCES, EPERM,
    O_CLOEXEC, O_WRONLY,
};
use breenix_suite::suite::CaseResult;
// The users suite's own per-architecture table, and libbreenix's for shmget.
use super::nr;
use libbreenix::syscall::nr::{IOCTL, SHMGET};

const ENOENT: i64 = 2;
const EBADF: i64 = 9;
const ENOMEM: i64 = 12;
const EOPNOTSUPP: i64 = 95;
/// statfs(2) SYSFS_MAGIC.
const SYSFS_MAGIC: u64 = 0x6265_6572;
/// mmap(2) and shmget(2) arguments.
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const MAP_PRIVATE: u64 = 0x02;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_HUGETLB: u64 = 0x4_0000;
const IPC_PRIVATE: u64 = 0;
const IPC_CREAT: u64 = 0o1000;
const SHM_HUGETLB: u64 = 0o4000;
const HUGE: u64 = 2 << 20;

const CPU: &str = "/sys/devices/system/cpu";
const MEMORY: &str = "/sys/devices/system/memory";
const POOL: &str = "/sys/kernel/mm/hugepages";

fn read(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("reading {path}: {e}"))
}

fn names(dir: &str) -> Result<Vec<String>, String> {
    let mut names = std::fs::read_dir(dir)
        .map_err(|e| format!("listing {dir}: {e}"))?
        .map(|entry| entry.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("listing {dir}: {e}"))?;
    names.sort();
    Ok(names)
}

fn write_text(path: &str, text: &str) -> i64 {
    let fd = open(path, O_WRONLY | O_CLOEXEC, 0);
    if fd < 0 {
        return fd;
    }
    let ret = write_fd(fd, text.as_bytes());
    close(fd);
    ret
}

/// stat(2)'s raw return: 0, or the negated errno.
fn stat_ret(path: &str) -> i64 {
    let c = cpath(path);
    let mut st = libbreenix::fs::Stat::default();
    sc(nr::NEWFSTATAT, &[AT_FDCWD, c.as_ptr() as u64, &mut st as *mut _ as u64, 0])
}

fn mode(path: &str) -> Result<u32, String> {
    super::stat(path).map(|st| st.st_mode)
}

/// statfs(2) `f_type`, the first word of struct statfs on both architectures.
fn fs_type(path: &str) -> Result<u64, String> {
    let c = cpath(path);
    let mut buf = [0u64; 16];
    let r = sc(nr::STATFS, &[c.as_ptr() as u64, buf.as_mut_ptr() as u64]);
    if r < 0 { Err(format!("statfs {path} failed with errno {}", -r)) } else { Ok(buf[0]) }
}

/// The CPU numbers a cpuset(7) list names: "0-3,5", or an empty line.
fn cpu_list(text: &str) -> Result<Vec<u32>, String> {
    let line = text.strip_suffix('\n').ok_or_else(|| format!("{text:?} has no final newline"))?;
    let mut cpus = Vec::new();
    for part in line.split(',').filter(|part| !part.is_empty()) {
        let (low, high) = part.split_once('-').unwrap_or((part, part));
        let parse = |n: &str| n.parse::<u32>().map_err(|_| format!("bad CPU list {text:?}"));
        cpus.extend(parse(low)?..=parse(high)?);
    }
    Ok(cpus)
}

/// The cpu<N> rows /proc/stat gives.
fn stat_cpus() -> Result<Vec<u32>, String> {
    Ok(read("/proc/stat")?
        .lines()
        .filter_map(|line| line.split_whitespace().next()?.strip_prefix("cpu")?.parse().ok())
        .collect())
}

/// /sys is sysfs; the CPU lists agree with /proc/stat and each other;
/// cpu1 and up have an `online` file a write to fails with EOPNOTSUPP.
pub(super) fn sysfs_cpu() -> CaseResult {
    as_account(None, || {
        for path in ["/sys", "/sys/devices/system/cpu/online"] {
            let kind = fs_type(path)?;
            want(kind == SYSFS_MAGIC, format!("statfs {path}: type {kind:#x}"))?;
        }
        let mounts = read("/proc/mounts")?;
        want(
            mounts.lines().any(|line| line.split_whitespace().nth(1) == Some("/sys") && line.split_whitespace().nth(2) == Some("sysfs")),
            "/proc/mounts names /sys as sysfs",
        )?;
        want(mode("/sys")? == 0o040555, "/sys is mode 0555")?;
        let online = cpu_list(&read(&format!("{CPU}/online"))?)?;
        let present = cpu_list(&read(&format!("{CPU}/present"))?)?;
        let possible = cpu_list(&read(&format!("{CPU}/possible"))?)?;
        let offline = cpu_list(&read(&format!("{CPU}/offline"))?)?;
        let rows = stat_cpus()?;
        want(online == rows, format!("online {online:?} but /proc/stat rows {rows:?}"))?;
        want(possible == present, format!("possible {possible:?}, present {present:?}"))?;
        let expected: Vec<u32> = present.iter().copied().filter(|cpu| !online.contains(cpu)).collect();
        want(offline == expected, format!("offline {offline:?}, present {present:?}, online {online:?}"))?;
        let max: u32 = read(&format!("{CPU}/kernel_max"))?.trim_end().parse().map_err(|_| "kernel_max".to_string())?;
        want(present.iter().all(|&cpu| cpu <= max), format!("kernel_max {max} below a present CPU"))?;
        let mut listed = names(CPU)?;
        listed.retain(|name| name.starts_with("cpu"));
        let mut dirs: Vec<String> = present.iter().map(|cpu| format!("cpu{cpu}")).collect();
        dirs.sort();
        want(listed == dirs, format!("{CPU} lists {listed:?}, present {dirs:?}"))?;
        refused("stat cpu0/online", stat_ret(&format!("{CPU}/cpu0/online")), ENOENT)?;
        for &cpu in present.iter().filter(|&&cpu| cpu > 0) {
            let file = format!("{CPU}/cpu{cpu}/online");
            want(mode(&file)? == 0o100644, format!("{file} is mode 0644"))?;
            let state = if online.contains(&cpu) { "1\n" } else { "0\n" };
            want(read(&file)? == state, format!("{file} reads {state:?}"))?;
        }
        // Breenix has no CPU hotplug: taking a CPU offline, or bringing one
        // online, is refused, and cpu1 stays as it was.
        if present.contains(&1) {
            let file = format!("{CPU}/cpu1/online");
            let before = read(&file)?;
            refused("root writing 0 to cpu1/online", write_text(&file, "0"), EOPNOTSUPP)?;
            refused("root writing 1 to cpu1/online", write_text(&file, "1"), EOPNOTSUPP)?;
            want(read(&file)? == before, format!("cpu1/online changed from {before:?}"))?;
            become_account(A)?;
            want(cpu_list(&read(&format!("{CPU}/online"))?)? == online, "a user reads the online list")?;
            refused("a user opening cpu1/online for writing", open(&file, O_WRONLY, 0), EACCES)?;
        }
        Ok(())
    })
}

/// The microseconds of a line of a file in /proc/pressure, which has three averages in percent.
fn pressure_total(file: &str, line: usize, name: &str) -> Result<u64, String> {
    let text = read(&format!("/proc/pressure/{file}"))?;
    let words: Vec<&str> = text.lines().nth(line).unwrap_or("").split(' ').collect();
    let value = |at: usize, key: &str| words.get(at)?.strip_prefix(key);
    let averages = [value(1, "avg10="), value(2, "avg60="), value(3, "avg300=")];
    let percent = |average: &Option<&str>| average.and_then(|a| a.parse().ok()).is_some_and(|a: f64| (0. ..=100.).contains(&a));
    value(4, "total=")
        .filter(|_| words.len() == 5 && words[0] == name && averages.iter().all(percent))
        .and_then(|total| total.parse().ok())
        .ok_or_else(|| format!("line {line} of /proc/pressure/{file}: {text:?}"))
}

/// https://docs.kernel.org/accounting/psi.html
pub(super) fn pressure() -> CaseResult {
    for file in ["cpu", "io", "memory"] {
        let (some, full) = (pressure_total(file, 0, "some")?, pressure_total(file, 1, "full")?);
        want(full <= some, format!("/proc/pressure/{file}: full {full} over some {some}"))?;
    }
    let before = pressure_total("cpu", 0, "some")?;
    let end = std::time::Instant::now() + std::time::Duration::from_secs(1);
    std::thread::scope(|scope| {
        for _ in 0..2 * stat_cpus()?.len() {
            scope.spawn(move || while std::time::Instant::now() < end {});
        }
        Ok::<(), String>(())
    })?;
    let waited = pressure_total("cpu", 0, "some")? - before;
    want(waited >= 500_000, format!("{waited} microseconds of a second in which threads waited for a processor"))?;
    Ok(())
}

/// One field of a /proc/meminfo reading, in kB.
fn meminfo_kb(text: &str, name: &str) -> Result<u64, String> {
    text.lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':')?.trim().strip_suffix(" kB")?.parse().ok())
        .ok_or_else(|| format!("no {name} line"))
}

/// Each memory block holding RAM has a directory named by its index; the
/// blocks cover MemTotal; each is online, not removable, and in one zone
/// or the multi-zone value; a write to `state` or `online` fails with EOPNOTSUPP.
pub(super) fn sysfs_memory() -> CaseResult {
    as_account(None, || {
        let text = read(&format!("{MEMORY}/block_size_bytes"))?;
        let size = text.strip_suffix('\n').and_then(|hex| u64::from_str_radix(hex, 16).ok())
            .ok_or_else(|| format!("block_size_bytes {text:?}"))?;
        want(size.is_power_of_two() && size >= 4096, format!("block size {size:#x}"))?;
        let mut blocks: Vec<u64> = names(MEMORY)?
            .iter()
            .filter_map(|name| name.strip_prefix("memory")?.parse().ok())
            .collect();
        blocks.sort();
        want(!blocks.is_empty(), "no memory blocks")?;
        let meminfo = read("/proc/meminfo")?;
        // free(1) and top(1) add these up: no page may stand in two of them.
        let mut parts = 0;
        for name in ["MemFree", "Buffers", "Cached", "Slab"] {
            parts += meminfo_kb(&meminfo, name)?;
        }
        let total = meminfo_kb(&meminfo, "MemTotal")?;
        want(parts <= total, format!("MemFree, Buffers, Cached, and Slab make {parts} kB of {total}"))?;
        let total = total * 1024;
        want(blocks.len() as u64 * size >= total, format!("{} blocks of {size:#x} below MemTotal {total}", blocks.len()))?;
        let mut zones = Vec::new();
        for &index in &blocks {
            let dir = format!("{MEMORY}/memory{index}");
            want(mode(&dir)? == 0o040755, format!("{dir} is mode 0755"))?;
            for (file, expected) in [("state", "online\n"), ("online", "1\n"), ("removable", "0\n"), ("phys_device", "0\n")] {
                let got = read(&format!("{dir}/{file}"))?;
                want(got == expected, format!("{dir}/{file} reads {got:?}"))?;
            }
            let phys = read(&format!("{dir}/phys_index"))?;
            want(phys == format!("{index:08x}\n"), format!("{dir}/phys_index reads {phys:?}"))?;
            let zone = read(&format!("{dir}/valid_zones"))?;
            want(matches!(zone.as_str(), "DMA32\n" | "Normal\n" | "none\n"), format!("{dir}/valid_zones reads {zone:?}"))?;
            zones.push(zone);
        }
        want(zones.iter().any(|zone| zone == "DMA32\n"), "no block in DMA32")?;
        let first = format!("{MEMORY}/memory{}", blocks[0]);
        want(mode(&format!("{first}/state"))? == 0o100644, "state is mode 0644")?;
        // Breenix cannot take memory offline.
        refused("root writing offline to state", write_text(&format!("{first}/state"), "offline"), EOPNOTSUPP)?;
        refused("root writing 0 to online", write_text(&format!("{first}/online"), "0"), EOPNOTSUPP)?;
        want(read(&format!("{first}/state"))? == "online\n", "the block is still online")?;
        become_account(A)?;
        refused("a user opening state for writing", open(&format!("{first}/state"), O_WRONLY, 0), EACCES)
    })
}

/// https://docs.kernel.org/admin-guide/abi-stable.html (sysfs-devices-node)
pub(super) fn sysfs_node() -> CaseResult {
    const NODE: &str = "/sys/devices/system/node/node0";
    let online = read(&format!("{CPU}/online"))?;
    want(read(&format!("{NODE}/cpulist"))? == online, "node0/cpulist is not the list of processors online")?;
    want(read(&format!("{NODE}/distance"))? == "10\n", "node0/distance is not 10")?;
    for cpu in cpu_list(&online)? {
        let found = std::fs::canonicalize(format!("{NODE}/cpu{cpu}")).map_err(|e| format!("node0/cpu{cpu}: {e}"))?;
        want(found == std::path::Path::new(&format!("{CPU}/cpu{cpu}")), format!("node0/cpu{cpu} leads to {found:?}"))?;
    }
    let text = read(&format!("{NODE}/meminfo"))?;
    let of = |name: &str| meminfo_kb(&text, &format!("Node 0 {name}"));
    let (total, free, used) = (of("MemTotal")?, of("MemFree")?, of("MemUsed")?);
    want(total == meminfo_kb(&read("/proc/meminfo")?, "MemTotal")? && free > 0 && free + used == total, text)?;
    Ok(())
}

/// The rows of /proc/partitions and the folders of /sys/class/block name the
/// same devices, with the same numbers and sizes, and each device's
/// read-ahead and block size answer (sysfs(5) and ioctl_blk requests of
/// blockdev(8)).
pub(super) fn sysfs_block() -> CaseResult {
    /// _IO(0x12, 99), a long, and _IOR(0x12, 112, size_t), an int.
    const BLKRAGET: u64 = 0x1263;
    const BLKBSZGET: u64 = 0x8008_1270;
    as_account(None, || {
        let table = read("/proc/partitions")?;
        let mut rows: Vec<[&str; 4]> = table.lines().skip(1)
            .filter_map(|line| line.split_whitespace().collect::<Vec<_>>().try_into().ok()).collect();
        want(!rows.is_empty(), "no row in /proc/partitions")?;
        rows.sort_by_key(|row| row[3]);
        let listed: Vec<&str> = rows.iter().map(|row| row[3]).collect();
        want(names("/sys/class/block")? == listed, format!("/sys/class/block lists {:?}, not {listed:?}", names("/sys/class/block")))?;
        for [major, minor, blocks, name] in rows {
            let folder = format!("/sys/class/block/{name}");
            let real = std::fs::canonicalize(&folder).map_err(|e| format!("{folder}: {e}"))?;
            let number = format!("/sys/dev/block/{major}:{minor}");
            let numbered = std::fs::canonicalize(&number).map_err(|e| format!("{number}: {e}"))?;
            want(real == numbered && real.starts_with("/sys/devices"), format!("{folder} is {real:?}, {number} {numbered:?}"))?;
            want(read(&format!("{folder}/dev"))? == format!("{major}:{minor}\n"), format!("{folder}/dev"))?;
            let sectors: u64 = read(&format!("{folder}/size"))?.trim().parse().map_err(|_| format!("{folder}/size"))?;
            want((sectors / 2).to_string() == blocks, format!("{folder}/size {sectors}, /proc/partitions {blocks}"))?;
            let device = format!("/dev/{name}");
            let fd = open(&device, O_CLOEXEC, 0);
            want(fd >= 0, format!("open {device} returned {fd}"))?;
            let (mut ahead, mut block) = (0i64, 0i32);
            let got = [
                sc(IOCTL, &[fd as u64, BLKRAGET, &mut ahead as *mut i64 as u64]),
                sc(IOCTL, &[fd as u64, BLKBSZGET, &mut block as *mut i32 as u64]),
            ];
            close(fd);
            want(got == [0, 0] && ahead > 0, format!("{device}: BLKRAGET and BLKBSZGET gave {got:?}, {ahead} sectors"))?;
            want(block >= 512 && (block as u32).is_power_of_two(), format!("{device}: block size {block}"))?;
        }
        Ok(())
    })
}

/// The huge-page pool is empty in meminfo, status, and sysfs; growing it,
/// MAP_HUGETLB, and SHM_HUGETLB fail as they do when no huge page is free,
/// or with EPERM for a caller without the privilege to ask.
pub(super) fn hugepages() -> CaseResult {
    as_account(None, || {
        let meminfo = read("/proc/meminfo")?;
        let field = |name: &str| meminfo.lines().find_map(|line| line.strip_prefix(name)).map(str::trim);
        for name in ["HugePages_Total:", "HugePages_Free:", "HugePages_Rsvd:", "HugePages_Surp:"] {
            want(field(name) == Some("0"), format!("{name} {:?}", field(name)))?;
        }
        want(field("Hugepagesize:") == Some("2048 kB"), format!("Hugepagesize {:?}", field("Hugepagesize:")))?;
        want(field("Hugetlb:") == Some("0 kB"), format!("Hugetlb {:?}", field("Hugetlb:")))?;
        let status = read("/proc/self/status")?;
        want(status.lines().any(|line| line == "HugetlbPages:\t0 kB"), "status has HugetlbPages 0 kB")?;
        want(names(POOL)? == ["hugepages-2048kB"], format!("{POOL} lists {:?}", names(POOL)))?;
        let size = format!("{POOL}/hugepages-2048kB");
        let files = ["free_hugepages", "nr_hugepages", "nr_hugepages_mempolicy", "nr_overcommit_hugepages", "resv_hugepages", "surplus_hugepages"];
        want(names(&size)? == files, format!("{size} lists {:?}", names(&size)))?;
        for file in files {
            let path = format!("{size}/{file}");
            want(read(&path)? == "0\n", format!("{path} reads 0"))?;
            let writable = file.starts_with("nr_");
            want(mode(&path)? == if writable { 0o100644 } else { 0o100444 }, format!("{path} mode"))?;
            if writable {
                refused(&format!("root writing 4 to {file}"), write_text(&path, "4"), EOPNOTSUPP)?;
            }
        }
        want(read(&format!("{size}/nr_hugepages"))? == "0\n", "the pool is still empty")?;
        // Root holds the privilege mmap(2) and shmget(2) require, so it gets
        // the empty pool's ENOMEM; without MAP_ANONYMOUS the descriptor is
        // checked first, so fd -1 is EBADF.
        let rw = PROT_READ | PROT_WRITE;
        let anon = MAP_PRIVATE | MAP_ANONYMOUS | MAP_HUGETLB;
        refused("root mmap MAP_HUGETLB", sc(nr::MMAP, &[0, HUGE, rw, anon, u64::MAX, 0]), ENOMEM)?;
        let filed = sc(nr::MMAP, &[0, HUGE, rw, MAP_PRIVATE | MAP_HUGETLB, u64::MAX, 0]);
        refused("root mmap MAP_HUGETLB on fd -1", filed, EBADF)?;
        let huge_segment = || sc(SHMGET, &[IPC_PRIVATE, HUGE, IPC_CREAT | SHM_HUGETLB | 0o600]);
        refused("root shmget SHM_HUGETLB", huge_segment(), ENOMEM)?;
        // A user outside group 0 has neither, so both are EPERM.
        become_account(A)?;
        refused("a user's mmap MAP_HUGETLB", sc(nr::MMAP, &[0, HUGE, rw, anon, u64::MAX, 0]), EPERM)?;
        refused("a user's shmget SHM_HUGETLB", huge_segment(), EPERM)
    })
}

/// K81 is not built: as on a Linux kernel booted without profile=, there is
/// no /proc/profile for readprofile to read.
pub(super) fn no_proc_profile() -> CaseResult {
    as_account(None, || -> Checked {
        refused("stat /proc/profile", stat_ret("/proc/profile"), ENOENT)?;
        refused("open /proc/profile", open("/proc/profile", 0, 0), ENOENT)
    })
}
