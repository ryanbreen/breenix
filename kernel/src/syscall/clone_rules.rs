//! What clone(2) and clone3(2) take, and which of it is refused, before a
//! process is looked at. Where the page leaves the errno or the order of two
//! refusals open, it is what Linux 7.0 answered when asked
//! (`userspace/programs/src/clone_cases.txt`).

use super::errno::{E2BIG, EINVAL};

// The flags (rust-lang libc crate).
pub const CLONE_VM: u64 = 0x0000_0100;
pub const CLONE_FS: u64 = 0x0000_0200;
pub const CLONE_FILES: u64 = 0x0000_0400;
pub const CLONE_SIGHAND: u64 = 0x0000_0800;
pub const CLONE_PIDFD: u64 = 0x0000_1000;
pub const CLONE_PTRACE: u64 = 0x0000_2000;
pub const CLONE_VFORK: u64 = 0x0000_4000;
pub const CLONE_PARENT: u64 = 0x0000_8000;
pub const CLONE_THREAD: u64 = 0x0001_0000;
pub const CLONE_SYSVSEM: u64 = 0x0004_0000;
pub const CLONE_SETTLS: u64 = 0x0008_0000;
pub const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
pub const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
pub const CLONE_DETACHED: u64 = 0x0040_0000;
pub const CLONE_UNTRACED: u64 = 0x0080_0000;
pub const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
pub const CLONE_CLEAR_SIGHAND: u64 = 1 << 32;
pub const CLONE_INTO_CGROUP: u64 = 1 << 33;

/// The low byte of clone(2)'s flags: the signal the parent gets when the child
/// ends. clone3 has a field for it.
pub const CSIGNAL: u64 = 0xff;
pub const SIGCHLD: u64 = 17;
const NSIG: u64 = 64;

/// clone3's `struct clone_args`, of which a caller may know less or more than
/// the kernel does: its first 64 bytes always, and what is missing is 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CloneArgs {
    pub flags: u64,
    pub pidfd: u64,
    pub child_tid: u64,
    pub parent_tid: u64,
    pub exit_signal: u64,
    pub stack: u64,
    pub stack_size: u64,
    pub tls: u64,
    pub set_tid: u64,
    pub set_tid_size: u64,
    pub cgroup: u64,
}

/// The bytes of the struct: eleven words.
pub const ARGS_SIZE: usize = 88;

impl From<[u64; ARGS_SIZE / 8]> for CloneArgs {
    fn from(words: [u64; ARGS_SIZE / 8]) -> Self {
        let [flags, pidfd, child_tid, parent_tid, exit_signal, stack, stack_size, tls, set_tid, set_tid_size, cgroup] = words;
        Self { flags, pidfd, child_tid, parent_tid, exit_signal, stack, stack_size, tls, set_tid, set_tid_size, cgroup }
    }
}

/// The first version of the struct, which is the least that clone3 takes.
const ARGS_SIZE_VER0: u64 = 64;
/// A longer struct than a page is E2BIG unread.
const ARGS_SIZE_MAX: u64 = 4096;
/// The most numbers that set_tid can hold, one for each PID namespace a
/// process can be in.
pub const MAX_PID_NS_LEVEL: u64 = 32;

/// The size that clone3 was given: how much of the struct to read, and how many
/// bytes past it have to be 0.
pub fn args_size(size: u64) -> Result<(usize, usize), i32> {
    match size {
        ..ARGS_SIZE_VER0 => Err(EINVAL),
        ARGS_SIZE_VER0..=ARGS_SIZE_MAX => {
            let known = (size as usize).min(ARGS_SIZE);
            Ok((known, size as usize - known))
        }
        _ => Err(E2BIG),
    }
}

/// Where clone(2) has its thread pointer: the two processors that Breenix runs
/// on differ in the last two arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    /// flags, stack, parent_tid, child_tid, tls.
    X86_64,
    /// flags, stack, parent_tid, tls, child_tid.
    Aarch64,
}

/// This processor's order.
pub const ORDER: Order = if cfg!(target_arch = "x86_64") { Order::X86_64 } else { Order::Aarch64 };

/// What a clone asks for, by either call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Request {
    /// The flags, without clone(2)'s exit signal.
    pub flags: u64,
    /// The signal that the parent gets when the child ends, 0 for none. Any
    /// that is not one, which only clone(2) lets through, sends none.
    pub exit_signal: u8,
    /// The child's stack pointer at first, 0 for its creator's.
    pub stack: u64,
    pub tls: u64,
    pub parent_tid: u64,
    pub child_tid: u64,
    pub pidfd: u64,
    /// The address of the thread numbers asked for, and how many.
    pub set_tid: (u64, u64),
    /// CLONE_INTO_CGROUP's descriptor.
    pub cgroup: Option<i32>,
}

