//! macOS backend. libproc(3) proc_pidinfo, proc_pidfdinfo, and
//! proc_pidpath report each process, sysctl(3) the boot time, arguments,
//! and environment, and the Mach host calls memory and processor time.
//! Layouts follow sys/proc_info.h, sys/sysctl.h, and mach/host_info.h in
//! the macOS SDK. The tests check each record size against what the
//! kernel returns.
use std::{
    ffi::{c_char, c_void},
    io,
    mem::{size_of, MaybeUninit},
    net::SocketAddrV4,
    os::fd::BorrowedFd,
    ptr,
};

// sys/proc_info.h flavors.
const PROC_PIDLISTFDS: i32 = 1;
const PROC_PIDTASKALLINFO: i32 = 2;
const PROC_PIDTBSDINFO: i32 = 3;
const PROC_PIDREGIONPATHINFO: i32 = 8;
const PROC_PIDVNODEPATHINFO: i32 = 9;
const PROC_PIDTHREADID64INFO: i32 = 15;
const PROC_PIDLISTTHREADIDS: i32 = 28;
const PROC_PIDFDVNODEPATHINFO: i32 = 2;
const PROC_PIDFDSOCKETINFO: i32 = 3;
const PROC_PIDFDPIPEINFO: i32 = 6;
const PROX_FDTYPE_VNODE: u32 = 1;
const PROX_FDTYPE_SOCKET: u32 = 2;
const PROX_FDTYPE_PSHM: u32 = 3;
const PROX_FDTYPE_PSEM: u32 = 4;
const PROX_FDTYPE_KQUEUE: u32 = 5;
const PROX_FDTYPE_PIPE: u32 = 6;
const PROX_FDTYPE_FSEVENTS: u32 = 7;
const MAXPATHLEN: usize = 1024;
// sys/proc.h p_stat values.
const SSTOP: u32 = 4;
const SZOMB: u32 = 5;
const SIDL: u32 = 1;
// sys/errno.h.
const ESRCH: i32 = 3;
// sys/tty.h, sys/types.h NODEV.
const NODEV: u32 = u32::MAX;

#[repr(C)]
struct BsdInfo {
    flags: u32,
    status: u32,
    xstatus: u32,
    pid: u32,
    ppid: u32,
    uid: u32,
    gid: u32,
    ruid: u32,
    rgid: u32,
    svuid: u32,
    svgid: u32,
    rfu: u32,
    comm: [u8; 16],
    name: [u8; 32],
    nfiles: u32,
    pgid: u32,
    pjobc: u32,
    tdev: u32,
    tpgid: u32,
    nice: i32,
    start_sec: u64,
    start_usec: u64,
}

#[repr(C)]
struct TaskInfo {
    virtual_size: u64,
    resident_size: u64,
    total_user: u64,
    total_system: u64,
    threads_user: u64,
    threads_system: u64,
    policy: i32,
    faults: i32,
    pageins: i32,
    cow_faults: i32,
    messages_sent: i32,
    messages_received: i32,
    syscalls_mach: i32,
    syscalls_unix: i32,
    csw: i32,
    threadnum: i32,
    numrunning: i32,
    priority: i32,
}

#[repr(C)]
struct TaskAllInfo {
    bsd: BsdInfo,
    task: TaskInfo,
}

#[repr(C)]
struct VinfoStat {
    dev: u32,
    mode: u16,
    nlink: u16,
    ino: u64,
    uid: u32,
    gid: u32,
    times: [i64; 8],
    size: i64,
    blocks: i64,
    blksize: i32,
    flags: u32,
    generation: u32,
    rdev: u32,
    spare: [i64; 2],
}

#[repr(C)]
struct VnodeInfo {
    stat: VinfoStat,
    kind: i32,
    pad: i32,
    fsid: [i32; 2],
}

#[repr(C)]
struct VnodeInfoPath {
    info: VnodeInfo,
    path: [u8; MAXPATHLEN],
}

#[repr(C)]
struct VnodePathInfo {
    cwd: VnodeInfoPath,
    root: VnodeInfoPath,
}

#[repr(C)]
struct RegionInfo {
    protection: u32,
    max_protection: u32,
    inheritance: u32,
    flags: u32,
    offset: u64,
    behavior: u32,
    user_wired_count: u32,
    user_tag: u32,
    pages_resident: u32,
    pages_shared_now_private: u32,
    pages_swapped_out: u32,
    pages_dirtied: u32,
    ref_count: u32,
    shadow_depth: u32,
    share_mode: u32,
    private_pages_resident: u32,
    shared_pages_resident: u32,
    obj_id: u32,
    depth: u32,
    address: u64,
    size: u64,
}

