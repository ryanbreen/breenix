//! DEV-640 K39 and K37: FIFREEZE and FITHAW hold BreenFS writers at a
//! per-mount gate (ioctl_fsfreeze numbers, fsfreeze(8)), and BreenFS keeps
//! POSIX ACLs (acl(5)) in system.posix_acl_access and
//! system.posix_acl_default, with the mode authoritative for the owner,
//! mask and other entries, and marks a volume holding one with incompat
//! POSIX_ACL. Red before K39 and K37: `FileSystem::freeze`, `thaw`,
//! `posix_acl` and `inherit_acls` did not exist, and an ACL name was
//! EOPNOTSUPP.
use super::*;
use super::fill_interface::{superblock, Disk, YieldWait};
use super::super::commit::DeviceStore;
use crate::fs::attrs::posix_acl::{self, GROUP, GROUP_OBJ, MASK, OTHER, USER, USER_OBJ};
use crate::fs::vfs::XattrSet;
use crate::syscall::errno::{EBUSY, EINVAL, EOPNOTSUPP, EPERM};
use std::sync::atomic::AtomicBool;

const ROOT_DIR: u64 = 2;
const UNDEFINED: u32 = posix_acl::UNDEFINED_ID;

fn formatted(id: u8) -> Arc<Disk> {
    let disk = Arc::new(Disk::new());
    let sb = superblock(id);
    let mut files = Files::format(DeviceStore(disk.as_ref()), &sb).unwrap();
    files.fsync(disk.as_ref(), &mut Committer::format(sb)).unwrap();
    drop(files);
    disk
}

fn mount(disk: &Arc<Disk>, id: usize) -> Arc<BreenFs<YieldWait>> {
    BreenFs::mount_writable(disk.clone(), Arc::new(BufferCache::new(YieldWait)), id, 1).unwrap()
}

fn user(uid: u32, gid: u32) -> Credentials {
    Credentials::user(uid, gid)
}

/// An ACL xattr value (acl(5) entries in the published layout).
fn value(entries: &[(u16, u16, u32)]) -> Vec<u8> {
    let mut bytes = posix_acl::VERSION.to_le_bytes().to_vec();
    for &(tag, perm, id) in entries {
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&perm.to_le_bytes());
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    bytes
}

fn set(fs: &BreenFs<YieldWait>, ino: u64, name: &[u8], bytes: &[u8], cred: &Credentials) -> Result<usize, Errno> {
    fs.xattr_as(ino, Xattr::Set { name, value: bytes, mode: XattrSet::Upsert }, Some(cred))
}

fn get(fs: &BreenFs<YieldWait>, ino: u64, name: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut bytes = [0; 256];
    let len = fs.xattr_as(ino, Xattr::Get { name, value: &mut bytes }, Some(&Credentials::kernel()))?;
    Ok(bytes[..len].to_vec())
}

fn mode(fs: &BreenFs<YieldWait>, ino: u64) -> u32 {
    fs.getattr(ino).unwrap().attrs.mode & 0o7777
}

fn durable_acl_bit(fs: &BreenFs<YieldWait>) -> u64 {
    fs.inner.state.lock().durable.incompat & format::INCOMPAT_POSIX_ACL
}

/// fsfreeze(8): a frozen filesystem holds its writers until it thaws; a
/// second freeze is EBUSY and thawing an unfrozen one is EINVAL.
#[test]
fn a_freeze_holds_writers_until_thaw() {
    let disk = formatted(0x71);
    let fs = mount(&disk, 3_640_001);
    fs.create(ROOT_DIR, b"before", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    assert_eq!(FileSystem::thaw(fs.as_ref()), Err(Errno(EINVAL)), "thawing an unfrozen filesystem");
    FileSystem::freeze(fs.as_ref()).unwrap();
    assert_eq!(FileSystem::freeze(fs.as_ref()), Err(Errno(EBUSY)), "freezing a frozen filesystem");
    // sync(2) on a frozen filesystem returns at once.
    fs.sync().unwrap();
    let created = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            let made = fs.create(ROOT_DIR, b"held", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) });
            created.store(true, Ordering::SeqCst);
            made
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!created.load(Ordering::SeqCst), "a create finished while the filesystem was frozen");
        assert_eq!(fs.lookup(ROOT_DIR, b"held"), Err(Errno(crate::syscall::errno::ENOENT)));
        FileSystem::thaw(fs.as_ref()).unwrap();
        writer.join().unwrap().unwrap();
    });
    assert!(fs.lookup(ROOT_DIR, b"held").is_ok());
    assert_eq!(FileSystem::thaw(fs.as_ref()), Err(Errno(EINVAL)), "thawing twice");
    FileSystem::freeze(fs.as_ref()).unwrap();
    FileSystem::thaw(fs.as_ref()).unwrap();
}

