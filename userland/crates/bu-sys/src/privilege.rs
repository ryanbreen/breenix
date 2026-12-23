//! Process privileges, for setpriv and enosys: the prctl(2) attributes,
//! capability sets (capget(2) and capset(2)), seccomp(2) filters, and
//! landlock(7) rulesets.
//!
//! The constants are the rust-lang libc crate's `PR_*`, `SECCOMP_*`, and
//! `SYS_*` bindings. A host without a call answers ENOSYS.
use crate::calls::{call, number, shared};
use std::{
    fs::File,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

const PR_SET_PDEATHSIG: usize = 1;
const PR_GET_PDEATHSIG: usize = 2;
const PR_SET_KEEPCAPS: usize = 8;
const PR_GET_SECCOMP: usize = 21;
const PR_SET_SECCOMP: usize = 22;
const PR_CAPBSET_READ: usize = 23;
const PR_CAPBSET_DROP: usize = 24;
const PR_GET_SECUREBITS: usize = 27;
const PR_SET_SECUREBITS: usize = 28;
const PR_SET_NO_NEW_PRIVS: usize = 38;
const PR_GET_NO_NEW_PRIVS: usize = 39;
const PR_CAP_AMBIENT: usize = 47;
const PR_CAP_AMBIENT_IS_SET: usize = 1;
const PR_CAP_AMBIENT_RAISE: usize = 2;
const PR_CAP_AMBIENT_LOWER: usize = 3;
const PR_SET_PTRACER: usize = 0x5961_6d61;

/// ENOSYS: 38 on Linux and Breenix, and 78 on macOS and FreeBSD.
const ENOSYS: i32 = if cfg!(any(target_os = "linux", target_os = "breenix")) { 38 } else { 78 };

/// A prctl(2) operation whose arguments are all integers.
fn attribute(operation: usize, a: usize, b: usize) -> io::Result<i32> {
    // SAFETY: each operation passed here takes integers alone, and the unused
    // arguments are zero, as prctl(2) requires. Std has no prctl.
    unsafe { call(number::PRCTL, [operation, a, b, 0, 0, 0]) }.map(|value| value as i32)
}

pub fn no_new_privs() -> io::Result<bool> {
    attribute(PR_GET_NO_NEW_PRIVS, 0, 0).map(|on| on != 0)
}
/// Give up gaining privileges through exec, for this process and its children.
pub fn set_no_new_privs() -> io::Result<()> {
    attribute(PR_SET_NO_NEW_PRIVS, 1, 0).map(drop)
}
/// The seccomp mode of this process: 0 when it has no filter.
pub fn seccomp_mode() -> io::Result<i32> {
    attribute(PR_GET_SECCOMP, 0, 0)
}
/// Keep permitted capabilities when the user IDs leave root.
pub fn keep_capabilities(keep: bool) -> io::Result<()> {
    attribute(PR_SET_KEEPCAPS, keep.into(), 0).map(drop)
}
pub fn securebits() -> io::Result<u32> {
    attribute(PR_GET_SECUREBITS, 0, 0).map(|bits| bits as u32)
}
pub fn set_securebits(bits: u32) -> io::Result<()> {
    attribute(PR_SET_SECUREBITS, bits as usize, 0).map(drop)
}
/// Whether the bounding set holds a capability. One the kernel lacks gets
/// EINVAL.
pub fn bounding(capability: u32) -> io::Result<bool> {
    attribute(PR_CAPBSET_READ, capability as usize, 0).map(|on| on != 0)
}
pub fn drop_bounding(capability: u32) -> io::Result<()> {
    attribute(PR_CAPBSET_DROP, capability as usize, 0).map(drop)
}
pub fn ambient(capability: u32) -> io::Result<bool> {
    attribute(PR_CAP_AMBIENT, PR_CAP_AMBIENT_IS_SET, capability as usize).map(|on| on != 0)
}
pub fn set_ambient(capability: u32, on: bool) -> io::Result<()> {
    let change = if on { PR_CAP_AMBIENT_RAISE } else { PR_CAP_AMBIENT_LOWER };
    attribute(PR_CAP_AMBIENT, change, capability as usize).map(drop)
}
/// The signal this process gets when its parent dies, or 0.
pub fn death_signal() -> io::Result<i32> {
    let mut signal = 0i32;
    let args = [PR_GET_PDEATHSIG, &mut signal as *mut i32 as usize, 0, 0, 0, 0];
    // SAFETY: the operation writes one int to the live local.
    unsafe { call(number::PRCTL, args) }?;
    Ok(signal)
}
pub fn set_death_signal(signal: i32) -> io::Result<()> {
    attribute(PR_SET_PDEATHSIG, signal as usize, 0).map(drop)
}
/// Let a process trace this one (Yama): a process ID, 0 for none, or -1 for
/// any.
pub fn set_tracer(pid: i32) -> io::Result<()> {
    attribute(PR_SET_PTRACER, pid as isize as usize, 0).map(drop)
}

/// The real, effective, and saved user IDs (`group` false) or group IDs.
pub fn ids(group: bool) -> io::Result<[u32; 3]> {
    let mut ids = [0u32; 3];
    let [real, effective, saved] = &mut ids;
    let args = [real as *mut u32 as usize, effective as *mut u32 as usize, saved as *mut u32 as usize, 0, 0, 0];
    let number = if group { number::GETRESGID } else { number::GETRESUID };
    // SAFETY: getresuid(2) and getresgid(2) write one ID to each of three
    // distinct live locals. Std does not report the IDs.
    unsafe { call(number, args) }?;
    Ok(ids)
}

/// The supplementary groups, in the kernel's order: getgroups(2).
pub fn groups() -> io::Result<Vec<u32>> {
    // NGROUPS_MAX is 65536 on Linux and on Breenix.
    let mut list = vec![0u32; 65536];
    let args = [list.len(), list.as_mut_ptr() as usize, 0, 0, 0, 0];
    // SAFETY: the call writes at most list.len() IDs to the live vector.
    let count = unsafe { call(number::GETGROUPS, args) }?;
    list.truncate(count);
    Ok(list)
}

/// A process's capability sets, one bit for each capability.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub effective: u64,
    pub permitted: u64,
    pub inheritable: u64,
}