#[repr(C)]
struct RegionWithPath {
    region: RegionInfo,
    vnode: VnodeInfoPath,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FdInfo {
    fd: i32,
    kind: u32,
}

#[repr(C)]
struct FileInfo {
    open_flags: u32,
    status: u32,
    offset: i64,
    kind: i32,
    guard_flags: u32,
}

#[repr(C)]
struct VnodeFdInfo {
    file: FileInfo,
    vnode: VnodeInfoPath,
}

// pipe_fdinfo and socket_fdinfo both begin with the file record, then a
// vinfo_stat, then the object's 64-bit handle. A socket's addresses are in
// the rest, which internet() reads.
#[repr(C)]
struct HandleFdInfo {
    file: FileInfo,
    stat: VinfoStat,
    handle: u64,
    rest: [u8; 1024],
}

/// An IPv4 socket's protocol number, addresses, and state. An unset address is
/// 0.0.0.0:0. `state` is TCP's: 1 listens, 4 is established, and 5 waits to
/// close. It is 0 for UDP.
pub struct Internet {
    pub protocol: i32,
    pub local: SocketAddrV4,
    pub peer: SocketAddrV4,
    pub state: i32,
}

/// The offsets come from observation on macOS 27.3: UDP, TCP, and Unix sockets
/// with addresses that std reports, read back through proc_pidfdinfo. The test
/// descriptors_report_internet_sockets repeats the comparison.
fn internet(rest: &[u8; 1024]) -> Option<Internet> {
    const AF_INET: i32 = 2;
    const TCP: i32 = 6;
    const UDP: i32 = 17;
    let bytes = |at: usize| [rest[at], rest[at + 1], rest[at + 2], rest[at + 3]];
    let word = |at| i32::from_ne_bytes(bytes(at));
    // Ports and addresses are in network order.
    let address = |ip, port| {
        let [high, low, ..] = bytes(port);
        SocketAddrV4::new(bytes(ip).into(), u16::from_be_bytes([high, low]))
    };
    let protocol = word(12);
    if word(16) != AF_INET || !matches!(protocol, TCP | UDP) {
        return None;
    }
    Some(Internet {
        protocol,
        local: address(156, 100),
        peer: address(140, 96),
        state: if protocol == TCP { word(176) } else { 0 },
    })
}

extern "C" {
    fn proc_listallpids(buffer: *mut c_void, size: i32) -> i32;
    fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut c_void, size: i32) -> i32;
    fn proc_pidfdinfo(pid: i32, fd: i32, flavor: i32, buffer: *mut c_void, size: i32) -> i32;
    fn proc_pidpath(pid: i32, buffer: *mut c_void, size: u32) -> i32;
    fn sysctl(
        name: *const i32,
        length: u32,
        old: *mut c_void,
        old_length: *mut usize,
        new: *const c_void,
        new_length: usize,
    ) -> i32;
    fn sysctlbyname(
        name: *const c_char,
        out: *mut u8,
        len: *mut usize,
        new: *const u8,
        size: usize,
    ) -> i32;
    fn getsid(pid: i32) -> i32;
    fn mach_timebase_info(info: *mut [u32; 2]) -> i32;
    fn mach_host_self() -> u32;
    static mach_task_self_: u32;
    fn mach_port_deallocate(task: u32, port: u32) -> i32;
    fn host_statistics64(host: u32, flavor: i32, info: *mut u32, count: *mut u32) -> i32;
    fn host_processor_info(
        host: u32,
        flavor: i32,
        processors: *mut u32,
        info: *mut *mut i32,
        count: *mut u32,
    ) -> i32;
    fn vm_deallocate(task: u32, address: usize, size: usize) -> i32;
}

/// The error of a failed libproc call. A vanished process reads as missing.
fn failure() -> io::Error {
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(ESRCH) {
        io::ErrorKind::NotFound.into()
    } else {
        e
    }
}

/// Fill a record of one flavor. libproc returns the bytes written, and a
/// short record means the flavor or the process is unavailable.
fn info<T>(pid: u32, flavor: i32, arg: u64) -> io::Result<Box<T>> {
    let mut value = Box::<T>::new_uninit();
    // SAFETY: the buffer is size_of::<T>() writable bytes, the size passed.
    // Std has no process table.
    let n = unsafe {
        proc_pidinfo(
            pid as i32,
            flavor,
            arg,
            value.as_mut_ptr().cast(),
            size_of::<T>() as i32,
        )
    };
    if n <= 0 {
        return Err(failure());
    }
    if n as usize != size_of::<T>() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // SAFETY: the kernel wrote the size_of::<T>() bytes, and the fields of
    // these plain records are integers and byte arrays.
    Ok(unsafe { value.assume_init() })
}

fn fd_info<T>(pid: u32, fd: i32, flavor: i32) -> io::Result<Box<T>> {
    let mut value = Box::<T>::new_uninit();
    // SAFETY: clear the size_of::<T>() bytes the box owns before the call
    // fills part of them.
    unsafe { ptr::write_bytes(value.as_mut_ptr(), 0, 1) };
    // SAFETY: the buffer is size_of::<T>() writable bytes, the size passed.
    // Std has no descriptor table of another process.
    let n = unsafe {
        proc_pidfdinfo(
            pid as i32,
            fd,
            flavor,
            value.as_mut_ptr().cast(),
            size_of::<T>() as i32,
        )
    };
    if n <= 0 {
        return Err(failure());
    }
    // SAFETY: cleared, then partly overwritten by the kernel. The fields
    // are integers and byte arrays.
    Ok(unsafe { value.assume_init() })
}

fn text(bytes: &[u8]) -> Vec<u8> {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    bytes[..end].to_vec()
}

