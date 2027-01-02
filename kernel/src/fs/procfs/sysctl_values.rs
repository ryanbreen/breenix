//! The limits are the values used by their Breenix producers. See the
//! sysctl catalog for the documented path and unit references.
use super::sysctl::{Sys, OSTYPE, RELEASE, VERSION};
use super::{oom, render};
use crate::ipc::sysv::state;
use alloc::vec::Vec;
use core::sync::atomic::Ordering;

pub(super) fn read(node: Sys) -> Result<Vec<u8>, i32> {
    macro_rules! line {
        ($value:expr) => {
            render(format_args!("{}\n", $value))
        };
    }
    let value = match node {
        Sys::Ostype => line!(OSTYPE),
        Sys::Osrelease => line!(RELEASE),
        Sys::Version => line!(VERSION),
        Sys::Hostname | Sys::Domainname => {
            // Counted UTS bytes need not be UTF-8.
            let name = node.name_bytes();
            let len = name.iter().position(|&b| b == 0).unwrap_or(name.len());
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(len + 1).map_err(oom)?;
            bytes.extend_from_slice(&name[..len]);
            bytes.push(b'\n');
            return Ok(bytes);
        }
        // proc_sys_kernel(5), including the four ordered sem limits and
        // shmall in pages (shmmax in bytes).
        Sys::Msgmax => line!(state::MSGMAX),
        Sys::Msgmnb => line!(state::MSGMNB),
        Sys::Msgmni => line!(state::MSGMNI),
        Sys::Sem => render(format_args!(
            "{}\t{}\t{}\t{}\n",
            state::SEMMSL,
            state::SEMMNS,
            state::SEMOPM,
            state::SEMMNI
        )),
        Sys::Shmmax => line!(state::SHMMAX),
        Sys::Shmall => line!(state::SHMALL),
        Sys::Shmmni => line!(state::SHMMNI),
        Sys::Ngroups => line!(crate::process::credentials::NGROUPS_MAX),
        Sys::CapLastCap => line!(crate::process::capability::LAST_CAP),
        Sys::Programs => line!(super::sysctl::programs::PROGRAMS),
        Sys::OverflowUid | Sys::OverflowGid => line!(crate::process::user_ns::OVERFLOW),
        // pid_namespaces(7): of the reader's own PID namespace.
        Sys::NsLastPid => {
            let own = crate::task::thread::current_pid_ns();
            line!(own.last().map_or_else(|| crate::task::usage::LAST.load(Ordering::Relaxed), u64::from))
        }
        Sys::MaxIpc | Sys::MaxMnt | Sys::MaxPid | Sys::MaxUser | Sys::MaxUts => {
            let kind = node.limits().ok_or(crate::syscall::errno::EINVAL)?;
            line!(crate::process::namespaces::user_ns().limit(kind.slot()).load(Ordering::Relaxed))
        }
        // sched_rr_get_interval(2), nanoseconds to milliseconds.
        Sys::Timeslice => line!(crate::syscall::sched::RR_INTERVAL_NS / 1_000_000),
        Sys::Printk => {
            let [console, message, minimum, default] = crate::log_buffer::printk();
            render(format_args!("{console}\t{message}\t{minimum}\t{default}\n"))
        }
        Sys::Uuid | Sys::BootId => {
            let id = node.uuid(|| {
                let mut bytes = [0; 16];
                crate::random::fill(&mut bytes);
                bytes
            });
            // RFC 9562 §4 hex-and-dash representation.
            let n = u128::from_be_bytes(id);
            render(format_args!(
                "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}\n",
                n >> 96,
                (n >> 80) as u16,
                (n >> 64) as u16,
                (n >> 48) as u16,
                n & ((1 << 48) - 1)
            ))
        }
        // proc_sys_fs(5), socket(7), tcp(7), listen(2).
        Sys::MountMax => line!(crate::fs::vfs::mount::most()),
        Sys::NrOpen => line!(crate::ipc::fd::MAX_FDS),
        // proc_sys_fs(5): the open files, those allocated and free, and the most there
        // can be. The system has no limit of its own beside each process's: the number
        // is the largest that file-max takes.
        Sys::FileNr => render(format_args!("{}\t0\t{}\n", crate::ipc::fd::open_files(), i64::MAX)),
        // The inodes in memory, and those of them that nobody has open.
        Sys::InodeNr => {
            let (all, free) = (crate::fs::vfs::inodes_held(), crate::fs::vfs::path_cache::closed_files());
            render(format_args!("{}\t{free}\n", all.max(free)))
        }
        // The names in memory, those of them that can go, 0 seconds before they can, 0
        // pages that memory asks for, and 0 names of files that are not there: none of
        // those are kept.
        Sys::DentryState => {
            let (all, held) = crate::fs::vfs::path_cache::names();
            render(format_args!("{all}\t{}\t0\t0\t0\t0\n", all - held))
        }
        // pipe(7): the F_SETPIPE_SZ ceiling for an unprivileged caller.
        Sys::PipeMaxSize => line!(crate::ipc::pipe::PIPE_MAX_SIZE),
        Sys::PipeUserPagesSoft => line!(crate::ipc::pipe::USER_PAGES_SOFT.load(Ordering::Relaxed)),
        Sys::PipeUserPagesHard => line!(crate::ipc::pipe::USER_PAGES_HARD.load(Ordering::Relaxed)),
        Sys::InotifyEvents | Sys::InotifyInstances | Sys::InotifyWatches => {
            line!(node.watch_limit().load(Ordering::Relaxed))
        }
        // proc_sys_kernel(5): 0 signals init, 1 restarts at once.
        Sys::CtrlAltDel => line!(crate::syscall::reboot::ctrl_alt_del_restarts() as u8),
        // syslog(2): reading the log takes CAP_SYSLOG.
        Sys::DmesgRestrict => line!(1),
        // proc_sys_kernel(5): 0, "Turn ASLR off". Breenix has none.
        Sys::RandomizeVaSpace => line!(0),
        // proc_sys_fs(5): what `namei` and link(2) enforce, and what open(2)
        // with O_CREAT does not.
        Sys::ProtectedHardlinks | Sys::ProtectedSymlinks => line!(1),
        Sys::ProtectedFifos | Sys::ProtectedRegular => line!(0),
        // proc_sys_fs(5): 0, a process whose credentials changed is not dumpable.
        Sys::SuidDumpable => line!(0),
        // mq_overview(7).
        Sys::MqueueQueues => line!(crate::ipc::mqueue::store::QUEUES_MAX),
        Sys::MqueueMsgDefault => line!(crate::ipc::mqueue::store::DFLT_MAXMSG),
        Sys::MqueueSizeDefault => line!(crate::ipc::mqueue::store::DFLT_MSGSIZE),
        // ip(7).
        Sys::IpForward
        | Sys::Forwards4All
        | Sys::Forwards4Default
        | Sys::Forwards4Ethernet
        | Sys::Forwards4Loopback
        | Sys::Forwards6All
        | Sys::Forwards6Default
        | Sys::Forwards6Ethernet
        | Sys::Forwards6Loopback
        | Sys::RedirectsAll
        | Sys::RedirectsDefault
        | Sys::RedirectsEthernet
        | Sys::RedirectsLoopback
        | Sys::ProxyNdpAll
        | Sys::ProxyNdpDefault
        | Sys::ProxyNdpEthernet
        | Sys::ProxyNdpLoopback => {
            let (setting, place) = node.forwards().ok_or(crate::syscall::errno::EIO)?;
            line!(crate::net::forward::get(setting, place))
        }
        Sys::DefaultTtl => line!(crate::net::ipv4::DEFAULT_TTL),
        Sys::LocalPortRange => {
            use crate::net::tcp_ident::{EPHEMERAL_FIRST, EPHEMERAL_LAST};
            render(format_args!("{EPHEMERAL_FIRST}\t{EPHEMERAL_LAST}\n"))
        }
        // tcp(7).
        Sys::SynAckRetries => line!(crate::net::tcp::MAX_SYN_RETRIES),
        Sys::SynBacklog => line!(crate::net::tcp::MAX_HALF_OPEN),
        Sys::SynCookies | Sys::Timestamps => line!(0),
        Sys::TimeWaitMost => line!(crate::net::tcp::time_wait::most()),
        Sys::WindowScaling | Sys::Sack => line!(1),
        Sys::KeepaliveTime => line!(crate::socket::opts::Keepalive::DEFAULT.idle),
        Sys::KeepaliveInterval => line!(crate::socket::opts::Keepalive::DEFAULT.interval),
        Sys::KeepaliveProbes => line!(crate::socket::opts::Keepalive::DEFAULT.count),
        Sys::FinTimeout => line!(crate::net::tcp::ORPHAN_FIN_WAIT2_MS / 1_000),
        Sys::CongestionControl | Sys::CongestionControls => line!("cubic"),
        // ipv6(7).
        Sys::BindV6Only => line!(0),
        Sys::Connections => line!(crate::net::firewall::connections()),
        Sys::ConnectionsMost => line!(crate::net::firewall::CONNECTIONS),
        Sys::Somaxconn => line!(crate::syscall::socket::SOMAXCONN),
        Sys::Rmem | Sys::Wmem => line!(crate::socket::opts::BUF_MAX),
        Sys::RmemDefault | Sys::WmemDefault => line!(crate::socket::opts::BUF_DEFAULT),
        Sys::SynRetries => line!(crate::net::tcp::MAX_SYN_RETRIES),
        Sys::Retries2 => line!(crate::net::tcp::MAX_RETRIES),
        // tcp(7): 0, for neither end (`socket::opts::TCP_FASTOPEN`).
        Sys::Fastopen => line!(0),
        Sys::PingGroupRange => {
            let (low, high) = crate::socket::icmp::ping_groups();
            render(format_args!("{low}\t{high}\n"))
        }
        // networking/ip-sysctl: an address, and an error while there is none.
        Sys::StableSecret => {
            let key = crate::net::inet6::key().ok_or(crate::syscall::errno::EIO)?;
            line!(core::net::Ipv6Addr::from(key))
        }
        Sys::TemporaryDefault | Sys::TemporaryAll | Sys::TemporaryEthernet => {
            line!(crate::net::inet6::temporary() as u8)
        }
        Sys::AcceptRaDefault | Sys::AcceptRaAll | Sys::AcceptRaEthernet => {
            line!(crate::net::inet6::trust().accept_ra)
        }
        Sys::AutoconfDefault | Sys::AutoconfAll | Sys::AutoconfEthernet => {
            line!(u8::from(crate::net::inet6::trust().autoconf))
        }
        // admin-guide/sysctl/vm: percentage of dirtyable memory.
        Sys::DirtyRatio => line!(crate::memory::dirty_limit::Limits::from_dirtyable(100, 0).limit),
        Sys::DirtyBackgroundRatio => line!(crate::memory::dirty_limit::Limits::from_dirtyable(100, 0).background),
        // proc_sys_vm(5): 1 is "always overcommit, never check". A mapping is
        // refused by its limits (RLIMIT_AS, RLIMIT_DATA) and never by how much
        // memory the machine has, which is what 0 and 2 promise to look at.
        Sys::OvercommitMemory => line!(1),
        // proc_sys_vm(5): 0, a process is ended instead (`memory::oom`).
        Sys::PanicOnOom => line!(0),
        Sys::Swappiness => line!(crate::memory::swap::swappiness()),
        Sys::DropCaches | Sys::RouteFlush => return Err(crate::syscall::errno::EACCES),
        Sys::Root
        | Sys::Kernel
        | Sys::Random
        | Sys::Fs
        | Sys::Mqueue
        | Sys::Inotify
        | Sys::Net
        | Sys::Core
        | Sys::Ipv4
        | Sys::Ipv4Conf
        | Sys::Ipv4All
        | Sys::Ipv4Default
        | Sys::Ipv4Ethernet
        | Sys::Ipv4Loopback
        | Sys::Route
        | Sys::Ipv6
        | Sys::Ipv6Conf
        | Sys::Ipv6Default
        | Sys::Ipv6All
        | Sys::Ipv6Ethernet
        | Sys::Ipv6Loopback
        | Sys::Netfilter
        | Sys::User
        | Sys::Vm => return super::listing(Sys::children(node.path()).map(Sys::name)),
    }?;
    Ok(value.into_bytes())
}
