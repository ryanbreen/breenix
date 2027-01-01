//! Mounts by descriptor: open_tree(2), move_mount(2), mount_setattr(2), and fsopen(2), fspick(2),
//! fsconfig(2), and fsmount(2). A tree that open_tree(2) copies and a mount that fsmount(2) makes
//! have no place until move_mount(2) gives them one (`mount_table::Entry::loose`). Flags and numbers
//! are the Linux system call ABI's.
//!
//! What is given by a descriptor belongs to who made it, and not to who holds it: rights over a
//! tree and a context are asked for over the user namespace of its maker.
//!
//! Not here, and EINVAL: an ID-mapped mount, MOUNT_ATTR_NOSYMFOLLOW, MOUNT_ATTR_STRICTATIME,
//! MOVE_MOUNT_SET_GROUP, and MOVE_MOUNT_BENEATH.
use super::at_path::AT_FDCWD;
use super::errno::*;
use super::fs::O_NOFOLLOW;
use super::SyscallResult;
use crate::fs::attrs::MountFlags;
use crate::fs::permissions::Credentials;
use crate::fs::vfs::{
    mount as registry,
    mount_ops::{self, At, Onto},
    mount_request,
    mount_table::MountPin,
    new_mount,
};
use crate::ipc::fd::status_flags::{O_CLOEXEC, O_RDWR};
use crate::ipc::fd_flags::O_PATH;
use crate::ipc::object::{Deliver, IpcFile};
use crate::ipc::sleep_mutex::SleepMutex;
use crate::process::{
    capability::SYS_ADMIN,
    pid_ns::PidNs,
    privilege::{require, Operation},
    user_ns::Over,
};
use alloc::{sync::Arc, vec::Vec};

/// The same on both architectures.
pub const OPEN_TREE: u64 = 428;
pub const MOVE_MOUNT: u64 = 429;
pub const FSOPEN: u64 = 430;
pub const FSCONFIG: u64 = 431;
pub const FSMOUNT: u64 = 432;
pub const FSPICK: u64 = 433;
pub const MOUNT_SETATTR: u64 = 442;

const OPEN_TREE_CLONE: u32 = 1;
const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
const AT_NO_AUTOMOUNT: u32 = 0x800;
const AT_EMPTY_PATH: u32 = 0x1000;
const AT_RECURSIVE: u32 = 0x8000;

const MOVE_MOUNT_F_SYMLINKS: u32 = 1;
const MOVE_MOUNT_F_AUTOMOUNTS: u32 = 2;
const MOVE_MOUNT_F_EMPTY_PATH: u32 = 4;
const MOVE_MOUNT_T_SYMLINKS: u32 = 0x10;
const MOVE_MOUNT_T_AUTOMOUNTS: u32 = 0x20;
const MOVE_MOUNT_T_EMPTY_PATH: u32 = 0x40;

/// The cloexec flag of fsopen and of fsmount.
const CLOEXEC: u32 = 1;

const PAGE: u64 = 4096;