/// The PIDs of the process table, ascending.
pub fn pids() -> io::Result<Vec<u32>> {
    loop {
        // SAFETY: a null buffer asks only for the current count.
        let count = unsafe { proc_listallpids(ptr::null_mut(), 0) };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        let room = count as usize + 64;
        let mut list = vec![0i32; room];
        // SAFETY: the buffer holds room integers, and the size is in bytes.
        let n =
            unsafe { proc_listallpids(list.as_mut_ptr().cast(), (room * size_of::<i32>()) as i32) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        // A full buffer may have been truncated. Ask again with more room.
        if (n as usize) < room {
            list.truncate(n as usize);
            let mut pids: Vec<u32> = list.into_iter().map(|p| p as u32).collect();
            pids.sort_unstable();
            pids.dedup();
            return Ok(pids);
        }
    }
}

/// One process. Task counters need the caller's own account or root, and
/// a zombie lacks them, so `counters` can be absent.
pub struct Task {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    pub sid: u32,
    /// Real, effective, and saved IDs.
    pub uid: [u32; 3],
    pub gid: [u32; 3],
    pub comm: Vec<u8>,
    /// proc(5) state letter: R, S, T, or Z.
    pub state: u8,
    /// Major and minor numbers of the controlling terminal.
    pub terminal: Option<(u32, u32)>,
    pub terminal_group: u32,
    pub nice: i32,
    /// Start time since the epoch, in seconds and microseconds.
    pub start: (u64, u64),
    pub counters: Option<Counters>,
}

pub struct Counters {
    pub user_ns: u64,
    pub system_ns: u64,
    pub virtual_bytes: u64,
    pub resident_bytes: u64,
    pub faults: u64,
    pub pageins: u64,
    pub threads: u32,
}

/// mach_absolute_time(3) units to nanoseconds. libproc reports task times
/// in these units.
fn nanoseconds(ticks: u64) -> u64 {
    let mut base = [0u32; 2];
    // SAFETY: mach_timebase_info(3) writes the numerator and denominator.
    if unsafe { mach_timebase_info(&mut base) } != 0 || base[1] == 0 {
        return ticks;
    }
    (u128::from(ticks) * u128::from(base[0]) / u128::from(base[1])) as u64
}

/// The BSD record from sysctl(3) KERN_PROC_PID. libproc refuses
/// PROC_PIDTBSDINFO for another account's process, and sysctl answers for
/// it. The offsets are struct kinfo_proc's in sys/sysctl.h: 648 bytes, the
/// extern_proc then the eproc.
fn kinfo(pid: u32) -> io::Result<BsdInfo> {
    const CTL_KERN: i32 = 1;
    const KERN_PROC: i32 = 14;
    const KERN_PROC_PID: i32 = 1;
    const SIZE: usize = 648;
    let k = sysctl_bytes(&[CTL_KERN, KERN_PROC, KERN_PROC_PID, pid as i32], SIZE)?;
    // A PID with no process returns no record.
    if k.is_empty() {
        return Err(io::ErrorKind::NotFound.into());
    }
    if k.len() != SIZE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let word = |at: usize| u32::from_ne_bytes([k[at], k[at + 1], k[at + 2], k[at + 3]]);
    // p_comm holds 16 characters and a NUL. libproc's comm keeps 15 and
    // its NUL, so the two paths name a process alike.
    let mut comm = [0; 16];
    comm[..15].copy_from_slice(&k[243..258]);
    Ok(BsdInfo {
        flags: 0,
        status: u32::from(k[36]),
        xstatus: 0,
        pid: word(40),
        ppid: word(560),
        // e_ucred: cr_uid, then cr_groups, whose first entry is the
        // effective group.
        uid: word(420),
        gid: word(428),
        // e_pcred: p_ruid, p_svuid, p_rgid, and p_svgid.
        ruid: word(392),
        rgid: word(400),
        svuid: word(396),
        svgid: word(404),
        rfu: 0,
        comm,
        name: [0; 32],
        nfiles: 0,
        pgid: word(564),
        pjobc: 0,
        tdev: word(572),
        tpgid: word(576),
        nice: i32::from(k[242] as i8),
        // p_starttime, a struct timeval.
        start_sec: u64::from_ne_bytes(k[..8].try_into().map_err(|_| io::ErrorKind::InvalidData)?),
        start_usec: u64::from(word(8)),
    })
}

pub fn task(pid: u32) -> io::Result<Task> {
    let (bsd, task) = match info::<TaskAllInfo>(pid, PROC_PIDTASKALLINFO, 0) {
        Ok(all) => {
            let TaskAllInfo { bsd, task } = *all;
            (bsd, Some(task))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(e),
        Err(_) => match info::<BsdInfo>(pid, PROC_PIDTBSDINFO, 0) {
            Ok(bsd) => (*bsd, None),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(e),
            Err(_) => (kinfo(pid)?, None),
        },
    };
    let counters = task.as_ref().map(|t| Counters {
        user_ns: nanoseconds(t.total_user),
        system_ns: nanoseconds(t.total_system),
        virtual_bytes: t.virtual_size,
        resident_bytes: t.resident_size,
        faults: t.faults as u32 as u64,
        pageins: t.pageins as u32 as u64,
        threads: t.threadnum as u32,
    });
    // macOS keeps run state per thread. A live process with a running
    // thread is R, and S otherwise.
    let state = match bsd.status {
        SZOMB => b'Z',
        SSTOP => b'T',
        SIDL => b'S',
        _ if task.as_ref().is_some_and(|t| t.numrunning > 0) => b'R',
        _ => b'S',
    };
    // SAFETY: getsid(2) takes a PID and returns an integer.
    let sid = unsafe { getsid(pid as i32) };
    Ok(Task {
        pid: bsd.pid,
        ppid: bsd.ppid,
        pgid: bsd.pgid,
        sid: sid.max(0) as u32,
        uid: [bsd.ruid, bsd.uid, bsd.svuid],
        gid: [bsd.rgid, bsd.gid, bsd.svgid],
        comm: text(&bsd.comm),
        state,
        // sys/types.h major(3) and minor(3): 8 and 24 bits.
        terminal: (bsd.tdev != NODEV).then_some((bsd.tdev >> 24, bsd.tdev & 0xff_ffff)),
        terminal_group: bsd.tpgid,
        nice: bsd.nice,
        start: (bsd.start_sec, bsd.start_usec),
        counters,
    })
}

/// sys/proc_info.h struct proc_threadinfo.
#[repr(C)]
struct ThreadInfo {
    user_time: u64,
    system_time: u64,
    cpu_usage: i32,
    policy: i32,
    run_state: i32,
    flags: i32,
    sleep_time: i32,
    current_priority: i32,
    priority: i32,
    max_priority: i32,
    name: [u8; 64],
}

/// One thread of a process.
pub struct Thread {
    pub id: u64,
    pub user_ns: u64,
    pub system_ns: u64,
    /// proc(5) state letter: R, S, D, T, or X.
    pub state: u8,
    /// The name pthread_setname_np(3) set, or empty.
    pub name: Vec<u8>,
}

/// The 64-bit IDs of a process's threads, as pthread_threadid_np(3)
/// reports them.
pub fn thread_ids(pid: u32) -> io::Result<Vec<u64>> {
    let mut room = 64;
    loop {
        let mut list = vec![0u64; room];
        let bytes = (room * size_of::<u64>()) as i32;
        // SAFETY: the buffer holds room IDs, and the size is in bytes.
        let n = unsafe {
            proc_pidinfo(
                pid as i32,
                PROC_PIDLISTTHREADIDS,
                0,
                list.as_mut_ptr().cast(),
                bytes,
            )
        };
        if n <= 0 {
            return Err(failure());
        }
        // A full buffer may have been truncated. Ask again with more room.
        if n < bytes {
            list.truncate(n as usize / size_of::<u64>());
            list.sort_unstable();
            return Ok(list);
        }
        room *= 2;
    }
}

pub fn thread(pid: u32, id: u64) -> io::Result<Thread> {
    let t = info::<ThreadInfo>(pid, PROC_PIDTHREADID64INFO, id)?;
    // sys/proc_info.h TH_STATE_RUNNING, STOPPED, WAITING, UNINTERRUPTIBLE,
    // and HALTED.
    let state = match t.run_state {
        1 => b'R',
        2 => b'T',
        4 => b'D',
        5 => b'X',
        _ => b'S',
    };
    Ok(Thread {
        id,
        user_ns: t.user_time,
        system_ns: t.system_time,
        state,
        name: text(&t.name),
    })
}

fn sysctl_bytes(mib: &[i32], room: usize) -> io::Result<Vec<u8>> {
    let mut data = vec![0u8; room];
    let mut length = room;
    // SAFETY: the name has mib.len() integers and the buffer length bytes.
    // A null new value makes the call a read. Std has no sysctl.
    let r = unsafe {
        sysctl(
            mib.as_ptr(),
            mib.len() as u32,
            data.as_mut_ptr().cast(),
            &mut length,
            ptr::null(),
            0,
        )
    };
    if r < 0 {
        return Err(failure());
    }
    data.truncate(length);
    Ok(data)
}

fn sysctl_value<T: Copy>(name: &[u8]) -> io::Result<T> {
    let mut value = MaybeUninit::<T>::zeroed();
    let mut length = size_of::<T>();
    // SAFETY: the name is terminated and the buffer holds length bytes.
    // A null new value makes the call a read. Std has no sysctl.
    let r = unsafe {
        sysctlbyname(
            name.as_ptr().cast(),
            value.as_mut_ptr().cast(),
            &mut length,
            ptr::null(),
            0,
        )
    };
    if r < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: zeroed, then written by the kernel. T is a plain integer record.
    Ok(unsafe { value.assume_init() })
}

/// A process's argument or environment strings, without their NULs.
pub type Strings = Vec<Vec<u8>>;

/// Arguments and environment from sysctl(3) KERN_PROCARGS2: argc, the
/// executable path, padding, then the strings, each terminated by NUL.
pub fn arguments(pid: u32) -> io::Result<(Strings, Strings)> {
    const CTL_KERN: i32 = 1;
    const KERN_ARGMAX: i32 = 8;
    const KERN_PROCARGS2: i32 = 49;
    let max = sysctl_bytes(&[CTL_KERN, KERN_ARGMAX], 4)?;
    let max = i32::from_ne_bytes(max.try_into().map_err(|_| io::ErrorKind::InvalidData)?);
    let data = sysctl_bytes(&[CTL_KERN, KERN_PROCARGS2, pid as i32], max as usize)?;
    let (count, rest) = data.split_at_checked(4).ok_or(io::ErrorKind::InvalidData)?;
    let count = i32::from_ne_bytes(count.try_into().unwrap()).max(0) as usize;
    let mut strings = rest.split(|&b| b == 0);
    strings.next(); // the executable path
    let mut strings = strings.skip_while(|s| s.is_empty());
    let argv: Vec<Vec<u8>> = strings.by_ref().take(count).map(<[u8]>::to_vec).collect();
    let env = strings
        .take_while(|s| !s.is_empty())
        .map(<[u8]>::to_vec)
        .collect();
    Ok((argv, env))
}

pub fn executable(pid: u32) -> io::Result<Vec<u8>> {
    let mut path = vec![0u8; 4 * MAXPATHLEN];
    // SAFETY: the buffer holds path.len() bytes, the size passed.
    let n = unsafe { proc_pidpath(pid as i32, path.as_mut_ptr().cast(), path.len() as u32) };
    if n <= 0 {
        return Err(failure());
    }
    path.truncate(n as usize);
    Ok(path)
}

/// Current and root directories. An unset root is the file system root.
pub fn directories(pid: u32) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let paths = info::<VnodePathInfo>(pid, PROC_PIDVNODEPATHINFO, 0)?;
    let root = text(&paths.root.path);
    Ok((
        text(&paths.cwd.path),
        if root.is_empty() { b"/".to_vec() } else { root },
    ))
}

/// One open descriptor. `kind` names the object type. Files carry their
/// path and identity, and pipes and sockets their kernel handle.
pub struct Descriptor {
    pub fd: i32,
    pub kind: &'static str,
    pub path: Vec<u8>,
    pub device: u32,
    pub inode: u64,
    pub offset: i64,
    /// Kernel open flags: FREAD is 1 and FWRITE is 2.
    pub flags: u32,
    pub handle: u64,
    /// The addresses of an IPv4 TCP or UDP socket.
    pub internet: Option<Internet>,
}

fn listing(pid: u32) -> io::Result<Vec<FdInfo>> {
    // SAFETY: a null buffer asks only for the size the list needs.
    let size = unsafe { proc_pidinfo(pid as i32, PROC_PIDLISTFDS, 0, ptr::null_mut(), 0) };
    if size <= 0 {
        return Err(failure());
    }
    let room = size as usize / size_of::<FdInfo>() + 16;
    let mut list = vec![FdInfo { fd: 0, kind: 0 }; room];
    // SAFETY: the buffer holds room records, and the size is in bytes.
    let n = unsafe {
        proc_pidinfo(
            pid as i32,
            PROC_PIDLISTFDS,
            0,
            list.as_mut_ptr().cast(),
            (room * size_of::<FdInfo>()) as i32,
        )
    };
    if n <= 0 {
        return Err(failure());
    }
    list.truncate(n as usize / size_of::<FdInfo>());
    Ok(list)
}

/// The record of one listed descriptor. A descriptor closed since the
/// listing gives no record.
fn detail(pid: u32, entry: &FdInfo) -> io::Result<Option<Descriptor>> {
    let mut d = Descriptor {
        fd: entry.fd,
        kind: match entry.kind {
            PROX_FDTYPE_VNODE => "vnode",
            PROX_FDTYPE_SOCKET => "socket",
            PROX_FDTYPE_PSHM => "pshm",
            PROX_FDTYPE_PSEM => "psem",
            PROX_FDTYPE_KQUEUE => "kqueue",
            PROX_FDTYPE_PIPE => "pipe",
            PROX_FDTYPE_FSEVENTS => "fsevents",
            _ => "unknown",
        },
        path: Vec::new(),
        device: 0,
        inode: 0,
        offset: 0,
        flags: 0,
        handle: 0,
        internet: None,
    };
    let read = match entry.kind {
        PROX_FDTYPE_VNODE => {
            fd_info::<VnodeFdInfo>(pid, entry.fd, PROC_PIDFDVNODEPATHINFO).map(|v| {
                d.path = text(&v.vnode.path);
                d.device = v.vnode.info.stat.dev;
                d.inode = v.vnode.info.stat.ino;
                d.offset = v.file.offset;
                d.flags = v.file.open_flags;
            })
        }
        PROX_FDTYPE_PIPE | PROX_FDTYPE_SOCKET => {
            let flavor = if entry.kind == PROX_FDTYPE_PIPE {
                PROC_PIDFDPIPEINFO
            } else {
                PROC_PIDFDSOCKETINFO
            };
            fd_info::<HandleFdInfo>(pid, entry.fd, flavor).map(|v| {
                d.handle = v.handle;
                d.flags = v.file.open_flags;
                if entry.kind == PROX_FDTYPE_SOCKET {
                    d.internet = internet(&v.rest);
                }
            })
        }
        _ => Ok(()),
    };
    match read {
        Ok(()) => Ok(Some(d)),
        Err(e) if e.raw_os_error() == Some(9) => Ok(None), // EBADF
        Err(e) => Err(e),
    }
}

pub fn descriptors(pid: u32) -> io::Result<Vec<Descriptor>> {
    let mut out = Vec::new();
    for entry in listing(pid)? {
        out.extend(detail(pid, &entry)?);
    }
    Ok(out)
}

/// One descriptor, without reading the records of the others.
pub fn descriptor(pid: u32, fd: i32) -> io::Result<Descriptor> {
    listing(pid)?
        .iter()
        .find(|e| e.fd == fd)
        .map(|e| detail(pid, e))
        .transpose()?
        .flatten()
        .ok_or_else(|| io::ErrorKind::NotFound.into())
}

/// One mapped region. Protection bits are VM_PROT_READ (1), WRITE (2),
/// and EXECUTE (4). A file mapping has a path and identity.
pub struct Region {
    pub start: u64,
    pub end: u64,
    pub protection: u32,
    pub shared: bool,
    pub offset: u64,
    pub device: u32,
    pub inode: u64,
    pub path: Vec<u8>,
}

pub fn regions(pid: u32) -> io::Result<Vec<Region>> {
    // mach/vm_region.h share modes that other tasks can see.
    const SM_SHARED: u32 = 4;
    const SM_TRUESHARED: u32 = 5;
    const SM_SHARED_ALIASED: u32 = 7;
    let mut out: Vec<Region> = Vec::new();
    let mut address = 0u64;
    loop {
        let r = match info::<RegionWithPath>(pid, PROC_PIDREGIONPATHINFO, address) {
            Ok(r) => r,
            // The walk ends past the last region.
            Err(e) if e.raw_os_error() == Some(22) && !out.is_empty() => break, // EINVAL
            Err(e) if e.kind() == io::ErrorKind::NotFound && !out.is_empty() => break,
            Err(e) => return Err(e),
        };
        let start = r.region.address;
        let end = start.saturating_add(r.region.size);
        if end <= address {
            break;
        }
        out.push(Region {
            start,
            end,
            protection: r.region.protection,
            shared: matches!(
                r.region.share_mode,
                SM_SHARED | SM_TRUESHARED | SM_SHARED_ALIASED
            ),
            offset: r.region.offset,
            device: r.vnode.info.stat.dev,
            inode: r.vnode.info.stat.ino,
            path: text(&r.vnode.path),
        });
        address = end;
    }
    Ok(out)
}

/// Seconds and microseconds since the epoch at boot, sysctl(3) kern.boottime.
pub fn boot_time() -> io::Result<(i64, i64)> {
    let [sec, usec] = sysctl_value::<[i64; 2]>(b"kern.boottime\0")?;
    Ok((sec, usec & 0xffff_ffff))
}

/// Physical memory and swap in bytes. `available` follows the system's
/// used-memory accounting: anonymous pages that are not purgeable, wired
/// pages, and compressed pages are in use, and the rest is available.
pub struct Memory {
    pub total: u64,
    pub free: u64,
    pub available: u64,
    pub active: u64,
    pub inactive: u64,
    pub wired: u64,
    pub compressed: u64,
    pub file_backed: u64,
    pub swap_total: u64,
    pub swap_free: u64,
}

pub fn memory() -> io::Result<Memory> {
    const HOST_VM_INFO64: i32 = 4;
    let total = sysctl_value::<u64>(b"hw.memsize\0")?;
    let page = sysctl_value::<u64>(b"hw.pagesize\0")?;
    // vm.swapusage, struct xsw_usage: total, available, used, page size.
    let swap = sysctl_value::<[u64; 4]>(b"vm.swapusage\0")?;
    // mach/vm_statistics.h vm_statistics64, read as 32-bit words.
    let mut words = [0u32; 64];
    let mut count = words.len() as u32;
    // SAFETY: mach_host_self(3) returns a send right that is released below.
    let host = unsafe { mach_host_self() };
    // SAFETY: the buffer holds count integers, and the call lowers count to
    // the words it wrote.
    let r = unsafe { host_statistics64(host, HOST_VM_INFO64, words.as_mut_ptr(), &mut count) };
    // SAFETY: release the host port right obtained above.
    unsafe { mach_port_deallocate(mach_task_self_, host) };
    if r != 0 || count < 36 {
        return Err(io::Error::other("host memory statistics unavailable"));
    }
    let pages = |i: usize| u64::from(words[i]) * page;
    let (free, active, inactive, wired) = (pages(0), pages(1), pages(2), pages(3));
    let (purgeable, speculative) = (pages(22), pages(23));
    let (compressed, file_backed, anonymous) = (pages(32), pages(34), pages(35));
    let used = anonymous.saturating_sub(purgeable) + wired + compressed;
    Ok(Memory {
        total,
        free: free.saturating_sub(speculative),
        available: total.saturating_sub(used),
        active,
        inactive,
        wired,
        compressed,
        file_backed,
        swap_total: swap[0],
        swap_free: swap[1],
    })
}

/// Clock ticks per processor in user, system, idle, and nice time,
/// host_processor_info(3) PROCESSOR_CPU_LOAD_INFO.
pub fn processor_ticks() -> io::Result<Vec<[u64; 4]>> {
    const PROCESSOR_CPU_LOAD_INFO: i32 = 2;
    let mut processors = 0u32;
    let mut info: *mut i32 = ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: mach_host_self(3) returns a send right that is released below.
    let host = unsafe { mach_host_self() };
    // SAFETY: the call stores a buffer it allocated in our task, with its
    // processor and word counts, in the three out parameters.
    let r = unsafe {
        host_processor_info(
            host,
            PROCESSOR_CPU_LOAD_INFO,
            &mut processors,
            &mut info,
            &mut count,
        )
    };
    // SAFETY: release the host port right obtained above.
    unsafe { mach_port_deallocate(mach_task_self_, host) };
    if r != 0 || info.is_null() {
        return Err(io::Error::other("processor load unavailable"));
    }
    // SAFETY: the kernel wrote count words at info.
    let words = unsafe { std::slice::from_raw_parts(info, count as usize) };
    let ticks = words
        .chunks_exact(4)
        .take(processors as usize)
        .map(|w| [w[0], w[1], w[2], w[3]].map(|t| u64::from(t as u32)))
        .collect();
    // SAFETY: return the buffer the call allocated, with its byte size.
    unsafe {
        vm_deallocate(
            mach_task_self_,
            info as usize,
            count as usize * size_of::<i32>(),
        )
    };
    Ok(ticks)
}

pub fn sigqueue(_pid: i32, _signal: i32, _value: i32) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "queued signals are not supported",
    ))
}