/// capget(2): the version with two 32-bit words for each set.
const CAPABILITY_VERSION_3: u32 = 0x2008_0522;

#[repr(C)]
struct Header {
    version: u32,
    pid: i32,
}

/// The capability sets of this process.
pub fn capabilities() -> io::Result<Capabilities> {
    let header = Header { version: CAPABILITY_VERSION_3, pid: 0 };
    let mut words = [[0u32; 3]; 2];
    let args = [&header as *const Header as usize, words.as_mut_ptr() as usize, 0, 0, 0, 0];
    // SAFETY: capget(2) reads the live 8-byte header, and version 3 writes two
    // 12-byte records to the live array.
    unsafe { call(number::CAPGET, args) }?;
    let set = |i: usize| u64::from(words[0][i]) | u64::from(words[1][i]) << 32;
    Ok(Capabilities { effective: set(0), permitted: set(1), inheritable: set(2) })
}

/// Replace the capability sets of this process.
pub fn set_capabilities(sets: Capabilities) -> io::Result<()> {
    let header = Header { version: CAPABILITY_VERSION_3, pid: 0 };
    let word = |shift: u32| [sets.effective, sets.permitted, sets.inheritable].map(|set| (set >> shift) as u32);
    let words = [word(0), word(32)];
    let args = [&header as *const Header as usize, words.as_ptr() as usize, 0, 0, 0, 0];
    // SAFETY: capset(2) reads the live 8-byte header and, for version 3, two
    // 12-byte records from the live array.
    unsafe { call(number::CAPSET, args) }.map(drop)
}

/// One classic BPF instruction: struct sock_filter.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instruction {
    pub code: u16,
    pub jump_true: u8,
    pub jump_false: u8,
    pub value: u32,
}

impl Instruction {
    pub fn from_bytes(bytes: [u8; 8]) -> Self {
        let [c0, c1, jump_true, jump_false, v0, v1, v2, v3] = bytes;
        Self {
            code: u16::from_ne_bytes([c0, c1]),
            jump_true,
            jump_false,
            value: u32::from_ne_bytes([v0, v1, v2, v3]),
        }
    }
    pub fn to_bytes(self) -> [u8; 8] {
        let [c0, c1] = self.code.to_ne_bytes();
        let [v0, v1, v2, v3] = self.value.to_ne_bytes();
        [c0, c1, self.jump_true, self.jump_false, v0, v1, v2, v3]
    }
}

