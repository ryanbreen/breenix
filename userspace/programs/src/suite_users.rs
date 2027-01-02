//! Users & permissions: credentials, file access, sticky directories, set-ID exec,
//! signal permission, /proc and device permissions and the file creation mask, as POSIX
//! and `docs/users/design.md` (section 2) specify them.
//!
//! The suite runs as root, as PID 1, and the runner forks each case. A case that needs
//! another identity forks again: that child becomes a fixture account (`become_account`:
//! its supplementary groups, then setresgid and setresuid, then a check that setuid(0) is
//! refused), performs the operation and reports through a pipe. The fixture accounts are
//! IDs only: ua 2001 (in group ug 2100), ub 2002 and uw 2003 (in wheel, 10). Each case
//! makes its files in its own directory under /tmp, or under /home for the nosuid case,
//! and removes them when it ends. Error assertions read the raw system call return, so an
//! errno the library does not name is still reported.
use libbreenix::io;
use libbreenix::process::{self, ForkResult};
use breenix_suite::suite::{case, category, check, fail, suite, CaseError, CaseResult, Suite};
use libbreenix::syscall::raw;
use libbreenix::types::Fd;
use std::collections::HashMap;
use std::ffi::CString;
use std::sync::mpsc;
use std::fs;
use std::path::Path;
use std::os::unix::fs::MetadataExt;

mod suite_disks;
mod suite_mount;
mod suite_net_config;
mod suite_net_ipv6;
mod suite_net_needs;
mod suite_net_raw;
mod suite_net_tunnel;
mod suite_proc_needs;
mod suite_sched_needs;
mod suite_report_needs;
mod suite_devtime_needs;
mod suite_mount_calls;
mod suite_namespace_needs;
mod suite_own_namespaces;
mod suite_loop_needs;
mod suite_swap_needs;
mod suite_cap_needs;
mod suite_ptrace;
mod suite_seccomp;
mod suite_proc_devices;
mod suite_terminal;

