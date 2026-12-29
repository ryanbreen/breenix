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
        Sys::NrOpen => line!(crate::ipc::fd::MAX_FDS),
        // pipe(7): the F_SETPIPE_SZ ceiling for an unprivileged caller.
        Sys::PipeMaxSize => line!(crate::ipc::pipe::PIPE_MAX_SIZE),
        Sys::PipeUserPagesSoft => line!(crate::ipc::pipe::USER_PAGES_SOFT.load(Ordering::Relaxed)),
        Sys::PipeUserPagesHard => line!(crate::ipc::pipe::USER_PAGES_HARD.load(Ordering::Relaxed)),
        Sys::InotifyEvents | Sys::InotifyInstances | Sys::InotifyWatches => {
            line!(node.watch_limit().load(Ordering::Relaxed))
        }
        // proc_sys_kernel(5): 0 signals init, 1 restarts at once.
        Sys::CtrlAltDel => line!(crate::syscall::reboot::ctrl_alt_del_restarts() as u8),
        Sys::Somaxconn => line!(crate::syscall::socket::SOMAXCONN),
        Sys::Rmem | Sys::Wmem => line!(crate::socket::opts::BUF_MAX),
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
        // proc_sys_vm(5): 1 is "always overcommit, never check". A mapping is
        // refused by its limits (RLIMIT_AS, RLIMIT_DATA) and never by how much
        // memory the machine has, which is what 0 and 2 promise to look at.
        Sys::OvercommitMemory => line!(1),
        Sys::Root
        | Sys::Kernel
        | Sys::Random
        | Sys::Fs
        | Sys::Inotify
        | Sys::Net
        | Sys::Core
        | Sys::Ipv4
        | Sys::Ipv6
        | Sys::Ipv6Conf
        | Sys::Ipv6Default
        | Sys::Ipv6All
        | Sys::Ipv6Ethernet
        | Sys::Vm => return super::listing(Sys::children(node.path()).map(Sys::name)),
    }?;
    Ok(value.into_bytes())
}
