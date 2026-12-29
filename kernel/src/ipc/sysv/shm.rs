//! System V shared memory segments: shmget, shmat, shmdt and shmctl.
//!
//! A segment is a `ShmObject` with no name. Each attachment is a MAP_SHARED
//! mapping of it whose VMA holds a `ShmMapping`, so fork, munmap, exec and
//! exit attach and detach through the VMAs, and shm_nattch is the object's
//! count of mappings. IPC_RMID of an attached segment removes its key, marks
//! it SHM_DEST and keeps only a weak reference: the last detach frees it, and
//! the next lookup of its identifier finds it gone.

use super::state::{
    self, ObjectTable, IpcPerm, ShmStat, IPC_64, IPC_INFO, IPC_RMID, IPC_SET, IPC_STAT, READ, SHMID_DS_SIZE, SHMMAX,
    SHMLBA, SHMMIN, SHMMNI, SHM_DEST, SHM_EXEC, SHM_INFO, SHM_INFO_SIZE, SHMINFO_SIZE, SHM_LOCK, SHM_LOCKED,
    SHM_RDONLY, SHM_REMAP, SHM_RND, SHM_STAT, SHM_STAT_ANY, SHM_UNLOCK, WRITE,
};
use super::{caller, access_granted, get_granted, lock_allowance, now, Caller};
use crate::ipc::shmem::{self, Attachment, ShmObject};
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::memory::address_space::SpaceMut;
use crate::memory::vma::{Protection, Vma};
use crate::syscall::errno::{EACCES, EEXIST, EFAULT, EINVAL, ENOMEM, EPERM};
use crate::syscall::memory_common::PAGE_SIZE;
use crate::syscall::mmap::{unmap_range, EmptyTables};
use crate::syscall::userptr::{read_user_bytes, write_user_bytes};
use crate::syscall::SyscallResult;
use alloc::sync::{Arc, Weak};

enum Backing {
    Live(Arc<ShmObject>),
    /// Removed while attached: alive only while a mapping holds it.
    Removed(Weak<ShmObject>),
}

pub(crate) struct Segment {
    backing: Backing,
    segsz: u64,
    cpid: i32,
    ctime: i64,
    /// The real user charged for the segment while SHM_LOCK holds it, which
    /// the mode's SHM_LOCKED bit reports.
    locker: Option<u32>,
}

impl Segment {
    fn object(&self) -> Option<Arc<ShmObject>> {
        match &self.backing {
            Backing::Live(obj) => Some(obj.clone()),
            Backing::Removed(weak) => weak.upgrade(),
        }
    }

    /// Whether the segment still exists: not removed, or removed with a
    /// mapping still holding it.
    fn exists(&self) -> bool {
        match &self.backing {
            Backing::Live(_) => true,
            Backing::Removed(weak) => weak.strong_count() > 0,
        }
    }

    fn pages(&self) -> u64 {
        self.segsz.div_ceil(PAGE_SIZE)
    }

    /// What IPC_STAT reports of the segment backed by `obj`: the object
    /// keeps the last attach and detach, including the detach that exec,
    /// exit and munmap do.
    fn stat(&self, obj: &ShmObject) -> ShmStat {
        let (atime, dtime, lpid) = obj.activity();
        ShmStat {
            segsz: self.segsz,
            atime,
            dtime,
            ctime: self.ctime,
            cpid: self.cpid,
            lpid,
            nattch: obj.attachments() as u64,
        }
    }
}

/// The segments of one IPC namespace.
pub(crate) type Segments = ObjectTable<Segment>;
pub(crate) const EMPTY: Segments = ObjectTable::new(SHMMNI);

/// The initial namespace's.
pub(crate) static SYSV_SHM: IrqSafeMutex<Segments> = IrqSafeMutex::new(EMPTY);

fn err(e: i32) -> SyscallResult {
    SyscallResult::Err(e as u64)
}

/// The segment `id` names and its object, or EINVAL. A removed segment whose
/// last mapping is gone leaves the table here; its object, if this drops the
/// last reference, is freed by the caller after the table is released.
fn live(ids: &mut ObjectTable<Segment>, id: i32) -> Result<Arc<ShmObject>, i32> {
    let entry = ids.get(id).ok_or(EINVAL)?;
    match entry.obj.object() {
        Some(obj) => Ok(obj),
        None => {
            ids.remove(id);
            Err(EINVAL)
        }
    }
}

/// The execute bit of a mode's class, which SHM_EXEC needs.
const EXECUTE: u32 = 1;

/// The rust-lang libc crate's SHM_HUGETLB for Linux.
const SHM_HUGETLB: u32 = 0o4000;

