//! /proc/sys catalog and mutable values. Paths and units follow
//! proc_sys_kernel(5), proc_sys_fs(5), and the documented interfaces in
//! admin-guide/sysctl/{kernel,net,vm} and networking/ip-sysctl.
use crate::ipc::pipe::{USER_PAGES_HARD, USER_PAGES_SOFT};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::fs::permissions::{Credentials, InodeAttrs, Kgid, Kuid};
use crate::net::forward::{self, Place, Setting};
use crate::process::capability::SYS_RESOURCE;
use crate::process::namespace::Kind;
use crate::process::namespaces::{require_names, user_ns, with_names};
use crate::process::pid_ns::PID_MAX;
use crate::process::privilege::{require, require_over, Operation};
use crate::process::user_ns::Over;
use crate::socket::icmp::{ping_groups, set_ping_groups};
use crate::syscall::errno::{EINVAL, EPERM, EROFS};
use crate::task::thread::current_pid_ns;
use core::sync::atomic::Ordering;

macro_rules! catalog {
    ($($key:ident => $path:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum Sys { $($key),+ }
        impl Sys {
            pub const ALL: &'static [Self] = &[$(Self::$key),+];
            pub fn path(self) -> &'static str {
                match self { $(Self::$key => concat!("/proc/sys", $path)),+ }
            }
        }
    }
}