fn result(result: Result<u64, u64>) -> SyscallResult {
    match result {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// A descriptor of `path`, which it is for O_PATH, or with OPEN_TREE_CLONE of a copy of what is
/// mounted there that is mounted nowhere.
pub fn sys_open_tree(dirfd: i32, path: u64, flags: u32) -> SyscallResult {
    result((|| {
        let known = OPEN_TREE_CLONE | O_CLOEXEC | AT_EMPTY_PATH | AT_RECURSIVE | AT_NO_AUTOMOUNT | AT_SYMLINK_NOFOLLOW;
        let copies = flags & OPEN_TREE_CLONE != 0;
        if flags & !known != 0 || flags & AT_RECURSIVE != 0 && !copies {
            return Err(EINVAL as u64);
        }
        if copies {
            require(Operation::Mount)?;
        }
        let cred = Credentials::current(false)?;
        let at = At::named(dirfd, path, flags & AT_SYMLINK_NOFOLLOW == 0, flags & AT_EMPTY_PATH != 0)?;
        let cloexec = flags & O_CLOEXEC;
        if !copies {
            if at.open {
                return super::fs::reopen_path_only(dirfd, cloexec, &cred);
            }
            if at.path == b"." {
                return super::fs::open_directory_path(&at.resolve(&cred)?, cloexec);
            }
            let nofollow = if flags & AT_SYMLINK_NOFOLLOW != 0 { O_NOFOLLOW } else { 0 };
            return match super::fs::sys_open_from(dirfd, path, O_PATH | cloexec | nofollow, 0, 0) {
                SyscallResult::Ok(fd) => Ok(fd),
                SyscallResult::Err(errno) => Err(errno),
            };
        }
        let id = mount_ops::clone_tree(&at.resolve(&cred)?, &Onto::Nowhere, flags & AT_RECURSIVE != 0, &cred)?;
        super::fs::open_mount(registry::let_loose(id, &cred.user_ns)?, cloexec)
    })())
}

/// Move a mount to another place, or put a tree there that is mounted nowhere.
pub fn sys_move_mount(from_fd: i32, from: u64, to_fd: i32, to: u64, flags: u32) -> SyscallResult {
    result((|| {
        let known = MOVE_MOUNT_F_SYMLINKS | MOVE_MOUNT_F_AUTOMOUNTS | MOVE_MOUNT_F_EMPTY_PATH
            | MOVE_MOUNT_T_SYMLINKS | MOVE_MOUNT_T_AUTOMOUNTS | MOVE_MOUNT_T_EMPTY_PATH;
        require(Operation::Mount)?;
        if flags & !known != 0 {
            return Err(EINVAL as u64);
        }
        let cred = Credentials::current(false)?;
        let has = |flag| flags & flag != 0;
        let from = At::named(from_fd, from, has(MOVE_MOUNT_F_SYMLINKS), has(MOVE_MOUNT_F_EMPTY_PATH))?;
        let to = At::named(to_fd, to, has(MOVE_MOUNT_T_SYMLINKS), has(MOVE_MOUNT_T_EMPTY_PATH))?;
        mount_ops::move_to(&from, &to, &cred).map(|()| 0)
    })())
}

/// MOUNT_ATTR__ATIME, the bits that choose one of the access-time attributes: 0 is
/// MOUNT_ATTR_RELATIME, and the other one here is MOUNT_ATTR_NOATIME.
const ATIME: u64 = 0x70;
const NOATIME: u64 = 0x10;
const NODIRATIME: u64 = 0x80;
/// It can be cleared: no mount has it.
const NOSYMFOLLOW: u64 = 0x20_0000;

/// The attributes that a mount has or loses, as its flags.
fn attributes(word: u64) -> Result<MountFlags, u64> {
    if word & !(0xf | NOATIME | NODIRATIME) != 0 {
        return Err(EINVAL as u64);
    }
    Ok(MountFlags {
        read_only: word & 1 != 0,
        nosuid: word & 2 != 0,
        nodev: word & 4 != 0,
        noexec: word & 8 != 0,
        noatime: word & NOATIME != 0,
        nodiratime: word & NODIRATIME != 0,
    })
}

/// Change the attributes and the propagation type of a mount, and with AT_RECURSIVE of each
/// below it.
pub fn sys_mount_setattr(dirfd: i32, path: u64, flags: u32, attr: u64, size: u64) -> SyscallResult {
    result((|| {
        if flags & !(AT_EMPTY_PATH | AT_RECURSIVE | AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT) != 0 {
            return Err(EINVAL as u64);
        }
        // struct mount_attr: attr_set, attr_clr, propagation, and userns_fd.
        let mut words = [0u64; 4];
        let known = size_of_val(&words) as u64;
        if size > PAGE {
            return Err(E2BIG as u64);
        }
        if size < known {
            return Err(EINVAL as u64);
        }
        require(Operation::Mount)?;
        super::clone::read_extensible(&mut words, attr, known as usize, (size - known) as usize)?;
        let [set, clear, propagation, _] = words;
        if (set, clear, propagation) == (0, 0, 0) {
            return Ok(0);
        }
        // "To change the access-time setting, the caller ... must set MOUNT_ATTR__ATIME in the
        // attr_clr field", whole.
        if !matches!((clear & ATIME, set & ATIME), (0, 0) | (ATIME, _)) {
            return Err(EINVAL as u64);
        }
        let lost = if clear & ATIME != 0 { clear & !ATIME | NOATIME } else { clear } & !NOSYMFOLLOW;
        let change = (attributes(set)?, attributes(lost)?);
        let to = match propagation {
            0 => None,
            kind => Some(mount_request::propagation(kind).ok_or(EINVAL as u64)?),
        };
        let cred = Credentials::current(false)?;
        let at = At::named(dirfd, path, flags & AT_SYMLINK_NOFOLLOW == 0, flags & AT_EMPTY_PATH != 0)?;
        let id = at.mount(&cred)?;
        mount_ops::may_change(id, &cred)?;
        registry::set_attributes(id, flags & AT_RECURSIVE != 0, change, to)?;
        Ok(0)
    })())
}

/// How far a filesystem context is.
enum Stage {
    /// It takes options.
    Asked,
    /// It takes options for the filesystem that the mount of this number shows (fspick(2)), and
    /// is no use of that mount.
    Picked(usize),
    /// It has a mount, which no descriptor has yet.
    Made(MountPin),
    /// Nothing more can be done with it.
    Over,
}

/// What fsopen(2) and fspick(2) give: the filesystem that fsconfig(2) describes.
struct Context(SleepMutex<Wanted>);

struct Wanted {
    kind: &'static str,
    source: Option<Vec<u8>>,
    read_only: bool,
    /// As mount(2)'s data, each after a comma.
    options: Vec<u8>,
    stage: Stage,
    /// Who opened it, and the PID namespace then. The filesystem is theirs, whoever has it made,
    /// and the IDs in its options are those of their user namespace.
    maker: Credentials,
    pids: PidNs,
}

/// The most bytes of options that a context has, as mount(2)'s data.
const MOST_OPTIONS: usize = PAGE as usize;

impl core::fmt::Debug for Context {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("fscontext")
    }
}

impl IpcFile for Context {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn fill_stat(&self, st: &mut super::fs::Stat) {
        st.st_mode = 0o600;
        st.st_nlink = 1;
        st.st_blksize = 4096;
    }

    fn link_text(&self) -> &'static str {
        "anon_inode:[fscontext]"
    }

    fn has_records(&self) -> bool {
        true
    }

    /// The messages of a refusal: there are none, and its error says it all.
    fn read_records(&self, _count: usize, _nonblocking: bool, _deliver: &mut Deliver) -> Result<u64, u64> {
        Err(ENODATA as u64)
    }
}

