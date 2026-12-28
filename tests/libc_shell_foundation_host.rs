//! Focused host harness: compile the foundation implementations unchanged with
//! scripted syscall responses and an in-memory procfs/resolver configuration.
extern crate libbreenix as production_libbreenix;
extern crate self as libbreenix;
pub use production_libbreenix::{auxv, signal};

mod crt {
    pub fn auxv_entry(_: u64) -> Option<u64> { None }
}
use std::{
    cell::{Cell, RefCell, UnsafeCell},
    collections::HashMap,
    ffi::CStr,
};
// The included module supports the E6 libc configuration, which this host target does not select.
#[allow(unexpected_cfgs)]
#[path = "../libs/libbreenix-libc/src/conf.rs"]
mod conf;
#[path = "../libs/libbreenix-libc/src/inet.rs"]
mod inet;
#[path = "../libs/libbreenix-libc/src/netdb.rs"]
mod netdb;
#[path = "../libs/libbreenix-libc/src/process.rs"]
mod process;
/// The host's interfaces, as the tests set them up.
mod netif {
    use std::net::IpAddr;
    pub const NAME: usize = 15;
    pub struct Name;
    impl Name {
        pub fn text(&self) -> &str {
            "eth0"
        }
    }
    pub fn index(name: &str) -> Option<u32> {
        (name == "eth0").then_some(2)
    }
    pub fn name(index: u32) -> Option<Name> {
        (index == 2).then_some(Name)
    }
    pub fn has_ipv4() -> bool {
        crate::V4.with(std::cell::Cell::get)
    }
    /// 192.0.2.2 is this host's, and with `V6` 2001:db8::2 too.
    pub fn source(ip: IpAddr, _scope: u32) -> Option<IpAddr> {
        match ip {
            IpAddr::V4(_) => Some([192, 0, 2, 2].into()),
            IpAddr::V6(_) => crate::V6.with(std::cell::Cell::get).then(|| "2001:db8::2".parse().unwrap()),
        }
    }
}
#[path = "../libs/libbreenix-libc/src/sysinfo.rs"]
mod sysinfo;
thread_local! {
    static ERRNO: UnsafeCell<i32> = const { UnsafeCell::new(0) };
    static H_ERRNO: UnsafeCell<i32> = const { UnsafeCell::new(0) };
    static FILES: RefCell<HashMap<Vec<u8>, Vec<u8>>> = RefCell::new(HashMap::new());
    static OPEN: RefCell<HashMap<i32, (Vec<u8>, usize)>> = RefCell::new(HashMap::new());
    static REPLIES: RefCell<std::collections::VecDeque<i64>> = const { RefCell::new(std::collections::VecDeque::new()) };
    static CALLS: RefCell<Vec<(u64, Vec<u64>)>> = const { RefCell::new(Vec::new()) };
    static STAT_DEV: Cell<u64> = const { Cell::new(1) };
    static STAT_ERROR: Cell<i32> = const { Cell::new(0) };
    static READ_ERROR: Cell<i32> = const { Cell::new(0) };
    static V4: Cell<bool> = const { Cell::new(true) };
    static V6: Cell<bool> = const { Cell::new(false) };
    static ASKED: RefCell<Vec<(String, dns::Families)>> = const { RefCell::new(Vec::new()) };
}
fn __errno_location() -> *mut i32 {
    ERRNO.with(|e| e.get())
}
mod pthread {
    pub fn set_errno(e: i32) {
        unsafe {
            *crate::__errno_location() = e;
        }
    }
    pub fn errno() -> i32 {
        unsafe { *crate::__errno_location() }
    }
    pub unsafe fn pthread_key_create(
        key: *mut u32,
        _: Option<unsafe extern "C" fn(*mut u8)>,
    ) -> i32 {
        *key = 1;
        0
    }
    pub unsafe fn pthread_once(once: *mut i32, init: unsafe extern "C" fn()) -> i32 {
        if *once == 0 {
            init();
            *once = 1;
        }
        0
    }
    pub unsafe fn pthread_getspecific(_: u32) -> *mut u8 {
        std::ptr::null_mut()
    }
    pub unsafe fn pthread_setspecific(_: u32, _: *const u8) -> i32 {
        0
    }
    pub fn __h_errno_location() -> *mut i32 {
        crate::H_ERRNO.with(|e| e.get())
    }
    pub fn processor_count() -> i64 {
        4
    }
}
#[repr(C)]
struct rlimit {
    rlim_cur: u64,
    rlim_max: u64,
}
unsafe fn getrlimit(resource: i32, out: *mut rlimit) -> i32 {
    // NOFILE 256; NPROC unlimited.
    (*out).rlim_cur = if resource == 7 { 256 } else { u64::MAX };
    (*out).rlim_max = (*out).rlim_cur;
    0
}
pub mod errno {
    #[repr(i32)]
    pub enum Errno {
        ENOENT = 2,
        EINTR = 4,
        ENOMEM = 12,
        EACCES = 13,
        EFAULT = 14,
        ENOSPC = 28,
        EAFNOSUPPORT = 97,
    }
}
pub mod syscall {
    pub mod nr {
        pub const GETPGID: u64 = 155;
        pub const SETSID: u64 = 157;
        pub const SETHOSTNAME: u64 = 161;
    }
}
pub mod raw {
    unsafe fn run(n: u64, args: &[u64]) -> u64 {
        crate::CALLS.with(|c| c.borrow_mut().push((n, args.to_vec())));
        crate::REPLIES.with(|r| r.borrow_mut().pop_front().expect("unscripted syscall")) as u64
    }
    pub unsafe fn syscall0(n: u64) -> u64 {
        run(n, &[])
    }
    pub unsafe fn syscall1(n: u64, a: u64) -> u64 {
        run(n, &[a])
    }
    pub unsafe fn syscall2(n: u64, a: u64, b: u64) -> u64 {
        run(n, &[a, b])
    }
    pub unsafe fn syscall3(n: u64, a: u64, b: u64, c: u64) -> u64 {
        run(n, &[a, b, c])
    }
}
pub mod dns {
    pub use production_libbreenix::dns::{
        conf, is_local, order, DnsError, DnsLookup, DnsResult, Families, DNS_PORT, LOCAL_NAMES,
    };
    pub fn resolve_all(name: &str, _: std::net::SocketAddr, families: Families) -> Result<DnsLookup, DnsError> {
        crate::ASKED.with(|asked| asked.borrow_mut().push((name.into(), families)));
        let addresses: &[&str] = match name {
            "www.example" => &["198.51.100.7"],
            "both.example" => &["198.51.100.7", "2001:db8::7"],
            "new.example" => &["2001:db8::7"],
            "near.local" => &["fe80::7"],
            "temporary.example" => return Err(DnsError::Timeout),
            // Exercise libc's error mapping; resolve_all currently uses an
            // unbounded deadline, so this does not test DNS deadline execution.
            "deadline.example" => return Err(DnsError::ResolutionDeadline),
            "noaddress.example" => &[],
            _ => return Err(DnsError::ServerError(3)),
        };
        let nothing = DnsResult { addr: [0; 4].into(), ttl: 0 };
        let mut reply = DnsLookup { answers: [nothing; 64], len: 0, canonical: [0; 256], canonical_len: 12 };
        reply.canonical[..12].copy_from_slice(b"real.example");
        for addr in addresses.iter().map(|text| text.parse().unwrap()).filter(|addr| families.takes(addr)) {
            reply.answers[reply.len].addr = addr;
            reply.len += 1;
        }
        if reply.len == 0 { Err(DnsError::NoAddress) } else { Ok(reply) }
    }
    pub use resolve_all as resolve_soon;
}
#[repr(C)]
struct Utsname {
    nodename: [u8; 65],
}
// netdb uses the production spelling for this ABI type.
use Utsname as utsname;
unsafe fn uname(out: *mut utsname) -> i32 {
    let mut name = [0; 65];
    name[..7].copy_from_slice(b"machine");
    (*out).nodename = name;
    0
}
fn syscall_result_to_c_int(r: i64) -> i32 {
    if r < 0 {
        pthread::set_errno(-r as i32);
        -1
    } else {
        r as i32
    }
}
fn kill(pid: i32, sig: i32) -> i32 {
    unsafe { syscall_result_to_c_int(raw::syscall2(129, pid as i64 as u64, sig as u64) as i64) }
}
fn setpgid(pid: i32, group: i32) -> i32 {
    syscall_result_to_c_int(unsafe { raw::syscall2(154, pid as i64 as u64, group as i64 as u64) } as i64)
}
unsafe fn stat(_: *const u8, out: *mut u8) -> i32 {
    out.cast::<u64>().write(STAT_DEV.with(Cell::get));
    status()
}
unsafe fn fstat(_: i32, out: *mut u8) -> i32 {
    out.cast::<u64>().write(STAT_DEV.with(Cell::get));
    status()
}
mod statfs {
    /// struct statfs with a 1 KiB block size.
    pub unsafe fn statfs(_: *const u8, buf: *mut u8) -> i32 {
        *buf.cast::<[i64; 2]>() = [0xef53, 1024];
        0
    }
    pub unsafe fn fstatfs(_: i32, buf: *mut u8) -> i32 {
        statfs(std::ptr::null(), buf)
    }
}
fn status() -> i32 {
    STAT_ERROR.with(|e| {
        if e.get() == 0 {
            0
        } else {
            pthread::set_errno(e.get());
            -1
        }
    })
}
unsafe fn open(path: *const u8, _: i32, _: u32) -> i32 {
    let key = CStr::from_ptr(path.cast()).to_bytes().to_vec();
    if !FILES.with(|f| f.borrow().contains_key(&key)) {
        pthread::set_errno(2);
        return -1;
    }
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let fd = o.len() as i32 + 3;
        o.insert(fd, (key, 0));
        fd
    })
}
unsafe fn read(fd: i32, dest: *mut u8, cap: usize) -> isize {
    let error = READ_ERROR.with(|e| e.replace(0));
    if error != 0 {
        pthread::set_errno(error);
        return -1;
    }
    OPEN.with(|o| {
        let mut o = o.borrow_mut();
        let (key, offset) = o.get_mut(&fd).unwrap();
        FILES.with(|f| {
            let f = f.borrow();
            let bytes = &f[key];
            let n = cap.min(13).min(bytes.len() - *offset);
            std::ptr::copy_nonoverlapping(bytes[*offset..].as_ptr(), dest, n);
            *offset += n;
            n as isize
        })
    })
}
unsafe fn close(fd: i32) -> i32 {
    OPEN.with(|o| o.borrow_mut().remove(&fd));
    0
}
unsafe fn malloc(n: usize) -> *mut u8 {
    std::alloc::alloc(std::alloc::Layout::from_size_align(n, 16).unwrap())
}
unsafe fn calloc(n: usize, size: usize) -> *mut u8 {
    let p = malloc(n * size);
    p.write_bytes(0, n * size);
    p
}
unsafe fn free(p: *mut u8) {
    // The lists of a test's few lookups are left to the end of the process.
    let _ = p;
}
fn reset() {
    REPLIES.with(|r| r.borrow_mut().clear());
    CALLS.with(|c| c.borrow_mut().clear());
    FILES.with(|f| f.borrow_mut().clear());
    OPEN.with(|o| o.borrow_mut().clear());
    pthread::set_errno(77);
    STAT_ERROR.with(|e| e.set(0));
}
fn replies(r: &[i64]) {
    REPLIES.with(|q| q.borrow_mut().extend(r));
}
fn file(name: &str, bytes: &[u8]) {
    FILES.with(|f| {
        f.borrow_mut()
            .insert(name.as_bytes().to_vec(), bytes.to_vec())
    });
}
#[test]
fn groups_and_errno() {
    reset();
    replies(&[7, 8, 9, -3, 0, 0]);
    assert_eq!(process::getpgid(42), 7);
    assert_eq!(process::getpgrp(), 8);
    assert_eq!(process::setsid(), 9);
    assert_eq!(process::getpgid(-1), -1);
    assert_eq!(pthread::errno(), 3);
    assert_eq!(process::killpg(7, 15), 0);
    assert_eq!(process::killpg(0, 0), 0);
    assert_eq!(process::killpg(1, 15), -1);
    assert_eq!(process::killpg(i32::MIN, 15), -1);
    assert_eq!(pthread::errno(), 22);
    CALLS.with(|c| {
        let c = c.borrow();
        assert_eq!(c[0], (155, vec![42]));
        assert_eq!(c[1], (155, vec![0]));
        assert_eq!(c[3].1, vec![u64::MAX]);
        assert_eq!(c[4].1, vec![(-7i64) as u64, 15]);
        assert_eq!(c[5].1, vec![0, 0]);
    });
}
#[test]
fn priority_bias_nice_minus_one_and_permission() {
    reset();
    replies(&[40, 1, 21, -3]);
    assert_eq!(process::getpriority(0, 0), -20);
    assert_eq!(process::getpriority(1, 7), 19);
    assert_eq!(process::getpriority(2, 8), -1);
    assert_eq!(pthread::errno(), 77);
    assert_eq!(process::getpriority(0, 999), -1);
    assert_eq!(pthread::errno(), 3);
    pthread::set_errno(77);
    replies(&[21, 0, 21]);
    assert_eq!(process::nice(0), -1);
    assert_eq!(pthread::errno(), 77);
    replies(&[20, 0, 1]);
    assert_eq!(process::nice(i32::MAX), 19);
    CALLS.with(|c| assert_eq!(c.borrow()[8].1, vec![0, 0, 19]));
    replies(&[20, -13]);
    assert_eq!(process::nice(-1), -1);
    assert_eq!(pthread::errno(), 1);
    replies(&[-22]);
    assert_eq!(process::setpriority(3, 0, 1), -1);
    assert_eq!(pthread::errno(), 22);
}
#[test]
fn configuration_truncation_invalid_queries_and_bad_objects() {
    unsafe {
        reset();
        assert_eq!(conf::confstr(0, std::ptr::null_mut(), 0), 14);
        assert_eq!(conf::confstr(0, std::ptr::null_mut(), 1), 14);
        assert_eq!(pthread::errno(), 77);
        let mut bytes = [0xaa; 20];
        assert_eq!(conf::confstr(0, bytes.as_mut_ptr(), 5), 14);
        assert_eq!(&bytes[..5], b"/bin\0");
        assert_eq!(bytes[5], 0xaa);
        assert_eq!(conf::confstr(0, bytes.as_mut_ptr(), 20), 14);
        assert_eq!(
            CStr::from_ptr(bytes.as_ptr().cast()).to_bytes(),
            b"/bin:/usr/bin"
        );
        assert_eq!(conf::confstr(99, bytes.as_mut_ptr(), 20), 0);
        assert_eq!(pthread::errno(), 22);
        // The LP64 environment's flags are empty; ILP32's have no value.
        pthread::set_errno(77);
        assert_eq!(conf::confstr(1168, bytes.as_mut_ptr(), 20), 1);
        assert_eq!(bytes[0], 0);
        assert_eq!(conf::confstr(1160, bytes.as_mut_ptr(), 20), 0);
        assert_eq!(pthread::errno(), 77);
        assert_eq!(conf::confstr(1151, bytes.as_mut_ptr(), 20), 20);
        assert_eq!(&bytes[..20], b"POSIX_V8_LP64_OFF64\0");
        assert_eq!(conf::system_value(4), 256);
        assert_eq!(conf::system_value(1), -1);
        assert_eq!(conf::system_value(29), 202405);
        assert_eq!(conf::system_value(7), 1);
        assert_eq!(conf::system_value(84), 4);
        assert_eq!(conf::system_value(252), 1);
        assert_eq!(conf::system_value(250), -1);
        assert_eq!(pthread::errno(), 77);
        assert_eq!(conf::system_value(9999), -1);
        assert_eq!(pthread::errno(), 22);
        assert_eq!(conf::pathconf(b"/\0".as_ptr(), 0), 32000);
        assert_eq!(conf::fpathconf(3, 3), 255);
        assert_eq!(conf::fpathconf(3, 5), 4096);
        assert_eq!(conf::fpathconf(3, 19), 1023);
        assert_eq!(conf::pathconf(b"/\0".as_ptr(), 13), 64);
        assert_eq!(conf::fpathconf(3, 99), -1);
        assert_eq!(pthread::errno(), 22);
        STAT_ERROR.with(|e| e.set(9));
        assert_eq!(conf::fpathconf(-1, 3), -1);
        assert_eq!(pthread::errno(), 9);
        STAT_ERROR.with(|e| e.set(2));
        assert_eq!(conf::pathconf(b"/missing\0".as_ptr(), 3), -1);
        assert_eq!(pthread::errno(), 2);
    }
}
#[test]
fn configuration_distinguishes_pseudo_file_systems_and_terminal_lines() {
    unsafe {
        reset();
        // MAX_CANON and MAX_INPUT are the line discipline's buffer.
        assert_eq!(conf::fpathconf(3, 1), 4096);
        assert_eq!(conf::fpathconf(3, 2), 4095);
        for dev in [0xffff0002, 0xffff0004] {
            STAT_DEV.with(|d| d.set(dev));
            // ext2's link, size, block, symlink and timestamp values do not
            // apply to procfs or devfs: valid names, indeterminate values.
            for name in [0, 13, 18, 19, 20, 21] {
                assert_eq!(conf::pathconf(b"/\0".as_ptr(), name), -1);
                assert_eq!(pthread::errno(), 77);
            }
            assert_eq!(conf::fpathconf(3, 3), 255);
        }
        STAT_DEV.with(|d| d.set(1));
        assert_eq!(conf::fpathconf(3, 0), 32000);
        assert_eq!(conf::fpathconf(3, 18), 1024);
        assert_eq!(conf::fpathconf(3, 20), 1);
        assert_eq!(conf::fpathconf(3, 21), 1_000_000_000);
        // POSIX.1-2024's TEXTDOMAIN_MAX (no limit) and _POSIX_FALLOC (no
        // posix_fallocate): valid names, -1 with errno unchanged.
        for name in [22, 23] {
            assert_eq!(conf::fpathconf(3, name), -1);
            assert_eq!(pthread::errno(), 77);
        }
    }
}

