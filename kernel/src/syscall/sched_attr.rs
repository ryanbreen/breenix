//! struct sched_attr and the checks of sched_setattr(2) and sched_getattr(2),
//! without the kernel: the layout, the size rules, and what a request asks
//! for. `syscall/sched.rs` applies them to a thread.
//!
//! Sources: sched_setattr(2) gives the structure, its fields, the 48-byte
//! initial version, and the errors. The flag values are the rust-lang libc
//! crate's (0.2.192, `linux/mod.rs` SCHED_FLAG_*), whose `sched_attr` is the
//! 48-byte initial version; the utilization fields that bring it to 56 bytes
//! are the man page's. Policy numbers are the ones `syscall/sched.rs` takes
//! (sched(7), libc crate SCHED_*).
//!
//! Breenix runs each CPU at one speed and capacity, so a utilization clamp
//! has no work to do: a request with SCHED_FLAG_UTIL_CLAMP_MIN or MAX gets
//! EOPNOTSUPP, the error sched_setattr(2) gives a kernel without clamp
//! support (ruling DEV-640(3)(c)). There is no SCHED_DEADLINE, so policy 6
//! and the deadline flags are EINVAL, as an unrecognized policy and flag are.

/// The initial version of the structure (sched_setattr(2): 48 bytes).
pub const VER0: u32 = 48;
/// Breenix's structure: VER0 and the two utilization fields.
pub const SIZE: u32 = 56;
/// The largest size sched_getattr(2) takes: the system page size. Breenix
/// also refuses a larger sched_setattr structure, with E2BIG.
pub const PAGE: u32 = 4096;

/// libc crate SCHED_FLAG_RESET_ON_FORK.
pub const SCHED_FLAG_RESET_ON_FORK: u64 = 0x01;
/// libc crate SCHED_FLAG_RECLAIM (SCHED_DEADLINE only).
pub const SCHED_FLAG_RECLAIM: u64 = 0x02;
/// libc crate SCHED_FLAG_DL_OVERRUN (SCHED_DEADLINE only).
pub const SCHED_FLAG_DL_OVERRUN: u64 = 0x04;
/// libc crate SCHED_FLAG_KEEP_POLICY.
pub const SCHED_FLAG_KEEP_POLICY: u64 = 0x08;
/// libc crate SCHED_FLAG_KEEP_PARAMS.
pub const SCHED_FLAG_KEEP_PARAMS: u64 = 0x10;
/// libc crate SCHED_FLAG_UTIL_CLAMP_MIN.
pub const SCHED_FLAG_UTIL_CLAMP_MIN: u64 = 0x20;
/// libc crate SCHED_FLAG_UTIL_CLAMP_MAX.
pub const SCHED_FLAG_UTIL_CLAMP_MAX: u64 = 0x40;
/// libc crate SCHED_FLAG_ALL: the flags the interface defines.
pub const SCHED_FLAG_ALL: u64 = SCHED_FLAG_RESET_ON_FORK
    | SCHED_FLAG_RECLAIM
    | SCHED_FLAG_DL_OVERRUN
    | SCHED_FLAG_KEEP_POLICY
    | SCHED_FLAG_KEEP_PARAMS
    | SCHED_FLAG_UTIL_CLAMP_MIN
    | SCHED_FLAG_UTIL_CLAMP_MAX;
/// The top of the utilization range (sched_setattr(2): 1024 is 100%).
pub const UTIL_MAX: u32 = 1024;

/// Whether a caller without CAP_SYS_NICE may give the nice value `new` to a process that
/// has `old`, and `limit` as its soft RLIMIT_NICE: a higher one always, and a
/// lower one down to 20 - `limit` (getrlimit(2)).
pub fn may_nice(old: i8, new: i8, limit: u64) -> bool {
    new >= old || (20 - i64::from(new)) as u64 <= limit
}

/// SCHED_OTHER, SCHED_FIFO, SCHED_RR, SCHED_BATCH, and SCHED_IDLE (sched(7)).
const OTHER: u8 = 0;
const FIFO: u8 = 1;
const RR: u8 = 2;
const BATCH: u8 = 3;
/// The real-time priorities (sched(7)).
const RT_PRIORITY_MIN: u32 = 1;
const RT_PRIORITY_MAX: u32 = 99;
/// The nice range (sched_setattr(2), setpriority(2)).
const NICE_MIN: i32 = -20;
const NICE_MAX: i32 = 19;

const E2BIG: i32 = 7;
const EINVAL: i32 = 22;
const EOPNOTSUPP: i32 = 95;

/// struct sched_attr (sched_setattr(2)), in its 56-byte version.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SchedAttr {
    pub size: u32,
    pub policy: u32,
    pub flags: u64,
    pub nice: i32,
    pub priority: u32,
    pub runtime: u64,
    pub deadline: u64,
    pub period: u64,
    pub util_min: u32,
    pub util_max: u32,
}

