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
    SHMMIN, SHMMNI, SHM_DEST, SHM_INFO, SHM_INFO_SIZE, SHMINFO_SIZE, SHM_LOCK, SHM_STAT,
    SHM_STAT_ANY, SHM_UNLOCK,
};
use super::{caller, access_granted, now};
use crate::ipc::shmem::ShmObject;
use crate::irq_safe_mutex::IrqSafeMutex;
use crate::syscall::errno::{EACCES, EEXIST, EFAULT, EINVAL, EPERM};
use crate::syscall::memory_common::PAGE_SIZE;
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

/// The rust-lang libc crate's SHM_HUGETLB for Linux.
const SHM_HUGETLB: u32 = 0o4000;

/// shmget: the segment `key` names, made with `size` bytes of zeroed memory
/// when IPC_CREAT asks for it. For an existing segment, asking for more
/// than its size is EINVAL before the permission check, as on Linux.
pub fn sys_shmget(key: i32, size: u64, flags: u32) -> SyscallResult {
    let me = match caller() {
        Ok(me) => me,
        Err(e) => return err(e as i32),
    };
    let existing = {
        let ids = me.shm().lock();
        match ids.resolve(key, flags) {
            Err(e) => return err(e),
            Ok(Some(id)) => match ids.get(id) {
                Some(entry) if size > entry.obj.segsz => return err(EINVAL),
                Some(entry) if !access_granted(&entry.perm, &me.cred, state::requested(flags)) => return err(EACCES),
                _ => Some(id),
            },
            Ok(None) => None,
        }
    };
    if let Some(id) = existing {
        return SyscallResult::Ok(id as u64);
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
    // Another process may have made the key meanwhile.
    if key != state::IPC_PRIVATE {
        if let Ok(Some(id)) = ids.resolve(key, flags) {
            drop(ids);
            return if flags & state::IPC_EXCL != 0 { err(EEXIST) } else { SyscallResult::Ok(id as u64) };
        }
    }
    // Removed segments whose last mapping has gone give their slots back.
    loop {
        let gone = ids.iter().find(|(_, e)| !e.obj.exists()).map(|(id, _)| id);
        let Some(id) = gone else { break };
        ids.remove(id);
    }
    let segment = Segment {
        backing: Backing::Live(obj),
        segsz: size,
        cpid: me.pid,
        ctime: t,
    };
    let made = ids.insert(perm, segment);
    drop(ids);
    match made {
        Ok(id) => SyscallResult::Ok(id as u64),
        Err(e) => err(e),
    }
}

pub fn sys_shmat(id: i32, addr: u64, flags: u32) -> SyscallResult {
    todo!()
}

pub fn sys_shmdt(addr: u64) -> SyscallResult {
    todo!()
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
        SHM_LOCK | SHM_UNLOCK => todo!(),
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
                        Some(entry) if !entry.perm.owned_by(me.cred.euid) => err(EPERM),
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
                    Some(entry) if !entry.perm.owned_by(me.cred.euid) => {
                        held = Some(obj);
                        err(EPERM)
                    }
                    Some(_) if obj.attachments() == 0 => {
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