/// acl_set_file(3) and acl(5): an access ACL is stored, its mask is the
/// group bits of the mode (chmod changes it), only the owner or root sets
/// it, a minimal ACL leaves only the mode, and the volume is marked.
#[test]
fn an_access_acl_follows_the_mode_and_survives_a_remount() {
    let disk = formatted(0x72);
    let fs = mount(&disk, 3_640_002);
    let ino = fs.create(ROOT_DIR, b"shared", NewNode::Regular { attrs: InodeAttrs::new(0o640, 10, 20) }).unwrap();
    let owner = user(10, 20);
    let acl = value(&[(USER_OBJ, 6, UNDEFINED), (USER, 4, 30), (GROUP_OBJ, 4, UNDEFINED), (MASK, 6, UNDEFINED), (OTHER, 0, UNDEFINED)]);
    assert_eq!(set(&fs, ino, posix_acl::ACCESS_NAME, &acl, &user(30, 30)), Err(Errno(EPERM)), "a non-owner sets an ACL");
    let invalid = value(&[(USER_OBJ, 6, UNDEFINED), (USER, 4, 30), (GROUP_OBJ, 4, UNDEFINED), (OTHER, 0, UNDEFINED)]);
    assert_eq!(set(&fs, ino, posix_acl::ACCESS_NAME, &invalid, &owner), Err(Errno(EINVAL)), "a named entry needs a mask");
    set(&fs, ino, posix_acl::ACCESS_NAME, &acl, &owner).unwrap();
    assert_eq!(mode(&fs, ino), 0o660, "the mask is the group class");
    assert!(fs.getattr(ino).unwrap().attrs.has_access_acl());
    assert_eq!(get(&fs, ino, posix_acl::ACCESS_NAME).unwrap(), acl);

    // The access check: the named user reads; the mask limits it.
    let attrs = fs.getattr(ino).unwrap().attrs;
    let named = user(30, 30);
    assert!(crate::fs::vfs::acl::may(&named, fs.as_ref(), ino, attrs, 4));
    assert!(!crate::fs::vfs::acl::may(&named, fs.as_ref(), ino, attrs, 2));
    assert!(!crate::fs::vfs::acl::may(&user(31, 31), fs.as_ref(), ino, attrs, 4), "others have no permission");

    // chmod(2) sets the mask; the stored entries follow.
    fs.setattr(ino, SetAttr { mode: Some(0o600), ..SetAttr::default() }).unwrap();
    let masked = value(&[(USER_OBJ, 6, UNDEFINED), (USER, 4, 30), (GROUP_OBJ, 4, UNDEFINED), (MASK, 0, UNDEFINED), (OTHER, 0, UNDEFINED)]);
    assert_eq!(get(&fs, ino, posix_acl::ACCESS_NAME).unwrap(), masked);
    let attrs = fs.getattr(ino).unwrap().attrs;
    assert!(!crate::fs::vfs::acl::may(&named, fs.as_ref(), ino, attrs, 4), "a zero mask denies the named user");
    assert_eq!(durable_acl_bit(&fs), 0);
    fs.sync().unwrap();
    fs.sync().unwrap();
    drop(fs);

    let fs = mount(&disk, 3_640_003);
    assert_eq!(get(&fs, ino, posix_acl::ACCESS_NAME).unwrap(), masked);
    assert_ne!(durable_acl_bit(&fs), 0, "a checkpoint holding an ACL mark sets incompat POSIX_ACL");
    // A minimal ACL is the mode alone.
    let minimal = value(&[(USER_OBJ, 6, UNDEFINED), (GROUP_OBJ, 4, UNDEFINED), (OTHER, 4, UNDEFINED)]);
    set(&fs, ino, posix_acl::ACCESS_NAME, &minimal, &owner).unwrap();
    assert_eq!(mode(&fs, ino), 0o644);
    assert!(!fs.getattr(ino).unwrap().attrs.has_access_acl());
    assert_eq!(get(&fs, ino, posix_acl::ACCESS_NAME), Err(Errno(ENODATA)));
}