static SUITE: Suite = suite(
    "users",
    "Users & permissions",
    &[
        category("credentials", "Real, effective and saved IDs, supplementary groups and their thread-group commit", &[
            case("ids-after-drop", "A root process that becomes a user holds that user's real, effective and saved IDs and groups", ids_after_drop),
            case("no-regain-root", "A user cannot take user ID 0 back through setuid, setreuid or setresuid", no_regain_root),
            case("saved-toggle", "A process whose saved user ID differs from its real one switches its effective ID between them", saved_toggle),
            case("setres-rules", "Unprivileged setresuid and setresgid accept only the current three IDs, and a refusal changes nothing", setres_rules),
            case("setgroups-user-eperm", "setgroups by a user fails with EPERM and leaves the groups as they were", setgroups_user_eperm),
            case("threads-share-groups", "setgroups in one thread changes the supplementary groups of every thread of the process", threads_share_groups),
            case("orphan-thread-not-root", "A thread whose process cannot be found is refused, never checked as root (forcing point)", orphan_thread_not_root),
        ]),
        category("files", "File access classes, ownership, chmod, chown and set-ID clearing", &[
            case("other-0600-read-eacces", "Another user's 0600 file cannot be opened for reading (EACCES)", other_read_eacces),
            case("other-0600-write-eacces", "Another user's 0600 file cannot be opened for writing (EACCES)", other_write_eacces),
            case("group-0640-member", "A member of a 0640 file's group may read it and may not write it", group_member),
            case("group-0640-nonmember", "A user outside a 0640 file's group gets the other class: no read", group_nonmember),
            case("supplementary-access", "A supplementary group grants its group class", supplementary_access),
            case("root-exec-needs-x", "Root may not execute a file with no execute bit, and may with one in any class", root_exec_needs_x),
            case("search-denied", "A directory without search permission blocks the path through it and chdir into it", search_denied),
            case("create-owner", "A new file takes the creator's effective user and group IDs and the mode less the umask", create_owner),
            case("sgid-dir-group", "In a set-group-ID directory new files take its group and new directories its set-group-ID bit", sgid_dir_group),
            case("chmod-not-owner-eperm", "chmod of another user's file fails with EPERM", chmod_not_owner),
            case("chown-giveaway-eperm", "A user cannot give a file to another user (EPERM)", chown_giveaway),
            case("chgrp-nonmember-eperm", "The owner may change a file's group only to a group they belong to", chgrp_nonmember),
            case("write-clears-setid", "A user's write or truncate clears a file's set-user-ID and set-group-ID bits", write_clears_setid),
            case("mmap-shared-clears-setid", "A user's shared writable mapping clears a file's set-ID bits, and its pending stores confer no identity at exec", mmap_clears_setid),
            case("utimes-explicit-nonowner-eperm", "Explicit times need ownership (EPERM); setting both to now needs ownership or write (EACCES)", utimes_nonowner),
        ]),
        category("sticky", "Sticky world-writable directories: removal, rename, symlinks and hard links", &[
            case("tmp-1777", "/tmp is a root-owned sticky directory every user may write: mode 1777", tmp_1777),
            case("unlink-other-eperm", "In a sticky directory a user cannot remove another user's file (EPERM)", sticky_unlink),
            case("rename-other-eperm", "In a sticky directory a user cannot rename another user's file (EPERM)", sticky_rename),
            case("replace-other-eperm", "In a sticky directory a user cannot rename over another user's file (EPERM)", sticky_replace),
            case("dir-owner-may-remove", "The owner of a sticky directory may remove another user's file in it", sticky_dir_owner),
            case("symlink-follow-refused", "A symlink in a sticky directory is followed only by its owner or the directory's owner (EACCES)", sticky_symlink),
            case("hardlink-other-refused", "A user cannot hard-link a file they neither own nor may read and write (EPERM)", sticky_hardlink),
        ]),
        category("setid-exec", "Set-user-ID and set-group-ID execution, nosuid and AT_SECURE", &[
            case("setuid-euid", "A set-user-ID program runs with its owner as the effective user ID and the caller's real one", setuid_euid),
            case("setuid-saved", "A set-user-ID program switches between its real and saved user IDs", setuid_saved),
            case("setgid-egid", "A set-group-ID program runs with its group as the effective group ID", setgid_egid),
            case("setgid-no-gx-ignored", "A set-group-ID bit without group execute confers no group", setgid_no_gx),
            case("nosuid-home-ignored", "Set-ID bits confer nothing under /home, which is mounted nosuid,nodev", nosuid_home),
            case("shared-fs-no-gain", "An exec while another process shares the working directory gains no identity", shared_fs_no_gain),
            case("at-secure", "A set-ID program starts with AT_SECURE set, and an ordinary one without it", at_secure),
            case("closed-stdio-opened", "A set-ID program started with descriptors 0 to 2 closed finds them open on /dev/null", closed_stdio),
        ]),
        category("signals", "Signal and priority permission between users", &[
            case("kill-other-eperm", "A user cannot signal another user's process (EPERM), which keeps running", kill_other),
            case("kill-probe-eperm", "kill(pid, 0) on another user's process fails with EPERM", kill_probe),
            case("kill-setuid-child", "A user may signal a set-user-ID program they started", kill_setuid_child),
            case("root-kills-any", "Root may signal any user's process", root_kills_any),
            case("renice-other-eperm", "A user cannot change another user's priority (EPERM)", renice_other),
        ]),
        category("proc-dev", "/proc, device nodes and privileged ports by owner and mode", &[
            case("locks", "Both advisory lock classes identify the held file and range", suite_proc_devices::locks),
            case("slabinfo", "Slab cache statistics use the version 2.1 layout", suite_proc_devices::slabinfo),
            case("tpgid", "Process stat agrees with the controlling terminal foreground group", suite_proc_devices::tpgid),
            case("fd-links", "Descriptor links reopen the redirected standard input", suite_proc_devices::descriptors),
            case("random", "Random devices return bytes within their documented read limits", suite_proc_devices::random),
            case("watchdog", "Exclusive watchdog open, timeout, keepalive, and magic close", suite_proc_devices::watchdog),
            case("offsets", "Devices without a position accept any valid offset, and terminals refuse one", suite_proc_devices::offsets),
            case("interrupt-echo", "The terminal echoes ^C and leaves the cursor on that line", suite_proc_devices::interrupt_echo),
            case("record-vectors", "One vectored read of the file system device takes one request", suite_proc_devices::record_vectors),
            case("prompt-line", "A shell starts its prompt on a new line after ^C or ^Z ends the wait for a job", suite_proc_devices::prompt_line),
            case("net-interfaces", "List both interfaces' addresses, flags, and hardware addresses, and refuse a user's change", suite_net_config::interfaces),
            case("net-alias", "Set and remove a second address and a route, leaving the first address and its routes", suite_net_config::alias),
            case("net-loopback-mtu", "lo takes another MTU: a datagram over it is cut, or refused under IP_PMTUDISC_DO (EMSGSIZE), and TCP connections, open ones too, keep their segments within it", suite_net_config::loopback_mtu),
            case("net-proc", "Interface, route, and protocol counters in /proc/net", suite_net_config::proc_files),
            case("net-arp", "Set, read, and delete a permanent ARP entry", suite_net_config::arp_cache),
            case("net-dhcp", "The DHCP lease state agrees with the interface, and only root may control it", suite_net_config::dhcp_state),
            case("icmp-raw", "A raw socket pings this host and the gateway, and only root may open one (EPERM)", suite_net_raw::icmp_raw),
            case("icmp-datagram", "A user in ping_group_range pings with echo requests alone, under the kernel's identifier", suite_net_raw::icmp_datagram),
            case("icmp-errors", "Port unreachable and time exceeded reach the UDP, raw, and datagram sockets that drew them", suite_net_raw::icmp_errors),
            case("socket-options", "IP_PKTINFO, SO_TIMESTAMP, SO_BINDTODEVICE, SO_REUSEPORT, and TCP keepalive options read back and act", suite_net_raw::socket_options),
            case("tcp-urgent", "MSG_OOB carries an urgent byte, a read stops at its mark, SIOCATMARK finds it, SO_OOBINLINE keeps it in place, and SIGURG tells the owner", suite_net_raw::tcp_urgent),
            case("net-rename", "SIOCSIFNAME renames a downed lo, keeping its index, and refuses an up, missing, taken, or invalid name and a user", suite_net_needs::rename_interface),
            case("net-multicast", "SIOCADDMULTI and SIOCDELMULTI keep eth0's link-layer list in /proc/net/dev_mcast, and refuse lo, another family, a missing group, and a user", suite_net_needs::multicast_list),
            case("net-pmtu", "IP_MTU_DISCOVER DO and PROBE refuse a datagram over the MTU, reported with it, DONT and WANT send it as RFC 791 fragments, and IP_MTU reads the path MTU", suite_net_needs::path_mtu),
            case("net-packet", "A root-only AF_PACKET socket exchanges ARP with the gateway, reports sockaddr_ll addresses, and refuses what packet(7) does not do", suite_net_needs::packet_socket),
            case("net-tunnel", "The tunnel requests are a stub: no tunnel exists (ENODEV), adding one is EOPNOTSUPP, and a user's add is EPERM", suite_net_needs::tunnel_stub),
            case("net-tun", "A TUN device of /dev/net/tun answers echoes and carries datagrams both ways, loses cut and damaged packets, is its owner's once it stays, and goes when it is closed", suite_net_tunnel::tunnel),
            case("inet6-loopback", "A user in ping_group_range pings ::1 with ICMPv6 echo requests alone, under the kernel's identifier, and is told the reply's address, interface, and hop limit", suite_net_ipv6::loopback),
            case("inet6-link", "/proc/net/if_inet6 lists ::1 and the link-local address made from eth0's hardware address, which joins its groups, answers this host, and needs its interface named (EINVAL)", suite_net_ipv6::link),
            case("inet6-neighbor", "An echo request to a link-local address nobody has sends three neighbor solicitations (RFC 4861) and is reported unreachable (EHOSTUNREACH)", suite_net_ipv6::neighbor),
            case("inet6-udp", "UDP over ::1 carries IPV6_PKTINFO, the hop limit, and the traffic class both ways, sends 65527 bytes as fragments or refuses them under IPV6_DONTFRAG (EMSGSIZE), and reports a closed port (ECONNREFUSED)", suite_net_ipv6::udp),
            case("inet6-tcp", "TCP over ::1 echoes 300,000 bytes, names both ends, is listed in /proc/net/tcp6, and refuses a closed port (ECONNREFUSED)", suite_net_ipv6::tcp),
            case("inet6-dual", "Sockets bound to :: serve IPv4 too and see its addresses mapped, until IPV6_V6ONLY leaves the IPv4 port to another socket (ipv6(7))", suite_net_ipv6::dual),
            case("inet6-raw", "A raw IPv6 socket is root's (EPERM), gets the ICMPv6 types that ICMP6_FILTER passes and the messages whose IPV6_CHECKSUM is right, and joins and leaves a group that /proc/net/igmp6 lists", suite_net_ipv6::raw),
            case("mount-flags", "nosuid, nodev, noexec, and read-only mounts each refuse what mount(2) says and nothing else, and only root mounts", suite_mount::flags),
            case("mount-remount", "A remount makes a tmpfs read-only (EROFS) and back, is refused while a file is open for writing (EBUSY), and can change one mount alone", suite_mount::remount),
            case("mount-bind", "A bind mount shows a directory at a second place, a move takes the mount and its open files along, and a program that runs through it keeps it busy (EBUSY) and has its flags at /proc/<pid>/exe", suite_mount::bind_and_move),
            case("mount-info", "/proc/<pid>/mountinfo has a line for a tmpfs and its bind that follows a remount and a move", suite_mount::mountinfo),
            case("mount-tmpfs", "A tmpfs keeps to its size=, nr_inodes=, and mode= options", suite_mount::tmpfs_options),
            case("disk-nodes", "Disk and partition nodes are root's alone (EACCES), and their names, numbers, sizes, sector sizes, and ends agree with /proc/partitions", suite_disks::nodes),
            case("disk-stats", "/proc/diskstats gives each disk and partition the 17 iostats fields, and a read of one adds to its own", suite_disks::stats),
            case("disk-busy", "The partition or the disk the root is mounted from refuses even root's open for writing, and its disk O_EXCL and BLKRRPART (EBUSY); both open for reading", suite_disks::busy),
            case("spawn-arguments", "spawn passes 300 arguments and refuses a list over ARG_MAX (E2BIG)", suite_net_config::spawn_arguments),
            case("pipe-size", "F_SETPIPE_SZ sets a power-of-two number of pages that binds writes, refuses a shrink below the queued bytes (EBUSY), and keeps a user within pipe-max-size and, over all their pipes, pipe-user-pages-soft (EPERM) and pipe-user-pages-hard (ENFILE)", suite_proc_needs::pipe_size),
            case("rights-in-flight", "A user has as many descriptors in flight over Unix sockets as RLIMIT_NOFILE and one message past it (ETOOMANYREFS), until they are received or closed", suite_proc_needs::rights_in_flight),
            case("fork-protected", "fork gives the child the bytes of pages that mprotect allows no access to, and each side its own copy", suite_proc_needs::fork_protected),
            case("adopted-ended", "A subreaper that already waits is told of a child that had ended before it was adopted, and so is a thread in a wait with __WNOTHREAD", suite_proc_needs::adopted_ended),
            case("flock-restart", "A wait for a file lock goes on after a handler set with SA_RESTART and ends with EINTR after another", suite_proc_needs::flock_restart),
            case("pidfd", "pidfd_open (also of one thread), pidfd_send_signal with its scope flags, poll, and waitid P_PIDFD follow a child from running to reaped", suite_proc_needs::pidfd),
            case("acct", "acct writes one version 3 record for each process that ends while it is on, naming a session leader's terminal, and only root may turn it on or off", suite_proc_needs::acct_records),
            case("ctrl-alt-del", "reboot CAD_ON and CAD_OFF and /proc/sys/kernel/ctrl-alt-del set one switch only root may change", suite_proc_needs::ctrl_alt_del),
            case("oom-score-adj", "/proc/<pid>/oom_score_adj reads and writes -1000 to 1000, is inherited by fork, and keeps a user above the floor root set (EACCES)", suite_proc_needs::oom_score_adj),
            case("proc-figures", "/proc/<pid>/status shows the size of the program's text and of the stack as it grows, /proc/meminfo the page tables in use, and /proc/<pid>/syscall the call that a process waits in", suite_proc_needs::proc_figures),
            case("personality", "personality takes the domains and flags that Debian takes, and mmap, mprotect, fork, exec, uname, and /proc/<pid>/personality follow it", suite_sched_needs::personality_case),
            case("sched-attr", "sched_setattr and sched_getattr agree on the 48- and 56-byte layouts, refuse a short or nonzero-tailed struct (EINVAL, E2BIG), and keep a user from lowering its nice value past its RLIMIT_NICE (EPERM)", suite_sched_needs::sched_attr),
            case("sched-clamp", "Utilization clamps are refused (EOPNOTSUPP) and change nothing", suite_sched_needs::sched_clamp),
            case("sched-nice", "A nice 19 process set through sched_setattr gets under a quarter of a CPU it shares with a nice 0 one", suite_sched_needs::sched_nice),
            case("sched-core", "PR_SCHED_CORE is not supported (EINVAL)", suite_sched_needs::sched_core),
            case("login-tag", "Root sets the login-session tag, fork, spawn, exec, setsid, and a change of user keep it, and a user may not set or signal by it (EPERM)", suite_sched_needs::login_tag),
            case("login-tag-chain", "One SIGKILL by login-session tag ends a fork chain racing to outrun it", suite_sched_needs::login_tag_chain),
            case("sysfs-cpu", "/sys is sysfs; its CPU lists agree with /proc/stat, and a write to cpuN/online fails (EOPNOTSUPP)", suite_report_needs::sysfs_cpu),
            case("pressure", "While two threads for each processor spin for a second, /proc/pressure/cpu counts at least half of it, and cpu, io, and memory have the lines that the documentation of PSI gives", suite_report_needs::pressure),
            case("sysfs-memory", "Each memory block's sysfs directory reports it online and not removable, the blocks cover MemTotal, and a write to state fails (EOPNOTSUPP)", suite_report_needs::sysfs_memory),
            case("sysfs-node", "The one memory node has every processor that is online, by a list and by links, and the memory of /proc/meminfo", suite_report_needs::sysfs_node),
            case("sysfs-block", "Each disk and partition of /proc/partitions has its folder in /sys, reached through /sys/class/block and /sys/dev/block, and BLKRAGET and BLKBSZGET answer", suite_report_needs::sysfs_block),
            case("hugepages", "meminfo, status, and sysfs report an empty huge-page pool; growing it fails (EOPNOTSUPP), MAP_HUGETLB and SHM_HUGETLB fail (ENOMEM for root, EPERM for a user), and MAP_HUGETLB on a bad descriptor fails (EBADF)", suite_report_needs::hugepages),
            case("no-proc-profile", "There is no /proc/profile (ENOENT), as on a kernel booted without profile=", suite_report_needs::no_proc_profile),
            case("watchdog-status", "/dev/watchdog's GETSUPPORT, GETSTATUS, GETBOOTSTATUS, and GETTIMELEFT agree with /sys/class/watchdog/watchdog0, which reads inactive again after magic close", suite_devtime_needs::watchdog_status),
            case("rtc-set-time", "Root's RTC_SET_TIME moves the RTC and puts it back (EIO on a firmware clock Breenix does not drive yet), bad dates fail (EINVAL), and a user's fails (EPERM)", suite_devtime_needs::rtc_set_time),
            case("rtc-seconds", "RTC_UIE_ON makes /dev/rtc0 readable at each new second, which a read counts, until RTC_UIE_OFF (EINVAL), and a PC's clock starts its second when it is set: the next one comes half a second later", suite_devtime_needs::rtc_seconds),
            case("rtc-alarm", "RTC_ALM_SET, RTC_WKALM_SET, and RTC_AIE_ON/OFF set, read, enable, and disable the alarm for root only (EPERM), an alarm the clock cannot hold fails (EINVAL), and there is no /sys/power/state (ENOENT); a firmware clock Breenix does not drive yet refuses the six alarm requests (EINVAL)", suite_devtime_needs::rtc_alarm),
            case("rtcwake", "/sys/class/rtc/rtc0 agrees with /dev/rtc0's requests, a device held with O_PATH opens through /proc/self/fd with its own permission check (EACCES), and rtcwake shows, sets, and disables the alarm, which is off at the end", suite_devtime_needs::rtcwake_class),
            case("ns-links", "/proc/<pid>/ns has ten links whose text, st_dev, and st_ino agree between processes; each names a read-only nsfs file no one may open for writing (EPERM), and another user's are private (EACCES)", suite_namespace_needs::links),
            case("ns-ioctls", "NS_GET_NSTYPE, NS_GET_USERNS, and NS_GET_OWNER_UID describe an initial namespace, which has no parent (EPERM for pid and user, EINVAL for the rest)", suite_namespace_needs::ioctls),
            case("ns-setns", "setns joins each initial namespace by its file or by a pidfd, refuses the caller's own user namespace, a mismatched type (EINVAL), and a reaped process (ESRCH), and is root's alone (EPERM)", suite_namespace_needs::joins),
            case("ns-setns-caller", "Joining the mount namespace returns a chrooted process to its root, and is refused while the root is shared (EINVAL); a threaded process may not join a time namespace (EUSERS)", suite_namespace_needs::caller_state),
            case("ns-unshare", "unshare and clone give a process mount, UTS, and IPC namespaces with inode numbers of their own, which fork keeps; the cgroup, network, and time kinds and the pairs clone rules out fail (EINVAL), and a user is refused (EPERM)", suite_namespace_needs::own_namespaces),
            case("ns-uts", "A host name set in a new UTS namespace is seen there, by uname and by /proc/sys/kernel/hostname, and nowhere else, and setns moves a process between the two", suite_namespace_needs::own_uts),
            case("ns-ipc", "A System V queue, semaphore set, and segment and a POSIX queue are found only in the IPC namespace they were made in (ENOENT)", suite_namespace_needs::own_ipc),
            case("ns-mounts", "A new mount namespace starts as a copy; a mount or an unmount on one side is not seen on the other, nor in the other's /proc/<pid>/mounts and mountinfo, and /proc/<pid>/root leads into it", suite_namespace_needs::own_mounts),
            case("mount-calls", "fsopen, fspick, fsconfig, and fsmount make and change a filesystem by descriptor, open_tree copies a tree of mounts, move_mount gives it a place, and mount_setattr changes all of a tree or nothing, with the answers of Linux", suite_mount_calls::by_descriptor),
            case("mount-handed", "A tree of mounts, a filesystem, and a context stay their maker's when a process of a less privileged user namespace has the descriptor: it can change none of them (EPERM), and the tree keeps its flags and its mounts together where it puts it", suite_mount_calls::handed),
            case("mount-spread", "A mount or an unmount on a shared mount reaches its peers, their slaves, and the peers in other namespaces, and never a private mount or the master of a slave", suite_mount_calls::spreading),
            case("ns-pivot-root", "pivot_root puts a mount at / and the old root below it or, given `. .`, on top of it, for the one namespace; the old root can be detached, and the restrictions of the page are EINVAL, EBUSY, ENOTDIR, and ENOENT", suite_namespace_needs::pivots),
            case("ns-lifetime", "An open namespace file or a bind mount of one keeps a namespace after its processes; its mounts go with the last holder, and killing processes that are making namespaces leaves none behind", suite_namespace_needs::lifetimes),
            case("ns-users", "A user namespace answers as Linux does, as root and as a user: its maps and who may write them, the IDs that files, sockets, signals, and programs show, what its capabilities count over, its mounts, its depth and limit, setns, and ioctl_ns", suite_own_namespaces::users),
            case("ns-processes", "A PID namespace answers as Linux does, as root and as a user: the numbers at each level in every call that has one, the first process with its signals, its orphans, and its end, /proc inside, set_tid, ns_last_pid, setns, and reboot", suite_own_namespaces::processes),
            case("loop-control", "/dev/loop-control finds, adds (EEXIST, EINVAL), and removes (ENODEV, EBUSY) loop devices, and a loop device's requests are root's alone (EACCES to open, EPERM to ask); a partition scan makes the nodes of the table's partitions, and a detach takes them away; LOOP_CHANGE_FD and the older status requests fail (ENOTTY), as do encryption and direct I/O (EINVAL)", suite_loop_needs::control_requests),
            case("loop-file", "A loop device reads and writes its file's bytes within the offset and limit it was given, keeps them over a detach, grows with LOOP_SET_CAPACITY, refuses writers when read-only (EROFS), and detaches at the last close", suite_loop_needs::file_window),
            case("loop-mount", "Files written through a BreenFS image mounted from a loop device are intact after an unmount, a detach, a new attach, and a mount; detaching, moving, or writing the mounted device fails (EBUSY), as does unmounting a volume in use", suite_loop_needs::mounted_image),
            case("swap-requests", "swapon and swapoff are root's (EPERM), take only a block device with a swap header (EINVAL, ENOENT, EROFS), and refuse one that is mounted, open for writing, or swap already (EBUSY); a device that is swap is not mounted, written, moved, or detached (EBUSY)", suite_swap_needs::requests),
            case("swap-pages", "Pages that MADV_PAGEOUT writes to swap come back with their data for the program and for read and write, are counted in /proc/swaps, meminfo, sysinfo, status, and vmstat, and give their slots back when discarded or unmapped", suite_swap_needs::pages_out_and_in),
            case("swap-fork", "After a fork with pages in swap, parent and child each see the data from before it and their own changes, through more trips to swap", suite_swap_needs::across_fork),
            case("swap-mremap", "Pages in swap move with mremap: they stay in swap, come back with their data at the new address, and a smaller size gives slots back", suite_swap_needs::moved),
            case("swap-off", "swapoff while two processes read and write swapped pages brings each page back unchanged and ends the area", suite_swap_needs::off_brings_pages_back),
            case("swap-pressure", "When locked memory fills the machine, pages go to swap without being asked, their data is intact, and swapoff brings the rest back once memory is free", suite_swap_needs::under_pressure),
            case("out-of-memory", "A process that uses up memory, by new pages, by copies of shared ones, or by its stack, is killed (SIGKILL), its parent, the kernel log, vmstat, and oom_score say so, and another process goes on", suite_swap_needs::out_of_memory),
            case("calls-in-full-memory", "Opening files, starting programs, logging, and talking over sockets go on without an error while another process uses up memory, with and without swap in a file", suite_swap_needs::calls_in_full_memory),
            case("no-new-privs", "no_new_privs takes only its documented arguments (EINVAL), cannot be cleared, stays one thread's own when a sibling changes the user IDs, and passes to fork, spawn, new threads, and exec", suite_cap_needs::no_new_privs),
            case("nnp-set-id", "Under no_new_privs a set-user-ID and set-group-ID program runs with its caller's own IDs, by root or another user, from any thread", suite_cap_needs::nnp_set_id),
            case("capget", "capget and /proc/<pid>/status report a full set for root and an empty one for a user, in the version 1 and 3 layouts", suite_cap_needs::capget_sets),
            case("cap-refusals", "Additions to the capability sets, bounding-set drops, and securebits that capabilities(7) refuses fail for root and for a user (EPERM, EINVAL), and a refusal changes nothing", suite_cap_needs::cap_refusals),
            case("cap-changes", "Root without a capability is refused what it covers (EPERM), makes a permitted one effective again, cannot take back one it gave up, and gets no dropped one from an exec", suite_cap_needs::cap_changes),
            case("cap-ambient", "A user keeps one capability over a change of user ID with PR_SET_KEEPCAPS and over an exec with the ambient set, has no other, and loses it in a set-ID exec or with the ambient set", suite_cap_needs::cap_ambient),
            case("cap-file", "A program gets the capabilities of its file, which only CAP_SETFCAP sets, and which a write or a change of the owner takes away", suite_cap_needs::cap_file),
            case("seccomp-errno", "A seccomp filter matches a call's number, architecture, address, and arguments, a refused call returns the filter's errno without running, the strictest of several filters decides, and PR_GET_SECCOMP and /proc/<pid>/status report them", suite_seccomp::errno),
            case("seccomp-kill", "SECCOMP_RET_KILL_PROCESS ends the process by SIGSYS from any thread, SECCOMP_RET_KILL_THREAD ends one thread, or the process with its last, and an action the kernel lacks ends the process", suite_seccomp::kill),
            case("seccomp-inherit", "Fork, a new thread, spawn, and exec carry a thread's seccomp filters, and they do not reach its sibling threads", suite_seccomp::inherit),
            case("seccomp-tsync", "SECCOMP_FILTER_FLAG_TSYNC gives the caller's filters and its no_new_privs to the threads that were running, those of a user and of root, and to no thread when one of them has a filter of its own, which the call names or reports (ESRCH)", suite_seccomp::tsync),
            case("seccomp-privilege", "Installing a seccomp filter needs the calling thread's own no_new_privs or root (EACCES)", suite_seccomp::privilege),
            case("seccomp-refusals", "Invalid seccomp programs are refused (EINVAL, EFAULT), a thread's filters are bounded (ENOMEM), and strict mode, notification sizes, and three filter flags (EINVAL) and three actions (EOPNOTSUPP) are stubs", suite_seccomp::refusals),
            case("proc-fd-other", "Refuse descriptor and private process access across users", proc_fd_other),
            case("proc-environ-other", "Refuse another user’s initial environment", proc_environ_other),
            case("proc-dumpable", "PR_SET_DUMPABLE closes a user's own process to that user: its /proc files belong to root, the private ones are refused (EACCES), and a child inherits the setting", proc_dumpable),
            case("proc-title", "A program finds its arguments through /proc/self/stat, and the title it writes over them and the environment is its cmdline, while another user sees no address", proc_title),
            case("proc-exe-other-eacces", "A user cannot read another user's /proc/<pid>/exe (EACCES) and may read their own", proc_exe_other),
            case("kernel-output-other-eacces", "A user cannot read another user's thread kernel_output (EACCES) and may read their own", kernel_output_other),
            case("kmsg-user-eacces", "/proc/kmsg is root's alone (EACCES)", kmsg_user),
            case("trace-user-eacces", "/proc/trace is root's alone (EACCES)", trace_user),
            case("vcs-user-eacces", "The console and the screen devices are root's 0600 nodes a user cannot open (EACCES)", vcs_user),
            case("dev-owner", "chmod, chown, and utimensat of a node of /dev set its mode, owner, and times, by path and by descriptor, as its owner or root, and the mode decides who opens it", dev_owner),
            case("tcp-low-port-eacces", "A user cannot bind a TCP port below 1024 (EACCES); root can", tcp_low_port),
            case("home-nodev-device-eacces", "A device node under /home, mounted nodev, opens no device (EACCES), and only root may make one", home_nodev_device),
            case("window-other-eperm", "A user cannot list, read, map or exchange input with another user's window (EPERM)", window_other),
        ]),
        category("ptrace", "ptrace(2): stops, waits, requests, memory, and who may trace whom", &[
            case("ptrace-calls", "PTRACE_SEIZE, PTRACE_INTERRUPT, and PTRACE_SYSCALL stop a thread at the start and the end of each call, with the wait status and siginfo of ptrace(2), and PTRACE_GET_SYSCALL_INFO gives the call's number, arguments, addresses, and result", || suite_ptrace::run("calls")),
            case("ptrace-traceme-exec", "A child that asks its parent to trace it stops at its signals, at its calls, and at an exec: with PTRACE_EVENT_EXEC when the tracer asked for it, and with a SIGTRAP when not", || suite_ptrace::run("traceme-exec")),
            case("ptrace-children", "The events for fork, vfork, the end of a vfork, clone, and exit come with their messages, and each new child or thread starts traced", || suite_ptrace::run("children")),
            case("ptrace-signals", "A signal stops the thread before it is delivered, and the tracer withholds it, gives another, which then comes from the tracer, or changes its siginfo; ignored and blocked signals do as ptrace(2) says", || suite_ptrace::run("signals")),
            case("ptrace-restarts", "A call that a signal or an interruption breaks off ends with the restart code that the tracer sees, and is made again, goes on with its time, or fails with EINTR", || suite_ptrace::run("restarts")),
            case("ptrace-group-stop", "A stopped process shows its tracer a group stop, PTRACE_LISTEN keeps it stopped until SIGCONT, and its parent hears of the stop as before", || suite_ptrace::run("group-stop")),
            case("ptrace-change-call", "The tracer changes a call's number, its arguments, and its result, and leaves a call out, a sleep that would go on among them", || suite_ptrace::run("change-call")),
            case("ptrace-filter", "SECCOMP_RET_TRACE stops the thread for a tracer that asked for it, and fails with ENOSYS without one", || suite_ptrace::run("filter")),
            case("ptrace-memory", "process_vm_readv, process_vm_writev, PTRACE_PEEKDATA, and PTRACE_POKEDATA read and write another process, as far as both sides can be reached", || suite_ptrace::run("memory")),
            case("ptrace-requests", "PTRACE_GETREGSET and PTRACE_SETREGSET, PTRACE_GETSIGMASK and PTRACE_SETSIGMASK, and requests that are wrong, unknown, or made of a thread that runs (EIO, EINVAL, EFAULT, ESRCH)", || suite_ptrace::run("requests")),
            case("ptrace-waits", "wait4 and waitid report the stops of traced threads, with __WALL, __WNOTHREAD, WNOWAIT, and WNOHANG, to the tracer, and the end to the tracer first and then to the parent", || suite_ptrace::run("waits")),
            case("ptrace-tracer-threads", "Several threads of a tracer wait for another's child: each hears that it is let go or has ended, one gets its status, and then its parent does; and a thread is traced by the number that gettid gives", || suite_ptrace::run("tracer-threads")),
            case("ptrace-exec-takes-number", "A tracer that waits for a thread by its number, and did not ask for PTRACE_EVENT_EXEC, gets ECHILD when that thread executes a program and goes on under its process's number, by which the tracer still traces it", || suite_ptrace::run("exec-takes-number")),
            case("ptrace-tracer-thread-ends", "The thread of a tracer that attached ends, alone or together with its tracee, and another thread that waits for the tracee gets its end or ECHILD", || suite_ptrace::run("tracer-thread-ends")),
            case("ptrace-attach-stopped", "PTRACE_SEIZE and PTRACE_ATTACH of a program that is already stopped give a stop, and it stays stopped when it is let go, until SIGCONT", || suite_ptrace::run("attach-stopped")),
            case("ptrace-leave", "PTRACE_DETACH lets a thread go from each kind of stop, with a signal or without", || suite_ptrace::run("leave")),
            case("ptrace-tracer-ends", "When the tracer ends, the threads that it traced go on, or are killed with PTRACE_O_EXITKILL", || suite_ptrace::run("tracer-ends")),
            case("ptrace-killed", "SIGKILL ends a thread in each kind of stop, before it makes the call at whose start it stands, and its process is reaped", || suite_ptrace::run("killed")),
            case("ptrace-exec-in-thread", "An exec in one of several traced threads leaves one thread, with the number of the process, and reports the number that it had", || suite_ptrace::run("exec-in-thread")),
            case("ptrace-status", "/proc/<pid>/status shows the state t and TracerPid", || suite_ptrace::run("status")),
            case("ptrace-who-may", "A user traces, reads the memory of, and sees in /proc only processes with all the same user and group numbers, that may be dumped, and that have no more capabilities; root all but init, and nobody itself", || suite_ptrace::run("who-may")),
            case("ptrace-set-user-id", "A set-user-ID program that a traced process starts runs without its rights, unless root traces it, and one that runs already cannot be traced by a user", || suite_ptrace::run("set-user-id")),
            case("debug-steps", "PTRACE_SINGLESTEP runs one instruction, over a system call, a breakpoint, and a fault too, with the siginfo of each stop", || suite_ptrace::debug("steps")),
            case("debug-step-calls", "A step over a system call, with PTRACE_SYSCALL before or after it, over a call that waits, and over an exec", || suite_ptrace::debug("step-calls")),
            case("debug-step-signals", "A step into a signal handler stops at its first instruction, a handler is stepped to its end, and the trap flag of a step is in no handler's frame", || suite_ptrace::debug("step-signals")),
            case("debug-step-children", "A child of a program that is stepped runs on by itself, and one that is traced starts without the step", || suite_ptrace::debug("step-children")),
            case("debug-step-threads", "One of two threads is stepped, and the other runs on without a stop", || suite_ptrace::debug("step-threads")),
            case("debug-step-ends", "A program runs on after a detach, and after the end of its tracer, in the middle of its steps", || suite_ptrace::debug("step-ends")),
            case("debug-breakpoint", "A breakpoint instruction gives SIGTRAP with its code, address, and program counter, to a handler, to a tracer that has it run on, and by default as an end", || suite_ptrace::debug("breakpoint")),
            case("debug-private-copy", "A tracer's write into code and pages that cannot be written changes that process alone: no other process that runs the program, no child, and not the file", || suite_ptrace::debug("private-copy")),
            case("debug-shared-pages", "A tracer's write into a shared page that the program cannot write fails with EIO, and the file stays as it was", || suite_ptrace::debug("shared-pages")),
            case("debug-memory-file", "/proc/<pid>/mem reads and writes another process at an offset, across pages, up to an end, and into its code", || suite_ptrace::debug("memory-file")),
            case("debug-memory-file-ends", "A /proc/<pid>/mem that was open reads nothing of the program that an exec started, and nothing after the end", || suite_ptrace::debug("memory-file-ends")),
            case("debug-memory-file-who", "/proc/<pid>/mem opens for whoever may trace the process, and one that is open stays so", || suite_ptrace::debug("memory-file-who")),
            case("debug-float-registers", "The registers for floating point are read, written in part or whole, and refused at an odd size", || suite_ptrace::debug("float-registers")),
            case("debug-watch", "An address that is watched, for data or for code, stops a program, a wrong one is refused, and a child and a program that was let go have none", || suite_ptrace::debug("watch")),
            case("debug-watch-each", "A store of the same value, a load, a step over either, and code after a handler stop a watched program; what the kernel writes, another thread, and an exec do not; and programs that take turns keep their own", || suite_ptrace::debug("watch-each")),
            case("debug-thread-pidfds", "A PIDFD_THREAD descriptor is ready when its thread ends, the first one as well whatever the others do; one of a thread that executes a program is hung up from then on, and one of the first thread goes on with that program, however often each is polled", || suite_ptrace::debug("thread-pidfds")),
        ]),
        category("umask", "File creation mask across files, directories, fork and threads", &[
            case("umask-file", "A new file's mode is the requested mode less the umask", umask_file),
            case("umask-dir", "A new directory's mode is the requested mode less the umask", umask_dir),
            case("umask-fork", "A forked child inherits the umask", umask_fork),
            case("umask-threads", "umask in one thread sets the mask of every thread of the process", umask_threads),
        ]),
    category("layout", "The standard filesystem layout with its owners and modes", &[
        case("fhs-paths", "Standard layout paths have their specified owners and modes", fhs_paths),
        case("shadow-0600", "The shadow database is a root-owned regular file at mode 0600", shadow),
        case("greeter", "The greeter has a private system identity and no password login", greeter),
        case("sudo-policy-0440", "The admin policy is a root-owned regular file at mode 0440", sudo_policy),
        case("setuid-set", "Image set-ID files are limited to the design table", setuid_set),
        case("run-cleared", "Startup removes stale runtime and temporary state", run_cleared),
    ]),
    category("accounts", "passwd, group and shadow files and the account tools", &[
        case("useradd-entries", "useradd creates matching passwd, group and locked shadow entries", accounts_entries),
        case("useradd-home-0700", "useradd -m copies the skeleton into a user-owned 0700 home", accounts_home),
        case("useradd-duplicate-refused", "Duplicate names and IDs are refused without changing any database", accounts_duplicate),
        case("useradd-options", "Explicit IDs, groups, shell and home are stored and non-root useradd is refused", accounts_options),
        case("userdel-removes", "userdel removes account entries, memberships and an owned home", accounts_delete),
        case("userdel-busy-refused", "userdel refuses a user with running processes", accounts_busy),
        case("userdel-home-owner-refused", "userdel -r leaves a home owned by another identity", accounts_home_owner),
        case("usermod-groups", "usermod replaces or appends supplementary groups and preserves other members", accounts_groups),
        case("usermod-lock-expire", "usermod locks and unlocks a password, changes shell and sets account expiration", accounts_modify),
        case("groupadd-groupdel", "Group tools allocate IDs, refuse duplicates and retain primary groups", accounts_group_tools),
        case("lock-serializes", "Concurrent useradds wait for the password lock and retain both new accounts", accounts_serializes),
        case("libc-lock-shared", "libc lckpwdf and the library contend on the same POSIX record lock", accounts_libc_lock),
        case("interrupted-write-intact", "Exit at every write boundary leaves complete old or new files and publishes shadow before passwd", accounts_interrupted),
        case("passwd-own", "passwd library verifies the old password and writes a fresh 500000-round hash for the caller", accounts_password),
        case("password-budget", "One default password check takes at most one second", password_budget),
        case("passwd-other-refused", "passwd library refuses another account, a wrong old password and a short replacement", accounts_password_refused),
        case("id-output", "id and groups resolve a newly created account through libc", accounts_id),
        case("malformed-isolated", "A malformed account is disabled while a valid neighbour remains usable", accounts_malformed),
        case("audit-log", "Account tools append a successful change to the protected authentication log", accounts_audit),
        case("locate-private-names", "The daily list for locate names a public file, and none in /root/.ssh or in the 0700 home of another account", accounts_locate),
    ]),
    category("su", "su: passwords, wheel, login environment and the auth log", &[
        case("setuid-set", "Exactly su, passwd, chsh, chfn, newgrp, gpasswd, expiry, sudo, crontab, and bprefs-helper are installed set-user-ID root", admin_setuid_set),
        case("su-wrong-password-refused", "su refuses a wrong target password and accepts the right one", su_wrong_password),
        case("su-root-ok", "A wheel member becomes root with root's password", su_root_ok),
        case("su-nonwheel-ok", "A caller outside wheel becomes root with root's password", su_nonwheel_ok),
        case("su-dash-env", "su - gives the target's clean login environment and home; plain su keeps the caller's", su_dash_env),
        case("su-logged", "su successes and refusals are recorded in the protected auth log without passwords", su_logged),
        case("passwd-command", "The set-user-ID passwd command changes the caller's own password and no other account's", passwd_command),
    ]),
    category("sudo", "sudo-style administration: policy, password cache, environment and the auth log", &[
        case("sudo-wheel-ok", "A wheel member runs a command as root without a password", sudo_wheel_ok),
        case("sudo-nonwheel-refused", "A valid password cannot authorize a caller who has no matching rule", sudo_nonwheel_refused),
        case("sudo-wrong-password", "sudo refuses a wrong password", sudo_wrong_password),
        case("sudo-env-reset", "The command gets a reset environment, the secure PATH, and the caller's umask with 022 added", sudo_env_reset),
        case("sudo-bad-policy-mode-refused", "A policy that any user may write, and a rule that does not parse, grant no authorization", sudo_bad_policy_mode),
        case("sudo-cache-session", "An authentication is remembered for the session and terminal only", sudo_cache_session),
        case("sudo-policy-rules", "A rule's target and command decide", sudo_policy_rules),
        case("sudo-last-match", "Of two rules that both permit the call, the last decides, in each order", sudo_last_match),
        case("sudo-argv-no-shell", "The permitted command gets its arguments as given, and no word of them starts another program, with and without -i", sudo_argv_no_shell),
        case("sudo-logged", "sudo successes and refusals are recorded with the command and without passwords", sudo_logged),
    ]),
    category("login", "Console login as any account, tty ownership and umask", &[
        case("login-user", "A fixture account logs in through getty and login with its IDs, groups, environment, home and login shell", login_user),
        case("login-bad-password-refused", "A wrong password is refused with Login incorrect and the right one then logs in", login_bad_password),
        case("login-root-refused", "On a pseudo-terminal line login refuses root as shipped, and the same password logs in there once /etc/securetty names the line", login_root_refused),
        case("login-locked-refused", "A locked password is refused at login and the unlocked one logs in", login_locked_refused),
        case("login-expired-refused", "An expired account is refused at login, and logs in once its expiry is cleared", login_expired_refused),
        case("login-tty-owned", "The session's terminal belongs to the account, group tty, mode 0620", login_tty_owned),
        case("login-umask", "A session starts with the umask from /etc/login.defs", login_umask),
        case("logout-tty-restored", "After logout getty returns the terminal to root at 0620 and records the logout", logout_tty_restored),
        case("logout-revokes-terminal", "A descriptor the old session kept on the line reads end of file, cannot write and cannot reopen it once getty serves the next login", logout_revokes_terminal),
    ]),
    category("ssh", "SSH sessions as the account: the boot host's OpenSSH with the operator's key, and ssh over loopback", &[
        case("openssh-operator", "The boot host's OpenSSH, pinning this boot's host key strictly, logs in as the operator account with the operator's key", openssh_operator),
        case("openssh-root-refused", "The boot host's OpenSSH is refused root with the operator's key, and the same key logs in as the operator account", openssh_root_refused),
        case("vi-hangup", "An SSH session terminates vi by SIGHUP after init ignored it", ssh_vi_hangup),
        case("ssh-identity", "An SSH command runs as the account with its IDs, groups, environment and home", ssh_identity),
        case("ssh-root-refused", "sshd refuses root's key, and the same key logs in as an ordinary account", ssh_root_refused),
        case("ssh-groups", "An SSH session holds the account's supplementary groups", ssh_groups),
        case("ssh-pty-owner", "An interactive SSH session's PTY belongs to the account, group tty, mode 0620", ssh_pty_owner),
        case("ssh-bad-key-mode-refused", "An authorized_keys that others can write grants no login until only its user and that user's own group can", ssh_bad_key_mode_refused),
    ]),
    ],
);