pub fn record_lock_owner(fd: BorrowedFd<'_>) -> io::Result<Option<i32>> {
    // sys/fcntl.h struct flock: start, length, PID, type, whence.
    #[repr(C)]
    struct Lock {
        start: i64,
        len: i64,
        pid: i32,
        kind: i16,
        whence: i16,
    }
    const F_GETLK: i32 = 7;
    const F_RDLCK: i16 = 1;
    const F_UNLCK: i16 = 2;
    let mut lock = Lock {
        start: 0,
        len: 0,
        pid: 0,
        kind: F_RDLCK,
        whence: 0,
    };
    super::query_lock(fd, F_GETLK, &mut lock)?;
    Ok((lock.kind != F_UNLCK).then_some(lock.pid))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The spin tests compare one busy thread with the wall clock, so
    // only one spins at a time.
    static SPIN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn records_match_the_kernel_sizes() {
        let me = std::process::id();
        // info() rejects a record of any other length than its type.
        let t = task(me).unwrap();
        assert_eq!(t.pid, me);
        assert_eq!(t.ppid, std::os::unix::process::parent_id());
        assert!(t.counters.is_some());
        assert!(directories(me).unwrap().0.starts_with(b"/"));
        assert!(executable(me).unwrap().starts_with(b"/"));
        let (argv, _) = arguments(me).unwrap();
        assert_eq!(argv.len(), std::env::args_os().count());
        assert!(pids().unwrap().contains(&me));
        let regions = regions(me).unwrap();
        assert!(regions.windows(2).all(|w| w[0].end <= w[1].start));
        assert!(regions
            .iter()
            .any(|r| r.inode != 0 && r.path.starts_with(b"/")));
    }

    // sysctl's record of this process agrees with libproc's, field by field,
    // and it answers for launchd, which libproc refuses to another account.
    #[test]
    fn kinfo_matches_libproc() {
        let me = std::process::id();
        let a = info::<BsdInfo>(me, PROC_PIDTBSDINFO, 0).unwrap();
        let b = kinfo(me).unwrap();
        assert_eq!(
            (a.pid, a.ppid, a.pgid, a.status, a.comm, a.tdev, a.tpgid, a.nice),
            (b.pid, b.ppid, b.pgid, b.status, b.comm, b.tdev, b.tpgid, b.nice)
        );
        assert_eq!(
            [a.uid, a.gid, a.ruid, a.rgid, a.svuid, a.svgid],
            [b.uid, b.gid, b.ruid, b.rgid, b.svuid, b.svgid]
        );
        assert_eq!((a.start_sec, a.start_usec), (b.start_sec, b.start_usec));
        assert_eq!(
            kinfo(u32::MAX >> 1).err().map(|e| e.kind()),
            Some(io::ErrorKind::NotFound)
        );
        let launchd = task(1).unwrap();
        assert_eq!((launchd.pid, launchd.ppid, launchd.uid), (1, 0, [0; 3]));
        assert!(launchd.start.0 > 0);
    }

    #[test]
    fn descriptors_report_files_and_pipes() {
        let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let (reader, _writer) = std::io::pipe().unwrap();
        use std::os::fd::AsRawFd;
        let list = descriptors(std::process::id()).unwrap();
        let find = |fd: i32| list.iter().find(|d| d.fd == fd).unwrap();
        let entry = find(file.as_raw_fd());
        assert_eq!(entry.kind, "vnode");
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata().unwrap();
        assert_eq!(
            (u64::from(entry.device), entry.inode),
            (meta.dev() as u64, meta.ino())
        );
        assert_eq!(entry.flags & 3, 1);
        let pipe = find(reader.as_raw_fd());
        assert_eq!(pipe.kind, "pipe");
        assert_ne!(pipe.handle, 0);
    }

    // The offsets were measured on sockets whose addresses std reports, and
    // this compares them the same way.
    #[test]
    fn descriptors_report_internet_sockets() {
        use std::{
            net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpListener, TcpStream, UdpSocket},
            os::fd::AsRawFd,
        };
        let v4 = |addr: SocketAddr| match addr {
            SocketAddr::V4(addr) => addr,
            SocketAddr::V6(_) => panic!("{addr}"),
        };
        let any = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0);
        let bound = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let wildcard = UdpSocket::bind(any).unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (unix, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let list = descriptors(std::process::id()).unwrap();
        let find = |fd: i32| {
            let d = list.iter().find(|d| d.fd == fd).unwrap();
            assert_eq!(d.kind, "socket");
            d.internet
                .as_ref()
                .map(|s| (s.protocol, s.local, s.peer, s.state))
        };
        for socket in [&bound, &wildcard] {
            let local = v4(socket.local_addr().unwrap());
            assert_eq!(find(socket.as_raw_fd()), Some((17, local, any, 0)));
        }
        let local = v4(listener.local_addr().unwrap());
        assert_eq!(find(listener.as_raw_fd()), Some((6, local, any, 1)));
        let ours = v4(client.local_addr().unwrap());
        assert_eq!(find(client.as_raw_fd()), Some((6, ours, local, 4)));
        assert_eq!(find(unix.as_raw_fd()), None);
        if let Ok(v6) = UdpSocket::bind((std::net::Ipv6Addr::LOCALHOST, 0)) {
            let list = descriptors(std::process::id()).unwrap();
            let d = list.iter().find(|d| d.fd == v6.as_raw_fd()).unwrap();
            assert!(d.internet.is_none());
        }
    }

    #[test]
    fn processor_time_is_in_nanoseconds() {
        // Spin for 80 ms of wall time and check the process total against
        // the wall clock. Mach time units on Apple silicon are about 41 ns,
        // so a total in those units would fall below the lower bound.
        let _spin = SPIN.lock().unwrap_or_else(|e| e.into_inner());
        let start = std::time::Instant::now();
        let before = task(std::process::id()).unwrap().counters.unwrap();
        let mut x = 0u64;
        while start.elapsed() < std::time::Duration::from_millis(80) {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        let after = task(std::process::id()).unwrap().counters.unwrap();
        let spent = (after.user_ns + after.system_ns) - (before.user_ns + before.system_ns);
        // Other test threads also run, but the process cannot use more than
        // its processors for the wall time, and the spinning thread gets a
        // share of it.
        let cpus = std::thread::available_parallelism().unwrap().get() as u64;
        let limit = (start.elapsed().as_nanos() as u64 + 5_000_000) * cpus;
        assert!(spent <= limit, "{spent}");
        assert!(spent >= 20_000_000, "{spent}");
    }

    // The same spin, measured on this thread alone. Its ID is the one
    // pthread_threadid_np(3) reports.
    #[test]
    fn thread_time_is_in_nanoseconds() {
        extern "C" {
            fn pthread_threadid_np(thread: usize, id: *mut u64) -> i32;
        }
        let mut id = 0;
        // SAFETY: a null thread names the caller, and id is writable.
        assert_eq!(unsafe { pthread_threadid_np(0, &mut id) }, 0);
        let me = std::process::id();
        assert!(thread_ids(me).unwrap().contains(&id));
        let _spin = SPIN.lock().unwrap_or_else(|e| e.into_inner());
        let start = std::time::Instant::now();
        let before = thread(me, id).unwrap();
        let mut x = 0u64;
        while start.elapsed() < std::time::Duration::from_millis(80) {
            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(7));
        }
        let after = thread(me, id).unwrap();
        assert_eq!(after.state, b'R');
        let spent = (after.user_ns + after.system_ns) - (before.user_ns + before.system_ns);
        assert!(
            spent <= start.elapsed().as_nanos() as u64 + 5_000_000,
            "{spent}"
        );
        assert!(spent >= 20_000_000, "{spent}");
    }

    #[test]
    fn host_totals() {
        let m = memory().unwrap();
        assert!(m.total > 0 && m.available <= m.total && m.free <= m.total);
        let cpus = processor_ticks().unwrap();
        assert_eq!(
            cpus.len(),
            std::thread::available_parallelism().unwrap().get()
        );
        let (boot, _) = boot_time().unwrap();
        assert!(boot > 0);
    }

    // A child takes a whole-file write lock with F_SETLK (sys/fcntl.h: 8,
    // F_WRLCK 3), because F_GETLK skips the caller's own locks.
    #[test]
    fn record_lock_reports_the_child() {
        use std::{
            io::{Read, Write},
            os::fd::AsFd,
            process::{Command, Stdio},
        };
        #[repr(C)]
        struct Lock {
            start: i64,
            len: i64,
            pid: i32,
            kind: i16,
            whence: i16,
        }
        if let Some(path) = std::env::var_os("BU_SYS_LOCK_FILE") {
            let file = std::fs::File::options().write(true).open(path).unwrap();
            let mut lock = Lock {
                start: 0,
                len: 0,
                pid: 0,
                kind: 3,
                whence: 0,
            };
            super::super::query_lock(file.as_fd(), 8, &mut lock).unwrap();
            std::io::stdout().write_all(b"!").unwrap();
            std::io::stdout().flush().unwrap();
            std::io::stdin().read_exact(&mut [0]).unwrap();
            return;
        }
        let path = std::env::temp_dir().join(format!("bu-sys-lock-{}", std::process::id()));
        let file = std::fs::File::create_new(&path).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "procinfo::macos::tests::record_lock_reports_the_child",
            ])
            .args(["--nocapture"])
            .env("BU_SYS_LOCK_FILE", &path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = child.stdout.take().unwrap();
        let mut byte = [0];
        while byte != [b'!'] {
            out.read_exact(&mut byte).unwrap();
        }
        let owner = record_lock_owner(file.as_fd());
        child.stdin.take().unwrap().write_all(b"!").unwrap();
        assert!(child.wait().unwrap().success());
        std::fs::remove_file(path).unwrap();
        assert_eq!(owner.unwrap(), Some(child.id() as i32));
        assert_eq!(record_lock_owner(file.as_fd()).unwrap(), None);
    }
}
