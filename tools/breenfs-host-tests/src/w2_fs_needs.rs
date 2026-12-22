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
    let mut cred = Credentials::kernel();
    cred.euid = uid;
    cred.egid = gid;
    cred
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
