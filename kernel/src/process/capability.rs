//! Capabilities: a thread's sets, and the rules of capabilities(7) that change
//! them (`docs/users/capabilities.md`).
//!
//! Each thread has five sets and its securebits (`Capabilities`), in its row's
//! `ProcessCredentials`. The kernel's checks read the effective set, one
//! capability for each operation over the user namespace that owns its object
//! (`process::user_ns`, `ProcessCredentials::has`,
//! `fs::permissions::Credentials::has`, and `process::privilege`), and never the
//! user ID. User ID 0 has its privileges since a change to it, or an exec with it,
//! fills the sets (`after_ids`, `after_exec`).
//!
//! A program file may have capabilities of its own (`FileCapabilities`), which
//! `fs::vfs::capability` reads at an exec and takes away when the file changes.
//!
//! Sources: capabilities(7) for the sets and their rules; capget(2) for the
//! versions, both structures, and the errors; prctl(2) and its PR_SET_NO_NEW_PRIVS,
//! PR_GET_NO_NEW_PRIVS, PR_CAPBSET_READ, PR_CAPBSET_DROP, PR_CAP_AMBIENT,
//! PR_GET_SECUREBITS, PR_SET_SECUREBITS, PR_GET_KEEPCAPS, and PR_SET_KEEPCAPS
//! pages (2const) for the requests; and the rust-lang libc crate (0.2.192,
//! `linux_like/linux_l4re_shared.rs`) for their numbers. The capabilities'
//! numbers and the securebits' are interface facts from the published ABI
//! headers <linux/capability.h> and <linux/securebits.h>, and so is the layout of a
//! file's. What the pages leave open (extra arguments, bits past the last capability,
//! when a file's capabilities count for root) follows what Linux answered to probes
//! written from the pages.

use crate::syscall::errno::{EINVAL, EPERM};

/// The last capability, which `/proc/sys/kernel/cap_last_cap` reports
/// (proc_sys_kernel(5)).
pub const LAST_CAP: u32 = 40;
/// Each capability's bit.
pub const ALL: u64 = (1 << (LAST_CAP + 1)) - 1;

/// _LINUX_CAPABILITY_VERSION_1 to _3 (capget(2)).
const VERSION_1: u32 = 0x1998_0330;
const VERSION_2: u32 = 0x2007_1026;
/// The version the kernel prefers, which a call with an unknown one gets back.
pub const VERSION_3: u32 = 0x2008_0522;

/// How many `Data` elements a call of `version` passes (capget(2)
/// _LINUX_CAPABILITY_U32S_*), if there is such a version.
pub fn elements(version: u32) -> Option<usize> {
    match version {
        VERSION_1 => Some(1),
        VERSION_2 | VERSION_3 => Some(2),
        _ => None,
    }
}

/// struct __user_cap_header_struct (capget(2)).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Header {
    pub version: u32,
    pub pid: i32,
}

/// struct __user_cap_data_struct (capget(2)): element 0 holds capabilities 0
/// to 31, element 1 those from 32.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Data {
    pub effective: u32,
    pub permitted: u32,
    pub inheritable: u32,
}

/// The capabilities that a check of the kernel asks for (capabilities(7),
/// "Capabilities list").
pub const CHOWN: u32 = 0;
pub const DAC_OVERRIDE: u32 = 1;
pub const DAC_READ_SEARCH: u32 = 2;
pub const FOWNER: u32 = 3;
pub const FSETID: u32 = 4;
pub const KILL: u32 = 5;
pub const SETGID: u32 = 6;
pub const SETUID: u32 = 7;
pub const SETPCAP: u32 = 8;
pub const LINUX_IMMUTABLE: u32 = 9;
pub const NET_BIND_SERVICE: u32 = 10;
pub const NET_ADMIN: u32 = 12;
pub const NET_RAW: u32 = 13;
pub const IPC_LOCK: u32 = 14;
pub const IPC_OWNER: u32 = 15;
pub const SYS_RAWIO: u32 = 17;
pub const SYS_CHROOT: u32 = 18;
pub const SYS_PTRACE: u32 = 19;
pub const SYS_PACCT: u32 = 20;
pub const SYS_ADMIN: u32 = 21;
pub const SYS_BOOT: u32 = 22;
pub const SYS_NICE: u32 = 23;
pub const SYS_RESOURCE: u32 = 24;
pub const SYS_TIME: u32 = 25;
pub const SYS_TTY_CONFIG: u32 = 26;
pub const MKNOD: u32 = 27;
pub const SETFCAP: u32 = 31;
const MAC_OVERRIDE: u32 = 32;
pub const SYSLOG: u32 = 34;
pub const WAKE_ALARM: u32 = 35;

