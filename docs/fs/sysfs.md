# sysfs, huge pages, and kernel profiling

Kernel wave 2 lane 3 (ruling DEV-640(3)): needs K69 and K70, and the decision not to build K81.

## /sys (K69)

`/sys` is mounted as `sysfs` at boot, beside `/proc`. statfs(2) reports `SYSFS_MAGIC` (0x62656572), and
`/proc/mounts` lists it as `sysfs /sys sysfs rw 0 0` <!-- claim-lint:ok: the literal line kernel/src/fs/vfs/mount.rs mounts_text writes for a virtual mount -->. The tree is generated on demand by
`kernel/src/fs/procfs/sysfs_layout.rs`, through procfs's open, read, and directory machinery
(`kernel/src/fs/procfs/sysfs.rs`). stat(2) reports its own device number. Root owns every node. `/sys` is mode
0555, the other directories 0755, the files listed as writable below 0644, the serial numbers of a disk and of the machine 0400, and
every other file 0444. A figure that the kernel does not know has no file, as on a Linux machine whose hardware does not say it.

| Path | Contents |
|------|----------|
| `devices/system/cpu/online` | The online CPUs, in cpuset(7)'s list format (`0-1,3`) |
| `devices/system/cpu/present`, `possible` | The CPUs the firmware reported, clamped to the kernel's limit, and at least the online ones; with no hotplug these are also the possible CPUs |
| `devices/system/cpu/offline` | Present CPUs that are not online (an empty line when each present CPU is online) <!-- claim-lint:ok: tools/sysfs-host-tests/src/lib.rs k69_cpu_lists_follow_the_online_and_present_cpus --> |
| `devices/system/cpu/kernel_max` | The highest CPU number the kernel can address |
| `devices/system/cpu/cpuN/` | One directory for each present CPU |
| `devices/system/cpu/cpuN/online` | `1` or `0`, for CPU 1 and up; cpu0 has no such file, as on a Linux x86-64 host |
| `devices/system/cpu/cpuN/topology/` | `core_id`, `physical_package_id`, `cluster_id`, and the lists and masks of the CPUs that share each, from CPUID or from MPIDR_EL1. A cluster is, as on Linux, the CPUs that share a second-level cache on x86-64, and the package on ARM64. There is none for a CPU that is off line |
| `devices/system/cpu/cpuN/cache/indexN/` | One directory for each cache: `level`, `type`, `size`, `coherency_line_size`, `number_of_sets`, `ways_of_associativity`, and who shares it, from CPUID leaf 4 or CTR_EL0 and CCSIDR_EL1. A file whose figure is not known is absent |
| `devices/system/memory/block_size_bytes` | The block size in bare hexadecimal: `8000000` (128 MiB, a Breenix choice) |
| `devices/system/memory/memoryN/` | One directory for each 128 MiB block holding usable RAM; N is the block's start address divided by the block size |
| `memoryN/state`, `online` | `online` and `1` |
| `memoryN/phys_index` | N in eight hexadecimal digits |
| `memoryN/phys_device` | `0` |
| `memoryN/removable` | `0`: the guide says a kernel reports 1 only when it can take memory offline |
| `memoryN/valid_zones` | `DMA32` or `Normal`, or `none` when the block's RAM is in both zones <!-- claim-lint:ok: tools/sysfs-host-tests/src/lib.rs k69_a_block_in_two_zones_reports_none --> |
| `devices/system/node/possible`, `online`, `has_cpu`, `has_memory`, `has_normal_memory` | `0`: [node 0](#one-memory-node) alone |
| `devices/system/node/node0/` | `cpulist`, `cpumap`, `distance`, `meminfo`, a link `cpuN` for each present CPU, and `hugepages/` |
| `kernel/mm/hugepages/hugepages-2048kB/` | See K70 |
| `devices/block/DISK/`, `devices/block/DISK/PARTITION/` | One directory for each disk and partition of `/proc/partitions`, with `dev`, `size` (sectors of 512 bytes), `ro`, `stat`, `alignment_offset`, and `subsystem`; a partition also has `partition` and `start`, and a disk `queue/` with `logical_block_size`, `physical_block_size`, `minimum_io_size`, `optimal_io_size`, `max_sectors_kb`, `max_hw_sectors_kb`, `read_ahead_kb`, and `scheduler`, and `device/`, which tells the bus and, if the disk does, its names and its serial number ([a disk and its partitions](../devices/partitions.md)) |
| `devices/block/loopN/loop/` | While loop device N has a file: `backing_file`, `offset`, `sizelimit`, `autoclear`, `partscan`, and `dio` ([loop devices](../devices/loop-devices.md)) |
| `class/block/`, `block/`, `dev/block/MAJOR:MINOR` | Links to those directories |
| `class/net/NAME` | A link to the interface's directory: `devices/net/eth0`, or `devices/virtual/net/NAME` for `lo` and the [tunnel devices](../networking.md#tunnel-devices) |
| `devices/net/eth0/`, `devices/virtual/net/NAME/` | `address`, `addr_len`, `broadcast`, `carrier`, `flags`, `ifindex`, `mtu`, `operstate`, `tx_queue_len`, `type`, `statistics/`, and others of an interface, all to be read only; a tunnel device also has `tun_flags`, `owner`, and `group`. `carrier` is EINVAL while the interface is down |
| `class/hidraw/hidrawN` | A link to the node's directory in its device's, `devices/hid/BUS:VENDOR:PRODUCT.INSTANCE/hidraw/hidrawN/`, which has `dev`, `uevent`, and the links `device` and `subsystem` ([raw HID devices](../devices/hidraw.md)) |
| `devices/hid/BUS:VENDOR:PRODUCT.INSTANCE/` | `report_descriptor`, as the device gave it, and `uevent` with HID_ID, HID_NAME, HID_PHYS, and HID_UNIQ |
| `class/dmi/id/`, `devices/virtual/dmi/id/` | The names of the machine, its board, its chassis, and its firmware, from the SMBIOS table, and `modalias`. Only root reads the serial numbers and `product_uuid`. Without a table there is no such directory |
| `bus/usb/devices/`, `bus/usb/drivers/` | Links to each USB device and root hub, each of its interfaces, and those that a driver has, in `devices/usb/` ([USB devices for programs](../devices/usb.md)) |
| `class/watchdog/watchdog0/`, `class/rtc/rtc0/` | See `docs/devices/watchdog-and-rtc.md` |

Sources: statfs(2), cpuset(7), and the rust-lang libc crate. The kernel's CPU topology, memory-hotplug, and
hugetlbpage administration guides were used as interface facts. Black-box reads of a Linux 6.8 x86-64 host's
`/sys` (read-only) settled what the guides leave open: the hexadecimal formats, the empty list, cpu0's missing
`online` file, and the file modes.

**Stubs.** Breenix has no CPU or memory hotplug. Taking a CPU offline would need PSCI CPU_OFF, an x86 re-INIT,
scheduler migration, and timer handover, which the wave 2 plan puts at about 30 hours with boot risk, so it is out
of this wave. So:

- A write to `cpuN/online`, `memoryN/state`, or `memoryN/online` fails with **EOPNOTSUPP**, whatever the value.
  This holds even for a write that names the current state.
- Opening those files for writing needs root (DAC, mode 0644); a user gets EACCES.
- chcpu(8) and chmem(8) therefore report an error for each change they ask for. lsmem(1) reads the tree.
- Opening a 0444 file for writing fails with EROFS, as Breenix's other constant procfs files do.

## One memory node

Breenix allocates memory without regard to where a CPU is, so it has one node, 0, with every CPU and all memory.
`kernel/src/fs/procfs/sysfs_node.rs` has its files, by the
[stable ABI document](https://docs.kernel.org/admin-guide/abi-stable.html):

- `cpulist` and `cpumap` name the online CPUs in cpuset(7)'s two formats.
- `distance` is `10`, which ACPI's System Locality Information Table gives for a node and itself.
- `meminfo` has the lines of `/proc/meminfo`, each after `Node 0`, and `MemUsed`, without those on swap, on the limit of
  commitments, and on the range for vmalloc.
- `hugepages/hugepages-2048kB/` has `nr_hugepages`, `free_hugepages`, and `surplus_hugepages`, each `0`.

There is no `numastat`, `vmstat`, `compact`, or `reclaim`, and no `accessN` or `memory_side_cache`.

## Huge pages (K70)

Breenix has no huge-page pool; only the kernel's own mappings use large pages. The interfaces report that:

- `/proc/meminfo` gains `HugePages_Total`, `HugePages_Free`, `HugePages_Rsvd`, and `HugePages_Surp`, each reading 0;
  `Hugepagesize` 2048 kB; and `Hugetlb` 0 kB. Values end at column 24, as the other lines do.
- `/proc/<pid>/status` gains `HugetlbPages:\t0 kB` (proc(5)), after `VmPTE`.
- `/sys/kernel/mm/hugepages/hugepages-2048kB/` holds the guide's six files, each reading `0`:
  `nr_hugepages`, `nr_hugepages_mempolicy`, `nr_overcommit_hugepages`, `free_hugepages`, `resv_hugepages`, and
  `surplus_hugepages`. The first three are mode 0644.

**Stubs:**

- A write to `nr_hugepages` there or of the node, `nr_hugepages_mempolicy`, or `nr_overcommit_hugepages` fails with **EOPNOTSUPP**:
  pool creation is not supported.
- mmap(2) with `MAP_HUGETLB` (0x40000) fails with **ENOMEM**, mmap(2)'s "No memory is available", as on a kernel
  whose pool is empty. A length of 0 is still EINVAL, and without `MAP_ANONYMOUS` the descriptor is checked first,
  so an invalid one is still EBADF.
- shmget(2) creating a segment with `SHM_HUGETLB` (0o4000) fails with **ENOMEM**, as on a kernel whose pool is
  empty. A lookup of an existing key is unchanged.
- Both calls fail with **EPERM** instead for a caller without the privilege mmap(2) and shmget(2) name
  (`CAP_IPC_LOCK`, which Breenix's model gives to effective user 0) who is not in the huge-page group. Breenix has
  no `hugetlb_shm_group` setting, so that group is fixed at 0.
- Before this change both flags were ignored and the caller silently got 4 KiB pages.

hugetop(1)'s page does not say which files it reads. The system summary it describes is the meminfo lines and
the sysfs directory above, and with no huge page in any process its per-process list is empty.

## No /proc/profile (K81, not built)

readprofile(8) reads `/proc/profile`, a histogram of kernel program-counter buckets that a timer interrupt fills.
Collecting it needs an edit to the timer interrupt path, which is Tier-1 (CLAUDE.md). The standing policy allows
a Tier-1 edit only to repair a defect that lives in the file, not to add a feature. So ruling DEV-640(3)(f) decided
that K81 is not built.

Breenix behaves as a Linux kernel booted without `profile=`: there is no `/proc/profile`, and opening or stat-ing
it fails with ENOENT. On a Linux 6.8 host booted without `profile=`, readprofile prints
`readprofile: /proc/profile: No such file or directory` (a black-box run), and the same open fails the same way here. The ARM64-only sampling profiler behind
the `profile` cargo feature (`kernel/src/profile/`) is separate and unchanged.

## Tests

- `tools/sysfs-host-tests`: the layout's CPU lists, CPU directories, memory blocks across a hole and two ranges, a
  block in two zones, the pool files, meminfo's lines, the huge-page refusal by privilege, and lookup edges with
  unique inodes; `src/net.rs` has the network interfaces and their files, `src/hid.rs` the HID devices, and
  `src/usb.rs` the USB devices.
- `tools/vfs-host-tests` (`statfs_reports_distinct_nonzero_mount_ids`): `/sys` reports `SYSFS_MAGIC`.
- Users-suite cases `sysfs-cpu`, `sysfs-memory`, `sysfs-block`, `hugepages`, and `no-proc-profile`, selected together as
  `--case report-needs`. Each write they make is refused, so the cases leave CPU, memory, and pool state as they found it.
  `sysfs-node` has the memory node.