catalog! {
    Root => "",
    Kernel => "/kernel",
    Ostype => "/kernel/ostype",
    Osrelease => "/kernel/osrelease",
    Version => "/kernel/version",
    Hostname => "/kernel/hostname",
    Domainname => "/kernel/domainname",
    Msgmax => "/kernel/msgmax",
    Msgmnb => "/kernel/msgmnb",
    Msgmni => "/kernel/msgmni",
    Sem => "/kernel/sem",
    Shmmax => "/kernel/shmmax",
    Shmall => "/kernel/shmall",
    Shmmni => "/kernel/shmmni",
    Ngroups => "/kernel/ngroups_max",
    CapLastCap => "/kernel/cap_last_cap",
    // Breenix's own.
    Programs => "/kernel/breenix_programs",
    OverflowUid => "/kernel/overflowuid",
    OverflowGid => "/kernel/overflowgid",
    NsLastPid => "/kernel/ns_last_pid",
    Timeslice => "/kernel/sched_rr_timeslice_ms",
    Random => "/kernel/random",
    Uuid => "/kernel/random/uuid",
    BootId => "/kernel/random/boot_id",
    Printk => "/kernel/printk",
    CtrlAltDel => "/kernel/ctrl-alt-del",
    DmesgRestrict => "/kernel/dmesg_restrict",
    RandomizeVaSpace => "/kernel/randomize_va_space",
    Fs => "/fs",
    FileNr => "/fs/file-nr",
    InodeNr => "/fs/inode-nr",
    DentryState => "/fs/dentry-state",
    ProtectedFifos => "/fs/protected_fifos",
    ProtectedHardlinks => "/fs/protected_hardlinks",
    ProtectedRegular => "/fs/protected_regular",
    ProtectedSymlinks => "/fs/protected_symlinks",
    SuidDumpable => "/fs/suid_dumpable",
    Mqueue => "/fs/mqueue",
    MqueueQueues => "/fs/mqueue/queues_max",
    MqueueMsgDefault => "/fs/mqueue/msg_default",
    MqueueSizeDefault => "/fs/mqueue/msgsize_default",
    MountMax => "/fs/mount-max",
    NrOpen => "/fs/nr_open",
    PipeMaxSize => "/fs/pipe-max-size",
    PipeUserPagesSoft => "/fs/pipe-user-pages-soft",
    PipeUserPagesHard => "/fs/pipe-user-pages-hard",
    // inotify(7).
    Inotify => "/fs/inotify",
    InotifyEvents => "/fs/inotify/max_queued_events",
    InotifyInstances => "/fs/inotify/max_user_instances",
    InotifyWatches => "/fs/inotify/max_user_watches",
    Net => "/net",
    Core => "/net/core",
    Somaxconn => "/net/core/somaxconn",
    Rmem => "/net/core/rmem_max",
    Wmem => "/net/core/wmem_max",
    RmemDefault => "/net/core/rmem_default",
    WmemDefault => "/net/core/wmem_default",
    Ipv4 => "/net/ipv4",
    IpForward => "/net/ipv4/ip_forward",
    DefaultTtl => "/net/ipv4/ip_default_ttl",
    LocalPortRange => "/net/ipv4/ip_local_port_range",
    Ipv4Conf => "/net/ipv4/conf",
    Ipv4All => "/net/ipv4/conf/all",
    Forwards4All => "/net/ipv4/conf/all/forwarding",
    RedirectsAll => "/net/ipv4/conf/all/send_redirects",
    Ipv4Default => "/net/ipv4/conf/default",
    Forwards4Default => "/net/ipv4/conf/default/forwarding",
    RedirectsDefault => "/net/ipv4/conf/default/send_redirects",
    // By the name that the interface has until it is renamed.
    Ipv4Ethernet => "/net/ipv4/conf/eth0",
    Forwards4Ethernet => "/net/ipv4/conf/eth0/forwarding",
    RedirectsEthernet => "/net/ipv4/conf/eth0/send_redirects",
    Ipv4Loopback => "/net/ipv4/conf/lo",
    Forwards4Loopback => "/net/ipv4/conf/lo/forwarding",
    RedirectsLoopback => "/net/ipv4/conf/lo/send_redirects",
    Route => "/net/ipv4/route",
    RouteFlush => "/net/ipv4/route/flush",
    SynAckRetries => "/net/ipv4/tcp_synack_retries",
    SynBacklog => "/net/ipv4/tcp_max_syn_backlog",
    SynCookies => "/net/ipv4/tcp_syncookies",
    TimeWaitMost => "/net/ipv4/tcp_max_tw_buckets",
    KeepaliveTime => "/net/ipv4/tcp_keepalive_time",
    KeepaliveInterval => "/net/ipv4/tcp_keepalive_intvl",
    KeepaliveProbes => "/net/ipv4/tcp_keepalive_probes",
    FinTimeout => "/net/ipv4/tcp_fin_timeout",
    WindowScaling => "/net/ipv4/tcp_window_scaling",
    Sack => "/net/ipv4/tcp_sack",
    Timestamps => "/net/ipv4/tcp_timestamps",
    CongestionControl => "/net/ipv4/tcp_congestion_control",
    CongestionControls => "/net/ipv4/tcp_available_congestion_control",
    SynRetries => "/net/ipv4/tcp_syn_retries",
    Retries2 => "/net/ipv4/tcp_retries2",
    Fastopen => "/net/ipv4/tcp_fastopen",
    PingGroupRange => "/net/ipv4/ping_group_range",
    Ipv6 => "/net/ipv6",
    BindV6Only => "/net/ipv6/bindv6only",
    Ipv6Conf => "/net/ipv6/conf",
    Ipv6Default => "/net/ipv6/conf/default",
    StableSecret => "/net/ipv6/conf/default/stable_secret",
    Ipv6All => "/net/ipv6/conf/all",
    TemporaryDefault => "/net/ipv6/conf/default/use_tempaddr",
    AcceptRaDefault => "/net/ipv6/conf/default/accept_ra",
    AutoconfDefault => "/net/ipv6/conf/default/autoconf",
    Forwards6Default => "/net/ipv6/conf/default/forwarding",
    ProxyNdpDefault => "/net/ipv6/conf/default/proxy_ndp",
    Forwards6All => "/net/ipv6/conf/all/forwarding",
    ProxyNdpAll => "/net/ipv6/conf/all/proxy_ndp",
    TemporaryAll => "/net/ipv6/conf/all/use_tempaddr",
    AcceptRaAll => "/net/ipv6/conf/all/accept_ra",
    AutoconfAll => "/net/ipv6/conf/all/autoconf",
    Ipv6Ethernet => "/net/ipv6/conf/eth0",
    Forwards6Ethernet => "/net/ipv6/conf/eth0/forwarding",
    ProxyNdpEthernet => "/net/ipv6/conf/eth0/proxy_ndp",
    Ipv6Loopback => "/net/ipv6/conf/lo",
    Forwards6Loopback => "/net/ipv6/conf/lo/forwarding",
    ProxyNdpLoopback => "/net/ipv6/conf/lo/proxy_ndp",
    TemporaryEthernet => "/net/ipv6/conf/eth0/use_tempaddr",
    AcceptRaEthernet => "/net/ipv6/conf/eth0/accept_ra",
    AutoconfEthernet => "/net/ipv6/conf/eth0/autoconf",
    // networking/nf_conntrack-sysctl.
    Netfilter => "/net/netfilter",
    Connections => "/net/netfilter/nf_conntrack_count",
    ConnectionsMost => "/net/netfilter/nf_conntrack_max",
    // namespaces(7).
    User => "/user",
    MaxIpc => "/user/max_ipc_namespaces",
    MaxMnt => "/user/max_mnt_namespaces",
    MaxPid => "/user/max_pid_namespaces",
    MaxUser => "/user/max_user_namespaces",
    MaxUts => "/user/max_uts_namespaces",
    Vm => "/vm",
    DirtyRatio => "/vm/dirty_ratio",
    DirtyBackgroundRatio => "/vm/dirty_background_ratio",
    DropCaches => "/vm/drop_caches",
    OvercommitMemory => "/vm/overcommit_memory",
    PanicOnOom => "/vm/panic_on_oom",
    Swappiness => "/vm/swappiness",
}