/// The capabilities that go with file-system user ID 0 ("Effect of user ID
/// changes on capabilities").
const FILE_SET: u64 = 1 << CHOWN
    | 1 << DAC_OVERRIDE
    | 1 << DAC_READ_SEARCH
    | 1 << FOWNER
    | 1 << FSETID
    | 1 << LINUX_IMMUTABLE
    | 1 << MKNOD
    | 1 << MAC_OVERRIDE;

/// Whether `set` holds capability `cap`.
pub const fn holds(set: u64, cap: u32) -> bool {
    set & 1 << cap != 0
}

/// The securebits. Each has its lock in the next bit.
const NOROOT: u8 = 1 << 0;
const NO_SETUID_FIXUP: u8 = 1 << 2;
const KEEP_CAPS: u8 = 1 << 4;
const NO_CAP_AMBIENT_RAISE: u8 = 1 << 6;
const SECUREBITS: u8 = NOROOT | NO_SETUID_FIXUP | KEEP_CAPS | NO_CAP_AMBIENT_RAISE;

/// The sets that capget(2) and capset(2) pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sets {
    pub effective: u64,
    pub permitted: u64,
    pub inheritable: u64,
}

impl Sets {
    pub fn to_data(self) -> [Data; 2] {
        [0, 32].map(|shift| Data {
            effective: (self.effective >> shift) as u32,
            permitted: (self.permitted >> shift) as u32,
            inheritable: (self.inheritable >> shift) as u32,
        })
    }
}

/// How an exec stands to the capabilities (`Capabilities::after_exec`).
#[derive(Clone, Copy, Debug)]
pub struct Exec {
    /// Whether the real and the effective user ID that the program starts with are
    /// user 0 of its user namespace.
    pub real_root: bool,
    pub effective_root: bool,
    /// The file confers an identity: its set-user-ID or set-group-ID bit counts.
    pub set_id: bool,
    /// The exec may give nothing that the caller lacks (no_new_privs).
    pub confined: bool,
    pub file: Option<FileCapabilities>,
}

/// The capabilities of a program file, its attribute `security.capability`
/// (capabilities(7), "File capabilities").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileCapabilities {
    pub permitted: u64,
    pub inheritable: u64,
    /// The program starts with them in its effective set.
    pub effective: bool,
    /// User 0 of the user namespace that they are for, as the first one numbers it.
    pub root: u32,
}

/// VFS_CAP_REVISION_2 and _3, and VFS_CAP_FLAGS_EFFECTIVE.
const REVISION_2: u32 = 0x0200_0000;
const REVISION_3: u32 = 0x0300_0000;
const EFFECTIVE: u32 = 1;

impl FileCapabilities {
    /// The bytes of the longer form, version 3.
    pub const LONGEST: usize = 24;
    const SHORTER: usize = 20;

    /// The attribute's value as it is set, read, and stored: a word with the version and
    /// the flag, the low halves of the permitted and the inheritable set, their high
    /// halves, and in version 3 the user ID. None for another form, version 1 among them.
    pub fn parse(value: &[u8]) -> Option<Self> {
        let word = |at: usize| value.get(4 * at..4 * at + 4)?.try_into().ok().map(u32::from_le_bytes);
        let root = match (word(0)? & !EFFECTIVE, value.len()) {
            (REVISION_2, Self::SHORTER) => 0,
            (REVISION_3, Self::LONGEST) => word(5)?,
            _ => return None,
        };
        let set = |low: usize| Some(u64::from(word(low + 2)?) << 32 | u64::from(word(low)?));
        Some(Self { permitted: set(1)?, inheritable: set(2)?, effective: word(0)? & EFFECTIVE != 0, root })
    }