fn attrs(path: &Path, mode: u32, uid: u32, gid: u32, directory: bool) -> CaseResult {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {}", path.display(), e))?;
    check(if directory { meta.is_dir() } else { meta.is_file() }, &format!("{}: wrong kind", path.display()))?;
    check(meta.uid() == uid && meta.gid() == gid && meta.mode() & 0o7777 == mode,
        &format!("{}: owner {}:{} mode {:o}, expected {}:{} {:o}", path.display(), meta.uid(), meta.gid(), meta.mode() & 0o7777, uid, gid, mode))
}
fn fhs_paths() -> CaseResult {
    for line in breenix_suite::layout::TABLE.lines() {
        let row: Vec<_> = line.split_whitespace().collect();
        if row.len() != 5 || !matches!(row[0], "dir" | "file") { continue; }
        let mode = u32::from_str_radix(row[2], 8).map_err(|e| e.to_string())?;
        attrs(&Path::new("/").join(row[1]), mode, row[3].parse().map_err(|_| "bad uid")?, row[4].parse().map_err(|_| "bad gid")?, row[0] == "dir")?;
    }
    for line in fs::read_to_string("/etc/passwd").map_err(|e| e.to_string())?.lines() {
        let fields: Vec<_> = line.split(':').collect();
        if fields.len() == 7 && fields[5].starts_with("/home/") {
            attrs(Path::new(fields[5]), 0o700, fields[2].parse().map_err(|_| "bad account uid")?,
                fields[3].parse().map_err(|_| "bad account gid")?, true)?;
        }
    }
    check(!Path::new("/test").exists() && !Path::new("/deep").exists() && !Path::new("/usr/local/test").exists()
        && !Path::new("/usr/local/libc").exists(), "test fixtures remain in administrator paths")
}
fn shadow() -> CaseResult { attrs(Path::new("/etc/shadow"), 0o600, 0, 0, false) }
fn greeter() -> CaseResult {
    let db = ac::Database::read(Path::new("/"))?;
    for (path, mode, rows, expected) in [
        ("/etc/passwd", 0o644, db.passwd, "greeter:x:101:101:greeter:/nonexistent:/bin/nologin"),
        ("/etc/group", 0o644, db.group, "greeter:x:101:"),
        ("/etc/shadow", 0o600, db.shadow, "greeter:*:::::::"),
    ] {
        attrs(Path::new(path), mode, 0, 0, false)?;
        let mut records = rows.lines().filter(|row| row.starts_with("greeter:")
            || (path != "/etc/shadow" && row.split(':').nth(2) == Some("101")));
        check(records.next() == Some(expected) && records.next().is_none(),
            &format!("{path}: missing, conflicting, or incorrect greeter entry"))?;
    }
    Ok(())
}
fn sudo_policy() -> CaseResult { attrs(Path::new("/etc/sudoers"), 0o440, 0, 0, false) }
fn setuid_set() -> CaseResult {
    breenix_suite::layout::check_setid(Path::new("/"), true)?;
    Ok(())
}
fn admin_setuid_set() -> CaseResult {
    setuid_set()?;
    for path in ["/bin/su", "/usr/bin/passwd", "/usr/bin/chsh", "/usr/bin/chfn",
                 "/usr/bin/newgrp", "/usr/bin/gpasswd", "/usr/bin/expiry", "/usr/bin/sudo", "/usr/bin/crontab",
                 "/usr/libexec/breenix/bprefs-helper"] {
        attrs(Path::new(path), 0o4755, 0, 0, false)?;
    }
    for (path, group) in [("/usr/bin/wall", 5), ("/usr/bin/write", 5), ("/usr/bin/at", 1), ("/usr/bin/atq", 1),
                          ("/usr/bin/atrm", 1), ("/usr/bin/batch", 1), ("/usr/sbin/sendmail", 8)] {
        attrs(Path::new(path), 0o2755, 0, group, false)?;
    }
    Ok(())
}
fn run_cleared() -> CaseResult {
    check(!Path::new("/run/layout-stale").exists() && !Path::new("/tmp/layout-stale").exists(), "startup left stale state")
}

fn main() {
    suite_own_namespaces::run_program(std::env::args().skip(1));
    // `ptrace-set-user-id`, `proc-figures`, and `personality` start a copy of this program.
    match std::env::args().nth(1).as_deref() {
        Some("--set-user-id") => suite_ptrace::set_user_id_program(),
        Some("--deep-stack") => suite_proc_needs::deep_stack_program(),
        Some("--mapping-order") => suite_sched_needs::mapping_order_program(),
        _ => {}
    }
    SUITE.run()
}