fn context(
    kind: &'static str, read_only: bool, options: Vec<u8>, stage: Stage, maker: Credentials, cloexec: bool,
) -> Result<u64, u64> {
    let pids = crate::task::thread::current_pid_ns();
    let wanted = Wanted { kind, source: None, read_only, options, stage, maker, pids };
    let context = Arc::try_new(Context(SleepMutex::new(wanted))).map_err(|_| ENOMEM as u64)?;
    let cloexec = if cloexec { O_CLOEXEC } else { 0 };
    super::pidfd::install(context, O_RDWR | cloexec).map(|fd| fd as u64).map_err(|errno| errno as u64)
}

/// A context for a filesystem of the type `name`.
pub fn sys_fsopen(name: u64, flags: u32) -> SyscallResult {
    result((|| {
        require(Operation::Mount)?;
        if flags & !CLOEXEC != 0 {
            return Err(EINVAL as u64);
        }
        let name = super::userptr::copy_path_bytes_from_user(name)?;
        let kind = new_mount::kind(&name).ok_or(ENODEV as u64)?;
        context(kind, false, Vec::new(), Stage::Asked, Credentials::current(false)?, flags != 0)
    })())
}

const FSPICK_CLOEXEC: u32 = 1;
const FSPICK_SYMLINK_NOFOLLOW: u32 = 2;
const FSPICK_NO_AUTOMOUNT: u32 = 4;
const FSPICK_EMPTY_PATH: u32 = 8;