    /// The value, and its length: version 2 for user 0 and version 3 for another.
    pub fn encode(&self, out: &mut [u8; Self::LONGEST]) -> usize {
        let version = if self.root == 0 { REVISION_2 } else { REVISION_3 };
        let words = [
            version | if self.effective { EFFECTIVE } else { 0 },
            self.permitted as u32,
            self.inheritable as u32,
            (self.permitted >> 32) as u32,
            (self.inheritable >> 32) as u32,
            self.root,
        ];
        for (out, word) in out.chunks_exact_mut(4).zip(words) {
            out.copy_from_slice(&word.to_le_bytes());
        }
        if self.root == 0 { Self::SHORTER } else { Self::LONGEST }
    }
}

/// A thread's capability sets and securebits. `effective` is in `permitted`, and
/// `ambient` in `permitted` and `inheritable`: only the methods here change them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    effective: u64,
    permitted: u64,
    inheritable: u64,
    bounding: u64,
    ambient: u64,
    securebits: u8,
}

impl Capabilities {
    /// The first process's: init "begins with a full bounding set". So does the
    /// first process of a new user namespace, and one that joins another, with "a
    /// complete set of capabilities" there, the securebits "cleared"
    /// (user_namespaces(7)).
    pub const ROOT: Self =
        Self { effective: ALL, permitted: ALL, inheritable: 0, bounding: ALL, ambient: 0, securebits: 0 };

    pub const NONE: Self =
        Self { effective: 0, permitted: 0, inheritable: 0, bounding: 0, ambient: 0, securebits: 0 };

    /// Whether the effective set holds `cap`, which is a right only over what the
    /// thread's own user namespace owns (`user_ns::holds_over`).
    fn has(&self, cap: u32) -> bool {
        holds(self.effective, cap)
    }

    pub fn sets(&self) -> Sets {
        Sets { effective: self.effective, permitted: self.permitted, inheritable: self.inheritable }
    }

    pub fn effective(&self) -> u64 {
        self.effective
    }

    pub fn permitted(&self) -> u64 {
        self.permitted
    }

    pub fn bounding(&self) -> u64 {
        self.bounding
    }

    pub fn ambient(&self) -> u64 {
        self.ambient
    }

    /// The sets after the real, effective, and saved user IDs changed, each being user
    /// 0 of the thread's user namespace or not, from `old` to `new` ("Effect of user ID changes on capabilities"). SECBIT_KEEP_CAPS keeps
    /// the permitted set, and the effective one if the effective user ID was not 0.
    pub fn after_ids(mut self, old: [bool; 3], new: [bool; 3]) -> Self {
        if self.securebits & NO_SETUID_FIXUP != 0 {
            return self;
        }
        if old.contains(&true) && !new.contains(&true) {
            self.ambient = 0;
            if self.securebits & KEEP_CAPS == 0 {
                self.permitted = 0;
                self.effective = 0;
            }
        }
        match (old[1], new[1]) {
            (true, false) => self.effective = 0,
            (false, true) => self.effective = self.permitted,
            _ => (),
        }
        self
    }

    /// The sets after the file-system user ID alone changed, from user 0 or not to
    /// user 0 or not.
    pub fn after_file_id(mut self, old: bool, new: bool) -> Self {
        if self.securebits & NO_SETUID_FIXUP == 0 {
            match (old, new) {
                (true, false) => self.effective &= !FILE_SET,
                (false, true) => self.effective |= self.permitted & FILE_SET,
                _ => (),
            }
        }
        self
    }

    /// The sets of the program that an exec starts ("Transformation of capabilities
    /// during execve()" and "Capabilities and execution of programs by root").
    ///
    /// A program of root counts as one with each capability, whatever its own are. But a
    /// program that is set-user-ID root and has its own gives another user those alone.
    ///
    /// `confined` keeps the promise of no_new_privs, that the exec gives nothing that the
    /// caller could not do without it. A caller of user ID 0 that gave up a
    /// capability would else have it back from the notional file sets.
    pub fn after_exec(self, exec: Exec) -> Self {
        let own_alone = exec.file.is_some() && !exec.real_root;
        let by_root = self.securebits & NOROOT == 0 && (exec.real_root || exec.effective_root) && !own_alone;
        let file = if by_root { (ALL, ALL) } else { exec.file.map_or((0, 0), |own| (own.permitted, own.inheritable)) };
        let file_effective = by_root && exec.effective_root || exec.file.is_some_and(|own| own.effective);
        let ambient = if exec.set_id || exec.file.is_some() { 0 } else { self.ambient };
        let mut permitted = self.from_file(file.0, file.1) | ambient;
        if exec.confined {
            permitted &= self.permitted;
        }
        Self {
            effective: if file_effective { permitted } else { ambient },
            permitted,
            ambient,
            securebits: self.securebits & !KEEP_CAPS,
            ..self
        }
    }