/// Removing an access ACL gives the owning group what `setfacl -b` leaves it
/// on Linux: its own entry within the mask, never more than it had (#4421).
#[test]
fn removing_an_access_acl_never_widens_the_group() {
    let disk = formatted(0x7a);
    let fs = mount(&disk, 3_640_020);
    let owner = user(10, 20);
    for (name, group, mask, left) in [(b"narrow", 7, 4, 0o640), (b"wider.", 4, 7, 0o640), (b"across", 6, 5, 0o640)] {
        let ino = fs.create(ROOT_DIR, name, NewNode::Regular { attrs: InodeAttrs::new(0o600, 10, 20) }).unwrap();
        let acl = value(&[(USER_OBJ, 6, UNDEFINED), (USER, 7, 30), (GROUP_OBJ, group, UNDEFINED), (MASK, mask, UNDEFINED), (OTHER, 0, UNDEFINED)]);
        set(&fs, ino, posix_acl::ACCESS_NAME, &acl, &owner).unwrap();
        fs.xattr_as(ino, Xattr::Remove { name: posix_acl::ACCESS_NAME }, Some(&owner)).unwrap();
        assert_eq!(mode(&fs, ino), left, "group entry {group}, mask {mask}");
        assert_eq!(get(&fs, ino, posix_acl::ACCESS_NAME), Err(Errno(ENODATA)));
    }
}

/// acl(5) "OBJECT CREATION AND DEFAULT ACLs": a new file takes the default
/// ACL, limited by the requested mode; a new directory takes it as its
/// default ACL too. A default ACL needs a directory; a symlink refuses an ACL.
#[test]
fn a_default_acl_is_inherited_by_new_objects() {
    let disk = formatted(0x73);
    let fs = mount(&disk, 3_640_004);
    let dir = fs.create(ROOT_DIR, b"project", NewNode::Directory { attrs: InodeAttrs::new(0o755, 10, 20) }).unwrap();
    let owner = user(10, 20);
    let default = value(&[(USER_OBJ, 7, UNDEFINED), (USER, 7, 30), (GROUP_OBJ, 5, UNDEFINED), (GROUP, 7, 40), (MASK, 7, UNDEFINED), (OTHER, 0, UNDEFINED)]);
    set(&fs, dir, posix_acl::DEFAULT_NAME, &default, &owner).unwrap();
    assert_eq!(mode(&fs, dir), 0o755, "a default ACL leaves the directory's mode");
    assert!(fs.getattr(dir).unwrap().attrs.has_default_acl());

    // The VFS creates owner-only, then the filesystem applies the inheritance.
    let file = fs.create(dir, b"notes", NewNode::Regular { attrs: InodeAttrs::new(0o600, 10, 20) }).unwrap();
    fs.inherit_acls(dir, file, 0o664).unwrap();
    assert_eq!(mode(&fs, file), 0o660, "owner rw-, mask rw- (rwx & rw-), other ---");
    let inherited = value(&[(USER_OBJ, 6, UNDEFINED), (USER, 7, 30), (GROUP_OBJ, 5, UNDEFINED), (GROUP, 7, 40), (MASK, 6, UNDEFINED), (OTHER, 0, UNDEFINED)]);
    assert_eq!(get(&fs, file, posix_acl::ACCESS_NAME).unwrap(), inherited);
    assert_eq!(get(&fs, file, posix_acl::DEFAULT_NAME), Err(Errno(ENODATA)), "a file has no default ACL");

    let sub = fs.create(dir, b"sub", NewNode::Directory { attrs: InodeAttrs::new(0o700, 10, 20) }).unwrap();
    fs.inherit_acls(dir, sub, 0o755).unwrap();
    assert_eq!(mode(&fs, sub), 0o750);
    assert_eq!(get(&fs, sub, posix_acl::DEFAULT_NAME).unwrap(), default, "a directory inherits the default ACL");

    assert_eq!(set(&fs, file, posix_acl::DEFAULT_NAME, &default, &owner), Err(Errno(EINVAL)), "a default ACL on a file");
    let link = fs.create(dir, b"link", NewNode::Symlink { attrs: InodeAttrs::new(0o777, 10, 20), target: b"notes" }).unwrap();
    assert_eq!(set(&fs, link, posix_acl::ACCESS_NAME, &default, &owner), Err(Errno(EOPNOTSUPP)));

    // Removing the default ACL stops inheritance; the new object stays owner-only.
    fs.xattr_as(dir, Xattr::Remove { name: posix_acl::DEFAULT_NAME }, Some(&owner)).unwrap();
    let late = fs.create(dir, b"late", NewNode::Regular { attrs: InodeAttrs::new(0o600, 10, 20) }).unwrap();
    fs.inherit_acls(dir, late, 0o666).unwrap();
    assert_eq!(mode(&fs, late), 0o600);
}