// ---------------------------------------------------------------------------
// Fixture accounts and system calls.

const UA: u32 = 2001;
const UB: u32 = 2002;
const UW: u32 = 2003;
const UG: u32 = 2100;
const WHEEL: u32 = 10;
const KEEP: u32 = u32::MAX;

#[derive(Clone, Copy)]
struct Account { uid: u32, gid: u32, groups: &'static [u32] }
const A: Account = Account { uid: UA, gid: UA, groups: &[UG] };
const B: Account = Account { uid: UB, gid: UB, groups: &[] };
const W: Account = Account { uid: UW, gid: UW, groups: &[WHEEL] };

/// The exec target the set-ID cases copy (`users_exec.rs`).
const HELPER: &str = "/usr/libexec/breenix/users-exec_test";

#[cfg(target_arch = "x86_64")]
mod nr {
    pub const WRITE: u64 = 1;
    pub const CLOSE: u64 = 3;
    pub const MMAP: u64 = 9;
    pub const MPROTECT: u64 = 10;
    pub const FSYNC: u64 = 74;
    pub const GETPID: u64 = 39;
    pub const SOCKET: u64 = 41;
    pub const BIND: u64 = 49;
    pub const GETSOCKNAME: u64 = 51;
    pub const CLONE: u64 = 56;
    pub const EXECVE: u64 = 59;
    pub const WAIT4: u64 = 61;
    pub const KILL: u64 = 62;
    pub const FTRUNCATE: u64 = 77;
    pub const CHDIR: u64 = 80;
    pub const UMASK: u64 = 95;
    pub const SETUID: u64 = 105;
    pub const SETREUID: u64 = 113;
    pub const GETGROUPS: u64 = 115;
    pub const SETGROUPS: u64 = 116;
    pub const SETRESUID: u64 = 117;
    pub const GETRESUID: u64 = 118;
    pub const SETRESGID: u64 = 119;
    pub const GETRESGID: u64 = 120;
    pub const STATFS: u64 = 137;
    pub const FSTATFS: u64 = 138;
    pub const SETPRIORITY: u64 = 141;
    pub const GETTID: u64 = 186;
    pub const OPENAT: u64 = 257;
    pub const MKDIRAT: u64 = 258;
    pub const MKNODAT: u64 = 259;
    pub const FCHOWNAT: u64 = 260;
    pub const NEWFSTATAT: u64 = 262;
    pub const UNLINKAT: u64 = 263;
    pub const RENAMEAT: u64 = 264;
    pub const LINKAT: u64 = 265;
    pub const SYMLINKAT: u64 = 266;
    pub const READLINKAT: u64 = 267;
    pub const FCHMODAT: u64 = 268;
    pub const UTIMENSAT: u64 = 280;
    pub const FCHMOD: u64 = 91;
}
#[cfg(target_arch = "aarch64")]
mod nr {
    pub const WRITE: u64 = 64;
    pub const CLOSE: u64 = 57;
    pub const MMAP: u64 = 222;
    pub const MPROTECT: u64 = 226;
    pub const FSYNC: u64 = 82;
    pub const GETPID: u64 = 172;
    pub const SOCKET: u64 = 198;
    pub const BIND: u64 = 200;
    pub const GETSOCKNAME: u64 = 204;
    pub const CLONE: u64 = 220;
    pub const EXECVE: u64 = 221;
    pub const WAIT4: u64 = 260;
    pub const KILL: u64 = 129;
    pub const FTRUNCATE: u64 = 46;
    pub const CHDIR: u64 = 49;
    pub const UMASK: u64 = 166;
    pub const SETUID: u64 = 146;
    pub const SETREUID: u64 = 145;
    pub const GETGROUPS: u64 = 158;
    pub const SETGROUPS: u64 = 159;
    pub const SETRESUID: u64 = 147;
    pub const GETRESUID: u64 = 148;
    pub const SETRESGID: u64 = 149;
    pub const GETRESGID: u64 = 150;
    pub const STATFS: u64 = 43;
    pub const FSTATFS: u64 = 44;
    pub const SETPRIORITY: u64 = 140;
    pub const GETTID: u64 = 178;
    pub const OPENAT: u64 = 56;
    pub const MKDIRAT: u64 = 34;
    pub const MKNODAT: u64 = 33;
    pub const FCHOWNAT: u64 = 54;
    pub const NEWFSTATAT: u64 = 79;
    pub const UNLINKAT: u64 = 35;
    pub const RENAMEAT: u64 = 38;
    pub const LINKAT: u64 = 37;
    pub const SYMLINKAT: u64 = 36;
    pub const READLINKAT: u64 = 78;
    pub const FCHMODAT: u64 = 53;
    pub const UTIMENSAT: u64 = 88;
    pub const FCHMOD: u64 = 52;
}
/// Suite-mode test controls, the same number on both architectures.
const TEST_CONTROL: u64 = 415;
const TC_ARM: u64 = 1;
const TC_FIRED: u64 = 3;
/// The kernel's `cred-orphan` point: the armed thread's next credential lookup finds no process.
const CRED_ORPHAN: u32 = 32;

const EPERM: i64 = 1;
const ESRCH: i64 = 3;
const EACCES: i64 = 13;

const AT_FDCWD: u64 = (-100i64) as u64;
const AT_REMOVEDIR: u64 = 0x200;
const O_RDONLY: u64 = 0;
const O_WRONLY: u64 = 1;
const O_RDWR: u64 = 2;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_CLOEXEC: u64 = 0x80000;
const PROT_READ: u64 = 1;
const PROT_WRITE: u64 = 2;
const MAP_SHARED: u64 = 1;
const S_IFCHR: u32 = 0o020000;
/// /dev/null's device number, major 1 minor 3.
const NULL_RDEV: u64 = 0x103;
const CLONE_FS: u64 = 0x200;
const SIGKILL: i32 = 9;
const SIGTERM: i32 = 15;
const SIGCHLD: u64 = 17;
const WNOHANG: i32 = 1;
const PRIO_PROCESS: u64 = 0;
const UTIME_NOW: i64 = (1 << 30) - 1;
const ST_NOSUID: u64 = 2;
const ST_NODEV: u64 = 4;

type Checked = Result<(), String>;

fn sc(n: u64, args: &[u64]) -> i64 {
    let a = |i: usize| args.get(i).copied().unwrap_or(0);
    // SAFETY: the callers keep the buffers their arguments point to alive through the call.
    unsafe { raw::syscall6(n, a(0), a(1), a(2), a(3), a(4), a(5)) as i64 }
}

fn errname(errno: i64) -> String {
    let name = match errno {
        1 => "EPERM", 2 => "ENOENT", 3 => "ESRCH", 5 => "EIO", 9 => "EBADF", 13 => "EACCES", 17 => "EEXIST",
        20 => "ENOTDIR", 22 => "EINVAL", 38 => "ENOSYS", 98 => "EADDRINUSE",
        _ => return format!("errno {errno}"),
    };
    name.to_string()
}

/// A raw return as text: the errno name for an error, else the value.
fn shown(ret: i64) -> String { if ret < 0 { errname(-ret) } else { ret.to_string() } }

/// Succeed when `ret` is not an error; otherwise name the call.
fn ok(what: &str, ret: i64) -> Result<i64, String> {
    if ret < 0 { Err(format!("{what} failed with {}", errname(-ret))) } else { Ok(ret) }
}

/// Succeed when `ret` is the error `errno`.
fn refused(what: &str, ret: i64, errno: i64) -> Checked {
    if ret == -errno { Ok(()) } else { Err(format!("{what}: expected {}, got {}", errname(errno), shown(ret))) }
}

fn want(cond: bool, msg: impl Into<String>) -> Checked { if cond { Ok(()) } else { Err(msg.into()) } }

fn cpath(path: &str) -> CString { CString::new(path).expect("path without NUL") }

fn pid() -> i32 { sc(nr::GETPID, &[]) as i32 }
fn gettid() -> i64 { sc(nr::GETTID, &[]) }
fn kill(pid: i32, sig: i32) -> i64 { sc(nr::KILL, &[pid as i64 as u64, sig as u64]) }
fn umask(mask: u32) -> u32 { sc(nr::UMASK, &[mask as u64]) as u32 }
fn open(path: &str, flags: u64, mode: u32) -> i64 { let c = cpath(path); sc(nr::OPENAT, &[AT_FDCWD, c.as_ptr() as u64, flags, mode as u64]) }
fn close(fd: i64) { if fd >= 0 { sc(nr::CLOSE, &[fd as u64]); } }
/// Open `path` with `flags` and close it again: the open's raw return.
fn try_open(path: &str, flags: u64) -> i64 { let fd = open(path, flags, 0); close(fd); fd.min(0) }
fn mkdir(path: &str, mode: u32) -> i64 { let c = cpath(path); sc(nr::MKDIRAT, &[AT_FDCWD, c.as_ptr() as u64, mode as u64]) }
fn unlink(path: &str) -> i64 { let c = cpath(path); sc(nr::UNLINKAT, &[AT_FDCWD, c.as_ptr() as u64, 0]) }
fn rmdir(path: &str) -> i64 { let c = cpath(path); sc(nr::UNLINKAT, &[AT_FDCWD, c.as_ptr() as u64, AT_REMOVEDIR]) }
fn rename(from: &str, to: &str) -> i64 {
    let (f, t) = (cpath(from), cpath(to));
    sc(nr::RENAMEAT, &[AT_FDCWD, f.as_ptr() as u64, AT_FDCWD, t.as_ptr() as u64])
}
fn link(from: &str, to: &str) -> i64 {
    let (f, t) = (cpath(from), cpath(to));
    sc(nr::LINKAT, &[AT_FDCWD, f.as_ptr() as u64, AT_FDCWD, t.as_ptr() as u64, 0])
}
fn symlink(target: &str, at: &str) -> i64 {
    let (t, a) = (cpath(target), cpath(at));
    sc(nr::SYMLINKAT, &[t.as_ptr() as u64, AT_FDCWD, a.as_ptr() as u64])
}
fn readlink(path: &str) -> Result<String, i64> {
    let c = cpath(path);
    let mut buf = [0u8; 512];
    let r = sc(nr::READLINKAT, &[AT_FDCWD, c.as_ptr() as u64, buf.as_mut_ptr() as u64, buf.len() as u64]);
    if r < 0 { Err(r) } else { Ok(String::from_utf8_lossy(&buf[..r as usize]).into_owned()) }
}
fn chmod(path: &str, mode: u32) -> i64 { let c = cpath(path); sc(nr::FCHMODAT, &[AT_FDCWD, c.as_ptr() as u64, mode as u64, 0]) }
fn chown(path: &str, uid: u32, gid: u32) -> i64 {
    let c = cpath(path);
    sc(nr::FCHOWNAT, &[AT_FDCWD, c.as_ptr() as u64, uid as u64, gid as u64, 0])
}
fn chdir(path: &str) -> i64 { let c = cpath(path); sc(nr::CHDIR, &[c.as_ptr() as u64]) }
fn stat(path: &str) -> Result<libbreenix::fs::Stat, String> {
    let c = cpath(path);
    let mut st = libbreenix::fs::Stat::default();
    let r = sc(nr::NEWFSTATAT, &[AT_FDCWD, c.as_ptr() as u64, &mut st as *mut _ as u64, 0]);
    if r < 0 { Err(format!("stat {path} failed with {}", errname(-r))) } else { Ok(st) }
}
fn mode_of(path: &str) -> Result<u32, String> { stat(path).map(|st| st.st_mode) }
fn write_fd(fd: i64, bytes: &[u8]) -> i64 { sc(nr::WRITE, &[fd as u64, bytes.as_ptr() as u64, bytes.len() as u64]) }
fn setuid(uid: u32) -> i64 { sc(nr::SETUID, &[uid as u64]) }
fn setreuid(real: u32, effective: u32) -> i64 { sc(nr::SETREUID, &[real as u64, effective as u64]) }
fn setresuid(r: u32, e: u32, s: u32) -> i64 { sc(nr::SETRESUID, &[r as u64, e as u64, s as u64]) }
fn setresgid(r: u32, e: u32, s: u32) -> i64 { sc(nr::SETRESGID, &[r as u64, e as u64, s as u64]) }
fn setgroups(list: &[u32]) -> i64 { sc(nr::SETGROUPS, &[list.len() as u64, list.as_ptr() as u64]) }
fn getgroups() -> Result<Vec<u32>, String> {
    let mut list = [0u32; 64];
    let r = sc(nr::GETGROUPS, &[list.len() as u64, list.as_mut_ptr() as u64]);
    if r < 0 { return Err(format!("getgroups failed with {}", errname(-r))); }
    let mut groups = list[..r as usize].to_vec();
    groups.sort_unstable();
    Ok(groups)
}
fn res(n: u64) -> [u32; 3] {
    let mut v = [KEEP; 3];
    sc(n, &[&mut v[0] as *mut u32 as u64, &mut v[1] as *mut u32 as u64, &mut v[2] as *mut u32 as u64]);
    v
}
fn resuid() -> [u32; 3] { res(nr::GETRESUID) }
fn resgid() -> [u32; 3] { res(nr::GETRESGID) }
fn utimens(path: &str, times: Option<[i64; 4]>) -> i64 {
    let c = cpath(path);
    let ptr = times.as_ref().map_or(0, |t| t.as_ptr() as u64);
    sc(nr::UTIMENSAT, &[AT_FDCWD, c.as_ptr() as u64, ptr, 0])
}
/// The flags statvfs reports for the filesystem holding `path` (`f_flags`).
fn statvfs_flags(path: &str) -> Result<u64, String> {
    let c = cpath(path);
    let mut buf = [0u64; 16];
    let r = sc(nr::STATFS, &[c.as_ptr() as u64, buf.as_mut_ptr() as u64]);
    if r < 0 { Err(format!("statfs {path} failed with {}", errname(-r))) } else { Ok(buf[10]) }
}
/// The flags fstatvfs reports for the filesystem holding `path`, through a descriptor
/// opened with `flags`.
fn fstatvfs_flags(path: &str, flags: u64) -> Result<u64, String> {
    let fd = ok(&format!("open {path}"), open(path, flags | O_CLOEXEC, 0))?;
    let mut buf = [0u64; 16];
    let r = sc(nr::FSTATFS, &[fd as u64, buf.as_mut_ptr() as u64]);
    close(fd);
    if r < 0 { Err(format!("fstatfs of {path} failed with {}", errname(-r))) } else { Ok(buf[10]) }
}
fn mknod(path: &str, mode: u32, dev: u64) -> i64 {
    let c = cpath(path);
    sc(nr::MKNODAT, &[AT_FDCWD, c.as_ptr() as u64, mode as u64, dev])
}
/// Map the first page of `path`, shared, through a descriptor opened with `flags`: the
/// address. The mapping stays until the process ends.
fn map_shared(path: &str, flags: u64, prot: u64) -> Result<u64, String> {
    let fd = ok(&format!("open {path}"), open(path, flags | O_CLOEXEC, 0))?;
    let addr = sc(nr::MMAP, &[0, 4096, prot, MAP_SHARED, fd as u64, 0]);
    close(fd);
    ok(&format!("mmap of {path}"), addr).map(|addr| addr as u64)
}
/// Store into the ELF identification's padding (byte 9), which a loader ignores.
fn store_padding(addr: u64) {
    // SAFETY: `addr` is a live, writable mapping of at least one page.
    unsafe { core::ptr::write_volatile((addr as *mut u8).add(9), 0x5a) };
}

/// Become `who` for good: its supplementary groups, then its group IDs, then its user
/// IDs, after which taking user ID 0 back must be refused.
fn become_account(who: Account) -> Checked {
    ok("setgroups", setgroups(who.groups))?;
    ok("setresgid", setresgid(who.gid, who.gid, who.gid))?;
    ok("setresuid", setresuid(who.uid, who.uid, who.uid))?;
    refused("setuid(0) after becoming the account", setuid(0), EPERM)
}

// ---------------------------------------------------------------------------
// Processes a case starts.

/// Read until end of file.
fn read_all(fd: Fd) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 256];
    while let Ok(n) = io::read(fd, &mut buf) {
        if n == 0 { break; }
        out.extend_from_slice(&buf[..n]);
    }
    out
}

/// Wait for `pid`; its wait status.
fn wait(pid: i32) -> Result<i32, String> {
    let mut status = 0;
    ok("waitpid", sc(nr::WAIT4, &[pid as i64 as u64, &mut status as *mut i32 as u64, 0, 0]))?;
    Ok(status)
}

fn status_text(s: i32) -> String {
    if s & 0x7f == 0 { format!("exit {}", (s >> 8) & 0xff) } else { format!("signal {}", s & 0x7f) }
}