    /// What a file with these sets gives a caller with the sets that `self` has.
    fn from_file(&self, permitted: u64, inheritable: u64) -> u64 {
        (self.inheritable & inheritable | permitted & self.bounding) & ALL
    }

    /// Whether an exec of a program with the capabilities `file` may begin: a program
    /// whose effective bit is set does not look which ones it got, so it must get each
    /// ("Safety checking for capability-dumb binaries"). Linux asks this of root too, and
    /// under no_new_privs.
    pub fn may_exec(&self, file: Option<FileCapabilities>) -> bool {
        file.is_none_or(|own| !own.effective || own.permitted & ALL & !self.from_file(own.permitted, own.inheritable) == 0)
    }

    /// capset(2) to `new`, whose bits past the last capability count for nothing
    /// ("Programmatically adjusting capability sets"). EPERM for an addition that
    /// the rules refuse. A capability that leaves the permitted or the inheritable set
    /// leaves the ambient one.
    pub fn set(self, new: Sets) -> Result<Self, i32> {
        let [effective, permitted, inheritable] = [new.effective, new.permitted, new.inheritable].map(|set| set & ALL);
        let added = inheritable & !self.inheritable;
        if permitted & !self.permitted != 0
            || effective & !permitted != 0
            || added & !self.bounding != 0
            || (added & !self.permitted != 0 && !self.has(SETPCAP))
        {
            return Err(EPERM);
        }
        Ok(Self { effective, permitted, inheritable, ambient: self.ambient & permitted & inheritable, ..self })
    }

    /// The securebits `bits`, for a caller with CAP_SETPCAP. A lock stays, and so
    /// does what it locks.
    fn secure(self, bits: u8) -> Result<Self, i32> {
        let locks = self.securebits & SECUREBITS << 1;
        let locked = locks | locks >> 1;
        if (bits ^ self.securebits) & locked != 0 {
            return Err(EPERM);
        }
        Ok(Self { securebits: bits, ..self })
    }

    /// What `request` answers, and the sets after it.
    pub fn answer(self, request: Request) -> Result<(u64, Self), i32> {
        let bit = |cap: u32| 1u64 << cap;
        let same = |value: bool| Ok((u64::from(value), self));
        let changed = |new: Self| Ok((0, new));
        match request {
            Request::BoundingRead(cap) => same(holds(self.bounding, cap)),
            Request::BoundingDrop(_) | Request::SetSecurebits(_) if !self.has(SETPCAP) => Err(EPERM),
            Request::BoundingDrop(cap) => {
                let cap = cap.ok_or(EINVAL)?;
                changed(Self { bounding: self.bounding & !bit(cap), ..self })
            }
            Request::GetSecurebits => Ok((u64::from(self.securebits), self)),
            Request::SetSecurebits(bits) => changed(self.secure(bits.ok_or(EINVAL)?)?),
            Request::GetKeepCaps => same(self.securebits & KEEP_CAPS != 0),
            Request::SetKeepCaps(_) if self.securebits & KEEP_CAPS << 1 != 0 => Err(EPERM),
            Request::SetKeepCaps(keep) => {
                let others = self.securebits & !KEEP_CAPS;
                changed(Self { securebits: if keep { others | KEEP_CAPS } else { others }, ..self })
            }
            Request::AmbientIsSet(cap) => same(holds(self.ambient, cap)),
            Request::AmbientRaise(cap) => {
                let may = holds(self.permitted & self.inheritable, cap) && self.securebits & NO_CAP_AMBIENT_RAISE == 0;
                if may { changed(Self { ambient: self.ambient | bit(cap), ..self }) } else { Err(EPERM) }
            }
            Request::AmbientLower(cap) => changed(Self { ambient: self.ambient & !bit(cap), ..self }),
            Request::AmbientClear => changed(Self { ambient: 0, ..self }),
        }
    }
}