/// What shmget by `me` finds in `ids`: the segment `key` names, None when it
/// is to make one, or the errno. Asking for more than an existing segment's
/// size is EINVAL before the permission check, as on Linux.
fn find(ids: &Segments, key: i32, size: u64, flags: u32, me: &Caller) -> Result<Option<i32>, i32> {
    let Some(id) = ids.resolve(key, flags)? else { return Ok(None) };
    match ids.get(id) {
        Some(entry) if size > entry.obj.segsz => Err(EINVAL),
        Some(entry) if !get_granted(&entry.perm, &me.cred, flags) => Err(EACCES),
        _ => Ok(Some(id)),
    }
}

/// shmget: the segment `key` names, made with `size` bytes of zeroed memory
/// when IPC_CREAT asks for it.
pub fn sys_shmget(key: i32, size: u64, flags: u32) -> SyscallResult {
    let me = match caller() {
        Ok(me) => me,
        Err(e) => return err(e as i32),
    };
    let found = find(&me.shm().lock(), key, size, flags, &me);
    match found {
        Ok(Some(id)) => return SyscallResult::Ok(id as u64),
        Ok(None) => {}
        Err(e) => return err(e),
    }
    if !(SHMMIN..=SHMMAX).contains(&size) {
        return err(EINVAL);
    }
    // shmget(2) SHM_HUGETLB: Breenix has no huge-page pool (K70 stub), so a
    // new segment fails: EPERM for a caller without the privilege, else
    // ENOMEM, as on a kernel whose pool is empty. An existing segment is
    // found as before.
    if flags & SHM_HUGETLB != 0 {
        return SyscallResult::Err(crate::fs::procfs::sysfs::huge_page_refusal(&me.cred));
    }
    // The frames are allocated and zeroed with no table locked.
    let perm = IpcPerm::new(key, me.cred.euid, me.cred.egid, flags);
    let obj = match ShmObject::new(size, perm.mode, perm.uid, perm.gid) {
        Ok(obj) => obj,
        Err(e) => return SyscallResult::Err(e),
    };
    let t = now();
    let mut ids = me.shm().lock();
    // Another process may have made the key meanwhile: this call then finds
    // that segment, or fails with IPC_EXCL, as if it had come later.
    match find(&ids, key, size, flags, &me) {
        Ok(None) => {}
        Ok(Some(id)) => return SyscallResult::Ok(id as u64),
        Err(e) => return err(e),
    }
    // Removed segments whose last mapping has gone give their slots back.
    ids.retain(|entry| entry.obj.exists());
    let segment = Segment {
        backing: Backing::Live(obj),
        segsz: size,
        cpid: me.pid,
        ctime: t,
        locker: None,
    };
    let made = ids.insert(perm, segment);
    drop(ids);
    match made {
        Ok(id) => SyscallResult::Ok(id as u64),
        Err(e) => err(e),
    }
}

/// shmat: map the segment at `addr`, or where there is room for a null one;
/// returns the address. The attachment is counted by the mapping's hold on
/// the object (`ShmMapping`).
pub fn sys_shmat(id: i32, addr: u64, flags: u32) -> SyscallResult {
    // shmop(2): SHM_RND rounds an address down to a multiple of SHMLBA, any
    // other address must be one, and SHM_REMAP needs an address.
    let remap = flags & SHM_REMAP != 0;
    let start = if flags & SHM_RND != 0 { addr - addr % SHMLBA } else { addr };
    if id < 0 || start % SHMLBA != 0 || (remap && addr == 0) {
        return err(EINVAL);
    }
    let mut wanted = READ;
    let mut prot = Protection::READ.bits();
    if flags & SHM_RDONLY == 0 {
        wanted |= WRITE;
        prot |= Protection::WRITE.bits();
    }
    if flags & SHM_EXEC != 0 {
        wanted |= EXECUTE;
        prot |= Protection::EXEC.bits();
    }
    // READ_IMPLIES_EXEC asks for no permission that SHM_EXEC would.
    let prot = Protection::from_bits_truncate(prot).implied(crate::memory::address_space::read_implies_exec());
    let me = match caller() {
        Ok(me) => me,
        Err(e) => return err(e as i32),
    };
    // `obj` outlives the table's lock: dropping the last reference frees the
    // segment, and mapping it takes the address space's lock. The attachment
    // is announced under the table's lock, so an IPC_RMID that comes before
    // the mapping is counted keeps the identifier, as it does for a segment
    // already attached.
    let (obj, segsz, granted) = {
        let mut ids = me.shm().lock();
        let obj = match live(&mut ids, id) {
            Ok(obj) => obj,
            Err(e) => return err(e),
        };
        let Some(entry) = ids.get(id) else { return err(EINVAL) };
        (ShmObject::attaching(obj), entry.obj.segsz, access_granted(&entry.perm, &me.cred, wanted))
    };
    if !granted {
        return err(EACCES);
    }
    let mapped = if addr == 0 || remap {
        shmem::map_object(&obj, start, segsz, prot, remap)
    } else {
        // Memory already mapped there is EINVAL, not mmap's EEXIST.
        shmem::map_object_noreplace(&obj, start, segsz, prot)
            .map_err(|e| if e == EEXIST as u64 { EINVAL as u64 } else { e })
    };
    match mapped {
        Ok(at) => SyscallResult::Ok(at),
        Err(e) => SyscallResult::Err(e),
    }
}