/// Fork a child that becomes `who` (when given) and runs `f`, which reports a failure as
/// its message. Passes when the child reports no failure and exits 0.
fn as_account(who: Option<Account>, f: impl FnOnce() -> Checked) -> CaseResult {
    let (r, w) = io::pipe()?;
    match process::fork()? {
        ForkResult::Child => {
            let _ = io::close(r);
            let result = who.map_or(Ok(()), become_account).and_then(|()| f());
            if let Err(msg) = &result {
                let _ = io::write(w, msg.as_bytes());
            }
            process::exit(if result.is_ok() { 0 } else { 1 })
        }
        ForkResult::Parent(child) => {
            let _ = io::close(w);
            let msg = read_all(r);
            let _ = io::close(r);
            let status = wait(child.raw() as i32)?;
            if !msg.is_empty() {
                return fail(String::from_utf8_lossy(&msg).into_owned());
            }
            check(status == 0, &format!("the child ended with {}", status_text(status)))
        }
    }
}

fn as_user(who: Account, f: impl FnOnce() -> Checked) -> CaseResult { as_account(Some(who), f) }

/// A process running as `who` that waits until it is killed or the case ends.
struct Holder { pid: i32, hold: Option<Fd> }

impl Holder {
    fn start(who: Account) -> Result<Holder, CaseError> {
        Holder::start_with(Some(who), || Ok(String::new())).map(|(holder, _)| holder)
    }

    /// `start`, with `setup` run as `who`, or as the caller for None, before the
    /// holder waits; what it returns is passed back, and its failure fails the case.
    fn start_with(who: Option<Account>, setup: impl FnOnce() -> Result<String, String>) -> Result<(Holder, String), CaseError> {
        Self::start_with_cleanup(who, setup, |_| Ok(()))
    }

    /// Run cleanup after the parent closes the hold pipe, before reporting exit.
    fn start_with_cleanup(
        who: Option<Account>,
        setup: impl FnOnce() -> Result<String, String>,
        cleanup: impl FnOnce(&str) -> Checked,
    ) -> Result<(Holder, String), CaseError> {
        let (ready_r, ready_w) = io::pipe()?;
        let (hold_r, hold_w) = io::pipe()?;
        match process::fork()? {
            ForkResult::Child => {
                let _ = io::close(ready_r);
                let _ = io::close(hold_w);
                let result = who.map_or(Ok(()), become_account).and_then(|()| setup());
                let report = match &result {
                    Ok(value) => format!("+{value}"),
                    Err(msg) => format!("-{msg}"),
                };
                let _ = io::write(ready_w, report.as_bytes());
                let _ = io::close(ready_w);
                read_all(hold_r);
                let cleaned = result.and_then(|value| cleanup(&value));
                process::exit(if cleaned.is_ok() { 0 } else { 1 })
            }
            ForkResult::Parent(child) => {
                let _ = io::close(ready_w);
                let _ = io::close(hold_r);
                let report = String::from_utf8_lossy(&read_all(ready_r)).into_owned();
                let _ = io::close(ready_r);
                let holder = Holder { pid: child.raw() as i32, hold: Some(hold_w) };
                match report.strip_prefix('+') {
                    Some(value) => Ok((holder, value.to_string())),
                    None => Err(CaseError::Fail(format!(
                        "the holder as {}: {}",
                        who.map_or("the caller".to_string(), |who| who.uid.to_string()),
                        report.strip_prefix('-').unwrap_or("ended before reporting")
                    ))),
                }
            }
        }
    }

    /// Release the holder and require it to acknowledge successful cleanup.
    fn finish(mut self) -> CaseResult {
        if let Some(hold) = self.hold.take() { io::close(hold)?; }
        let status = wait(self.pid)?;
        self.pid = 0;
        check(status == 0, &format!("holder cleanup ended with {}", status_text(status)))
    }

    /// Whether the holder has not ended.
    fn alive(&self) -> bool {
        let mut status = 0;
        sc(nr::WAIT4, &[self.pid as i64 as u64, &mut status as *mut i32 as u64, WNOHANG as u64, 0]) == 0
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        if let Some(hold) = self.hold.take() { let _ = io::close(hold); }
        if self.pid != 0 {
            kill(self.pid, SIGKILL);
            let _ = wait(self.pid);
        }
    }
}

/// Run `f` in a new thread while the calling thread runs `main`; `f` waits for `go` and
/// returns what it saw.
fn with_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static, main: impl FnOnce()) -> Result<T, String> {
    let (go_tx, go_rx) = mpsc::channel::<()>();
    let handle = std::thread::Builder::new()
        .spawn(move || { let _ = go_rx.recv(); f() })
        .map_err(|e| format!("thread spawn failed: {e}"))?;
    main();
    let _ = go_tx.send(());
    handle.join().map_err(|_| String::from("the thread panicked"))
}

// ---------------------------------------------------------------------------
// Files.

/// A directory for one case's files, removed with what it holds when the case ends.
struct Dir { path: String }

impl Dir {
    /// `/tmp/users-<pid>-<name>`, with `mode`, owned by `owner` and group `group`.
    fn new(name: &str, mode: u32, owner: u32, group: u32) -> Result<Dir, String> {
        Dir::at(&format!("/tmp/users-{}-{name}", pid()), mode, owner, group)
    }

    fn at(path: &str, mode: u32, owner: u32, group: u32) -> Result<Dir, String> {
        ok("mkdir", mkdir(path, 0o700))?;
        let dir = Dir { path: path.to_string() };
        ok("chown", chown(path, owner, group))?;
        ok("chmod", chmod(path, mode))?;
        Ok(dir)
    }

    fn path(&self, name: &str) -> String { format!("{}/{name}", self.path) }

    /// Create `name` holding `data`, owned by `uid`:`gid` with exactly `mode`.
    fn file(&self, name: &str, uid: u32, gid: u32, mode: u32, data: &[u8]) -> Result<String, String> {
        let path = self.path(name);
        make_file(&path, data)?;
        ok("chown", chown(&path, uid, gid))?;
        ok("chmod", chmod(&path, mode))?;
        Ok(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.path); let _ = rmdir(&self.path); }
}

/// Create `path` holding `data` as the caller, with mode 0600.
fn make_file(path: &str, data: &[u8]) -> Checked {
    let fd = ok(&format!("creating {path}"), open(path, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0o600))?;
    let written = write_fd(fd, data);
    close(fd);
    ok("write", written).map(|_| ())
}

/// The part of an ELF64 image a loader reads: up to the end of the furthest segment its
/// program headers name. Copying only this keeps the set-ID cases quick.
fn loadable(mut elf: Vec<u8>) -> Result<Vec<u8>, String> {
    let word = |elf: &[u8], at: usize, len: usize| -> Option<usize> {
        let bytes = elf.get(at..at + len)?;
        Some(bytes.iter().rev().fold(0usize, |v, &b| (v << 8) | b as usize))
    };
    let bad = || format!("{HELPER} is not an ELF64 image this case can read");
    if elf.get(..4) != Some(&b"\x7fELF"[..]) { return Err(bad()); }
    let phoff = word(&elf, 0x20, 8).ok_or_else(bad)?;
    let phentsize = word(&elf, 0x36, 2).ok_or_else(bad)?;
    let phnum = word(&elf, 0x38, 2).ok_or_else(bad)?;
    let mut end = phoff + phentsize * phnum;
    for i in 0..phnum {
        let header = phoff + i * phentsize;
        end = end.max(word(&elf, header + 8, 8).ok_or_else(bad)? + word(&elf, header + 32, 8).ok_or_else(bad)?);
    }
    if end > elf.len() { return Err(bad()); }
    elf.truncate(end);
    elf[0x28..0x30].fill(0);
    elf[0x3c..0x40].fill(0);
    Ok(elf)
}

/// A copy of the helper in `dir`, owned by `uid`:`gid` with `mode`.
fn helper_copy(dir: &Dir, name: &str, uid: u32, gid: u32, mode: u32) -> Result<String, String> {
    let bytes = loadable(std::fs::read(HELPER).map_err(|e| format!("reading {HELPER}: {e}"))?)?;
    dir.file(name, uid, gid, mode, &bytes)
}

/// Exec `path` with `args` in the calling (child) process; FD in `args` is replaced by
/// `report`. Returns only when the exec fails.
fn exec(path: &str, args: &[&str], report: Option<i64>) -> String {
    let path_c = cpath(path);
    let owned: Vec<CString> = args.iter()
        .map(|a| if *a == "FD" { cpath(&report.unwrap_or(-1).to_string()) } else { cpath(a) })
        .collect();
    let mut argv: Vec<*const u8> = owned.iter().map(|c| c.as_ptr() as *const u8).collect();
    argv.push(core::ptr::null());
    let envp: [*const u8; 1] = [core::ptr::null()];
    let r = sc(nr::EXECVE, &[path_c.as_ptr() as u64, argv.as_ptr() as u64, envp.as_ptr() as u64]);
    format!("exec {path} failed with {}", errname(-r))
}