fn u32_at(b: &[u8; SIZE as usize], at: usize) -> u32 {
    u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn u64_at(b: &[u8; SIZE as usize], at: usize) -> u64 {
    let mut word = [0u8; 8];
    word.copy_from_slice(&b[at..at + 8]);
    u64::from_ne_bytes(word)
}

impl SchedAttr {
    /// The structure from its bytes; a caller's shorter structure is padded
    /// with zeros first, as sched_setattr(2) takes the fields it lacks.
    pub fn from_bytes(b: &[u8; SIZE as usize]) -> Self {
        Self {
            size: u32_at(b, 0),
            policy: u32_at(b, 4),
            flags: u64_at(b, 8),
            nice: u32_at(b, 16) as i32,
            priority: u32_at(b, 20),
            runtime: u64_at(b, 24),
            deadline: u64_at(b, 32),
            period: u64_at(b, 40),
            util_min: u32_at(b, 48),
            util_max: u32_at(b, 52),
        }
    }

    /// The structure's bytes, in the order sched_setattr(2) lists the fields.
    pub fn to_bytes(&self) -> [u8; SIZE as usize] {
        let mut b = [0u8; SIZE as usize];
        b[0..4].copy_from_slice(&self.size.to_ne_bytes());
        b[4..8].copy_from_slice(&self.policy.to_ne_bytes());
        b[8..16].copy_from_slice(&self.flags.to_ne_bytes());
        b[16..20].copy_from_slice(&self.nice.to_ne_bytes());
        b[20..24].copy_from_slice(&self.priority.to_ne_bytes());
        b[24..32].copy_from_slice(&self.runtime.to_ne_bytes());
        b[32..40].copy_from_slice(&self.deadline.to_ne_bytes());
        b[40..48].copy_from_slice(&self.period.to_ne_bytes());
        b[48..52].copy_from_slice(&self.util_min.to_ne_bytes());
        b[52..56].copy_from_slice(&self.util_max.to_ne_bytes());
        b
    }
}

/// sched_setattr(2): the caller's structure size, which the call reads.
/// Below the initial version is EINVAL (sched_getattr(2)'s rule; the
/// structure would lack fields the call needs), and above a page is E2BIG.
/// Bytes past Breenix's 56 must be 0, which the caller checks.
pub fn set_size(size: u32) -> Result<u32, i32> {
    if size < VER0 {
        Err(EINVAL)
    } else if size > PAGE {
        Err(E2BIG)
    } else {
        Ok(size)
    }
}

/// sched_getattr(2): how many bytes to copy into the caller's structure of
/// `size` bytes. EINVAL below the initial version or above a page; at most
/// Breenix's own 56 bytes, and no more than the caller's size.
pub fn get_size(size: u32) -> Result<usize, i32> {
    if !(VER0..=PAGE).contains(&size) {
        return Err(EINVAL);
    }
    Ok(size.min(SIZE) as usize)
}

/// What a valid sched_setattr(2) structure asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    /// The policy number.
    pub policy: u8,
    /// The static priority: 1 to 99 for SCHED_FIFO and SCHED_RR, else 0.
    pub priority: i32,
    /// SCHED_FLAG_RESET_ON_FORK.
    pub reset_on_fork: bool,
    /// The nice value, for SCHED_OTHER and SCHED_BATCH, clamped to -20..19
    /// as setpriority(2) clamps it.
    pub nice: Option<i8>,
}

/// Check `attr` as sched_setattr(2) does: a flag outside SCHED_FLAG_ALL is
/// EINVAL; a clamp is EOPNOTSUPP; any other flag than
/// SCHED_FLAG_RESET_ON_FORK is EINVAL (the man page's rule; Breenix has no
/// SCHED_DEADLINE for RECLAIM and DL_OVERRUN, and takes no KEEP flag); an
/// unrecognized policy, SCHED_DEADLINE among them, is EINVAL; and so is a
/// priority outside 1..99 for a real-time policy or other than 0 for another.
pub fn request(attr: &SchedAttr) -> Result<Request, i32> {
    if attr.flags & !SCHED_FLAG_ALL != 0 {
        return Err(EINVAL);
    }
    if attr.flags & (SCHED_FLAG_UTIL_CLAMP_MIN | SCHED_FLAG_UTIL_CLAMP_MAX) != 0 {
        return Err(EOPNOTSUPP);
    }
    if attr.flags & !SCHED_FLAG_RESET_ON_FORK != 0 {
        return Err(EINVAL);
    }
    // SCHED_OTHER, SCHED_FIFO, SCHED_RR, SCHED_BATCH, and SCHED_IDLE (5).
    let policy = match attr.policy {
        p @ (0 | 1 | 2 | 3 | 5) => p as u8,
        _ => return Err(EINVAL),
    };
    let realtime = matches!(policy, FIFO | RR);
    let valid = if realtime {
        (RT_PRIORITY_MIN..=RT_PRIORITY_MAX).contains(&attr.priority)
    } else {
        attr.priority == 0
    };
    if !valid {
        return Err(EINVAL);
    }
    // SCHED_IDLE, like the real-time policies, takes no nice value.
    let nice = matches!(policy, OTHER | BATCH).then(|| attr.nice.clamp(NICE_MIN, NICE_MAX) as i8);
    Ok(Request {
        policy,
        priority: attr.priority as i32,
        reset_on_fork: attr.flags & SCHED_FLAG_RESET_ON_FORK != 0,
        nice,
    })
}

/// sched_getattr(2)'s structure for a thread: Breenix's size, the policy
/// with SCHED_FLAG_RESET_ON_FORK, the priority, the nice value, no deadline
/// parameters, and the whole utilization range, since no clamp is set.
pub fn report(policy: u8, priority: u8, reset_on_fork: bool, nice: i8) -> SchedAttr {
    SchedAttr {
        size: SIZE,
        policy: u32::from(policy),
        flags: if reset_on_fork { SCHED_FLAG_RESET_ON_FORK } else { 0 },
        nice: i32::from(nice),
        priority: u32::from(priority),
        util_min: 0,
        util_max: UTIL_MAX,
        ..SchedAttr::default()
    }
}