#[test]
fn sysinfo_is_the_kernel_call_with_linux_layout() {
    unsafe {
        reset();
        let mut info: sysinfo::SysInfo = std::mem::zeroed();
        assert_eq!(std::mem::size_of_val(&info), 112);
        assert_eq!(std::mem::offset_of!(sysinfo::SysInfo, procs), 80);
        assert_eq!(std::mem::offset_of!(sysinfo::SysInfo, mem_unit), 104);
        // No procfs file or descriptor is involved: only the syscall.
        replies(&[0, -14]);
        assert_eq!(sysinfo::sysinfo(&mut info), 0);
        assert_eq!(pthread::errno(), 77);
        assert_eq!(sysinfo::sysinfo(8 as *mut sysinfo::SysInfo), -1);
        assert_eq!(pthread::errno(), 14);
        let number = if cfg!(target_arch = "aarch64") { 179 } else { 99 };
        CALLS.with(|c| {
            assert_eq!(*c.borrow(), vec![(number, vec![&mut info as *mut _ as u64]), (number, vec![8])])
        });
        OPEN.with(|o| assert!(o.borrow().is_empty()));
    }
}
#[test]
fn legacy_hostname_numeric_hosts_and_errors() {
    unsafe {
        reset();
        file(
            "/etc/hosts",
            b"192.0.2.1 server alias other\n192.0.2.2 server alias\n192.0.2.1 server alias\n",
        );
        let host = netdb::gethostbyname(b"alias\0".as_ptr());
        assert!(!host.is_null());
        assert_eq!(CStr::from_ptr((*host).name.cast()).to_bytes(), b"server");
        assert_eq!(CStr::from_ptr((*(*host).aliases).cast()).to_bytes(), b"alias");
        assert_eq!(CStr::from_ptr((*(*host).aliases.add(1)).cast()).to_bytes(), b"other");
        assert!((*(*host).aliases.add(2)).is_null());
        assert_eq!((*host).addrtype, 2);
        assert_eq!((*host).length, 4);
        assert_eq!(*(*(*host).addr_list).cast::<[u8; 4]>(), [192, 0, 2, 1]);
        assert_eq!(
            *(*(*host).addr_list.add(1)).cast::<[u8; 4]>(),
            [192, 0, 2, 2]
        );
        assert!((*(*host).addr_list.add(2)).is_null());
        let alias = |host: *mut netdb::HostEnt, i: usize| {
            let p = *(*host).aliases.add(i);
            (!p.is_null()).then(|| CStr::from_ptr(p.cast()).to_bytes().to_vec())
        };
        // A retried read still parses every line; the canonical name is never its own alias.
        file("/etc/hosts", b"# names\n192.0.2.9 box box.local loghost box\n");
        READ_ERROR.with(|e| e.set(4));
        let host = netdb::gethostbyname(b"box\0".as_ptr());
        assert_eq!(CStr::from_ptr((*host).name.cast()).to_bytes(), b"box");
        assert_eq!(alias(host, 0).as_deref(), Some(b"box.local".as_slice()));
        assert_eq!(alias(host, 1).as_deref(), Some(b"loghost".as_slice()));
        assert_eq!(alias(host, 2), None);
        let host = netdb::gethostbyname(b"www.example\0".as_ptr());
        assert_eq!(CStr::from_ptr((*host).name.cast()).to_bytes(), b"real.example");
        assert_eq!(alias(host, 0).as_deref(), Some(b"www.example".as_slice()));
        assert_eq!(alias(host, 1), None);
        let host = netdb::gethostbyname(b"127.0.0.1\0".as_ptr());
        assert_eq!(*(*(*host).addr_list).cast::<[u8; 4]>(), [127, 0, 0, 1]);
        assert!((*(*host).aliases).is_null());
        assert!(netdb::gethostbyname(b"missing.invalid\0".as_ptr()).is_null());
        assert_eq!(*pthread::__h_errno_location(), 1);
        assert!(netdb::gethostbyname(b"temporary.example\0".as_ptr()).is_null());
        assert_eq!(*pthread::__h_errno_location(), 2);
        assert!(netdb::gethostbyname(b"deadline.example\0".as_ptr()).is_null());
        assert_eq!(*pthread::__h_errno_location(), 2);
        for name in [b"temporary.example\0".as_slice(), b"deadline.example\0".as_slice()] {
            let mut result = std::ptr::null_mut();
            assert_eq!(
                netdb::getaddrinfo(name.as_ptr(), std::ptr::null(), std::ptr::null(), &mut result),
                -3 // EAI_AGAIN
            );
            assert!(result.is_null());
        }
        assert!(netdb::gethostbyname(b"noaddress.example\0".as_ptr()).is_null());
        assert_eq!(*pthread::__h_errno_location(), 4);
        let mut crowded = b"192.0.2.5 crowded".to_vec();
        for i in 0..70 {
            crowded.extend_from_slice(format!(" n{i}").as_bytes());
        }
        crowded.push(b'\n');
        file("/etc/hosts", &crowded);
        assert!(netdb::gethostbyname(b"crowded\0".as_ptr()).is_null());
        assert_eq!(*pthread::__h_errno_location(), 3);
        assert_eq!(pthread::errno(), 12);
        pthread::set_errno(77);
        assert!(!CStr::from_ptr(netdb::hstrerror(2).cast())
            .to_bytes()
            .is_empty());
        assert_eq!(pthread::errno(), 77);
    }
}
/// What `name` gives a program that asks for `family` with `flags`.
fn addresses(name: &str, family: i32, flags: i32) -> Result<Vec<String>, i32> {
    ASKED.with(|asked| asked.borrow_mut().clear());
    let name = std::ffi::CString::new(name).unwrap();
    let null = std::ptr::null_mut::<u8>;
    let hints = netdb::AddrInfo {
        flags, family, socktype: 1, protocol: 0, addrlen: 0, addr: null(), canonname: null(), next: null().cast(),
    };
    let mut list = std::ptr::null_mut();
    let mut found = Vec::new();
    unsafe {
        match netdb::getaddrinfo(name.as_ptr().cast(), c"80".as_ptr().cast(), &hints, &mut list) {
            0 => {}
            error => return Err(error),
        }
        while !list.is_null() {
            let mut host = [0u8; 64];
            let error = netdb::getnameinfo((*list).addr, (*list).addrlen, host.as_mut_ptr(), 64, null(), 0, 1);
            assert_eq!(error, 0);
            found.push(CStr::from_ptr(host.as_ptr().cast()).to_str().unwrap().into());
            list = (*list).next;
        }
    }
    Ok(found)
}
fn asked() -> Vec<(String, bool, bool)> {
    ASKED.with(|asked| asked.borrow().iter().map(|(name, kinds)| (name.clone(), kinds.v4, kinds.v6)).collect())
}