/// Run the helper at `path` in a child: `setup` runs first (become an account, close
/// descriptors), then the exec with `args`, where FD is a pipe the helper reports on.
/// Returns the report as key/value pairs and the helper's wait status.
fn helper_report(
    path: &str,
    args: &[&str],
    setup: impl FnOnce() -> Checked,
) -> Result<(HashMap<String, String>, i32), CaseError> {
    let (r, w) = io::pipe()?;
    let (er, ew) = io::pipe()?;
    match process::fork()? {
        ForkResult::Child => {
            let _ = io::close(r);
            let _ = io::close(er);
            let msg = match setup() {
                Ok(()) => {
                    // The error pipe closes on a successful exec.
                    mark_cloexec(ew.raw() as i64);
                    exec(path, args, Some(w.raw() as i64))
                }
                Err(msg) => msg,
            };
            let _ = io::write(ew, msg.as_bytes());
            process::exit(127)
        }
        ForkResult::Parent(child) => {
            let _ = io::close(w);
            let _ = io::close(ew);
            let failure = read_all(er);
            let out = read_all(r);
            let _ = io::close(er);
            let _ = io::close(r);
            let status = wait(child.raw() as i32)?;
            if !failure.is_empty() {
                return Err(CaseError::Fail(String::from_utf8_lossy(&failure).into_owned()));
            }
            if out.is_empty() && args.contains(&"FD") {
                return Err(CaseError::Fail(format!("{path} {} wrote no report and ended with {}", args[1], status_text(status))));
            }
            let map = String::from_utf8_lossy(&out).lines()
                .filter_map(|line| line.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
                .collect();
            Ok((map, status))
        }
    }
}

fn mark_cloexec(fd: i64) -> i64 {
    #[cfg(target_arch = "x86_64")]
    const FCNTL: u64 = 72;
    #[cfg(target_arch = "aarch64")]
    const FCNTL: u64 = 25;
    sc(FCNTL, &[fd as u64, 2, 1])
}

fn report_is(report: &HashMap<String, String>, key: &str, expected: &str, what: &str) -> Checked {
    match report.get(key) {
        Some(value) if value == expected => Ok(()),
        Some(value) => Err(format!("{what}: {key} is {value}, expected {expected}")),
        None => Err(format!("{what}: the program did not report {key}")),
    }
}

fn ids(uid: [u32; 3]) -> String { format!("{},{},{}", uid[0], uid[1], uid[2]) }

// ---------------------------------------------------------------------------
// credentials

fn ids_after_drop() -> CaseResult {
    as_user(A, || {
        want(resuid() == [UA; 3], format!("user IDs are {:?}, expected {UA} for each", resuid()))?;
        want(resgid() == [UA; 3], format!("group IDs are {:?}, expected {UA} for each", resgid()))?;
        let groups = getgroups()?;
        want(groups == [UG], format!("supplementary groups are {groups:?}, expected [{UG}]"))
    })
}

fn no_regain_root() -> CaseResult {
    as_user(A, || {
        refused("setuid(0)", setuid(0), EPERM)?;
        refused("setreuid(0, 0)", setreuid(0, 0), EPERM)?;
        refused("setreuid(-1, 0)", setreuid(KEEP, 0), EPERM)?;
        refused("setresuid(0, 0, 0)", setresuid(0, 0, 0), EPERM)?;
        refused("setresuid(-1, 0, -1)", setresuid(KEEP, 0, KEEP), EPERM)?;
        refused("setresgid(0, 0, 0)", setresgid(0, 0, 0), EPERM)?;
        want(resuid() == [UA; 3] && resgid() == [UA; 3], "a refused call changed the IDs")
    })
}

fn saved_toggle() -> CaseResult {
    as_account(None, || {
        ok("setgroups", setgroups(&[]))?;
        ok("setresgid", setresgid(UA, UA, UA))?;
        // Real ua, effective and saved ub: what a set-user-ID program owned by ub runs with.
        ok("setresuid", setresuid(UA, UB, UB))?;
        ok("setuid to the real user ID", setuid(UA))?;
        want(resuid() == [UA, UA, UB], format!("after setuid({UA}) the user IDs are {:?}", resuid()))?;
        ok("setuid back to the saved user ID", setuid(UB))?;
        want(resuid() == [UA, UB, UB], format!("after setuid({UB}) the user IDs are {:?}", resuid()))?;
        refused("setuid to an ID it never held", setuid(UW), EPERM)
    })
}

fn setres_rules() -> CaseResult {
    as_account(None, || {
        ok("setgroups", setgroups(&[]))?;
        ok("setresgid", setresgid(UA, UB, UW))?;
        ok("setresuid", setresuid(UA, UB, UW))?;
        ok("setresuid to a permutation of the current IDs", setresuid(UW, UA, UB))?;
        want(resuid() == [UW, UA, UB], format!("user IDs are {:?}, expected [{UW}, {UA}, {UB}]", resuid()))?;
        refused("setresuid to a new effective ID", setresuid(KEEP, 2004, KEEP), EPERM)?;
        refused("setresuid with one new ID among current ones", setresuid(UA, UB, 2004), EPERM)?;
        want(resuid() == [UW, UA, UB], "a refused setresuid changed the user IDs")?;
        ok("setresgid to a permutation of the current IDs", setresgid(UB, UW, UA))?;
        want(resgid() == [UB, UW, UA], format!("group IDs are {:?}, expected [{UB}, {UW}, {UA}]", resgid()))?;
        refused("setresgid to a new group", setresgid(KEEP, UG, KEEP), EPERM)?;
        want(resgid() == [UB, UW, UA], "a refused setresgid changed the group IDs")
    })
}

fn setgroups_user_eperm() -> CaseResult {
    as_user(A, || {
        refused("setgroups([wheel])", setgroups(&[WHEEL]), EPERM)?;
        refused("setgroups(0, NULL)", setgroups(&[]), EPERM)?;
        let groups = getgroups()?;
        want(groups == [UG], format!("groups are {groups:?} after the refusals, expected [{UG}]"))
    })
}

fn threads_share_groups() -> CaseResult {
    as_account(None, || {
        ok("setgroups", setgroups(&[UG]))?;
        let seen = with_thread(|| getgroups(), || { setgroups(&[WHEEL, UG]); })??;
        want(seen == [WHEEL, UG], format!("the other thread sees groups {seen:?}, expected [{WHEEL}, {UG}]"))?;
        // And the other way round: a thread's change reaches the first thread.
        let changed = with_thread(|| setgroups(&[UW]), || {})?;
        ok("setgroups in the second thread", changed)?;
        let groups = getgroups()?;
        want(groups == [UW], format!("the first thread sees groups {groups:?}, expected [{UW}]"))
    })
}

fn test_control(op: u64, arg: &mut [u64; 3]) -> i64 {
    let len = if op == TC_FIRED { 16 } else { 24 };
    sc(TEST_CONTROL, &[op, arg.as_mut_ptr() as u64, len])
}

fn orphan_thread_not_root() -> CaseResult {
    let dir = Dir::new("orphan", 0o755, 0, 0)?;
    // Root may read any file: a 0000 file owned by another user is the check's witness.
    let file = dir.file("secret", UB, UB, 0o000, b"secret")?;
    as_account(None, || {
        ok("open as root before the point is armed", try_open(&file, O_RDONLY))?;
        let mut fired = [CRED_ORPHAN as u64, 0, 0];
        ok("test_control FIRED", test_control(TC_FIRED, &mut fired))?;
        let before = fired[1];
        let mut arm = [CRED_ORPHAN as u64, gettid() as u64, 0];
        ok("test_control ARM cred-orphan", test_control(TC_ARM, &mut arm))?;
        refused("open by a thread whose process lookup fails", try_open(&file, O_RDONLY), ESRCH)?;
        ok("test_control FIRED", test_control(TC_FIRED, &mut fired))?;
        want(fired[1] == before + 1, format!("cred-orphan fired {} times, expected once", fired[1] - before))?;
        ok("open as root once the point has fired", try_open(&file, O_RDONLY)).map(|_| ())
    })
}

// ---------------------------------------------------------------------------
// files

fn other_read_eacces() -> CaseResult {
    let dir = Dir::new("other-read", 0o755, 0, 0)?;
    let file = dir.file("f", UB, UB, 0o600, b"b's")?;
    as_user(B, || ok("the owner's read", try_open(&file, O_RDONLY)).map(|_| ()))?;
    as_user(A, || refused("open for reading", try_open(&file, O_RDONLY), EACCES))
}

fn other_write_eacces() -> CaseResult {
    let dir = Dir::new("other-write", 0o755, 0, 0)?;
    let file = dir.file("f", UB, UB, 0o600, b"b's")?;
    as_user(B, || ok("the owner's write", try_open(&file, O_WRONLY)).map(|_| ()))?;
    as_user(A, || refused("open for writing", try_open(&file, O_WRONLY), EACCES))
}

fn group_member() -> CaseResult {
    let dir = Dir::new("group-member", 0o755, 0, 0)?;
    // ua's own group: the effective group ID selects the group class.
    let file = dir.file("f", UB, UA, 0o640, b"group")?;
    as_user(A, || {
        ok("open for reading as a member of the file's group", try_open(&file, O_RDONLY))?;
        refused("open for writing as a member of the file's group", try_open(&file, O_WRONLY), EACCES)
    })
}

fn group_nonmember() -> CaseResult {
    let dir = Dir::new("group-nonmember", 0o755, 0, 0)?;
    let file = dir.file("f", UB, UA, 0o640, b"group")?;
    as_user(W, || refused("open for reading outside the file's group", try_open(&file, O_RDONLY), EACCES))?;
    as_user(A, || ok("open for reading inside the file's group", try_open(&file, O_RDONLY)).map(|_| ()))
}

fn supplementary_access() -> CaseResult {
    let dir = Dir::new("supplementary", 0o755, 0, 0)?;
    let file = dir.file("f", UB, UG, 0o640, b"group")?;
    as_user(A, || ok("open for reading through supplementary group ug", try_open(&file, O_RDONLY)).map(|_| ()))?;
    as_user(W, || refused("open for reading without group ug", try_open(&file, O_RDONLY), EACCES))
}

fn root_exec_needs_x() -> CaseResult {
    let dir = Dir::new("root-exec", 0o755, 0, 0)?;
    let program = helper_copy(&dir, "p", 0, 0, 0o644)?;
    as_account(None, || {
        let msg = exec(&program, &["p", "ran"], None);
        want(msg.contains("EACCES"), format!("root's exec of a 0644 file: {msg}"))
    })?;
    ok("chmod", chmod(&program, 0o614))?;
    let (_, status) = helper_report(&program, &["p", "ran"], || Ok(()))?;
    check(status == 77 << 8, &format!("root's exec of a file with group execute only ended with {}", status_text(status)))
}

fn search_denied() -> CaseResult {
    let dir = Dir::new("search", 0o755, 0, 0)?;
    let inner = dir.path("inner");
    ok("mkdir", mkdir(&inner, 0o755))?;
    let file = format!("{inner}/f");
    make_file(&file, b"x")?;
    ok("chmod", chmod(&file, 0o644))?;
    // Read and write but no search for others.
    ok("chmod", chmod(&inner, 0o776))?;
    as_user(A, || {
        refused("open through a directory without search permission", try_open(&file, O_RDONLY), EACCES)?;
        refused("chdir into it", chdir(&inner), EACCES)
    })?;
    ok("chmod", chmod(&inner, 0o777))?;
    as_user(A, || ok("open once the directory may be searched", try_open(&file, O_RDONLY)).map(|_| ()))
}

fn create_owner() -> CaseResult {
    let dir = Dir::new("create", 0o777, 0, 0)?;
    let file = dir.path("mine");
    as_user(A, || {
        umask(0o022);
        let fd = ok("create", open(&file, O_CREAT | O_EXCL | O_WRONLY, 0o666))?;
        close(fd);
        let st = stat(&file)?;
        want((st.st_uid, st.st_gid) == (UA, UA), format!("the new file is {}:{}, expected {UA}:{UA}", st.st_uid, st.st_gid))?;
        want(st.st_mode & 0o7777 == 0o644, format!("the new file's mode is {:o}, expected 644", st.st_mode & 0o7777))
    })
}

fn sgid_dir_group() -> CaseResult {
    let dir = Dir::new("sgid", 0o2777, 0, UG)?;
    let (file, sub) = (dir.path("f"), dir.path("d"));
    as_user(B, || {
        umask(0);
        make_file(&file, b"x")?;
        ok("mkdir", mkdir(&sub, 0o755))?;
        let st = stat(&file)?;
        want(st.st_gid == UG, format!("the new file's group is {}, expected the directory's {UG}", st.st_gid))?;
        let st = stat(&sub)?;
        want(st.st_gid == UG, format!("the new directory's group is {}, expected {UG}", st.st_gid))?;
        want(st.st_mode & 0o2000 != 0, format!("the new directory's mode is {:o}, without set-group-ID", st.st_mode & 0o7777))
    })
}

fn chmod_not_owner() -> CaseResult {
    let dir = Dir::new("chmod", 0o755, 0, 0)?;
    let file = dir.file("f", UB, UB, 0o644, b"x")?;
    as_user(A, || refused("chmod of ub's file", chmod(&file, 0o666), EPERM))?;
    check(mode_of(&file)? & 0o7777 == 0o644, "a refused chmod changed the mode")?;
    as_user(B, || ok("chmod by the owner", chmod(&file, 0o600)).map(|_| ()))
}

fn chown_giveaway() -> CaseResult {
    let dir = Dir::new("chown", 0o755, 0, 0)?;
    let file = dir.file("f", UA, UA, 0o644, b"x")?;
    as_user(A, || refused("chown of ua's own file to ub", chown(&file, UB, KEEP), EPERM))?;
    check(stat(&file)?.st_uid == UA, "a refused chown changed the owner")
}

fn chgrp_nonmember() -> CaseResult {
    let dir = Dir::new("chgrp", 0o755, 0, 0)?;
    let file = dir.file("f", UA, UA, 0o644, b"x")?;
    as_user(A, || {
        refused("chgrp to a group ua is not in", chown(&file, KEEP, UB), EPERM)?;
        ok("chgrp to ua's supplementary group", chown(&file, KEEP, UG))?;
        want(stat(&file)?.st_gid == UG, "chgrp to ua's group did not take")
    })
}

fn write_clears_setid() -> CaseResult {
    let dir = Dir::new("setid-write", 0o755, 0, 0)?;
    let written = dir.file("w", UB, UB, 0o6777, b"x")?;
    let truncated = dir.file("t", UB, UB, 0o6777, b"x")?;
    as_user(A, || {
        let fd = ok("open for writing", open(&written, O_WRONLY, 0))?;
        let n = write_fd(fd, b"y");
        close(fd);
        ok("write", n)?;
        let fd = ok("open for writing", open(&truncated, O_WRONLY, 0))?;
        let r = sc(nr::FTRUNCATE, &[fd as u64, 0]);
        close(fd);
        ok("ftruncate", r).map(|_| ())
    })?;
    for (path, what) in [(&written, "write"), (&truncated, "truncate")] {
        let mode = mode_of(path)? & 0o7777;
        check(mode == 0o777, &format!("after ua's {what} the mode is {mode:o}, expected 777"))?;
    }
    Ok(())
}

fn mmap_clears_setid() -> CaseResult {
    fn unmap(addr: u64) -> Checked {
        ok("munmap of shared file", sc(libbreenix::syscall::nr::MUNMAP, &[addr, 4096])).map(|_| ())
    }
    fn unmap_report(value: &str) -> Checked {
        unmap(value.parse().map_err(|_| String::from("invalid mapped address"))?)
    }
    let dir = Dir::new("setid-mmap", 0o755, 0, 0)?;
    // A root-owned set-ID program, mode 6777, that ua may write.
    let program = helper_copy(&dir, "p", 0, 0, 0o6777)?;
    let setid_mode = |what: &str| -> Checked {
        let mode = mode_of(&program)? & 0o7777;
        want(mode == 0o6777, format!("{what}: the mode is {mode:o}, expected 6777"))
    };
    let cleared = |what: &str| -> Checked {
        let mode = mode_of(&program)? & 0o7777;
        want(mode == 0o777, format!("{what}: the mode is {mode:o}, expected 777"))
    };
    // Root sets the bits again once earlier stores are on disk, whose writeback would
    // otherwise clear them under the next check.
    let reset = || -> Checked {
        let fd = ok("open as root", open(&program, O_RDONLY | O_CLOEXEC, 0))?;
        let synced = sc(nr::FSYNC, &[fd as u64]);
        close(fd);
        ok("fsync as root", synced)?;
        ok("chmod 6777 as root", chmod(&program, 0o6777)).map(|_| ())
    };
    as_user(A, || {
        let addr = map_shared(&program, O_RDONLY, PROT_READ)?;
        setid_mode("after ua's read-only shared mapping")?;
        unmap(addr)?;
        let addr = map_shared(&program, O_RDONLY, PROT_READ)?;
        refused("mprotect(PROT_WRITE) of a mapping opened read-only", sc(nr::MPROTECT, &[addr, 4096, PROT_READ | PROT_WRITE]), EACCES)?;
        setid_mode("after ua's refused mprotect")?;
        unmap(addr)?;
        let addr = map_shared(&program, O_RDWR, PROT_WRITE | PROT_READ)?;
        cleared("after ua's shared writable mapping")?;
        store_padding(addr);
        cleared("after ua's store through the mapping")?;
        unmap(addr)
    })?;
    reset()?;
    as_user(A, || {
        let addr = map_shared(&program, O_RDWR, PROT_READ)?;
        setid_mode("after ua's read-only mapping of a writable descriptor")?;
        ok("mprotect(PROT_WRITE)", sc(nr::MPROTECT, &[addr, 4096, PROT_READ | PROT_WRITE]))?;
        cleared("after ua's mprotect to PROT_WRITE")?;
        unmap(addr)
    })?;
    reset()?;
    // ua's stores wait for writeback while root sets the bits again: exec of the file
    // must confer no identity, as the stores' writeback will clear the bits.
    let (writer, _) = Holder::start_with_cleanup(Some(A), || {
        let addr = map_shared(&program, O_RDWR, PROT_READ | PROT_WRITE)?;
        store_padding(addr);
        Ok(addr.to_string())
    }, unmap_report)?;
    ok("chmod 6777 as root", chmod(&program, 0o6777))?;
    let (report, _) = helper_report(&program, &["p", "ids", "FD"], || become_account(B))?;
    report_is(&report, "resuid", &ids([UB; 3]), "a set-user-ID program with mapped stores pending")?;
    report_is(&report, "resgid", &ids([UB; 3]), "a set-group-ID program with mapped stores pending")?;
    writer.finish()?;
    // These mappings are explicitly unmapped before the final positive check:
    // wait4 alone need not finish the deferred page-table/binding retirement.
    // No first write fault has occurred when root restores the bits. Exec must
    // already decline privilege: a first fault can change the ELF during its
    // copy without taking the filesystem guard. Include a read-only binding
    // that can gain PROT_WRITE by mprotect while exec holds that guard.
    for prot in [PROT_READ | PROT_WRITE, PROT_READ] {
        reset()?;
        let (writer, _) = Holder::start_with_cleanup(Some(A), || {
            map_shared(&program, O_RDWR, prot).map(|addr| addr.to_string())
        }, unmap_report)?;
        ok("chmod 6777 over a clean mapping as root", chmod(&program, 0o6777))?;
        let (report, _) = helper_report(&program, &["p", "ids", "FD"], || become_account(B))?;
        report_is(&report, "resuid", &ids([UB; 3]), "a set-ID program with a clean shared write-capable mapping")?;
        report_is(&report, "resgid", &ids([UB; 3]), "a set-ID program with a clean shared write-capable mapping")?;
        writer.finish()?;
    }
    reset()?;
    let (report, _) = helper_report(&program, &["p", "ids", "FD"], || become_account(B))?;
    report_is(&report, "resuid", &ids([UB, 0, 0]), "the program after the shared writer unmapped")?;
    report_is(&report, "resgid", &ids([UB, 0, 0]), "the program after the shared writer unmapped").map_err(CaseError::from)
}

fn utimes_nonowner() -> CaseResult {
    let dir = Dir::new("utimes", 0o755, 0, 0)?;
    let writable = dir.file("w", UB, UB, 0o666, b"x")?;
    let readonly = dir.file("r", UB, UB, 0o644, b"x")?;
    as_user(A, || {
        refused("explicit times on ub's writable file", utimens(&writable, Some([1000, 0, 2000, 0])), EPERM)?;
        refused("now and an explicit time on ub's writable file", utimens(&writable, Some([0, UTIME_NOW, 2000, 0])), EPERM)?;
        ok("both times now on ub's writable file", utimens(&writable, None))?;
        ok("both UTIME_NOW on ub's writable file", utimens(&writable, Some([0, UTIME_NOW, 0, UTIME_NOW])))?;
        refused("both times now on ub's read-only file", utimens(&readonly, None), EACCES)
    })?;
    as_user(B, || ok("explicit times by the owner", utimens(&readonly, Some([1000, 0, 2000, 0]))).map(|_| ()))
}

// ---------------------------------------------------------------------------
// sticky

fn tmp_1777() -> CaseResult {
    let st = stat("/tmp")?;
    check(st.st_mode == 0o041777, &format!("/tmp's mode is {:o}, expected 41777", st.st_mode))?;
    check((st.st_uid, st.st_gid) == (0, 0), &format!("/tmp is {}:{}, expected 0:0", st.st_uid, st.st_gid))
}

/// A root-owned sticky world-writable directory with a file `b` that ub made.
fn sticky_with_b(name: &str) -> Result<(Dir, String), CaseError> {
    let dir = Dir::new(name, 0o1777, 0, 0)?;
    let file = dir.path("b");
    as_user(B, || make_file(&file, b"b's"))?;
    Ok((dir, file))
}

fn sticky_unlink() -> CaseResult {
    let (dir, file) = sticky_with_b("sticky-unlink")?;
    as_user(A, || refused("unlink of ub's file", unlink(&file), EPERM))?;
    stat(&file)?;
    // Without the sticky bit the same unlink is allowed: the bit is what refuses it.
    ok("chmod", chmod(&dir.path, 0o777))?;
    as_user(A, || ok("unlink without the sticky bit", unlink(&file)).map(|_| ()))
}

fn sticky_rename() -> CaseResult {
    let (dir, file) = sticky_with_b("sticky-rename")?;
    let to = dir.path("taken");
    as_user(A, || refused("rename of ub's file", rename(&file, &to), EPERM))?;
    stat(&file)?;
    as_user(B, || ok("rename by the file's owner", rename(&file, &to)).map(|_| ()))
}

fn sticky_replace() -> CaseResult {
    let (dir, file) = sticky_with_b("sticky-replace")?;
    let mine = dir.path("a");
    as_user(A, || {
        make_file(&mine, b"a's")?;
        refused("rename over ub's file", rename(&mine, &file), EPERM)
    })?;
    check(stat(&file)?.st_uid == UB, "ub's file was replaced")
}

fn sticky_dir_owner() -> CaseResult {
    let dir = Dir::new("sticky-owner", 0o1777, UW, UW)?;
    let file = dir.path("b");
    as_user(B, || make_file(&file, b"b's"))?;
    as_user(A, || refused("unlink by a third user", unlink(&file), EPERM))?;
    as_user(W, || ok("unlink by the directory's owner", unlink(&file)).map(|_| ()))
}

fn sticky_symlink() -> CaseResult {
    let dir = Dir::new("sticky-link", 0o1777, 0, 0)?;
    let target = dir.file("target", 0, 0, 0o644, b"target")?;
    let link_path = dir.path("link");
    as_user(B, || ok("symlink", symlink(&target, &link_path)).map(|_| ()))?;
    as_user(A, || refused("open through ub's link", try_open(&link_path, O_RDONLY), EACCES))?;
    as_account(None, || refused("open through ub's link as root", try_open(&link_path, O_RDONLY), EACCES))?;
    as_user(B, || ok("open through the link by its owner", try_open(&link_path, O_RDONLY)).map(|_| ()))?;
    as_user(A, || ok("open of the target by name", try_open(&target, O_RDONLY)).map(|_| ()))
}

fn sticky_hardlink() -> CaseResult {
    let dir = Dir::new("sticky-hardlink", 0o1777, 0, 0)?;
    let private = dir.file("private", UB, UB, 0o600, b"b's")?;
    let shared = dir.file("shared", UB, UB, 0o666, b"b's")?;
    let (mine, also) = (dir.path("mine"), dir.path("also"));
    as_user(A, || {
        refused("link to ub's 0600 file", link(&private, &mine), EPERM)?;
        ok("link to ub's 0666 file, which ua may read and write", link(&shared, &also)).map(|_| ())
    })
}

// ---------------------------------------------------------------------------
// setid-exec

fn setuid_euid() -> CaseResult {
    let dir = Dir::new("setuid", 0o755, 0, 0)?;
    let program = helper_copy(&dir, "p", UB, UB, 0o4755)?;
    let (report, _) = helper_report(&program, &["p", "ids", "FD"], || become_account(A))?;
    report_is(&report, "resuid", &ids([UA, UB, UB]), "a set-user-ID program owned by ub run by ua")?;
    report_is(&report, "resgid", &ids([UA; 3]), "a set-user-ID program owned by ub run by ua").map_err(CaseError::from)
}

fn setuid_saved() -> CaseResult {
    let dir = Dir::new("setuid-saved", 0o755, 0, 0)?;
    let program = helper_copy(&dir, "p", UB, UB, 0o4755)?;
    let (report, status) = helper_report(&program, &["p", "saved", "FD"], || become_account(A))?;
    report_is(&report, "resuid", &ids([UA, UB, UB]), "the set-user-ID program")?;
    let step = match (status >> 8) & 0xff {
        0 if status & 0x7f == 0 => return Ok(()),
        10 => "setuid to the real user ID failed",
        11 => "setuid to the real user ID left the effective ID unchanged",
        12 => "setuid back to the saved user ID failed",
        13 => "setuid back to the saved user ID left the effective ID unchanged",
        _ => return fail(format!("the set-user-ID program ended with {}", status_text(status))),
    };
    fail(step)
}

fn setgid_egid() -> CaseResult {
    let dir = Dir::new("setgid", 0o755, 0, 0)?;
    let program = helper_copy(&dir, "p", UB, UG, 0o2755)?;
    let (report, _) = helper_report(&program, &["p", "ids", "FD"], || become_account(B))?;
    report_is(&report, "resgid", &ids([UB, UG, UG]), "a set-group-ID program of group ug run by ub")?;
    report_is(&report, "resuid", &ids([UB; 3]), "a set-group-ID program run by ub").map_err(CaseError::from)
}

fn setgid_no_gx() -> CaseResult {
    let dir = Dir::new("setgid-nogx", 0o755, 0, 0)?;
    let program = helper_copy(&dir, "p", UA, UG, 0o2745)?;
    let (report, _) = helper_report(&program, &["p", "ids", "FD"], || become_account(B))?;
    report_is(&report, "resgid", &ids([UB; 3]), "a set-group-ID program without group execute").map_err(CaseError::from)
}

fn nosuid_home() -> CaseResult {
    let flags = statvfs_flags("/home")?;
    check(flags & (ST_NOSUID | ST_NODEV) == ST_NOSUID | ST_NODEV,
        &format!("statvfs(/home) flags are {flags:#x}, without ST_NOSUID and ST_NODEV"))?;
    let fd_flags = fstatvfs_flags("/home", O_RDONLY)?;
    check(fd_flags == flags, &format!("fstatvfs of a descriptor for /home reports {fd_flags:#x}, statvfs {flags:#x}"))?;
    let mounts = std::fs::read_to_string("/proc/mounts").map_err(|e| format!("reading /proc/mounts: {e}"))?;
    let home = mounts.lines().find(|line| line.split_whitespace().nth(1) == Some("/home"));
    check(home.is_some_and(|line| {
        let options: Vec<&str> = line.split_whitespace().nth(3).unwrap_or("").split(',').collect();
        options.contains(&"nosuid") && options.contains(&"nodev")
    }), &format!("/proc/mounts shows /home as {home:?}"))?;
    let dir = Dir::at(&format!("/home/users-{}", pid()), 0o755, 0, 0)?;
    let program = helper_copy(&dir, "p", UB, UB, 0o6755)?;
    let file_flags = fstatvfs_flags(&program, O_RDONLY)?;
    check(file_flags == flags, &format!("fstatvfs of a file under /home reports {file_flags:#x}, statvfs {flags:#x}"))?;
    let (report, _) = helper_report(&program, &["p", "ids", "FD"], || become_account(A))?;
    report_is(&report, "resuid", &ids([UA; 3]), "a set-user-ID program under /home")?;
    report_is(&report, "resgid", &ids([UA; 3]), "a set-group-ID program under /home")?;
    report_is(&report, "secure", "0", "a set-ID program under /home").map_err(CaseError::from)
}

fn shared_fs_no_gain() -> CaseResult {
    let dir = Dir::new("shared-fs", 0o755, 0, 0)?;
    let program = helper_copy(&dir, "p", UB, UB, 0o4755)?;
    // The sharer reads this pipe until its two write ends are gone: the case's, and the
    // exec'd program's, which ends when the program does.
    let (hold_r, hold_w) = io::pipe()?;
    let result = helper_report(&program, &["p", "ids", "FD"], || {
        become_account(A)?;
        // A second process sharing the working directory, as clone(CLONE_FS) makes it,
        // that outlives the exec.
        let r = sc(nr::CLONE, &[CLONE_FS | SIGCHLD, 0, 0, 0, 0]);
        if r == 0 {
            // Keep only the hold pipe, so the case's report pipes end with the exec'd program.
            for fd in 0..64 {
                if fd != hold_r.raw() as i64 { close(fd); }
            }
            read_all(hold_r);
            process::exit(0);
        }
        ok("clone(CLONE_FS)", r).map(|_| ())
    });
    let _ = io::close(hold_w);
    let _ = io::close(hold_r);
    let (report, _) = result?;
    report_is(&report, "resuid", &ids([UA; 3]), "a set-user-ID exec while another process shares the working directory")
        .map_err(CaseError::from)
}

fn at_secure() -> CaseResult {
    let dir = Dir::new("at-secure", 0o755, 0, 0)?;
    let setuid = helper_copy(&dir, "s", UB, UB, 0o4755)?;
    let plain = helper_copy(&dir, "p", UB, UB, 0o755)?;
    let (report, _) = helper_report(&plain, &["p", "ids", "FD"], || become_account(A))?;
    report_is(&report, "secure", "0", "an ordinary program")?;
    let (report, _) = helper_report(&setuid, &["s", "ids", "FD"], || become_account(A))?;
    report_is(&report, "secure", "1", "a set-user-ID program").map_err(CaseError::from)
}

fn closed_stdio() -> CaseResult {
    let dir = Dir::new("stdio", 0o755, 0, 0)?;
    let program = helper_copy(&dir, "p", UB, UB, 0o4755)?;
    let close_stdio = || {
        become_account(A)?;
        for fd in 0..3 { close(fd); }
        Ok(())
    };
    let (report, _) = helper_report(&program, &["p", "ids", "FD"], close_stdio)?;
    report_is(&report, "resuid", &ids([UA, UB, UB]), "the set-user-ID program")?;
    for fd in ["fd0", "fd1", "fd2"] {
        report_is(&report, fd, "null", "a set-ID program started with descriptors 0 to 2 closed")?;
    }
    // An ordinary program keeps them closed: the kernel opens them only for a set-ID exec.
    let plain = helper_copy(&dir, "o", UB, UB, 0o755)?;
    let (report, _) = helper_report(&plain, &["o", "ids", "FD"], close_stdio)?;
    report_is(&report, "fd1", "closed", "an ordinary program started with descriptor 1 closed").map_err(CaseError::from)
}

// ---------------------------------------------------------------------------
// signals

fn kill_other() -> CaseResult {
    let target = Holder::start(B)?;
    let pid = target.pid;
    as_user(A, || refused("kill(SIGTERM) of ub's process", kill(pid, SIGTERM), EPERM))?;
    check(target.alive(), "ub's process ended after the refused kill")
}

fn kill_probe() -> CaseResult {
    let target = Holder::start(B)?;
    let pid = target.pid;
    as_user(A, || refused("kill(pid, 0) of ub's process", kill(pid, 0), EPERM))?;
    as_user(B, || ok("kill(pid, 0) by its owner", kill(pid, 0)).map(|_| ()))
}

fn kill_setuid_child() -> CaseResult {
    let dir = Dir::new("kill-setuid", 0o755, 0, 0)?;
    let program = helper_copy(&dir, "p", UB, UB, 0o4755)?;
    as_user(A, || {
        let (ready_r, ready_w) = io::pipe().map_err(|e| e.to_string())?;
        let (hold_r, hold_w) = io::pipe().map_err(|e| e.to_string())?;
        let child = match process::fork().map_err(|e| e.to_string())? {
            ForkResult::Child => {
                let _ = io::close(ready_r);
                let _ = io::close(hold_w);
                let ready = ready_w.raw().to_string();
                let hold = hold_r.raw().to_string();
                exec(&program, &["p", "hold", &ready, &hold], None);
                process::exit(127)
            }
            ForkResult::Parent(child) => child.raw() as i32,
        };
        let _ = io::close(ready_w);
        let _ = io::close(hold_r);
        let report = String::from_utf8_lossy(&read_all(ready_r)).into_owned();
        let _ = io::close(ready_r);
        let sent = kill(child, SIGTERM);
        let _ = io::close(hold_w);
        let status = wait(child)?;
        want(report.lines().any(|l| l == format!("resuid={}", ids([UA, UB, UB]))),
            format!("the set-user-ID child did not report running as ub: {report:?}"))?;
        ok("kill of the set-user-ID child ua started", sent)?;
        want(status & 0x7f == SIGTERM, format!("the child ended with {}, expected signal {SIGTERM}", status_text(status)))
    })
}

fn root_kills_any() -> CaseResult {
    let target = Holder::start(B)?;
    let pid = target.pid;
    ok("kill(SIGKILL) as root", kill(pid, SIGKILL))?;
    let status = wait(pid)?;
    core::mem::forget(target);
    check(status & 0x7f == SIGKILL, &format!("ub's process ended with {}, expected signal {SIGKILL}", status_text(status)))
}

fn renice_other() -> CaseResult {
    let target = Holder::start(B)?;
    let pid = target.pid;
    as_user(A, || refused("setpriority of ub's process", sc(nr::SETPRIORITY, &[PRIO_PROCESS, pid as u64, 5]), EPERM))?;
    as_user(B, || ok("setpriority by its owner", sc(nr::SETPRIORITY, &[PRIO_PROCESS, pid as u64, 5])).map(|_| ()))
}

// ---------------------------------------------------------------------------
// proc-dev

#[path = "proc_fd_case.rs"]
mod proc_fd_case;

fn proc_fd_other() -> CaseResult {
    proc_fd_case::second_user()?;
    proc_fd_case::device_access()?;
    proc_fd_case::names()?;
    proc_fd_case::program()?;
    let (reader, writer) = io::pipe()?;
    let inherited = format!("/proc/self/fd/{}", reader.raw());
    let result = as_user(B, || {
        readlink(&inherited).map_err(|e| format!("inspect inherited pipe: {e}"))?;
        refused("reopen root pipe", try_open(&inherited, O_RDONLY), EACCES)
    });
    let _ = io::close(reader);
    let _ = io::close(writer);
    result?;
    let null = ok("open null", open("/dev/null", O_RDWR, 0))?;
    let link = format!("/proc/self/fd/{null}");
    ok("narrow to read", try_open(&link, O_RDONLY))?;
    ok("narrow to write", try_open(&link, O_WRONLY))?;
    close(null);
    let report = ok("open meminfo", open("/proc/meminfo", O_RDONLY, 0))?;
    let bytes = std::fs::read(format!("/proc/self/fd/{report}")).map_err(|e| e.to_string())?;
    check(bytes.starts_with(b"MemTotal:"), "reopened meminfo")?;
    close(report);
    // proc_pid_fd(5). A replacement at the same name must not be opened.
    let dir = Dir::new("proc-fd", 0o700, 0, 0)?;
    let path = dir.file("held", 0, 0, 0o600, b"original")?;
    let held = ok("open held file", open(&path, O_RDONLY, 0))?;
    let rotated = dir.path("rotated");
    ok("rotate held file", rename(&path, &rotated))?;
    let link = format!("/proc/self/fd/{held}");
    check(readlink(&link).ok().as_ref() == Some(&rotated), "renamed fd link")?;
    ok("restore held name", rename(&rotated, &path))?;
    ok("unlink held file", unlink(&path))?;
    make_file(&path, b"replacement")?;
    check(readlink(&link).ok() == Some(format!("{path} (deleted)")), "deleted fd link")?;
    let bytes = std::fs::read(&link).map_err(|e| e.to_string())?;
    check(bytes == b"original", "reopened a replacement")?;
    close(held);
    let socket = ok("create socket", sc(nr::SOCKET, &[2, 1, 0]))?;
    refused("reopen socket", try_open(&format!("/proc/self/fd/{socket}"), O_RDONLY), 6)?;
    close(socket);
    let (target, fd) = Holder::start_with(Some(B), || {
        ok("hold a readable file", open("/etc/passwd", O_RDONLY, 0)).map(|n| n.to_string())
    })?;
    as_user(A, || {
        for leaf in ["fd", "fdinfo", &format!("fd/{fd}"), &format!("fdinfo/{fd}"), "cwd", "root", "maps", "smaps", "io"] {
            let path = format!("/proc/{}/{leaf}", target.pid);
            refused(&path, try_open(&path, O_RDONLY), EACCES)?;
            if leaf.starts_with("fd/") || matches!(leaf, "cwd" | "root") {
                match readlink(&path) {
                    Err(e) => refused(&path, e, EACCES)?,
                    Ok(_) => return Err(format!("readlink disclosed {path}")),
                }
            }
        }
        for leaf in ["comm", "limits", "statm"] {
            let path = format!("/proc/{}/{leaf}", target.pid);
            ok(&path, try_open(&path, O_RDONLY))?;
        }
        Ok(())
    })
}

fn proc_environ_other() -> CaseResult {
    let target = Holder::start(B)?;
    as_user(B, || {
        let path = format!("/proc/{}/environ", target.pid);
        refused("peer after ID drop without exec", try_open(&path, O_RDONLY), EACCES)
    })?;
    as_user(A, || {
        let path = format!("/proc/{}/environ", target.pid);
        refused(&path, try_open(&path, O_RDONLY), EACCES)?;
        ok("own initial environment", try_open("/proc/self/environ", O_RDONLY)).map(|_| ())
    })
}

/// prctl(2)'s "dumpable": a user may look into their own processes, but not into
/// one that asked not to be looked into, whose files are root's meanwhile.
fn proc_dumpable() -> CaseResult {
    use libbreenix::syscall::nr::PRCTL;
    const EINVAL: i64 = 22;
    const GET: u64 = 3;
    const SET: u64 = 4;
    const PRIVATE: [&str; 10] = ["environ", "auxv", "maps", "smaps", "io", "fd", "fdinfo", "exe", "cwd", "root"];
    as_user(B, || {
        let get = || sc(PRCTL, &[GET]);
        want(get() == 0, "a change of effective IDs leaves the process dumpable")?;
        for value in [2, u64::MAX, 1 << 32] {
            refused("PR_SET_DUMPABLE of another value", sc(PRCTL, &[SET, value]), EINVAL)?;
        }
        for (value, owner) in [(1, B.uid), (0, 0)] {
            ok("PR_SET_DUMPABLE", sc(PRCTL, &[SET, value]))?;
            want(get() == value as i64, "PR_GET_DUMPABLE does not read back what was set")?;
            // The child has its parent's setting.
            let (target, _) = Holder::start_with(None, || Ok(String::new())).map_err(|e| match e {
                CaseError::Fail(m) | CaseError::Skip(m) => m,
            })?;
            for leaf in PRIVATE {
                let path = format!("/proc/{}/{leaf}", target.pid);
                let opened = try_open(&path, O_RDONLY);
                if value == 1 { ok(&path, opened).map(|_| ())? } else { refused(&path, opened, EACCES)? }
            }
            for (leaf, uid) in [("status", owner), ("stat", owner), ("environ", owner), ("", B.uid), ("fdinfo", B.uid)] {
                let path = format!("/proc/{}/{leaf}", target.pid);
                want(stat(&path)?.st_uid == uid, format!("{path} belongs to another user than {uid}"))?;
            }
            for leaf in ["status", "stat", "cmdline", "comm"] {
                let path = format!("/proc/{}/{leaf}", target.pid);
                ok(&path, try_open(&path, O_RDONLY))?;
            }
        }
        Ok(())
    })
}

/// Where /proc/<pid>/stat says the arguments and the environment start and end.
fn string_fields(pid: &str) -> Result<[usize; 4], String> {
    let line = std::fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|e| format!("reading stat failed: {e}"))?;
    let fields: Vec<usize> = line.rsplit(')').next().unwrap_or("").split_whitespace().skip(45).take(4).filter_map(|f| f.parse().ok()).collect();
    fields.try_into().map_err(|_| format!("no fields 48 to 51 in {line}"))
}