/// The hold of `vma` on a segment, if shmat made it, and which shmat did.
fn attached(vma: &Vma) -> Option<(Attachment, &Arc<ShmObject>)> {
    let hold = vma.shm.as_ref()?;
    Some((hold.attachment()?, hold.object()))
}

/// shmdt(2): detach the segment that a shmat put at `addr`, or EINVAL when no
/// attachment has that address. None has one that is not a multiple of SHMLBA,
/// the call's other EINVAL.
pub fn sys_shmdt(addr: u64) -> SyscallResult {
    let Some(space) = crate::memory::address_space::current() else { return err(EINVAL) };
    let detached = detach(&mut space.change_current(), addr);
    match detached {
        // Dropped with the mapping lock free: the last reference frees the
        // segment.
        Ok(segment) => {
            segment.detached_by_caller();
            drop(segment);
            SyscallResult::Ok(0)
        }
        Err(e) => SyscallResult::Err(e),
    }
}

/// Unmap the latest attachment made at `addr`, and return its segment. munmap
/// and mprotect can have left it in several VMAs with other mappings between
/// them, so each goes by itself, until none is left. When one cannot be
/// unmapped this fails with that errno, and the VMAs still there keep the
/// attachment for another shmdt.
fn detach(space: &mut SpaceMut<'_>, addr: u64) -> Result<Arc<ShmObject>, u64> {
    let (attachment, segment) = space
        .mapping
        .vmas
        .iter()
        .filter_map(attached)
        .filter(|(attachment, _)| attachment.address == addr)
        .max_by_key(|(attachment, _)| attachment.number)
        .map(|(attachment, segment)| (attachment, segment.clone()))
        .ok_or(EINVAL as u64)?;
    loop {
        let part = space.mapping.vmas.iter().find(|vma| attached(vma).is_some_and(|(whose, _)| whose == attachment));
        let Some(range) = part.map(|vma| vma.start.as_u64()..vma.end.as_u64()) else { return Ok(segment) };
        unmap_range(space, range.start, range.end, EmptyTables::Reclaim)?;
    }
}

/// SHM_LOCK of segment `id` by a caller with credentials `cred` and real
/// user `uid`, whose RLIMIT_MEMLOCK is `limit`, or SHM_UNLOCK. A segment's
/// frames are never paged out, so the lock is only the accounting shmctl(2)
/// describes: the owner, the creator, or a privileged caller may lock and
/// unlock. For an unprivileged one a limit of 0 is EPERM, and segments of
/// its real user locked past the limit are ENOMEM.
fn set_locked(ids: &mut Segments, id: i32, lock: bool, cred: &crate::fs::permissions::Credentials, (uid, limit): (u32, u64)) -> Result<(), i32> {
    let entry = ids.get(id).ok_or(EINVAL)?;
    let privileged = cred.has(crate::process::capability::IPC_LOCK);
    if !privileged && !entry.perm.owned_by(cred.euid) {
        return Err(EPERM);
    }
    if lock && entry.obj.locker.is_none() && !privileged {
        if limit == 0 {
            return Err(EPERM);
        }
        let charged = ids.iter().filter(|(_, e)| e.obj.locker == Some(uid) && e.obj.exists());
        let pages = charged.fold(entry.obj.pages(), |sum, (_, e)| sum.saturating_add(e.obj.pages()));
        if pages > limit / PAGE_SIZE {
            return Err(ENOMEM);
        }
    }
    let entry = ids.get_mut(id).ok_or(EINVAL)?;
    if lock {
        entry.obj.locker.get_or_insert(uid);
        entry.perm.mode |= SHM_LOCKED;
    } else {
        entry.obj.locker = None;
        entry.perm.mode &= !SHM_LOCKED;
    }
    Ok(())
}