/// The sets a capset(2) call passed; a version 1 call leaves the second
/// element 0.
pub fn from_data(data: &[Data; 2]) -> Sets {
    let join = |pick: fn(&Data) -> u32| u64::from(pick(&data[1])) << 32 | u64::from(pick(&data[0]));
    Sets { effective: join(|d| d.effective), permitted: join(|d| d.permitted), inheritable: join(|d| d.inheritable) }
}

const PR_GET_KEEPCAPS: u32 = 7;
const PR_SET_KEEPCAPS: u32 = 8;
const PR_CAPBSET_READ: u32 = 23;
const PR_CAPBSET_DROP: u32 = 24;
const PR_GET_SECUREBITS: u32 = 27;
const PR_SET_SECUREBITS: u32 = 28;
const PR_SET_NO_NEW_PRIVS: u32 = 38;
const PR_GET_NO_NEW_PRIVS: u32 = 39;
const PR_CAP_AMBIENT: u32 = 47;
const PR_CAP_AMBIENT_IS_SET: u64 = 1;
const PR_CAP_AMBIENT_RAISE: u64 = 2;
const PR_CAP_AMBIENT_LOWER: u64 = 3;
const PR_CAP_AMBIENT_CLEAR_ALL: u64 = 4;

/// A prctl(2) request about the calling thread's capabilities. A capability that
/// is None is past the last one, and securebits that are None have a bit that is none
/// of the eight: EINVAL, but only for a caller that may make the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    BoundingRead(u32),
    BoundingDrop(Option<u32>),
    GetSecurebits,
    SetSecurebits(Option<u8>),
    GetKeepCaps,
    SetKeepCaps(bool),
    AmbientIsSet(u32),
    AmbientRaise(u32),
    AmbientLower(u32),
    AmbientClear,
}

/// What prctl(2) `option` asks for, if it is one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// Set the calling thread's no_new_privs, for good.
    SetNoNewPrivs,
    /// Report the calling thread's no_new_privs.
    GetNoNewPrivs,
    Capabilities(Request),
}

/// The request prctl(2) `option` makes with its four further arguments,
/// or its refusal, if `option` is one of these.
pub fn request(option: u32, args: [u64; 4]) -> Option<Result<Asked, i32>> {
    use Request::*;
    let valid = |cap: u64| u32::try_from(cap).ok().filter(|&cap| cap <= LAST_CAP);
    let one = |request: fn(u32) -> Request, cap: u64| valid(cap).map(request).ok_or(EINVAL);
    let asked = match (option, args) {
        (PR_SET_NO_NEW_PRIVS, [1, 0, 0, 0]) => return Some(Ok(Asked::SetNoNewPrivs)),
        (PR_GET_NO_NEW_PRIVS, [0, 0, 0, 0]) => return Some(Ok(Asked::GetNoNewPrivs)),
        (PR_CAPBSET_READ, [cap, ..]) => one(BoundingRead, cap),
        (PR_CAPBSET_DROP, [cap, ..]) => Ok(BoundingDrop(valid(cap))),
        (PR_GET_SECUREBITS, _) => Ok(GetSecurebits),
        (PR_SET_SECUREBITS, [bits, ..]) => Ok(SetSecurebits(u8::try_from(bits).ok())),
        (PR_GET_KEEPCAPS, _) => Ok(GetKeepCaps),
        (PR_SET_KEEPCAPS, [keep @ (0 | 1), ..]) => Ok(SetKeepCaps(keep == 1)),
        (PR_CAP_AMBIENT, [PR_CAP_AMBIENT_IS_SET, cap, 0, 0]) => one(AmbientIsSet, cap),
        (PR_CAP_AMBIENT, [PR_CAP_AMBIENT_RAISE, cap, 0, 0]) => one(AmbientRaise, cap),
        (PR_CAP_AMBIENT, [PR_CAP_AMBIENT_LOWER, cap, 0, 0]) => one(AmbientLower, cap),
        (PR_CAP_AMBIENT, [PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0]) => Ok(AmbientClear),
        (PR_SET_NO_NEW_PRIVS | PR_GET_NO_NEW_PRIVS | PR_SET_KEEPCAPS | PR_CAP_AMBIENT, _) => Err(EINVAL),
        _ => return None,
    };
    Some(asked.map(Asked::Capabilities))
}