/// A program shows a title by writing over its arguments, which /proc tells it
/// the place of, and over the environment behind them when the title is longer.
fn proc_title() -> CaseResult {
    let (target, title) = Holder::start_with(None, || {
        let [start, end, more, last] = string_fields("self")?;
        want(start != 0 && start < end && end == more && more <= last, format!("the areas are {start:#x} {end:#x} {more:#x} {last:#x}"))?;
        let len = end - start + (last - more).min(8);
        // SAFETY: the kernel put these strings on this process's own stack, and
        // the child reads none of them again.
        let strings = unsafe { std::slice::from_raw_parts_mut(start as *mut u8, len) };
        strings.fill(b't');
        strings[len - 1] = 0;
        Ok("t".repeat(len - 1))
    })?;
    let shown = std::fs::read(format!("/proc/{}/cmdline", target.pid)).map_err(|e| format!("reading cmdline failed: {e}"))?;
    check(shown == [title.as_bytes(), &[0]].concat(), &format!("cmdline is {:?}, not the title {title:?}", String::from_utf8_lossy(&shown)))?;
    let pid = target.pid.to_string();
    as_user(A, || want(string_fields(&pid)? == [0; 4], "another user sees where the strings are"))
}

fn proc_exe_other() -> CaseResult {
    let target = Holder::start(B)?;
    let path = format!("/proc/{}/exe", target.pid);
    as_user(A, || {
        match readlink(&path) {
            Err(r) => refused(&format!("readlink {path}"), r, EACCES)?,
            Ok(target) => return Err(format!("readlink {path} gave {target}, expected EACCES")),
        }
        readlink("/proc/self/exe").map(|_| ()).map_err(|r| format!("readlink /proc/self/exe failed with {}", shown(r)))
    })
}

