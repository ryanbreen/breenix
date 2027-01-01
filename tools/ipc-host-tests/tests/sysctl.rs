//! Exercise the kernel's UTS and sysctl code with host credentials and usercopy.
#![feature(allocator_api)]
extern crate alloc;
#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod errno;
#[path = "../../../kernel/src/syscall/sysinfo/names.rs"]
mod names;
#[path = "../../../kernel/src/fs/procfs/sysctl.rs"]
pub mod sysctl;

mod irq_safe_mutex {
    pub type IrqSafeMutex<T> = spin::Mutex<T>;
}
mod ipc {
    pub mod fd {
        pub fn open_files() -> usize {
            12
        }
    }
    pub mod pipe {
        use std::sync::atomic::AtomicUsize;
        pub static USER_PAGES_SOFT: AtomicUsize = AtomicUsize::new(16384);
        pub static USER_PAGES_HARD: AtomicUsize = AtomicUsize::new(0);
    }
}
mod memory {
    pub mod swap {
        pub static SWAPPINESS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
        pub fn set_swappiness(share: u8) {
            SWAPPINESS.store(share, std::sync::atomic::Ordering::Relaxed);
        }
    }
    pub mod file_map {
        pub static DROPS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
        pub fn drop_clean_pages() {
            DROPS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
}
mod net {
    pub fn forget_v4_path_mtus() {}
    pub mod tcp {
        pub mod time_wait {
            pub fn set_most(_: u32) {}
        }
    }
    /// The settings of forwarding, as they are written.
    pub mod forward {
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub enum Setting {
            Forwards4,
            Forwards6,
            Redirects,
            ProxyNdp,
        }
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub enum Place {
            All,
            Default,
            Ethernet,
            Loopback,
        }
        static SETTINGS: std::sync::Mutex<[[i32; 4]; 4]> = std::sync::Mutex::new([[0; 4], [0; 4], [1; 4], [0; 4]]);
        pub fn get(setting: Setting, place: Place) -> i32 {
            SETTINGS.lock().unwrap()[setting as usize][place as usize]
        }
        pub fn set(setting: Setting, place: Place, value: i32) {
            SETTINGS.lock().unwrap()[setting as usize][place as usize] = value;
        }
    }
    pub mod inet6 {
        pub static KEY: std::sync::Mutex<Option<[u8; 16]>> = std::sync::Mutex::new(None);
        pub fn set_key(key: [u8; 16]) {
            *KEY.lock().unwrap() = Some(key);
        }
        pub static TEMPORARY: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
        pub fn set_temporary(setting: i32) {
            TEMPORARY.store(setting, std::sync::atomic::Ordering::Relaxed);
        }
        pub struct Trust {
            pub accept_ra: u8,
            pub autoconf: bool,
        }
        pub static TRUST: std::sync::Mutex<Trust> = std::sync::Mutex::new(Trust { accept_ra: 1, autoconf: true });
        pub fn set_trust(change: impl FnOnce(&mut Trust)) {
            change(&mut TRUST.lock().unwrap());
        }
    }
}
#[path = "../../../kernel/src/fs/attrs.rs"]
pub mod attrs;
#[allow(dead_code)]
#[path = "../../../kernel/src/process/capability.rs"]
pub mod capability;
#[path = "../../test-support/namespaces.rs"]
mod namespaces;
mod task {
    pub mod thread {
        use crate::process::pid_ns::PidNs;
        thread_local! { pub static PIDS: std::cell::RefCell<PidNs> = const { std::cell::RefCell::new(PidNs::FIRST) }; }
        pub fn current_pid_ns() -> PidNs {
            PIDS.with_borrow(PidNs::clone)
        }
    }
}
mod fs {
    pub use crate::attrs;
    pub mod permissions {
        pub use crate::attrs::{InodeAttrs, Kgid, Kuid};
        use crate::process::{privilege::ROOT, user_ns::Over};
        /// The caller, which has each capability or none (`ROOT`).
        pub struct Credentials;
        impl Credentials {
            pub fn current(_real: bool) -> Result<Self, u64> {
                Ok(Self)
            }
            pub fn may(&self, _: InodeAttrs, _: u32) -> bool {
                ROOT.get()
            }
            pub fn has(&self, _: u32, _: Over<'_>) -> bool {
                ROOT.get()
            }
        }
    }
    pub mod notify {
        use std::sync::atomic::AtomicU32;
        pub struct Limits {
            pub queued_events: AtomicU32,
            pub user_instances: AtomicU32,
            pub user_watches: AtomicU32,
        }
        pub static LIMITS: Limits = Limits {
            queued_events: AtomicU32::new(16384),
            user_instances: AtomicU32::new(128),
            user_watches: AtomicU32::new(65536),
        };
    }
    pub mod procfs {
        pub use crate::sysctl;
    }
    pub mod vfs {
        pub mod mount {
            pub static MOST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(16384);
            pub fn set_most(most: usize) {
                MOST.store(most, std::sync::atomic::Ordering::Relaxed);
            }
        }
        pub fn inodes_held() -> usize {
            30
        }
        pub mod path_cache {
            pub fn forget() {
                crate::memory::file_map::DROPS.fetch_add(10, std::sync::atomic::Ordering::Relaxed);
            }
            /// Seven closed files are kept.
            pub fn closed_files() -> usize {
                7
            }
            /// Nine names, of which four are of files that are in use.
            pub fn names() -> (usize, usize) {
                (9, 4)
            }
        }
    }
}
mod syscall {
    pub use crate::errno;
    pub mod reboot {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RESTARTS: AtomicBool = AtomicBool::new(false);
        pub fn ctrl_alt_del_restarts() -> bool {
            RESTARTS.load(Ordering::Relaxed)
        }
        pub fn set_ctrl_alt_del_restarts(restart: bool) {
            RESTARTS.store(restart, Ordering::Relaxed);
        }
    }
    #[derive(Debug, PartialEq)]
    pub enum SyscallResult {
        Ok(u64),
        Err(u64),
    }
    pub mod userptr {
        pub fn read_user_bytes(dst: *mut u8, src: u64, len: usize) -> Result<(), u64> {
            if len > 0 {
                if src == 0 {
                    return Err(crate::errno::EFAULT as u64);
                }
                // Tests supply live buffers or deliberately invalid null pointers.
                unsafe { core::ptr::copy_nonoverlapping(src as *const u8, dst, len) };
            }
            Ok(())
        }
    }
}
mod process {
    pub use crate::capability;
    pub use crate::namespaces::{namespace, pid_ns, user_ns};
    pub const RESERVED_INIT_PID: u64 = 1;
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct ProcessId(u64);
    impl ProcessId {
        pub const fn new(id: u64) -> Self {
            Self(id)
        }
        pub const fn as_u64(self) -> u64 {
            self.0
        }
    }
    pub mod namespaces {
        use super::{privilege, user_ns::UserNs};
        use crate::sysctl::{Names, INITIAL_NAMES};
        thread_local! { pub static USER: std::cell::RefCell<UserNs> = const { std::cell::RefCell::new(UserNs::FIRST) }; }
        pub fn user_ns() -> UserNs {
            USER.with_borrow(UserNs::clone)
        }
        pub fn require_names(op: privilege::Operation) -> Result<(), u64> {
            privilege::require(op)
        }
        thread_local! { pub static OWN: std::cell::RefCell<Option<Names>> = const { std::cell::RefCell::new(None) }; }
        /// The calling thread's names, once it has its own.
        pub fn with_names<R>(f: impl FnOnce(&Names) -> R) -> R {
            OWN.with_borrow(|own| f(own.as_ref().unwrap_or(&INITIAL_NAMES)))
        }
    }
    pub mod privilege {
        use std::cell::Cell;
        thread_local! { pub static ROOT: Cell<bool> = const { Cell::new(false) }; }
        pub enum Operation {
            SetHostName,
            NetAdmin,
            KernelLog,
            Reboot,
            PipeSize,
            Swap,
            Administer,
            ChooseNumber,
        }
        pub fn require_over(op: Operation, _: &super::user_ns::UserNs) -> Result<(), u64> {
            require(op)
        }
        pub fn require(op: Operation) -> Result<(), u64> {
            if ROOT.get() {
                Ok(())
            } else {
                Err(match op {
                    Operation::SetHostName
                    | Operation::NetAdmin
                    | Operation::Reboot
                    | Operation::PipeSize
                    | Operation::Swap
                    | Operation::Administer
                    | Operation::ChooseNumber => crate::errno::EPERM,
                    Operation::KernelLog => crate::errno::EACCES,
                } as u64)
            }
        }
    }
}
#[path = "../../../kernel/src/socket/ping_groups.rs"]
mod ping_groups;
mod socket {
    pub mod icmp {
        pub use crate::ping_groups::*;
    }
}
mod log_buffer {
    static LEVELS: spin::Mutex<[u8; 4]> = spin::Mutex::new([7, 4, 1, 7]);
    pub fn printk() -> [u8; 4] {
        *LEVELS.lock()
    }
    pub fn set_printk(value: [u8; 4]) {
        *LEVELS.lock() = value;
    }
}

use process::privilege::ROOT;
use syscall::SyscallResult as R;
use sysctl::Sys;

/// uts_namespaces(7): a new namespace starts with a copy of the names, and
/// neither side sees what the other sets then. A thread has the initial ones
/// until `OWN` holds some, so this one leaves the shared names alone.
#[test]
fn a_uts_namespace_has_names_of_its_own() {
    use names::sys_sethostname;
    use process::namespaces::OWN;
    use sysctl::{Names, INITIAL_NAMES};
    let set = |name: &[u8]| sys_sethostname(name.as_ptr() as u64, name.len() as u64);
    let host = |names: Names| {
        let was = OWN.replace(Some(names));
        let host = Sys::Hostname.name_bytes();
        (host, OWN.replace(was).unwrap())
    };
    ROOT.set(true);
    OWN.set(Some(INITIAL_NAMES.copy()));
    assert_eq!(set(b"outer"), R::Ok(0));
    let outer = OWN.take().unwrap();
    OWN.set(Some(outer.copy()));
    assert_eq!(&Sys::Hostname.name_bytes()[..6], b"outer\0");
    assert_eq!(set(b"inner"), R::Ok(0));
    assert_eq!(&Sys::Hostname.name_bytes()[..6], b"inner\0");
    assert_eq!(&host(outer).0[..6], b"outer\0");
}

#[test]
fn names_share_uts_bytes_and_recheck_permission() {
    use names::{sys_setdomainname, sys_sethostname};
    let bytes = [0xffu8; 64];
    let p = bytes.as_ptr() as u64;
    for (call, key) in [
        (sys_sethostname as fn(u64, u64) -> R, Sys::Hostname),
        (sys_setdomainname, Sys::Domainname),
    ] {
        ROOT.set(false);
        assert_eq!(call(0, 65), R::Err(errno::EPERM as u64));
        ROOT.set(true);
        assert_eq!(call(p, 64), R::Ok(0));
        assert_eq!(call(0, 65), R::Err(errno::EINVAL as u64));
        assert_eq!(call(0, 1), R::Err(errno::EFAULT as u64));
        assert_eq!(&key.name_bytes()[..64], &bytes);
        assert_eq!(key.name_bytes()[64], 0);
        assert_eq!(key.set_name(&[1; 65]), Err(errno::EINVAL as u64));
        key.write(0, &[1; 65]).unwrap();
        key.write(65, b"ignored").unwrap();
        assert_eq!(&key.name_bytes()[..64], &[1; 64]);
        assert_eq!(key.name_bytes()[64], 0);
        key.write(0, b"first").unwrap();
        key.write(5, b"-part").unwrap();
        key.write(10, b"\n").unwrap();
        assert_eq!(&key.name_bytes()[..11], b"first-part\0");
        key.write(0, b"new\n").unwrap();
        ROOT.set(false);
        assert!(key.write(11, b"bad").is_err());
        assert_eq!(&key.name_bytes()[..5], b"new\0\0");
        ROOT.set(true);
        assert_eq!(call(0, 0), R::Ok(0));
        assert_eq!(key.name_bytes(), [0; 65]);
    }
}

#[test]
fn printk_validates_before_publication() {
    assert!(Sys::Printk.write(0, b"3").is_err());
    ROOT.set(true);
    Sys::Printk
        .write(0, b"6\t3 1 7\n")
        .unwrap();
    Sys::Printk.write(0, b"4").unwrap();
    Sys::Printk.write(1, b"\n").unwrap();
    for bad in ["", "5 invalid", "5 3 1 7 0", "9", "5 8"] {
        assert!(Sys::Printk
            .write(0, bad.as_bytes())
            .is_err());
    }
    assert_eq!(log_buffer::printk(), [4, 3, 1, 7]);
}

#[test]
fn only_the_listed_leaves_are_writable_and_no_flat_aliases() {
    ROOT.set(true);
    let mut writable = vec![];
    for &node in Sys::ALL {
        if node != Sys::Root {
            let parent = node.path().rsplit_once('/').unwrap().0;
            assert!(Sys::ALL.iter().any(|p| p.path() == parent && p.directory()));
        }
        if node.writable() {
            writable.push(node.name());
        } else {
            assert!(node.write(0, b"0").is_err());
        }
    }
    writable.sort();
    assert_eq!(
        writable,
        [
            "accept_ra", "accept_ra", "accept_ra", "autoconf", "autoconf", "autoconf", "ctrl-alt-del", "domainname",
            "drop_caches", "flush", "forwarding", "forwarding", "forwarding", "forwarding", "forwarding", "forwarding",
            "forwarding", "forwarding", "hostname", "ip_forward", "max_ipc_namespaces", "max_mnt_namespaces", "max_pid_namespaces",
            "max_queued_events", "max_user_instances", "max_user_namespaces", "max_user_watches", "max_uts_namespaces",
            "mount-max", "ns_last_pid", "ping_group_range", "pipe-user-pages-hard", "pipe-user-pages-soft", "printk",
            "proxy_ndp", "proxy_ndp", "proxy_ndp", "proxy_ndp",
            "send_redirects", "send_redirects", "send_redirects", "send_redirects", "stable_secret",
            "swappiness", "tcp_max_tw_buckets", "use_tempaddr", "use_tempaddr", "use_tempaddr"
        ]
    );
    assert_eq!(Sys::children("/proc/sys/kernel/random").count(), 2);
    assert_eq!(Sys::children("/proc/sys").count(), 5);
    assert_eq!(Sys::children("/proc").count(), 0);
    assert_eq!(
        Sys::children("/proc/sys")
            .filter(|n| !n.directory())
            .count(),
        0
    );
}

/// What Linux 6.12 took and refused.
#[test]
fn the_most_mounts_are_one_or_more() {
    let most = || fs::vfs::mount::MOST.load(std::sync::atomic::Ordering::Relaxed);
    ROOT.set(false);
    assert_eq!((Sys::MountMax.write(0, b"9"), most()), (Err(errno::EPERM as u64), 16384));
    ROOT.set(true);
    for text in ["0", "-1", "", "x"] {
        assert_eq!(Sys::MountMax.write(0, text.as_bytes()), Err(errno::EINVAL as u64), "{text:?}");
    }
    Sys::MountMax.write(0, b"300\n").unwrap();
    assert_eq!(most(), 300);
}

/// admin-guide/sysctl/vm: the ranges that Linux takes.
#[test]
fn swappiness_and_drop_caches_take_what_linux_takes() {
    use std::sync::atomic::Ordering::Relaxed;
    let bad = Err(errno::EINVAL as u64);
    ROOT.set(false);
    assert_eq!(Sys::Swappiness.write(0, b"10"), Err(errno::EPERM as u64));
    ROOT.set(true);
    Sys::Swappiness.write(0, b"200\n").unwrap();
    for text in ["", "-1", "201", "456", "x"] {
        assert_eq!(Sys::Swappiness.write(0, text.as_bytes()), bad, "{text:?}");
    }
    assert_eq!(memory::swap::SWAPPINESS.load(Relaxed), 200);
    for (text, drops) in [("1", 1), ("2", 11), ("3\n", 22), ("4", 22)] {
        Sys::DropCaches.write(0, text.as_bytes()).unwrap();
        assert_eq!(memory::file_map::DROPS.load(Relaxed), drops, "{text:?}");
    }
    assert_eq!((Sys::DropCaches.write(0, b"0"), Sys::DropCaches.write(0, b"5")), (bad, bad));
}

/// networking/ip-sysctl: use_tempaddr, one setting by two names.
#[test]
fn temporary_addresses_are_a_number_only_root_sets() {
    let node = *Sys::ALL.iter().find(|n| n.path() == "/proc/sys/net/ipv6/conf/all/use_tempaddr").unwrap();
    let write = |text: &[u8]| node.write(0, text);
    let now = || net::inet6::TEMPORARY.load(std::sync::atomic::Ordering::Relaxed);
    ROOT.set(false);
    assert_eq!((write(b"2"), now()), (Err(errno::EPERM as u64), 0));
    ROOT.set(true);
    assert_eq!((write(b"yes"), write(b""), now()), (Err(errno::EINVAL as u64), Err(errno::EINVAL as u64), 0));
    write(b"2\n").unwrap();
    assert_eq!(now(), 2);
}

/// networking/ip-sysctl: what ifup(8) sets by the interface's name.
#[test]
fn an_interface_has_a_say_on_advertisements() {
    let node = |name: &str| *Sys::ALL.iter().find(|n| n.path() == format!("/proc/sys/net/ipv6/conf/eth0/{name}")).unwrap();
    let write = |name: &str, text: &[u8]| node(name).write(0, text);
    ROOT.set(false);
    assert_eq!(write("accept_ra", b"0"), Err(errno::EPERM as u64));
    ROOT.set(true);
    assert_eq!(write("accept_ra", b"3"), Err(errno::EINVAL as u64));
    write("accept_ra", b"2\n").unwrap();
    write("autoconf", b"0").unwrap();
    let trust = net::inet6::TRUST.lock().unwrap();
    assert_eq!((trust.accept_ra, trust.autoconf), (2, false));
}

/// icmp(7): two group ids, inclusive. The refusals are those Linux gave.
#[test]
fn the_key_of_ipv6_addresses_is_an_address_only_root_sees() {
    let node = *Sys::ALL.iter().find(|n| n.name() == "stable_secret").unwrap();
    assert_eq!(node.path(), "/proc/sys/net/ipv6/conf/default/stable_secret");
    assert!(node.secret() && !Sys::PingGroupRange.secret());
    let write = |text: &[u8]| node.write(0, text);
    process::privilege::ROOT.set(false);
    assert_eq!(write(b"2001:db8::1\n"), Err(errno::EPERM as u64));
    process::privilege::ROOT.set(true);
    for bad in [&b""[..], b"\n", b"1", b"192.0.2.1", b"::1 ::2", b"\xff"] {
        assert_eq!(write(bad), Err(errno::EINVAL as u64));
    }
    assert_eq!(*net::inet6::KEY.lock().unwrap(), None);
    write(b"::0102\n").unwrap();
    assert_eq!(net::inet6::KEY.lock().unwrap().unwrap()[13..], [0, 1, 2]);
}

#[test]
fn ping_group_range_is_two_groups_only_root_sets() {
    let node = *Sys::ALL.iter().find(|n| n.name() == "ping_group_range").unwrap();
    assert_eq!(node.path(), "/proc/sys/net/ipv4/ping_group_range");
    let write = |text: &[u8]| node.write(0, text);
    ROOT.set(false);
    assert!(write(b"0 10").is_err());
    assert_eq!(socket::icmp::ping_groups(), (1, 0));
    ROOT.set(true);
    write(b"100\t4294967294\n").unwrap();
    assert_eq!(socket::icmp::ping_groups(), (100, 4_294_967_294));
    write(b"7").unwrap();
    assert_eq!(socket::icmp::ping_groups(), (7, 4_294_967_294));
    for bad in [&b"x"[..], b"-1 5", b"1 4294967295", b"1 2 3"] {
        assert!(write(bad).is_err());
        assert_eq!(socket::icmp::ping_groups(), (7, 4_294_967_294));
    }
    write(b"5 4").unwrap();
    assert_eq!(socket::icmp::ping_groups(), (1, 0));
}

/// proc_sys_kernel(5) ctrl-alt-del: 0 sends the keystroke to init, a value
/// above 0 restarts at once. reboot(2)'s CAD_ON and CAD_OFF share the state.
#[test]
fn k61_ctrl_alt_del_sysctl_is_the_reboot_switch_and_root_only() {
    let node = *Sys::ALL.iter().find(|n| n.name() == "ctrl-alt-del").unwrap();
    assert_eq!(node.path(), "/proc/sys/kernel/ctrl-alt-del");
    let write = |text: &[u8]| node.write(0, text);
    ROOT.set(false);
    assert_eq!(write(b"1"), Err(errno::EPERM as u64));
    assert!(!syscall::reboot::ctrl_alt_del_restarts());
    ROOT.set(true);
    write(b"1\n").unwrap();
    assert!(syscall::reboot::ctrl_alt_del_restarts());
    for bad in [&b""[..], b"x", b"1 2", b"0x1"] {
        assert_eq!(write(bad), Err(errno::EINVAL as u64));
        assert!(syscall::reboot::ctrl_alt_del_restarts());
    }
    write(b" 0 ").unwrap();
    assert!(!syscall::reboot::ctrl_alt_del_restarts());
    write(b"-3").unwrap();
    assert!(!syscall::reboot::ctrl_alt_del_restarts());
    write(b"7").unwrap();
    assert!(syscall::reboot::ctrl_alt_del_restarts());
    // pipe(7): the unprivileged F_SETPIPE_SZ ceiling, read-only.
    let max = *Sys::ALL.iter().find(|n| n.name() == "pipe-max-size").unwrap();
    assert_eq!(max.path(), "/proc/sys/fs/pipe-max-size");
    assert!(!max.writable());
}

/// pipe(7): the limits on the pages of a user's pipes, which a privileged
/// process changes.
#[test]
fn pipe_user_pages_are_set_with_privilege() {
    use std::sync::atomic::Ordering::Relaxed;
    for (name, limit) in [
        ("pipe-user-pages-soft", &ipc::pipe::USER_PAGES_SOFT),
        ("pipe-user-pages-hard", &ipc::pipe::USER_PAGES_HARD),
    ] {
        let node = *Sys::ALL.iter().find(|n| n.name() == name).unwrap();
        assert_eq!(node.path(), format!("/proc/sys/fs/{name}"));
        let write = |text: &[u8]| node.write(0, text);
        ROOT.set(false);
        assert_eq!(write(b"7\n"), Err(errno::EPERM as u64));
        ROOT.set(true);
        assert_eq!(write(b"7\n"), Ok(()));
        for bad in [&b""[..], b"x", b"-1", b"1 2"] {
            assert_eq!(write(bad), Err(errno::EINVAL as u64));
        }
        assert_eq!(limit.load(Relaxed), 7);
    }
}

/// namespaces(7), "The /proc/sys/user directory", and proc_sys_kernel(5), ns_last_pid: each is
/// the setting of the caller's own namespace.
#[test]
fn a_namespace_has_limits_and_a_last_number_of_its_own() {
    use process::{namespace::Kind, namespaces::USER, pid_ns::PidNs, user_ns::UserNs, ProcessId};
    use attrs::{Kgid, Kuid};
    let bad = Err(errno::EINVAL as u64);
    let refused = Err(errno::EPERM as u64);
    let own = UserNs::new(&UserNs::FIRST, (Kuid::stored(5), Kgid::stored(6)), false, u64::MAX, 9, None).unwrap();
    USER.set(own.clone());
    ROOT.set(false);
    assert_eq!(Sys::MaxUser.write(0, b"3"), refused);
    ROOT.set(true);
    assert_eq!(Sys::MaxUser.write(0, b"3\n"), Ok(()));
    assert_eq!((Sys::MaxUser.write(0, b"-1"), Sys::MaxUser.write(0, b"x")), (bad, bad));
    let limit = |ns: &UserNs, kind: Kind| ns.limit(kind.slot()).load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!((limit(&own, Kind::User), limit(&own, Kind::Pid)), (3, i32::MAX as u32));
    assert_ne!(limit(&UserNs::FIRST, Kind::User), 3);
    // The first namespace never gives a number twice, so nothing sets its last one.
    assert_eq!(Sys::NsLastPid.write(0, b"70"), refused);
    let pids = PidNs::new(&PidNs::FIRST, own, 10, None).unwrap();
    pids.enter(ProcessId::new(500), &[], &|_| true).unwrap();
    task::thread::PIDS.set(pids.clone());
    assert_eq!((Sys::NsLastPid.write(0, b"4194304"), Sys::NsLastPid.write(0, b"70")), (bad, Ok(())));
    pids.enter(ProcessId::new(501), &[], &|_| true).unwrap();
    assert_eq!(pids.number(ProcessId::new(501)), 71);
    ROOT.set(false);
    assert_eq!(Sys::NsLastPid.write(0, b"70"), refused);
}

#[test]
fn uuid_version_variant_and_boot_lifetime() {
    let mut n = 0;
    let mut generate = || {
        n += 1;
        [n; 16]
    };
    let boot = Sys::BootId.uuid(&mut generate);
    assert_eq!(boot, Sys::BootId.uuid(&mut generate));
    assert_ne!(Sys::Uuid.uuid(&mut generate), Sys::Uuid.uuid(&mut generate));
    assert_eq!(boot[6] >> 4, 4);
    assert_eq!(boot[8] >> 6, 2);
}