/// clone(2)'s arguments: the flags are its low 32 bits, and the exit signal
/// their low byte. CLONE_PIDFD stores the descriptor where CLONE_PARENT_SETTID
/// stores the number.
pub fn from_clone(order: Order, args: [u64; 5]) -> Result<Request, i32> {
    let [flags, stack, parent_tid, fourth, fifth] = args;
    let (child_tid, tls) = match order {
        Order::X86_64 => (fourth, fifth),
        Order::Aarch64 => (fifth, fourth),
    };
    let mut flags = flags & u64::from(u32::MAX);
    let exit_signal = (flags & CSIGNAL) as u8;
    flags &= !CSIGNAL;
    if flags & CLONE_PIDFD != 0 && flags & (CLONE_PARENT_SETTID | CLONE_DETACHED) != 0 {
        return Err(EINVAL);
    }
    // A flag that no longer means anything to clone(2), and none of clone3's.
    flags &= !CLONE_DETACHED;
    let request = Request {
        flags,
        exit_signal,
        stack,
        tls,
        parent_tid,
        child_tid,
        pidfd: parent_tid,
        ..Request::default()
    };
    together(&request)?;
    Ok(request)
}

/// clone3's struct, of which the caller has read what it was given. `limit` is
/// where user addresses end.
pub fn from_clone3(args: &CloneArgs, limit: u64) -> Result<Request, i32> {
    const KNOWN: u64 = CLONE_VM
        | CLONE_FS
        | CLONE_FILES
        | CLONE_SIGHAND
        | CLONE_PIDFD
        | CLONE_PTRACE
        | CLONE_VFORK
        | CLONE_PARENT
        | CLONE_THREAD
        | NEW_KINDS
        | CLONE_SYSVSEM
        | CLONE_SETTLS
        | CLONE_PARENT_SETTID
        | CLONE_CHILD_CLEARTID
        | CLONE_UNTRACED
        | CLONE_CHILD_SETTID
        | CLONE_IO
        | CLONE_CLEAR_SIGHAND
        | CLONE_INTO_CGROUP;
    if args.set_tid_size > MAX_PID_NS_LEVEL
        || (args.set_tid == 0) != (args.set_tid_size == 0)
        || args.exit_signal > NSIG
        || args.flags & CLONE_INTO_CGROUP != 0 && args.cgroup > i32::MAX as u64
        || args.flags & !KNOWN != 0
        || args.flags & (CLONE_THREAD | CLONE_PARENT) != 0 && args.exit_signal != 0
        || args.flags & CLONE_PIDFD != 0 && args.flags & CLONE_PARENT_SETTID != 0 && args.pidfd == args.parent_tid
        || (args.stack == 0) != (args.stack_size == 0)
    {
        return Err(EINVAL);
    }
    let stack = args.stack.checked_add(args.stack_size).filter(|&top| top <= limit).ok_or(EINVAL)?;
    let request = Request {
        flags: args.flags,
        exit_signal: args.exit_signal as u8,
        stack,
        tls: args.tls,
        parent_tid: args.parent_tid,
        child_tid: args.child_tid,
        pidfd: args.pidfd,
        set_tid: (args.set_tid, args.set_tid_size),
        cgroup: (args.flags & CLONE_INTO_CGROUP != 0).then_some(args.cgroup as i32),
    };
    together(&request)?;
    Ok(request)
}

/// CLONE_IO is taken and changes nothing, because there is no I/O context to
/// share, and so is CLONE_PTRACE: a tracer follows what it asked to follow.
const CLONE_IO: u64 = 0x8000_0000;
/// CLONE_NEWNS, NEWCGROUP, NEWUTS, NEWIPC, NEWUSER, NEWPID, and NEWNET, of which
/// `namespace_rules` refuses those that Breenix has not. It has no CLONE_NEWTIME
/// (0x80) either, which only clone3 can ask for.
const NEW_KINDS: u64 = 0x0002_0000 | 0x7e00_0000;

/// The flags that do not go together, by either call. Those about namespaces
/// are `namespace_rules::clone`'s.
fn together(request: &Request) -> Result<(), i32> {
    let has = |flag: u64| request.flags & flag != 0;
    if has(CLONE_THREAD) && !has(CLONE_SIGHAND)
        || has(CLONE_SIGHAND) && (!has(CLONE_VM) || has(CLONE_CLEAR_SIGHAND))
    {
        return Err(EINVAL);
    }
    Ok(())
}

/// How many numbers `set_tid` can name for a child in a PID namespace `level` deep: one
/// for each that it is in, of which the first is level 0.
pub fn levels(count: usize, level: u32) -> Result<(), i32> {
    if count > level as usize + 1 { Err(EINVAL) } else { Ok(()) }
}

/// A number that `set_tid` asks for, which is below `limit`.
pub fn chosen_number(asked: i32, limit: u32) -> Result<u32, i32> {
    u32::try_from(asked).ok().filter(|&number| (1..limit).contains(&number)).ok_or(EINVAL)
}

/// Whether wait(2) with `options` asks about a child with `exit_signal`:
/// without __WALL about one that sends SIGCHLD, or with __WCLONE about one
/// that does not.
pub fn waited_for(exit_signal: u8, wall: bool, wclone: bool) -> bool {
    wall || wclone == (u64::from(exit_signal) != SIGCHLD)
}