/// A host asks for the addresses it can use, and gets the one to try first
/// (RFC 6724, getaddrinfo(3)).
#[test]
fn names_have_addresses_of_both_kinds() {
    const MAPPED: i32 = 8;
    const ALL: i32 = 0x10;
    const CONFIG: i32 = 0x20;
    reset();
    file("/etc/resolv.conf", b"nameserver 192.0.2.1\nsearch example\n");
    file("/etc/hosts", b"127.0.0.1 localhost\n::1 localhost\nfe80::9%eth0 printer\n192.0.2.9 four\n");
    let link = b"fe800000000000000000000000000002 02 40 20 80 eth0\n".as_slice();
    file("/proc/net/if_inet6", link);
    V6.with(|v6| v6.set(false));
    // With no IPv6 address that reaches out, one question for IPv4's goes out.
    assert_eq!(addresses("both.example", 0, 0).unwrap(), ["198.51.100.7"]);
    assert_eq!(asked(), [("both.example".into(), true, false)]);
    // Mapped addresses are for a name without IPv6 ones, or a host without.
    assert_eq!(addresses("both.example", 10, MAPPED).unwrap(), ["2001:db8::7"]);
    assert_eq!(addresses("www.example", 10, MAPPED).unwrap(), ["::ffff:198.51.100.7"]);
    assert_eq!(addresses("both.example", 10, MAPPED | CONFIG).unwrap(), ["::ffff:198.51.100.7"]);
    assert_eq!(asked(), [("both.example".into(), true, false)]);
    // Of the kind that this host has no address of, nothing is asked or given.
    for name in ["both.example", "localhost", "printer"] {
        assert_eq!(addresses(name, 10, CONFIG), Err(-2));
        assert_eq!(asked(), []);
    }
    assert_eq!(addresses("printer", 0, CONFIG), Err(-2));
    // What a name has besides is asked for unless the program wants no such answer.
    assert_eq!(addresses("new.example", 0, CONFIG), Err(-2));
    assert_eq!(addresses("new.example", 0, 0).unwrap(), ["2001:db8::7"]);
    assert_eq!(addresses("new.example", 10, 0).unwrap(), ["2001:db8::7"]);
    assert_eq!(addresses("near.local", 0, CONFIG), Err(-2));
    assert_eq!(addresses("near.local", 10, 0).unwrap(), ["fe80::7%eth0"]);
    assert_eq!(addresses("localhost", 0, CONFIG).unwrap(), ["127.0.0.1"]);
    assert_eq!(addresses("printer", 0, 0).unwrap(), ["fe80::9%eth0"]);

    let both = [link, b"20010db8000000000000000000000002 02 40 00 00 eth0\n"].concat();
    file("/proc/net/if_inet6", &both);
    V6.with(|v6| v6.set(true));
    assert_eq!(addresses("both.example", 0, CONFIG).unwrap(), ["2001:db8::7", "198.51.100.7"]);
    assert_eq!(asked(), [("both.example".into(), true, true)]);
    assert_eq!(addresses("both.example", 2, 0).unwrap(), ["198.51.100.7"]);
    assert_eq!(addresses("both.example", 10, MAPPED).unwrap(), ["2001:db8::7"]);
    assert_eq!(addresses("both.example", 10, MAPPED | ALL).unwrap(), ["2001:db8::7", "::ffff:198.51.100.7"]);
    V4.with(|v4| v4.set(false));
    assert_eq!(addresses("both.example", 0, CONFIG).unwrap(), ["2001:db8::7"]);
    assert_eq!(addresses("four", 0, CONFIG), Err(-2));
    assert_eq!(addresses("four", 0, 0).unwrap(), ["192.0.2.9"]);
    // On no network, a host still has its own names.
    file("/proc/net/if_inet6", link);
    assert_eq!(addresses("localhost", 2, CONFIG).unwrap(), ["127.0.0.1"]);
    file("/proc/net/if_inet6", &both);
    V4.with(|v4| v4.set(true));
    // The administrator's order, and the search list.
    file("/etc/gai.conf", b"precedence ::ffff:0:0/96 100\n");
    assert_eq!(addresses("both", 0, 0).unwrap(), ["198.51.100.7", "2001:db8::7"]);
    assert_eq!(asked(), [("both.example".into(), true, true)]);

    // An address as text is of its own kind, and has its link.
    assert_eq!(addresses("fe80::1%eth0", 0, 4).unwrap(), ["fe80::1%eth0"]);
    assert_eq!(addresses("fe80::1%2", 10, 4).unwrap(), ["fe80::1%eth0"]);
    assert_eq!(addresses("::1", 2, 4), Err(-9));
    assert_eq!(addresses("192.0.2.1", 10, 4), Err(-9));
    assert_eq!(addresses("192.0.2.1", 10, 4 | MAPPED).unwrap(), ["::ffff:192.0.2.1"]);
    assert_eq!(addresses("fe80::1%nowhere", 10, 4), Err(-2));
}
/// sudo(8) and others look up the name of the machine they run on, which can
/// change after /etc/hosts was written.
#[test]
fn a_machine_knows_its_own_name() {
    reset();
    file("/etc/resolv.conf", b"nameserver 192.0.2.1\n");
    file("/etc/hosts", b"127.0.0.1 localhost\n127.0.1.1 former\n");
    V6.with(|v6| v6.set(false));
    assert_eq!(addresses("Machine", 2, 0).unwrap(), ["127.0.1.1"]);
    assert_eq!(addresses("machine", 10, 0).unwrap(), ["::1"]);
    assert_eq!(addresses("machine", 0, 0).unwrap().len(), 2);
    assert_eq!(asked(), []);
    let mut peer = [0u8; 16];
    peer[..8].copy_from_slice(&[2, 0, 0, 0, 127, 0, 1, 1]);
    let name = || {
        let mut host = [0u8; 64];
        let null = std::ptr::null_mut();
        assert_eq!(unsafe { netdb::getnameinfo(peer.as_ptr(), 16, host.as_mut_ptr(), 64, null, 0, 8) }, 0);
        String::from_utf8(host.split(|b| *b == 0).next().unwrap().into()).unwrap()
    };
    assert_eq!(name(), "former");
    // What /etc/hosts says of the name or the address comes first.
    file("/etc/hosts", b"192.0.2.7 machine\n");
    assert_eq!(addresses("machine", 0, 0).unwrap(), ["192.0.2.7"]);
    assert_eq!(name(), "machine");
}
#[test]
fn hostname_setter_asks_the_kernel() {
    unsafe {
        reset();
        // The kernel decides who may set the name, and sethostname passes its answer on.
        let name = b"new\0".as_ptr();
        REPLIES.with(|r| r.borrow_mut().extend([0, -1]));
        assert_eq!(process::sethostname(name, 3), 0);
        assert_eq!(process::sethostname(name, 3), -1);
        assert_eq!(pthread::errno(), 1);
        CALLS.with(|c| assert_eq!(c.take(), [(161, vec![name as u64, 3]), (161, vec![name as u64, 3])]));
    }
}