/// The INODE codec keeps ACL marks at bytes 116..120 and refuses others.
#[test]
fn the_inode_codec_carries_acl_marks() {
    let inode = Inode { mode: 0o100644, nlink: 1, acl: 3, ..Inode::default() };
    let bytes = inode.encode();
    assert_eq!(bytes[116..120], 3u32.to_le_bytes());
    assert_eq!(Inode::decode(&bytes), Ok(inode));
    assert_eq!(inode.incompat() & format::INCOMPAT_POSIX_ACL, format::INCOMPAT_POSIX_ACL);
    let mut unknown = bytes;
    unknown[116] = 4;
    assert!(Inode::decode(&unknown).is_err(), "an undefined ACL mark must not decode");

    // A journal INODE record replays an ACL change with its mode, so a
    // replayed ACL attribute keeps its mark (journal_apply and the N+1
    // replay, vfs.rs Change::Inode).
    let before = Inode { acl: 0, ..inode };
    let after = Inode { mode: 0o100660, acl: 1, ..inode };
    let mut current = before;
    super::super::journal_apply::merge_inode(&mut current, &before, &after);
    assert_eq!((current.mode, current.acl), (0o100660, 1), "journal replay must carry the ACL mark");
    let mut replayed = before;
    super::merge_inode(&mut replayed, &before, &after);
    assert_eq!((replayed.mode, replayed.acl), (0o100660, 1), "N+1 replay must carry the ACL mark");
}

/// Review round 1: the mode holds the mask, so a check pairs ACL entries
/// only with the attributes they were read under. Attributes read before
/// the owner replaced user 30's `r--` under mask `rw-` with `rw-` under
/// mask `r--` (mode 0o660 to 0o640) must not combine with the new entries
/// into write, which neither ACL grants.
#[test]
fn a_check_does_not_pair_old_attributes_with_new_acl_entries() {
    let disk = formatted(0x75);
    let fs = mount(&disk, 3_640_006);
    let ino = fs.create(ROOT_DIR, b"race", NewNode::Regular { attrs: InodeAttrs::new(0o660, 10, 20) }).unwrap();
    let owner = user(10, 20);
    let reader = user(30, 30);
    let a = value(&[(USER_OBJ, 6, UNDEFINED), (USER, 4, 30), (GROUP_OBJ, 4, UNDEFINED), (MASK, 6, UNDEFINED), (OTHER, 0, UNDEFINED)]);
    set(&fs, ino, posix_acl::ACCESS_NAME, &a, &owner).unwrap();
    let before = fs.getattr(ino).unwrap().attrs;
    assert_eq!(before.mode & 0o777, 0o660);
    let b = value(&[(USER_OBJ, 6, UNDEFINED), (USER, 6, 30), (GROUP_OBJ, 4, UNDEFINED), (MASK, 4, UNDEFINED), (OTHER, 0, UNDEFINED)]);
    set(&fs, ino, posix_acl::ACCESS_NAME, &b, &owner).unwrap();
    let after = fs.getattr(ino).unwrap().attrs;
    assert_eq!(after.mode & 0o777, 0o640);
    assert!(!crate::fs::vfs::acl::may(&reader, fs.as_ref(), ino, before, 2), "write from A's mask and B's entry");
    assert!(!crate::fs::vfs::acl::may(&reader, fs.as_ref(), ino, after, 2), "B: rw- & r--");
    assert!(crate::fs::vfs::acl::may(&reader, fs.as_ref(), ino, after, 4), "B grants read");
}