/// A context for the filesystem that is mounted at `path`, as it is now.
pub fn sys_fspick(dirfd: i32, path: u64, flags: u32) -> SyscallResult {
    result((|| {
        require(Operation::Mount)?;
        if flags & !(FSPICK_CLOEXEC | FSPICK_SYMLINK_NOFOLLOW | FSPICK_NO_AUTOMOUNT | FSPICK_EMPTY_PATH) != 0 {
            return Err(EINVAL as u64);
        }
        let cred = Credentials::current(false)?;
        let at = At::named(dirfd, path, flags & FSPICK_SYMLINK_NOFOLLOW == 0, flags & FSPICK_EMPTY_PATH != 0)?;
        let id = at.mount(&cred)?;
        // Whoever can name it can ask, and only CMD_RECONFIGURE changes it.
        mount_ops::in_reach(id, &cred)?;
        let (kind, read_only, options) = mount_ops::filesystem_as_is(id)?;
        context(kind, read_only, options, Stage::Picked(id), cred, flags & FSPICK_CLOEXEC != 0)
    })())
}

const SET_FLAG: u32 = 0;
const SET_STRING: u32 = 1;
const SET_BINARY: u32 = 2;
const SET_PATH: u32 = 3;
const SET_PATH_EMPTY: u32 = 4;
const SET_FD: u32 = 5;
const CMD_CREATE: u32 = 6;
const CMD_RECONFIGURE: u32 = 7;
const CMD_CREATE_EXCL: u32 = 8;

/// Give the context `fd` an option, or make its filesystem.
pub fn sys_fsconfig(fd: i32, command: u32, key: u64, value: u64, aux: i32) -> SyscallResult {
    result((|| {
        // Which of the three arguments each command has.
        let given = (key != 0, value != 0, aux != 0);
        let right = match command {
            SET_FLAG => given == (true, false, false),
            SET_STRING => given == (true, true, false),
            SET_BINARY => key != 0 && value != 0 && aux > 0,
            SET_PATH | SET_PATH_EMPTY => key != 0 && value != 0 && (aux == AT_FDCWD || aux >= 0),
            SET_FD => key != 0 && value == 0 && aux >= 0,
            CMD_CREATE | CMD_RECONFIGURE | CMD_CREATE_EXCL => given == (false, false, false),
            _ => return Err(EOPNOTSUPP as u64),
        };
        if fd < 0 || !right {
            return Err(EINVAL as u64);
        }
        let object = super::pidfd::object(fd)?;
        let context = object.as_any().downcast_ref::<Context>().ok_or(EINVAL as u64)?;
        let text = |at| super::userptr::copy_path_bytes_from_user(at);
        let key = if key == 0 { Vec::new() } else { text(key)? };
        let value = if command == SET_STRING { Some(text(value)?) } else { None };
        let cred = Credentials::current(false)?;
        let mut wanted = context.0.enter()?;
        match (command, &wanted.stage) {
            (_, Stage::Made(_) | Stage::Over) | (CMD_RECONFIGURE, Stage::Asked) => return Err(EBUSY as u64),
            (CMD_CREATE | CMD_CREATE_EXCL, Stage::Picked(_)) => return Err(EBUSY as u64),
            (CMD_RECONFIGURE, &Stage::Picked(id)) => {
                require(Operation::Mount)?;
                wanted.stage = Stage::Over;
                mount_ops::change_filesystem(id, wanted.read_only, &wanted.options, &cred, || Ok(()))?;
                (wanted.kind, wanted.read_only, wanted.options) = mount_ops::filesystem_as_is(id)?;
                wanted.stage = Stage::Picked(id);
            }
            (SET_FLAG | SET_STRING, _) => wanted.set(key, value)?,
            (CMD_CREATE | CMD_CREATE_EXCL, Stage::Asked) => {
                require(Operation::Mount)?;
                if !cred.has(SYS_ADMIN, Over::Owner(&wanted.maker.user_ns)) {
                    return Err(EPERM as u64);
                }
                let made = wanted.make(command == CMD_CREATE_EXCL);
                wanted.stage = Stage::Over;
                wanted.stage = Stage::Made(made?);
            }
            // No option here is a file or a run of bytes.
            _ => return Err(EINVAL as u64),
        }
        Ok(0)
    })())
}