/// The thread IDs `/proc/<pid>/task` lists.
fn task_ids(pid: i32) -> Result<Vec<String>, String> {
    let dir = format!("/proc/{pid}/task");
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("reading {dir}: {e}"))?;
    Ok(entries.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).collect())
}

fn kernel_output_other() -> CaseResult {
    let target = Holder::start(B)?;
    let tid = task_ids(target.pid)?.into_iter().next().ok_or("ub's process lists no thread")?;
    let path = format!("/proc/{}/task/{tid}/kernel_output", target.pid);
    ok(&format!("open {path} as root"), try_open(&path, O_RDONLY))?;
    as_user(A, || {
        refused(&format!("open {path}"), try_open(&path, O_RDONLY), EACCES)?;
        let me = pid();
        let own = format!("/proc/{me}/task/{}/kernel_output", gettid());
        ok("open of the caller's own kernel_output", try_open(&own, O_RDONLY)).map(|_| ())
    })
}

fn kmsg_user() -> CaseResult {
    ok("open /proc/kmsg as root", try_open("/proc/kmsg", O_RDONLY))?;
    as_user(A, || refused("open /proc/kmsg", try_open("/proc/kmsg", O_RDONLY), EACCES))
}

fn trace_user() -> CaseResult {
    ok("open /proc/trace/counters as root", try_open("/proc/trace/counters", O_RDONLY))?;
    as_user(A, || {
        for path in ["/proc/trace/counters", "/proc/trace/buffer", "/proc/trace/enable"] {
            refused(&format!("open {path}"), try_open(path, O_RDONLY), EACCES)?;
        }
        Ok(())
    })
}

/// The device that no other case opens by its mode, put back as it was.
fn dev_owner() -> CaseResult {
    const FULL: &str = "/dev/full";
    const TIMES: [i64; 4] = [1_000_000_001, 123_456_789, 1_000_000_002, 987_654_321];
    let set = |path: &str| -> Result<(), String> {
        ok("utimensat", utimens(path, Some(TIMES)))?;
        let st = stat(path)?;
        let got = [st.st_atime, st.st_atime_nsec, st.st_mtime, st.st_mtime_nsec];
        want(got == TIMES, format!("the times are {got:?}"))
    };
    let changed = || -> CaseResult {
        ok("chmod", chmod(FULL, 0o600))?;
        as_user(A, || {
            refused("open of a 0600 node", try_open(FULL, O_RDWR), EACCES)?;
            refused("a user's chmod", chmod(FULL, 0o666), EPERM)?;
            refused("a user's chown", chown(FULL, UA, UA), EPERM)?;
            refused("a user's utimensat", utimens(FULL, Some(TIMES)), EPERM)?;
            refused("a user's utimensat to now", utimens(FULL, None), EACCES)
        })?;
        ok("chown", chown(FULL, UA, UB))?;
        let st = stat(FULL)?;
        check((st.st_mode, st.st_uid, st.st_gid) == (0o020600, UA, UB), &format!("mode {:o}, owner {}:{}", st.st_mode, st.st_uid, st.st_gid))?;
        as_user(A, || {
            let fd = ok("the owner's open", open(FULL, O_RDWR, 0))?;
            ok("fchmod", sc(nr::FCHMOD, &[fd as u64, 0o640]))?;
            want(mode_of(FULL)? == 0o020640, "fchmod did not change the node")?;
            close(fd);
            set(FULL)
        })?;
        as_user(B, || {
            ok("open for reading by the group", try_open(FULL, O_RDONLY))?;
            refused("open for writing by the group", try_open(FULL, O_RDWR), EACCES)
        })
    };
    let result = changed();
    ok("chown back", chown(FULL, 0, 0))?;
    ok("chmod back", chmod(FULL, 0o666))?;
    ok("utimensat to now", utimens(FULL, None))?;
    result
}

fn vcs_user() -> CaseResult {
    for (path, mode) in [("/dev/vcs1", 0o020600), ("/dev/console", 0o020600), ("/dev/null", 0o020666)] {
        let st = stat(path)?;
        check(st.st_mode == mode && st.st_uid == 0,
            &format!("{path} is mode {:o} owner {}, expected {mode:o} owner 0", st.st_mode, st.st_uid))?;
    }
    ok("open /dev/vcs1 as root", try_open("/dev/vcs1", O_RDONLY))?;
    as_user(A, || {
        refused("open /dev/vcs1", try_open("/dev/vcs1", O_RDONLY), EACCES)?;
        refused("open /dev/vcsa1", try_open("/dev/vcsa1", O_RDONLY), EACCES)?;
        refused("open /dev/console for writing", try_open("/dev/console", O_WRONLY), EACCES)?;
        ok("open /dev/null for reading and writing", try_open("/dev/null", O_RDWR)).map(|_| ())
    })
}

/// Bind a new TCP socket to port `port` on any address: the raw return.
fn bind_tcp(port: u16) -> i64 {
    let fd = sc(nr::SOCKET, &[2, 1, 0]);
    if fd < 0 { return fd; }
    let mut addr = [0u8; 16];
    addr[0] = 2;
    addr[2..4].copy_from_slice(&port.to_be_bytes());
    let r = sc(nr::BIND, &[fd as u64, addr.as_ptr() as u64, addr.len() as u64]);
    close(fd);
    r
}

fn tcp_low_port() -> CaseResult {
    as_user(A, || {
        refused("bind of TCP port 1013", bind_tcp(1013), EACCES)?;
        ok("bind of TCP port 41013", bind_tcp(41013)).map(|_| ())
    })?;
    as_account(None, || ok("bind of TCP port 1013 as root", bind_tcp(1013)).map(|_| ()))
}

fn home_nodev_device() -> CaseResult {
    let home = Dir::at(&format!("/home/users-{}-dev", pid()), 0o755, 0, 0)?;
    let tmp = Dir::new("dev", 0o777, 0, 0)?;
    let (on_home, on_tmp) = (home.path("null"), tmp.path("null"));
    ok("mknod of a null device under /home as root", mknod(&on_home, S_IFCHR | 0o666, NULL_RDEV))?;
    ok("mknod of a null device under /tmp as root", mknod(&on_tmp, S_IFCHR | 0o666, NULL_RDEV))?;
    // The same node opens on the root filesystem: what refuses it under /home is nodev.
    ok("open of the null device under /tmp", try_open(&on_tmp, O_RDWR))?;
    refused("open of the null device under /home as root", try_open(&on_home, O_RDWR), EACCES)?;
    as_user(A, || {
        refused("open of the null device under /home", try_open(&on_home, O_RDWR), EACCES)?;
        refused("mknod of a device", mknod(&tmp.path("mine"), S_IFCHR | 0o666, NULL_RDEV), EPERM)
    })
}

/// Both architectures serve windows through syscall 414; production FBDRAW is retired.
fn make_window(title: &str) -> Result<u64, String> {
    let window = libbreenix::window::create(4, 4, 2, 0).map_err(|e| format!("CREATE: {e}"))?;
    libbreenix::window::register(window.id, title.as_bytes()).map_err(|e| format!("REGISTER: {e}"))?;
    Ok(window.id)
}

fn listed_windows() -> Result<Vec<libbreenix::window::abi::WinInfo>, String> {
    use libbreenix::window::{self, abi::{Plain, WinInfo}};
    let mut out = [WinInfo::ZERO; 256];
    let n = window::list(&mut out).map_err(|e| format!("LIST: {e}"))?;
    if n > out.len() { return Err(String::from("LIST exceeded the case's output capacity")); }
    Ok(out[..n].to_vec())
}

fn window_call<T: libbreenix::window::abi::Plain>(op: u32, arg: &mut T) -> i64 {
    // SAFETY: arg is a live plain ABI structure with its exact length.
    unsafe { libbreenix::window::raw_call(op, arg as *mut T as *mut u8, core::mem::size_of::<T>()) }
}

fn window_other() -> CaseResult {
    use libbreenix::window::{self, abi::{self, op, Plain}};
    let (_owner, id) = Holder::start_with(Some(B), || make_window("ub's").map(|id| id.to_string()))?;
    let id: u64 = id.parse().map_err(|_| format!("ub's window ID {id:?} is not a number"))?;
    check(listed_windows()?.iter().any(|w| w.id == id), "root's window list does not show ub's window")?;
    let mut claim = abi::Claim::ZERO;
    ok("claiming the compositor", window_call(op::CLAIM_COMPOSITOR, &mut claim))?;
    struct Claim;
    impl Drop for Claim {
        fn drop(&mut self) { let _ = window::release_compositor(); }
    }
    let _claim = Claim;
    let (mine, own_id) = Holder::start_with_cleanup(Some(A), || {
        refused("taking over the display as a non-root user", sc(libbreenix::syscall::nr::TAKE_OVER_DISPLAY, &[]), EPERM)?;
        let listed = listed_windows()?;
        want(!listed.iter().any(|w| w.id == id), "ua's window list shows ub's window")?;
        let mut pixels = [0u8; 64];
        let mut capture = abi::Capture::ZERO;
        capture.id = id;
        capture.dst = pixels.as_mut_ptr() as u64;
        capture.dst_len = pixels.len() as u64;
        refused("reading ub's pixels", window_call(op::CAPTURE, &mut capture), EPERM)?;
        let mut events = [abi::WindowEvent::ZERO; 4];
        let mut read = abi::ReadEvents::ZERO;
        read.id = id; read.ptr = events.as_mut_ptr() as u64; read.capacity = events.len() as u32;
        refused("reading ub's input", window_call(op::READ_EVENTS, &mut read), EPERM)?;
        let mut tree = abi::MapTree::ZERO; tree.id = id;
        refused("mapping ub's tree", window_call(op::MAP_TREE, &mut tree), EPERM)?;
        let mut metadata = abi::Meta::ZERO;
        let mut meta = abi::MetaQuery::ZERO; meta.id = id; meta.meta = &mut metadata as *mut _ as u64;
        refused("checking ub's frame", window_call(op::READ_META, &mut meta), EPERM)?;
        let mut geometry = abi::Geometry::ZERO; geometry.id = id;
        refused("moving ub's window", window_call(op::SET_GEOMETRY, &mut geometry), EPERM)?;
        let mut event = abi::WindowEvent::ZERO;
        event.kind = abi::event_kind::KEY_PRESS;
        let mut write = abi::WriteEvents::ZERO;
        write.id = id; write.ptr = &event as *const _ as u64; write.count = 1;
        refused("writing ub's input", window_call(op::WRITE_EVENTS, &mut write), EPERM)?;
        event.kind = abi::event_kind::RESIZE_REQUESTED; event.width = 8; event.height = 6;
        refused("sending ub a resize request", window_call(op::WRITE_EVENTS, &mut write), EPERM)?;
        let own = make_window("ua's")?;
        let listed = listed_windows()?;
        want(listed.len() == 1 && listed[0].id == own, "ua's window list does not show exactly ua's own window")?;
        // B48 item 5: v2 preserves the owner's positive read authorities.
        capture.id = own;
        ok("the owner capturing its own pixels", window_call(op::CAPTURE, &mut capture))?;
        want((capture.width, capture.height) == (4, 4), "the owner's capture has the wrong size")?;
        tree.id = own;
        ok("the owner mapping its own tree", window_call(op::MAP_TREE, &mut tree))?;
        want(tree.addr != 0 && tree.len > 0, "the owner's tree mapping is empty")?;
        ok("unmapping the owner's tree view", sc(libbreenix::syscall::nr::MUNMAP, &[tree.addr, tree.len]))?;
        meta.id = own;
        ok("the owner reading its own metadata", window_call(op::READ_META, &mut meta))?;
        // B46 preserves compositor-only input and placement even for the owner.
        write.id = own;
        refused("the owner sending its own resize event", window_call(op::WRITE_EVENTS, &mut write), EPERM)?;
        geometry.id = own;
        refused("the owner setting its own geometry", window_call(op::SET_GEOMETRY, &mut geometry), EPERM)?;
        Ok(own.to_string())
    }, |own| {
        let own: u64 = own.parse().map_err(|_| String::from("invalid own window ID"))?;
        let mut events = [abi::WindowEvent::ZERO; 8];
        let n = window::read_events(own, &mut events, false, 0).map_err(|e| format!("READ_EVENTS: {e}"))?;
        let request = events[..n].iter().find(|e| e.kind == abi::event_kind::RESIZE_REQUESTED)
            .ok_or_else(|| String::from("the compositor's resize request did not reach the owner"))?;
        want((request.width, request.height) == (8, 6), "the compositor's resize request has the wrong size")?;
        window::resize(own, request.width, request.height).map_err(|e| format!("RESIZE: {e}"))?;
        let listed = listed_windows()?;
        let info = listed.iter().find(|w| w.id == own).ok_or_else(|| String::from("the resized owner window is absent"))?;
        want((info.width, info.height, info.x, info.y) == (8, 6, 12, 18), "LIST does not show the owner-mediated resize and compositor placement")
    })?;
    let own_id: u64 = own_id.parse().map_err(|_| String::from("invalid owner window ID"))?;
    let mut request = abi::WindowEvent::ZERO;
    request.kind = abi::event_kind::RESIZE_REQUESTED; request.width = 8; request.height = 6; request.serial = 1;
    window::write_events(own_id, &[request])?;
    window::set_geometry(own_id, 12, 18, 1, abi::geometry_flags::VISIBLE)?;
    mine.finish()
}

// ---------------------------------------------------------------------------
// umask

fn umask_file() -> CaseResult {
    let dir = Dir::new("umask-file", 0o777, 0, 0)?;
    let file = dir.path("f");
    as_user(A, || {
        umask(0o027);
        let fd = ok("create", open(&file, O_CREAT | O_EXCL | O_WRONLY, 0o666))?;
        close(fd);
        let mode = mode_of(&file)? & 0o7777;
        want(mode == 0o640, format!("a file created with 666 under umask 027 has mode {mode:o}, expected 640"))
    })
}

fn umask_dir() -> CaseResult {
    let dir = Dir::new("umask-dir", 0o777, 0, 0)?;
    let sub = dir.path("d");
    as_user(A, || {
        umask(0o072);
        ok("mkdir", mkdir(&sub, 0o777))?;
        let mode = mode_of(&sub)? & 0o7777;
        want(mode == 0o705, format!("a directory made with 777 under umask 072 has mode {mode:o}, expected 705"))
    })
}

fn umask_fork() -> CaseResult {
    as_user(A, || {
        umask(0o035);
        as_account(None, || {
            let seen = umask(0o022);
            want(seen == 0o035, format!("the forked child's umask is {seen:o}, expected 35"))
        }).map_err(|e| match e { CaseError::Fail(msg) => msg, _ => String::from("the forked child failed") })?;
        let kept = umask(0o035);
        want(kept == 0o035, format!("the parent's umask became {kept:o} after the child changed its own"))
    })
}

fn umask_threads() -> CaseResult {
    as_user(A, || {
        umask(0o022);
        let seen = with_thread(|| { let m = umask(0o011); umask(m); m }, || { umask(0o037); })?;
        want(seen == 0o037, format!("the other thread sees umask {seen:o}, expected 37"))?;
        let set = with_thread(|| umask(0o053), || {})?;
        want(set == 0o037, format!("the second thread found umask {set:o}, expected 37"))?;
        let now = umask(0o022);
        want(now == 0o053, format!("after the second thread's umask the first sees {now:o}, expected 53"))
    })
}

include!("suite_users_accounts.rs");
include!("suite_users_login.rs");