/// Review round 1: an ACL longer than one `system.` record (4096 value
/// bytes) is refused with ENOSPC (acl_set_file(3)), and the mount stays
/// healthy.
#[test]
fn an_acl_longer_than_one_record_is_enospc() {
    let disk = formatted(0x76);
    let fs = mount(&disk, 3_640_007);
    let ino = fs.create(ROOT_DIR, b"crowded", NewNode::Regular { attrs: InodeAttrs::new(0o640, 10, 20) }).unwrap();
    let mut entries = vec![(USER_OBJ, 6, UNDEFINED), (GROUP_OBJ, 4, UNDEFINED), (MASK, 4, UNDEFINED), (OTHER, 0, UNDEFINED)];
    entries.extend((0..509).map(|n| (USER, 4, 100 + n)));
    let long = value(&entries);
    assert_eq!(long.len(), 4108);
    assert_eq!(set(&fs, ino, posix_acl::ACCESS_NAME, &long, &user(10, 20)), Err(Errno(crate::syscall::errno::ENOSPC)));
    fs.create(ROOT_DIR, b"after", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    fs.sync().unwrap();
}

/// Review round 1: inheritance applies only to the object as created. A
/// change to its mode since (here a set-user-ID clear, as a chown makes)
/// is not undone.
#[test]
fn inheritance_leaves_an_object_changed_since_its_create() {
    let disk = formatted(0x77);
    let fs = mount(&disk, 3_640_008);
    let dir = fs.create(ROOT_DIR, b"project", NewNode::Directory { attrs: InodeAttrs::new(0o755, 10, 20) }).unwrap();
    let default = value(&[(USER_OBJ, 7, UNDEFINED), (USER, 7, 30), (GROUP_OBJ, 5, UNDEFINED), (MASK, 7, UNDEFINED), (OTHER, 0, UNDEFINED)]);
    set(&fs, dir, posix_acl::DEFAULT_NAME, &default, &user(10, 20)).unwrap();
    let file = fs.create(dir, b"tool", NewNode::Regular { attrs: InodeAttrs::new(0o4700, 10, 20) }).unwrap();
    fs.setattr(file, SetAttr { mode: Some(0o700), ..SetAttr::default() }).unwrap();
    fs.inherit_acls(dir, file, 0o4755).unwrap();
    assert_eq!(mode(&fs, file), 0o700, "the set-user-ID clear stands");
    assert!(!fs.getattr(file).unwrap().attrs.has_access_acl());
}

/// Review round 1: a background pass begun while a freeze starts ends
/// before FIFREEZE returns, and a pass asked for once it holds is refused.
#[test]
fn a_freeze_waits_for_a_background_pass_under_way() {
    let gate = crate::fs::vfs::freeze::FreezeGate::new();
    assert!(gate.begin_pass());
    let frozen = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let freezer = scope.spawn(|| {
            let result = gate.freeze(|| Ok(()), || Ok(()));
            frozen.store(true, Ordering::SeqCst);
            result
        });
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(!frozen.load(Ordering::SeqCst), "FIFREEZE returned while a pass was writing");
        gate.end_pass();
        freezer.join().unwrap().unwrap();
    });
    assert!(!gate.begin_pass(), "a pass began on a frozen filesystem");
    gate.thaw().unwrap();
    assert!(gate.begin_pass());
    gate.end_pass();
}

/// A frozen filesystem refuses init's changes at once and takes them after the
/// thaw, so that a freeze which nobody ends cannot keep init from a shutdown.
#[test]
fn a_freeze_does_not_hold_init() {
    use crate::fs::vfs::freeze::AS_INIT;
    let disk = formatted(0x7a);
    let fs = mount(&disk, 3_649_001);
    let log = fs.create(ROOT_DIR, b"init.log", NewNode::Regular { attrs: InodeAttrs::new(0o640, 0, 4) }).unwrap();
    let node = fs.open(log).unwrap();
    let append = || {
        let request = crate::fs::vfs::WriteReq { at: crate::fs::vfs::WriteAt::Append, limit: u64::MAX, clear_setid: false };
        fs.write(&node, request, b"line").map(|_| ()).map_err(crate::fs::vfs::WriteError::errno)
    };
    let again = Err(Errno(crate::syscall::errno::EAGAIN));
    AS_INIT.set(true);
    FileSystem::freeze(fs.as_ref()).unwrap();
    assert_eq!(append(), again);
    assert_eq!(fs.create(ROOT_DIR, b"new.log", NewNode::Regular { attrs: InodeAttrs::new(0o640, 0, 4) }).map(|_| ()), again);
    assert_eq!(fs.setattr(log, SetAttr { mode: Some(0o600), ..SetAttr::default() }).map(|_| ()), again);
    FileSystem::thaw(fs.as_ref()).unwrap();
    append().unwrap();
    assert_eq!(fs.getattr(log).unwrap().size, 4);

    // A pause ends by itself, so init waits for it as others do.
    let gate = &crate::fs::vfs::freeze::FreezeGate::new();
    let hold = gate.enter().unwrap();
    let pause = gate.pause(&hold).unwrap().unwrap();
    std::thread::scope(|scope| {
        let init = scope.spawn(|| {
            AS_INIT.set(true);
            gate.enter().map(drop)
        });
        while gate.waiting_for_thaw() == 0 && !init.is_finished() { std::thread::yield_now(); }
        drop(pause);
        assert_eq!(init.join().unwrap(), Ok(()));
    });
}