#[path = "../../../../libs/libbreenix/src/programs.rs"]
pub mod programs;

// Existing Breenix uname(2) fields. sethostname(2), getdomainname(2)
// allow 64 bytes excluding the terminating NUL.
pub const OSTYPE: &str = "Breenix";
include!("../../release.rs");
// Host tests include this module without the kernel build script.
pub const VERSION: &str = match option_env!("BREENIX_KERNEL_VERSION") {
    Some(version) => version,
    None => "Breenix unknown",
};
pub const NAME_MAX: usize = 64;
type Field = [u8; NAME_MAX + 1];

const fn field(bytes: &[u8]) -> Field {
    let mut out = [0; NAME_MAX + 1];
    let mut i = 0;
    while i < bytes.len() && bytes[i] != 0 {
        out[i] = bytes[i];
        i += 1;
    }
    out
}

/// The names of one UTS namespace (uts_namespaces(7)).
// uname runs preemptibly. Hold the IRQ-safe lock only for a fixed-size
// copy. Keep user access, allocation and formatting outside it.
pub struct Names {
    host: IrqSafeMutex<Field>,
    domain: IrqSafeMutex<Field>,
}

/// The initial namespace's.
pub static INITIAL_NAMES: Names = Names {
    host: IrqSafeMutex::new(field(b"breenix")),
    domain: IrqSafeMutex::new(field(b"(none)")),
};

impl Names {
    /// The names a new namespace starts with, copied from these.
    pub fn copy(&self) -> Self {
        let (host, domain) = (*self.host.lock(), *self.domain.lock());
        Self { host: IrqSafeMutex::new(host), domain: IrqSafeMutex::new(domain) }
    }
}

/// The number written to a setting of an interface, by who may configure the
/// network.
fn interface_setting(bytes: &[u8]) -> Result<i32, u64> {
    require(Operation::NetAdmin)?;
    let text = core::str::from_utf8(bytes).ok();
    text.and_then(|text| text.trim_ascii().parse().ok()).ok_or(EINVAL as u64)
}

/// The one number of a write, from 0 to `i32::MAX`; none for the end of a line that a
/// formatter sends by itself.
fn whole(position: usize, bytes: &[u8]) -> Result<Option<u32>, u64> {
    if bytes == b"\n" && position != 0 {
        return Ok(None);
    }
    let value: Option<i32> = core::str::from_utf8(bytes).ok().and_then(|text| text.trim_ascii().parse().ok());
    value.and_then(|value| u32::try_from(value).ok()).map(Some).ok_or(EINVAL as u64)
}