/// shmctl: IPC_STAT, IPC_SET and IPC_RMID, and Linux's IPC_INFO, SHM_INFO,
/// SHM_STAT, SHM_STAT_ANY, SHM_LOCK and SHM_UNLOCK.
pub fn sys_shmctl(id: i32, cmd: u32, buf: u64) -> SyscallResult {
    if id < 0 {
        return err(EINVAL);
    }
    let me = match caller() {
        Ok(me) => me,
        Err(e) => return err(e as i32),
    };
    let cmd = cmd & !IPC_64;
    // An object reference taken under the table lock is dropped after it,
    // since dropping the last one frees the segment's frames.
    let mut held: Option<Arc<ShmObject>> = None;
    let result = match cmd {
        IPC_STAT | SHM_STAT | SHM_STAT_ANY => {
            let ds = {
                let mut ids = me.shm().lock();
                // SHM_STAT and SHM_STAT_ANY take an index into the table and
                // return the identifier of the segment there; SHM_STAT_ANY
                // skips the read permission check.
                let sid = match cmd {
                    IPC_STAT => Some(id),
                    _ => ids.at_index(id).map(|(sid, _)| sid),
                };
                match sid.ok_or(EINVAL).and_then(|sid| live(&mut ids, sid).map(|obj| (sid, obj))) {
                    Err(e) => Err(e),
                    Ok((sid, obj)) => {
                        let found = match ids.get(sid) {
                            Some(entry) if cmd != SHM_STAT_ANY && !access_granted(&entry.perm, &me.cred, READ) => {
                                Err(EACCES)
                            }
                            Some(entry) => {
                                let result = if cmd == IPC_STAT { 0 } else { sid as u64 };
                                Ok((state::shmid_ds(&entry.perm, &entry.obj.stat(&obj)), result))
                            }
                            None => Err(EINVAL),
                        };
                        held = Some(obj);
                        found
                    }
                }
            };
            match ds {
                Err(e) => err(e),
                Ok((ds, result)) => match write_user_bytes(buf, ds.as_ptr(), ds.len()) {
                    Ok(()) => SyscallResult::Ok(result),
                    Err(_) => err(EFAULT),
                },
            }
        }
        IPC_INFO | SHM_INFO => {
            let (info, len, max) = {
                let ids = me.shm().lock();
                let max = ids.highest_index_where(|e| e.obj.exists());
                if cmd == IPC_INFO {
                    (state::shminfo(), SHMINFO_SIZE, max)
                } else {
                    let (used, pages) = ids
                        .iter()
                        .filter(|(_, e)| e.obj.exists())
                        .fold((0, 0), |(n, p), (_, e)| (n + 1, p + e.obj.pages()));
                    let mut info = [0u8; SHMINFO_SIZE];
                    info[..SHM_INFO_SIZE].copy_from_slice(&state::shm_info(used, pages));
                    (info, SHM_INFO_SIZE, max)
                }
            };
            match write_user_bytes(buf, info.as_ptr(), len) {
                Ok(()) => SyscallResult::Ok(max as u64),
                Err(_) => err(EFAULT),
            }
        }
        SHM_LOCK | SHM_UNLOCK => {
            let allowance = match lock_allowance() {
                Ok(allowance) => allowance,
                Err(e) => return err(e as i32),
            };
            let mut ids = me.shm().lock();
            let done = live(&mut ids, id).and_then(|obj| {
                held = Some(obj);
                set_locked(&mut ids, id, cmd == SHM_LOCK, &me.cred, allowance)
            });
            match done {
                Ok(()) => SyscallResult::Ok(0),
                Err(e) => err(e),
            }
        }
        IPC_SET => {
            let mut ds = [0u8; SHMID_DS_SIZE];
            if read_user_bytes(ds.as_mut_ptr(), buf, ds.len()).is_err() {
                return err(EFAULT);
            }
            let (uid, gid, mode) = state::perm_set_fields(&ds);
            let t = now();
            let mut ids = me.shm().lock();
            match live(&mut ids, id) {
                Err(e) => err(e),
                Ok(obj) => {
                    held = Some(obj);
                    match ids.get_mut(id) {
                        Some(entry) if !super::control_granted(&entry.perm, &me.cred) => err(EPERM),
                        Some(entry) => match entry.perm.set(uid, gid, mode) {
                            Err(e) => err(e),
                            Ok(()) => {
                                entry.obj.ctime = t;
                                SyscallResult::Ok(0)
                            }
                        },
                        None => err(EINVAL),
                    }
                }
            }
        }
        IPC_RMID => {
            let mut ids = me.shm().lock();
            match live(&mut ids, id) {
                Err(e) => err(e),
                Ok(obj) => match ids.get(id) {
                    Some(entry) if !super::control_granted(&entry.perm, &me.cred) => {
                        held = Some(obj);
                        err(EPERM)
                    }
                    Some(_) if !obj.is_attached() => {
                        held = Some(obj);
                        ids.remove(id);
                        SyscallResult::Ok(0)
                    }
                    Some(_) => {
                        ids.forget_key(id);
                        if let Some(entry) = ids.get_mut(id) {
                            entry.perm.mode |= SHM_DEST;
                            entry.obj.backing = Backing::Removed(Arc::downgrade(&obj));
                        }
                        held = Some(obj);
                        SyscallResult::Ok(0)
                    }
                    None => err(EINVAL),
                },
            }
        }
        _ => err(EINVAL),
    };
    drop(held);
    result
}
