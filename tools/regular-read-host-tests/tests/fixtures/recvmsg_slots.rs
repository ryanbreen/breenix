extern crate alloc;
#[allow(dead_code)] // This fixture only exercises descriptor-number staging.
#[path = STAGING_PATH]
mod staging;

use std::cell::RefCell;

const ENOMEM: i32 = 12;
const EMFILE: i32 = 24;
const EFAULT: i32 = 14;
const CMSG_HDR: usize = 16;
const SCM_MAX_FD: usize = 253;
const MSG_WAITALL: u32 = 0x100;
const MSG_PEEK: u32 = 2;
const SOCK_STREAM: u16 = 1;
const AF_UNIX: u16 = 1;
const SOL_SOCKET: i32 = 1;
const SCM_RIGHTS: i32 = 1;
const MSG_CMSG_CLOEXEC: u32 = 1 << 30;
const MSG_CTRUNC: u32 = 8;
const MSGHDR_NAMELEN: u64 = 8;
const MSGHDR_CONTROLLEN: u64 = 40;
const MSGHDR_FLAGS: u64 = 48;

#[derive(Debug, PartialEq, Eq)]
pub enum SyscallResult {
    Ok(u64),
    Err(u64),
}

fn to_result(result: Result<u64, i32>) -> SyscallResult {
    match result {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MsgHdr {
    name: u64,
    namelen: u32,
    iov: u64,
    iovlen: u64,
    control: u64,
    controllen: u64,
    flags: i32,
}

struct IoVec {
    base: u64,
    len: u64,
}
struct FileDescriptor {
    flags: u32,
}
mod flags {
    pub const FD_CLOEXEC: u32 = 1;
}

struct State {
    held: Vec<i32>,
    installed: Vec<i32>,
    stop: Option<i32>,
    queued: bool,
    /// The installing thread is one an exec's kill marked: `install` is
    /// refused and gives its slots back, as socket.rs and ipc/fd.rs do.
    refuse: bool,
    /// A user address whose `copy_to_user` faults.
    fault_at: Option<u64>,
}
thread_local! {
    static STATE: RefCell<State> = const { RefCell::new(State {
        held: Vec::new(), installed: Vec::new(), stop: None, queued: true,
        refuse: false, fault_at: None,
    }) };
}

impl State {
    fn try_reserve_slot(&mut self) -> Result<i32, i32> {
        if !self.held.is_empty() {
            if let Some(errno) = self.stop {
                return Err(errno);
            }
        }
        let fd = 10 + self.held.len() as i32;
        self.held.push(fd);
        Ok(fd)
    }
    fn release_reserved(&mut self, fd: i32) {
        self.held.retain(|&held| held != fd);
    }
}

fn with_table<R>(f: impl FnOnce(&mut State) -> R) -> Result<R, i32> {
    Ok(STATE.with(|state| f(&mut state.borrow_mut())))
}
fn unhold(slots: &[i32]) {
    with_table(|table| {
        for &fd in slots {
            table.release_reserved(fd);
        }
    })
    .unwrap();
}
fn install(slots: &[i32], entries: impl IntoIterator<Item = FileDescriptor>) -> usize {
    with_table(|state| {
        if state.refuse {
            for &fd in slots {
                state.release_reserved(fd);
            }
            // A CLONE_FILES sharer installs at the first number given back,
            // before the recvmsg's next PROCESS_MANAGER hold.
            if let Some(&fd) = slots.first() {
                state.installed.push(fd);
            }
            return 0;
        }
        let mut installed = 0;
        for (&fd, entry) in slots.iter().zip(entries) {
            assert!(state.held.contains(&fd));
            assert_eq!(entry.flags, 0);
            state.release_reserved(fd);
            state.installed.push(fd);
            installed += 1;
        }
        installed
    })
    .unwrap()
}
fn close_own(slots: &[i32]) {
    with_table(|table| table.installed.retain(|fd| !slots.contains(fd))).unwrap();
}
fn discard_rights(rights: impl IntoIterator<Item = FileDescriptor>) {
    let _ = rights.into_iter().count();
}
fn cmsg_align(len: usize) -> usize {
    (len + 7) & !7
}

mod memory {
    pub mod layout {
        pub fn is_valid_user_range(addr: u64, len: usize) -> bool {
            addr != 0 && len == 1
        }
    }
}

mod userptr {
    pub fn copy_from_user<T: Copy>(p: *const T) -> Result<T, u64> {
        Ok(unsafe { p.read_unaligned() })
    }
    pub fn copy_to_user<T: Copy>(p: *mut T, value: &T) -> Result<(), u64> {
        if super::STATE.with(|state| state.borrow().fault_at) == Some(p as u64) {
            return Err(14);
        }
        unsafe { p.write_unaligned(*value) };
        Ok(())
    }
    pub fn write_user_bytes(p: u64, data: *const u8, count: usize) -> Result<(), u64> {
        unsafe { std::ptr::copy_nonoverlapping(data, p as *mut u8, count) };
        Ok(())
    }
}

fn user(result: Result<(), u64>) -> Result<(), i32> {
    result.map_err(|e| e as i32)
}
struct Socket {
    family: u16,
    kind: u16,
    proto: SocketProto,
}
#[allow(dead_code)] // The fixture's socket is AF_UNIX; Tcp names the byte path recvmsg checks for.
enum SocketProto {
    Tcp(()),
    Unix,
}
const MSG_OOB: u32 = 1;
fn socket_from_fd(_fd: i32) -> Result<(Socket, u32), i32> {
    Ok((Socket { family: AF_UNIX, kind: SOCK_STREAM, proto: SocketProto::Unix }, 0))
}
fn receive_bytes(
    _socket: &Socket,
    _msg: &mut RecvMsg,
    _deliver: &mut dyn FnMut(usize, &[u8]) -> Result<(), i32>,
) -> Result<usize, i32> {
    unreachable!("the fixture's socket is AF_UNIX")
}
fn scatter_at(_iovs: &[IoVec], _skip: usize, _data: &[u8]) -> Result<(), i32> {
    unreachable!("the fixture's socket is AF_UNIX")
}
fn is_nonblocking(_status: u32, _flags: u32) -> bool {
    false
}
fn read_iovecs(ptr: u64, _count: u64) -> Result<(Vec<IoVec>, usize), i32> {
    Ok((vec![IoVec { base: ptr, len: 1 }], 1))
}
fn scatter(iovs: &[IoVec], bytes: &[u8]) -> Result<(), i32> {
    user(userptr::write_user_bytes(
        iovs[0].base,
        bytes.as_ptr(),
        bytes.len(),
    ))
}
fn write_from(_from: Option<&()>, _addr: u64, _len: u64) -> Result<(), i32> {
    unreachable!()
}

struct RecvMsg {
    cap: usize,
    data: Vec<u8>,
    rights: Vec<FileDescriptor>,
    from: Option<()>,
    out_flags: u32,
}
fn new_recv(cap: usize, _flags: u32, _nonblock: bool) -> RecvMsg {
    RecvMsg {
        cap,
        data: vec![b'x'],
        rights: Vec::new(),
        from: None,
        out_flags: 0,
    }
}
fn receive(
    _socket: &Socket,
    msg: &mut RecvMsg,
    deliver: &mut dyn FnMut(&mut RecvMsg) -> Result<(), i32>,
) -> Result<usize, i32> {
    STATE.with(|state| assert!(state.borrow().queued));
    msg.rights = vec![FileDescriptor { flags: 1 }, FileDescriptor { flags: 1 }];
    deliver(msg)?;
    STATE.with(|state| state.borrow_mut().queued = false);
    Ok(1)
}

// HOLD_PREFIX
// DELIVER_RIGHTS
// RECVMSG

#[test]
fn allocation_failure_is_retryable_but_a_full_table_truncates() {
    let mut payload = 0u8;
    let mut control = [0u8; 24];
    let mut hdr = MsgHdr {
        name: 0,
        namelen: 19,
        iov: &mut payload as *mut u8 as u64,
        iovlen: 1,
        control: control.as_mut_ptr() as u64,
        controllen: 24,
        flags: 0,
    };
    let ptr = &mut hdr as *mut MsgHdr as u64;
    STATE.with(|state| state.borrow_mut().stop = Some(ENOMEM));
    assert_eq!(sys_recvmsg(0, ptr, 0), SyscallResult::Err(ENOMEM as u64));
    assert_eq!(
        (payload, hdr.namelen, hdr.controllen, hdr.flags),
        (0, 19, 24, 0)
    );
    assert_eq!(control, [0; 24]);
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        assert!(state.queued);
        assert!(state.held.is_empty());
        assert!(state.installed.is_empty());
        state.stop = Some(EMFILE);
    });
    assert_eq!(sys_recvmsg(0, ptr, 0), SyscallResult::Ok(1));
    assert_eq!(payload, b'x');
    assert_eq!(hdr.flags as u32 & MSG_CTRUNC, MSG_CTRUNC);
    assert_eq!(i32::from_ne_bytes(control[16..20].try_into().unwrap()), 10);
    STATE.with(|state| {
        let state = state.borrow();
        assert!(!state.queued);
        assert!(state.held.is_empty());
        assert_eq!(state.installed, [10]);
    });
}

#[test]
fn a_refused_install_is_not_rolled_back() {
    // #3371 third review, Major 1: the rights' install is refused (an exec's
    // kill marked this thread), a sharer takes slot 10, and the final header
    // copy faults. The rollback closes only what this call installed.
    let mut payload = 0u8;
    let mut control = [0u8; 24];
    let mut hdr = MsgHdr {
        name: 0,
        namelen: 19,
        iov: &mut payload as *mut u8 as u64,
        iovlen: 1,
        control: control.as_mut_ptr() as u64,
        controllen: 24,
        flags: 0,
    };
    let ptr = &mut hdr as *mut MsgHdr as u64;
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.refuse = true;
        state.fault_at = Some(ptr + MSGHDR_CONTROLLEN);
    });
    assert_eq!(sys_recvmsg(0, ptr, 0), SyscallResult::Err(EFAULT as u64));
    STATE.with(|state| {
        let state = state.borrow();
        assert!(state.held.is_empty());
        assert_eq!(state.installed, [10], "the rollback closed the sharer's descriptor");
    });
}