#[test]
fn v8_configuration_environments() {
    unsafe {
        reset();
        let mut buffer = [0xff; 64];
        // _CS_POSIX_V8_WIDTH_RESTRICTED_ENVS and the V7 name (Linux's 5).
        assert_eq!(conf::confstr(1151, buffer.as_mut_ptr(), buffer.len()), 20);
        assert_eq!(CStr::from_ptr(buffer.as_ptr().cast()).to_bytes(), b"POSIX_V8_LP64_OFF64");
        assert_eq!(conf::confstr(5, buffer.as_mut_ptr(), buffer.len()), 20);
        assert_eq!(CStr::from_ptr(buffer.as_ptr().cast()).to_bytes(), b"POSIX_V7_LP64_OFF64");
        // LP64_OFF64 CFLAGS/LDFLAGS/LIBS of both versions and the thread flags are empty.
        for name in [1168, 1169, 1170, 1140, 1141, 1142, 1152, 1153, 1154, 1155, 1149, 1150] {
            assert_eq!(conf::confstr(name, buffer.as_mut_ptr(), 1), 1);
            assert_eq!(buffer[0], 0);
        }
        // ILP32 and LPBIG environments are valid names with no value.
        for name in [1160, 1161, 1162, 1164, 1172, 1132, 1136, 1144] {
            assert_eq!(conf::confstr(name, buffer.as_mut_ptr(), 64), 0);
            assert_eq!(pthread::errno(), 77);
        }
    }
}