/// Loop devices' workers whose writes overlap do not hold a freeze off: once
/// the ordinary writers have gone it admits no more workers.
#[test]
fn a_freeze_does_not_wait_for_overlapping_workers() {
    let gate = crate::fs::vfs::freeze::FreezeGate::new();
    let writer = gate.try_enter().unwrap();
    let first = gate.enter_worker().unwrap();
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let freezer = scope.spawn(|| gate.freeze(|| Ok(()), || Ok(())).unwrap());
        while gate.is_thawed() {
            std::thread::yield_now();
        }
        // The other worker writes again and again as the first one's write lasts.
        let second = scope.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                drop(gate.enter_worker().unwrap());
            }
        });
        drop(writer);
        let held = waited_for_freeze(&gate);
        stop.store(true, Ordering::SeqCst);
        drop(first);
        freezer.join().unwrap();
        gate.thaw().unwrap();
        second.join().unwrap();
        assert!(held, "a starting freeze went on admitting workers");
    });
}

/// Review round 1: the set-ID clear before a shared write mapping is
/// refused with EBUSY while frozen, as the mapping is, and keeps the mode.
#[test]
fn a_frozen_filesystem_keeps_set_id_bits_a_mapping_would_clear() {
    let disk = formatted(0x78);
    let fs = mount(&disk, 3_640_009);
    let ino = fs.create(ROOT_DIR, b"setuid", NewNode::Regular { attrs: InodeAttrs::new(0o4755, 10, 20) }).unwrap();
    let node = fs.open(ino).unwrap();
    FileSystem::freeze(fs.as_ref()).unwrap();
    assert_eq!(fs.clear_mapping_privilege(&node), Err(Errno(EBUSY)));
    assert_eq!(mode(&fs, ino), 0o4755);
    FileSystem::thaw(fs.as_ref()).unwrap();
    fs.clear_mapping_privilege(&node).unwrap();
    assert_eq!(mode(&fs, ino), 0o755);
}

/// Review round 3: a low-space settle (unlink, rename, or an ACL removal)
/// edits the trees outside the journal and refuses the record buffer. With
/// no record numbered since the durable checkpoint, the checkpoint it
/// freezes into names the same first record as the durable one, so the
/// buffer stays unusable until that checkpoint's generation is durable.
#[test]
fn a_settled_release_waits_for_the_checkpoint_that_holds_it() {
    let mut records = JournalRecords::starting(7);
    records.refused = true;
    // Checkpoint 4 freezes over durable checkpoint 3; both name record 7.
    assert_eq!(records.freeze(4), 7);
    assert!(!records.usable(3), "an entry on the old checkpoint would leave out the settled change");
    assert!(records.usable(4), "entries resume once the checkpoint holding the change is durable");
}

/// Review round 3: sync(2) that meets a freeze still starting waits for it.
/// A freeze that then fails skipped its own sync, so this sync writes out.
#[test]
fn a_sync_overlapping_a_failed_freeze_writes_out() {
    let disk = formatted(0x79);
    let fs = mount(&disk, 3_640_010);
    fs.create(ROOT_DIR, b"dirty", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let before = fs.inner.state.lock().durable.generation;
    let gate = &fs.inner.freeze;
    let (started_tx, started) = std::sync::mpsc::channel();
    let (release_tx, release) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let freezer = scope.spawn(move || gate.freeze(move || {
            started_tx.send(()).unwrap();
            release.recv().unwrap();
            Err(Errno(EBUSY))
        }, || Ok(())));
        started.recv().unwrap();
        let syncer = scope.spawn(|| fs.sync());
        let waited = waited_for_freeze(gate);
        release_tx.send(()).unwrap();
        assert_eq!(freezer.join().unwrap(), Err(Errno(EBUSY)));
        assert_eq!(syncer.join().unwrap(), Ok(()));
        assert!(waited, "sync returned while a freeze was still starting");
    });
    assert!(fs.inner.state.lock().durable.generation > before, "the sync wrote nothing out");
}