impl Wanted {
    fn set(&mut self, mut option: Vec<u8>, value: Option<Vec<u8>>) -> Result<(), u64> {
        match (&option[..], &value) {
            (b"source", Some(_)) => {
                if self.source.is_some() {
                    return Err(EINVAL as u64);
                }
                self.source = value;
                return Ok(());
            }
            (b"ro" | b"rw", None) => {
                self.read_only = option == b"ro";
                return Ok(());
            }
            _ => {}
        }
        if let Some(value) = value {
            option.try_reserve_exact(value.len() + 1).map_err(|_| ENOMEM as u64)?;
            super::staging::push_reserved(&mut option, b'=');
            super::staging::append_bytes(&mut option, &value);
        }
        // One option, and no more than one.
        if option.is_empty() || option.contains(&b',') {
            return Err(EINVAL as u64);
        }
        if matches!(self.stage, Stage::Asked) || new_mount::kind(self.kind.as_bytes()).is_some() {
            new_mount::check(self.kind, &option, self.read_only, &self.maker)?;
        } else {
            return Err(EINVAL as u64);
        }
        if self.options.len() + 1 + option.len() > MOST_OPTIONS {
            return Err(EINVAL as u64);
        }
        self.options.try_reserve(option.len() + 1).map_err(|_| ENOMEM as u64)?;
        super::staging::push_reserved(&mut self.options, b',');
        super::staging::append_bytes(&mut self.options, &option);
        Ok(())
    }

    /// Mount it nowhere. With `new`, EBUSY for a filesystem that is mounted already.
    fn make(&mut self, new: bool) -> Result<MountPin, u64> {
        let flags = MountFlags { read_only: self.read_only, ..MountFlags::default() };
        let (source, options) = (self.source.take(), core::mem::take(&mut self.options));
        // BreenFS has no others than those that mount(2) has flags for.
        let (words, data) = if self.kind == "breenfs" { (options, None) } else { (Vec::new(), Some(options)) };
        let id = new_mount::mount(self.kind, source, &Onto::Nowhere, flags, &words, data, &self.maker, self.pids.clone())?;
        let pin = registry::let_loose(id, &self.maker.user_ns)?;
        if new && !registry::is_first(id) {
            return Err(EBUSY as u64);
        }
        Ok(pin)
    }
}

/// A descriptor of the mount that the context `fd` has made, with the attributes `attr`.
pub fn sys_fsmount(fd: i32, flags: u32, attr: u32) -> SyscallResult {
    result((|| {
        require(Operation::Mount)?;
        if flags & !CLOEXEC != 0 {
            return Err(EINVAL as u64);
        }
        let attr = attributes(attr.into())?;
        let object = super::pidfd::object(fd)?;
        let context = object.as_any().downcast_ref::<Context>().ok_or(EINVAL as u64)?;
        let mut wanted = context.0.enter()?;
        let pin = match &wanted.stage {
            Stage::Asked => return Err(EINVAL as u64),
            Stage::Made(pin) => pin.clone(),
            Stage::Picked(_) | Stage::Over => return Err(EBUSY as u64),
        };
        mount_ops::keep_proc(pin.id(), attr, &Credentials::current(false)?)?;
        registry::set_flags(pin.id(), attr)?;
        let fd = super::fs::open_mount(pin, if flags != 0 { O_CLOEXEC } else { 0 })?;
        wanted.stage = Stage::Over;
        Ok(fd)
    })())
}