/// The number written to a setting of memory, by who may turn swap on.
fn memory_setting(bytes: &[u8]) -> Result<i32, u64> {
    require(Operation::Swap)?;
    let text = core::str::from_utf8(bytes).ok();
    text.and_then(|text| text.trim_ascii().parse().ok()).ok_or(EINVAL as u64)
}

impl Sys {
    pub fn name(self) -> &'static str {
        self.path().rsplit('/').next().unwrap()
    }

    pub fn children(dir: &str) -> impl Iterator<Item = Self> + '_ {
        // /proc itself already lists Root through the static registry.
        let nodes = if dir.starts_with(Self::Root.path()) {
            Self::ALL
        } else {
            &[]
        };
        nodes.iter().copied().filter(move |node| {
            node.path()
                .rsplit_once('/')
                .is_some_and(|(parent, _)| parent == dir)
        })
    }

    pub fn directory(self) -> bool {
        matches!(
            self,
            Self::Root
                | Self::Kernel
                | Self::Random
                | Self::Fs
                | Self::Mqueue
                | Self::Inotify
                | Self::Net
                | Self::Core
                | Self::Ipv4
                | Self::Ipv4Conf
                | Self::Ipv4All
                | Self::Ipv4Default
                | Self::Ipv4Ethernet
                | Self::Ipv4Loopback
                | Self::Route
                | Self::Ipv6
                | Self::Ipv6Conf
                | Self::Ipv6Default
                | Self::Ipv6All
                | Self::Ipv6Ethernet
                | Self::Ipv6Loopback
                | Self::Netfilter
                | Self::User
                | Self::Vm
        )
    }

    /// Whether root alone may read it.
    pub fn secret(self) -> bool {
        self == Self::StableSecret
    }

    /// Whether it is an order, which no one reads.
    pub fn write_only(self) -> bool {
        matches!(self, Self::DropCaches | Self::RouteFlush)
    }

    pub fn writable(self) -> bool {
        self.limits().is_some() || self.forwards().is_some() || matches!(
            self,
            Self::Hostname
                | Self::NsLastPid
                | Self::Domainname
                | Self::Printk
                | Self::PingGroupRange
                | Self::TimeWaitMost
                | Self::StableSecret
                | Self::TemporaryDefault
                | Self::TemporaryAll
                | Self::TemporaryEthernet
                | Self::AcceptRaDefault
                | Self::AcceptRaAll
                | Self::AcceptRaEthernet
                | Self::AutoconfDefault
                | Self::AutoconfAll
                | Self::AutoconfEthernet
                | Self::CtrlAltDel
                | Self::MountMax
                | Self::PipeUserPagesSoft
                | Self::PipeUserPagesHard
                | Self::RouteFlush
                | Self::DropCaches
                | Self::Swappiness
                | Self::InotifyEvents
                | Self::InotifyInstances
                | Self::InotifyWatches
        )
    }

    /// What it tells of packets for other hosts, and of which interfaces.
    /// `ip_forward` is the setting of all.
    pub fn forwards(self) -> Option<(Setting, Place)> {
        use Place::*;
        Some(match self {
            Self::IpForward | Self::Forwards4All => (Setting::Forwards4, All),
            Self::Forwards4Default => (Setting::Forwards4, Default),
            Self::Forwards4Ethernet => (Setting::Forwards4, Ethernet),
            Self::Forwards4Loopback => (Setting::Forwards4, Loopback),
            Self::Forwards6All => (Setting::Forwards6, All),
            Self::Forwards6Default => (Setting::Forwards6, Default),
            Self::Forwards6Ethernet => (Setting::Forwards6, Ethernet),
            Self::Forwards6Loopback => (Setting::Forwards6, Loopback),
            Self::RedirectsAll => (Setting::Redirects, All),
            Self::RedirectsDefault => (Setting::Redirects, Default),
            Self::RedirectsEthernet => (Setting::Redirects, Ethernet),
            Self::RedirectsLoopback => (Setting::Redirects, Loopback),
            Self::ProxyNdpAll => (Setting::ProxyNdp, All),
            Self::ProxyNdpDefault => (Setting::ProxyNdp, Default),
            Self::ProxyNdpEthernet => (Setting::ProxyNdp, Ethernet),
            Self::ProxyNdpLoopback => (Setting::ProxyNdp, Loopback),
            _ => return None,
        })
    }

    /// The kind of namespace whose number a file of `/proc/sys/user` limits.
    pub fn limits(self) -> Option<Kind> {
        Some(match self {
            Self::MaxIpc => Kind::Ipc,
            Self::MaxMnt => Kind::Mnt,
            Self::MaxPid => Kind::Pid,
            Self::MaxUser => Kind::User,
            Self::MaxUts => Kind::Uts,
            _ => return None,
        })
    }

    /// Its mode, and the user and the group it is of. The limits of a user namespace are
    /// its own user 0's to set (namespaces(7)), and whoever may set `ns_last_pid` need not
    /// be user 0 anywhere (`write`).
    pub fn attrs(self) -> InodeAttrs {
        let mode = if self.directory() {
            0o040555
        } else if self.secret() {
            0o100600
        } else if self.write_only() {
            0o100200
        } else if self == Self::NsLastPid {
            0o100666
        } else if self.writable() {
            0o100644
        } else {
            0o100444
        };
        let (user, group) = match self.limits() {
            Some(_) => user_ns().root(),
            None => (Kuid::ROOT, Kgid::ROOT),
        };
        InodeAttrs::of(mode, user, group)
    }

    fn storage(self, names: &Names) -> &IrqSafeMutex<Field> {
        match self {
            Self::Hostname => &names.host,
            Self::Domainname => &names.domain,
            _ => unreachable!(),
        }
    }

    /// The name in the caller's UTS namespace.
    pub fn name_bytes(self) -> Field {
        with_names(|names| *self.storage(names).lock())
    }

    pub(crate) fn set_name(self, bytes: &[u8]) -> Result<(), u64> {
        if bytes.len() > NAME_MAX {
            return Err(EINVAL as u64);
        }
        let value = field(bytes);
        with_names(|names| *self.storage(names).lock() = value);
        Ok(())
    }

    /// write(2) of `bytes` at `position` of the file, which moves past them all.
    // Recheck the current caller even for an inherited descriptor.
    pub fn write(self, position: usize, bytes: &[u8]) -> Result<(), u64> {
        match self {
            Self::Hostname | Self::Domainname => {
                // Linux asks for no more than the file's own permission, which is asked
                // for again here.
                if !Credentials::current(false)?.may(self.attrs(), 2) {
                    require_names(Operation::SetHostName)?;
                }
                // sysctl_writes_strict: the bytes go where the position is.
                // The whole write is taken even when the field is full.
                with_names(|names| {
                    let mut value = self.storage(names).lock();
                    if position < NAME_MAX && !value[..position].contains(&0) {
                        let end = bytes
                            .iter()
                            .take(NAME_MAX - position)
                            .position(|&b| b == 0 || b == b'\n')
                            .unwrap_or(bytes.len().min(NAME_MAX - position));
                        value[position..position + end].copy_from_slice(&bytes[..end]);
                        value[position + end..].fill(0);
                    }
                });
                Ok(())
            }
            // Of the caller's own user namespace.
            Self::MaxIpc | Self::MaxMnt | Self::MaxPid | Self::MaxUser | Self::MaxUts => {
                if !Credentials::current(false)?.has(SYS_RESOURCE, Over::Own) {
                    return Err(EPERM as u64);
                }
                let limit = whole(position, bytes)?;
                if let (Some(kind), Some(limit)) = (self.limits(), limit) {
                    user_ns().limit(kind.slot()).store(limit, Ordering::Relaxed);
                }
                Ok(())
            }
            // Of the caller's own PID namespace. The first one's numbers are given once in a
            // boot, so nothing turns them back.
            Self::NsLastPid => {
                let pids = current_pid_ns();
                require_over(Operation::ChooseNumber, &pids.owner())?;
                match whole(position, bytes)? {
                    None => {}
                    Some(_) if pids.is_first() => return Err(EPERM as u64),
                    Some(last) if last >= PID_MAX => return Err(EINVAL as u64),
                    Some(last) => pids.set_last(last),
                }
                Ok(())
            }
            Self::Printk => {
                require(Operation::KernelLog)?;
                // A formatter can send the line terminator separately.
                if bytes == b"\n" && position != 0 {
                    return Ok(());
                }
                // syslog(2): console, default message, minimum console,
                // default console. Breenix accepts a prefix, with thresholds
                // 0..=8 and message severities 0..=7. Publish only on success.
                let bad = EINVAL as u64;
                let mut levels = crate::log_buffer::printk();
                let mut words = core::str::from_utf8(bytes)
                    .map_err(|_| bad)?
                    .split_ascii_whitespace()
                    .peekable();
                if words.peek().is_none() {
                    return Err(bad);
                }
                for (i, word) in words.enumerate() {
                    let slot = levels.get_mut(i).ok_or(bad)?;
                    *slot = word.parse().map_err(|_| bad)?;
                    if *slot > if i == 1 { 7 } else { 8 } {
                        return Err(bad);
                    }
                }
                crate::log_buffer::set_printk(levels);
                Ok(())
            }
            Self::PingGroupRange => {
                // Who may ping is a matter of who may use the network, so it
                // takes the privilege that configures it.
                require(Operation::NetAdmin)?;
                // icmp(7): the lowest group and the highest. As on Linux, one
                // number sets the lowest, and an empty write changes neither.
                let bad = EINVAL as u64;
                let (mut low, mut high) = ping_groups();
                let words = core::str::from_utf8(bytes).map_err(|_| bad)?.split_ascii_whitespace();
                for (i, word) in words.enumerate() {
                    let slot = [&mut low, &mut high].into_iter().nth(i).ok_or(bad)?;
                    *slot = word.parse().map_err(|_| bad)?;
                }
                set_ping_groups(low, high).map_err(|errno| errno as u64)
            }
            Self::TimeWaitMost => {
                // networking/ip-sysctl.
                require(Operation::NetAdmin)?;
                if let Some(most) = whole(position, bytes)? {
                    crate::net::tcp::time_wait::set_most(most);
                }
                Ok(())
            }
            Self::StableSecret => {
                // networking/ip-sysctl: an IPv6 address, which is the key that
                // the addresses made from prefixes come from (RFC 7217).
                require(Operation::NetAdmin)?;
                let key: core::net::Ipv6Addr = core::str::from_utf8(bytes)
                    .ok()
                    .and_then(|text| text.trim_ascii().parse().ok())
                    .ok_or(EINVAL as u64)?;
                crate::net::inet6::set_key(key.octets());
                Ok(())
            }
            // networking/ip-sysctl. One Ethernet interface has one setting, by
            // each of the three names.
            Self::TemporaryDefault | Self::TemporaryAll | Self::TemporaryEthernet => {
                // Temporary addresses (RFC 8981) are not made, made, or sent
                // from.
                crate::net::inet6::set_temporary(interface_setting(bytes)?.into());
                Ok(())
            }
            Self::AcceptRaDefault | Self::AcceptRaAll | Self::AcceptRaEthernet => {
                let value = interface_setting(bytes)?;
                let value = u8::try_from(value).ok().filter(|value| *value <= 2).ok_or(EINVAL as u64)?;
                crate::net::inet6::set_trust(|trust| trust.accept_ra = value);
                Ok(())
            }
            Self::AutoconfDefault | Self::AutoconfAll | Self::AutoconfEthernet => {
                let value = interface_setting(bytes)?;
                crate::net::inet6::set_trust(|trust| trust.autoconf = value != 0);
                Ok(())
            }
            Self::CtrlAltDel => {
                // reboot(2) sets the same switch with CAD_ON and CAD_OFF.
                require(Operation::Reboot)?;
                if bytes == b"\n" && position != 0 {
                    return Ok(());
                }
                // proc_sys_kernel(5): one integer; above 0 restarts at once.
                let value: i32 = core::str::from_utf8(bytes)
                    .ok()
                    .and_then(|text| text.trim_ascii().parse().ok())
                    .ok_or(EINVAL as u64)?;
                crate::syscall::reboot::set_ctrl_alt_del_restarts(value > 0);
                Ok(())
            }
            Self::MountMax => {
                // admin-guide/sysctl/fs: the most mounts of one mount namespace.
                require(Operation::Administer)?;
                match whole(position, bytes)? {
                    None => {}
                    Some(0) => return Err(EINVAL as u64),
                    Some(most) => crate::fs::vfs::mount::set_most(most as usize),
                }
                Ok(())
            }
            Self::PipeUserPagesSoft | Self::PipeUserPagesHard => {
                // pipe(7): a number of pages, and 0 for no limit.
                require(Operation::PipeSize)?;
                if bytes == b"\n" && position != 0 {
                    return Ok(());
                }
                let pages = core::str::from_utf8(bytes)
                    .ok()
                    .and_then(|text| text.trim_ascii().parse().ok())
                    .ok_or(EINVAL as u64)?;
                let limit = if self == Self::PipeUserPagesSoft { &USER_PAGES_SOFT } else { &USER_PAGES_HARD };
                limit.store(pages, Ordering::Relaxed);
                Ok(())
            }
            Self::RouteFlush => {
                // What Breenix learns of routes is the MTU of each path.
                require(Operation::NetAdmin)?;
                crate::net::forget_v4_path_mtus();
                Ok(())
            }
            Self::Swappiness => {
                // admin-guide/sysctl/vm: 0 to 200.
                let share = memory_setting(bytes)?;
                crate::memory::swap::set_swappiness(u8::try_from(share).ok().filter(|&share| share <= 200).ok_or(EINVAL as u64)?);
                Ok(())
            }
            Self::DropCaches => {
                // admin-guide/sysctl/vm: 1 for file pages, 2 for names, and 3
                // for both. Dirty pages and pages in use stay. 4 only quiets
                // a message that Breenix does not write.
                let what = memory_setting(bytes)?;
                if !(1..=4).contains(&what) {
                    return Err(EINVAL as u64);
                }
                if what & 1 != 0 {
                    crate::memory::file_map::drop_clean_pages();
                }
                if what & 2 != 0 {
                    crate::fs::vfs::path_cache::forget();
                }
                Ok(())
            }
            Self::InotifyEvents | Self::InotifyInstances | Self::InotifyWatches => {
                require(Operation::Administer)?;
                if bytes == b"\n" && position != 0 {
                    return Ok(());
                }
                let value: i32 = core::str::from_utf8(bytes)
                    .ok()
                    .and_then(|text| text.trim_ascii().parse().ok())
                    .ok_or(EINVAL as u64)?;
                let limit = u32::try_from(value).map_err(|_| EINVAL as u64)?;
                self.watch_limit().store(limit, Ordering::Relaxed);
                Ok(())
            }
            _ => {
                let (setting, place) = self.forwards().ok_or(EROFS as u64)?;
                forward::set(setting, place, interface_setting(bytes)?);
                Ok(())
            }
        }
    }

    /// The limit of inotify that one of its three files shows.
    pub fn watch_limit(self) -> &'static core::sync::atomic::AtomicU32 {
        let limits = &crate::fs::notify::LIMITS;
        match self {
            Self::InotifyEvents => &limits.queued_events,
            Self::InotifyInstances => &limits.user_instances,
            _ => &limits.user_watches,
        }
    }

    // RFC 9562 §§4.1, 5.4. admin-guide/sysctl/kernel "random" specifies
    // one UUID per retrieval and one boot_id retained from first retrieval.
    pub fn uuid(self, random: impl FnOnce() -> [u8; 16]) -> [u8; 16] {
        static BOOT: IrqSafeMutex<Option<[u8; 16]>> = IrqSafeMutex::new(None);
        let generate = || {
            let mut id = random();
            id[6] = (id[6] & 0x0f) | 0x40;
            id[8] = (id[8] & 0x3f) | 0x80;
            id
        };
        if self == Self::BootId {
            if let Some(id) = *BOOT.lock() {
                return id;
            }
            // Draw outside the lock. Concurrent first readers keep the winner.
            let id = generate();
            *BOOT.lock().get_or_insert(id)
        } else {
            generate()
        }
    }
}