/// Filter this process's system calls, for good: seccomp(2)
/// SECCOMP_SET_MODE_FILTER, or prctl(2) PR_SET_SECCOMP where the kernel lacks
/// that call. The kernel checks the program.
pub fn filter_system_calls(program: &[Instruction]) -> io::Result<()> {
    const SECCOMP_SET_MODE_FILTER: usize = 1;
    // Leave speculation as it is; a filter that answers errors guards nothing.
    const SECCOMP_FILTER_FLAG_SPEC_ALLOW: usize = 1 << 2;
    /// struct sock_fprog.
    #[repr(C)]
    struct Program {
        len: u16,
        filter: *const Instruction,
    }
    let len = u16::try_from(program.len()).map_err(|_| io::Error::from_raw_os_error(22))?;
    let record = Program { len, filter: program.as_ptr() };
    let program = &record as *const Program as usize;
    // SAFETY: the call reads the live record and the `len` instructions it
    // points to. The filter only makes later system calls fail, which every
    // caller in this program handles as an error.
    let result = unsafe { call(number::SECCOMP, [SECCOMP_SET_MODE_FILTER, SECCOMP_FILTER_FLAG_SPEC_ALLOW, program, 0, 0, 0]) };
    match result {
        Err(e) if e.kind() == io::ErrorKind::Unsupported || e.raw_os_error() == Some(ENOSYS) => {
            const SECCOMP_MODE_FILTER: usize = 2;
            // SAFETY: as above, with the same record.
            unsafe { call(number::PRCTL, [PR_SET_SECCOMP, SECCOMP_MODE_FILTER, program, 0, 0, 0]) }.map(drop)
        }
        result => result.map(drop),
    }
}

/// A landlock(7) ruleset under construction.
pub struct Ruleset(OwnedFd);

impl Ruleset {
    /// A ruleset that denies these file system accesses except where a rule
    /// allows them: landlock_create_ruleset(2).
    pub fn new(handled: u64) -> io::Result<Self> {
        // struct landlock_ruleset_attr, whose first field is
        // handled_access_fs. The size says where the caller's fields end.
        let args = [&handled as *const u64 as usize, 8, 0, 0, 0, 0];
        // SAFETY: the call reads the live 8-byte record.
        let fd = unsafe { call(shared::LANDLOCK_CREATE_RULESET, args) }?;
        // SAFETY: the call returned this new descriptor, so nothing else owns
        // it.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(fd as i32) }))
    }

    /// Allow these accesses beneath an open directory, or on an open file:
    /// landlock_add_rule(2) LANDLOCK_RULE_PATH_BENEATH.
    pub fn allow(&self, access: u64, beneath: &File) -> io::Result<()> {
        const LANDLOCK_RULE_PATH_BENEATH: usize = 1;
        // struct landlock_path_beneath_attr is packed: a 64-bit access word
        // and a 32-bit descriptor.
        let mut record = [0u8; 12];
        record[..8].copy_from_slice(&access.to_ne_bytes());
        record[8..].copy_from_slice(&beneath.as_raw_fd().to_ne_bytes());
        let args = [self.0.as_raw_fd() as usize, LANDLOCK_RULE_PATH_BENEATH, record.as_ptr() as usize, 0, 0, 0];
        // SAFETY: the call reads the live 12-byte record.
        unsafe { call(shared::LANDLOCK_ADD_RULE, args) }.map(drop)
    }

    /// Hold this process to the ruleset: landlock_restrict_self(2).
    pub fn enforce(&self) -> io::Result<()> {
        // SAFETY: the call takes a live descriptor and a flag word, no pointer.
        unsafe { call(shared::LANDLOCK_RESTRICT_SELF, [self.0.as_raw_fd() as usize, 0, 0, 0, 0, 0]) }.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_instruction_keeps_its_bytes() {
        let bytes = [0x20, 0, 1, 2, 4, 3, 2, 1];
        let instruction = Instruction::from_bytes(bytes);
        assert_eq!((instruction.jump_true, instruction.jump_false), (1, 2));
        assert_eq!(instruction.to_bytes(), bytes);
    }

    /// Reads alone, so the test process keeps its privileges.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_process_can_be_read() {
        let sets = capabilities().unwrap();
        assert_eq!(sets.effective & !sets.permitted, 0);
        assert!(securebits().is_ok() && death_signal().is_ok() && no_new_privs().is_ok());
        assert_eq!(bounding(63).unwrap_err().raw_os_error(), Some(22));
        assert!(ids(false).is_ok() && ids(true).is_ok() && groups().is_ok());
    }

    #[cfg(not(any(target_os = "linux", target_os = "breenix")))]
    #[test]
    fn other_hosts_refuse() {
        assert_eq!(set_no_new_privs().unwrap_err().raw_os_error(), Some(78));
        assert_eq!(capabilities().unwrap_err().raw_os_error(), Some(78));
        assert_eq!(filter_system_calls(&[]).unwrap_err().raw_os_error(), Some(78));
    }
}