/// Whether a caller started waiting on `gate` for a thaw, or for a starting
/// freeze to hold or fail, within five seconds.
fn waited_for_freeze(gate: &crate::fs::vfs::freeze::FreezeGate) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while gate.waiting_for_thaw() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    gate.waiting_for_thaw() != 0
}

/// A journalled writer holding one entry no checkpoint contains: an fsync
/// on a journalled mount writes an entry, not a checkpoint.
fn journalled_with_entry(tag: u8, id: usize) -> Arc<BreenFs<YieldWait>> {
    let disk = formatted(tag);
    let chosen = super::super::recover::recover(disk.as_ref(), true).unwrap();
    super::super::journal_apply::add_region(disk.as_ref(), chosen, 2048).unwrap().unwrap();
    let fs = mount(&disk, id);
    let ino = fs.create(ROOT_DIR, b"entry", NewNode::Regular { attrs: InodeAttrs::new(0o644, 0, 0) }).unwrap();
    let node = fs.open(ino).unwrap();
    let request = crate::fs::vfs::WriteReq { at: crate::fs::vfs::WriteAt::Offset(0), limit: u64::MAX, clear_setid: false };
    fs.write(&node, request, b"entry").unwrap();
    fs.fsync(&node, false).unwrap();
    assert!(holds_entries(&fs), "the fsync must leave a journal entry");
    fs
}

fn holds_entries(fs: &BreenFs<YieldWait>) -> bool {
    fs.inner.state.lock().journal.as_ref().is_some_and(super::super::journal::JournalState::holds_entries)
}

fn state_row(fs: &BreenFs<YieldWait>) -> Result<String, Errno> {
    let mut text = String::new();
    fs.report(Report::State, "home", &mut text).map(|()| text)
}

/// Review round 3: a space report that met an unpublished journal entry
/// must not ask a frozen mount for a checkpoint, which the kernel's commit
/// worker does not take while frozen (so the report waited until a thaw).
/// Freezing the gate with no sync leaves the entry such a report saw. Host
/// checks run the commit pass inline, so there the request shows as a
/// checkpoint written on a frozen mount. The report holds the gate before
/// it looks; on a frozen mount still holding entries, statfs is EBUSY and
/// the state row marks them unpublished (design 3.1).
#[test]
fn a_space_report_on_a_frozen_mount_does_not_wait_for_a_checkpoint() {
    let fs = journalled_with_entry(0x7a, 3_640_011);
    fs.inner.freeze.freeze(|| Ok(()), || Ok(())).unwrap();
    let frozen_at = fs.inner.state.lock().durable.generation;
    let report = fs.statfs().map(|_| ());
    let row = state_row(&fs);
    let after = fs.inner.state.lock().durable.generation;
    fs.inner.freeze.thaw().unwrap();
    assert_eq!(after, frozen_at, "a space report on a frozen mount asked for a checkpoint");
    assert_eq!(report, Err(Errno(EBUSY)));
    assert!(row.unwrap().contains("journal_unpublished=1"));
}

/// Review round 4: a space report that meets a freeze still starting waits
/// for it to hold or fail. After a failed freeze it publishes the entries
/// an fsync acknowledged, so the row counts them (design 3.1).
#[test]
fn a_space_report_during_a_failed_freeze_publishes_the_entries() {
    let fs = journalled_with_entry(0x7b, 3_640_012);
    let gate = &fs.inner.freeze;
    let (started_tx, started) = std::sync::mpsc::channel();
    let (release_tx, release) = std::sync::mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let freezer = scope.spawn(move || gate.freeze(move || {
            started_tx.send(()).unwrap();
            release.recv().unwrap();
            Err(Errno(EBUSY))
        }, || Ok(())));
        started.recv().unwrap();
        let reporter = scope.spawn(|| state_row(&fs));
        let waited = waited_for_freeze(gate);
        release_tx.send(()).unwrap();
        assert_eq!(freezer.join().unwrap(), Err(Errno(EBUSY)));
        let row = reporter.join().unwrap().unwrap();
        assert!(waited, "the report did not wait for the starting freeze");
        assert!(row.contains("journal_unpublished=0"), "{row}");
    });
    assert!(!holds_entries(&fs), "the report left the acknowledged entry unpublished");
}
