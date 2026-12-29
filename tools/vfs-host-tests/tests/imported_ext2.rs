//! What another system keeps in an ext filesystem and this one goes by: access
//! control lists, and fractions of a second. The images are e2fsprogs'.
use crate::{
    adapter::Ext2Adapter,
    attrs::{
        posix_acl::{self, Acl},
        InodeAttrs,
    },
    block::{BlockDevice, BlockError},
    errno::Errno,
    host_mounts::mount_adapter,
    permissions::Credentials,
    syscall_errno::*,
    vfs::{acl::may, FileSystem, NewNode, SetAttr, Timestamp, Xattr},
};
use std::{
    process::Command,
    sync::{Arc, Mutex},
};

struct Image(Mutex<Vec<u8>>);

impl BlockDevice for Image {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let at = block as usize * 512;
        bytes[..512].copy_from_slice(self.0.lock().unwrap().get(at..at + 512).ok_or(BlockError::OutOfBounds)?);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let at = block as usize * 512;
        self.0.lock().unwrap().get_mut(at..at + 512).ok_or(BlockError::OutOfBounds)?.copy_from_slice(&bytes[..512]);
        Ok(())
    }
    fn block_size(&self) -> usize {
        512
    }
    fn num_blocks(&self) -> u64 {
        self.0.lock().unwrap().len() as u64 / 512
    }
    fn flush(&self) -> Result<(), BlockError> {
        Ok(())
    }
}

/// A filesystem that mke2fs made and `commands` of debugfs(8) changed, which
/// find `files` by their names here.
pub fn made(name: &str, files: &[(&str, Vec<u8>)], commands: &str) -> Arc<Ext2Adapter> {
    let folder = std::env::temp_dir().join(format!("imported-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for (name, bytes) in files {
        std::fs::write(folder.join(name), bytes).unwrap();
    }
    std::fs::write(folder.join("commands"), commands).unwrap();
    std::fs::File::create(folder.join("image")).unwrap().set_len(4 << 20).unwrap();
    let path = format!("{}:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin:/usr/sbin", std::env::var("PATH").unwrap());
    for (program, args) in [
        ("mke2fs", &["-q", "-t", "ext2", "-b", "1024", "-I", "256", "image"][..]),
        ("debugfs", &["-w", "-f", "commands", "image"]),
    ] {
        let done = Command::new(program).args(args).current_dir(&folder).env("PATH", &path).output().unwrap();
        assert!(done.status.success(), "{program}: {}", String::from_utf8_lossy(&done.stderr));
    }
    let image = std::fs::read(folder.join("image")).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    mount_adapter(Box::new(Image(Mutex::new(image)))).unwrap()
}

/// acl(5) in the form of getxattr(2).
fn list(entries: &[(u16, u16, u32)]) -> Vec<u8> {
    let mut value = posix_acl::VERSION.to_le_bytes().to_vec();
    for (tag, permissions, id) in entries {
        value.extend([tag.to_le_bytes(), permissions.to_le_bytes()].concat());
        value.extend(id.to_le_bytes());
    }
    value
}

const NONE: u32 = posix_acl::UNDEFINED_ID;

/// The owner (3, group 4) reads and writes, user 1000 reads, group 4 nothing,
/// group 50 writes, and others nothing. The group's bits of the mode are the
/// mask's.
fn mixed(mask: u16) -> Vec<u8> {
    list(&[
        (posix_acl::USER_OBJ, 6, NONE),
        (posix_acl::USER, 4, 1000),
        (posix_acl::GROUP_OBJ, 0, NONE),
        (posix_acl::GROUP, 2, 50),
        (posix_acl::MASK, mask, NONE),
        (posix_acl::OTHER, 0, NONE),
    ])
}

fn lists(name: &str) -> Arc<Ext2Adapter> {
    let owner = |name: &str, mode: &str| {
        format!("set_inode_field {name} uid 3\nset_inode_field {name} gid 4\nset_inode_field {name} mode {mode}\n")
    };
    let commands = [
        "write empty shared\nwrite empty masked\nwrite empty wrong\nwrite empty plain\nmkdir folder\n".to_string(),
        owner("shared", "0100660"),
        owner("masked", "0100640"),
        owner("wrong", "0100660"),
        owner("plain", "0100660"),
        owner("folder", "040770"),
        "ea_set -f mixed shared system.posix_acl_access\n".into(),
        "ea_set -f narrow masked system.posix_acl_access\n".into(),
        "ea_set -f narrow wrong system.posix_acl_access\n".into(),
        "ea_set -f mixed folder system.posix_acl_default\n".into(),
    ];
    made(name, &[("empty", Vec::new()), ("mixed", mixed(6)), ("narrow", mixed(4))], &commands.concat())
}

fn find(fs: &dyn FileSystem, name: &[u8]) -> u64 {
    fs.lookup(fs.root().unwrap(), name).unwrap()
}

/// Who may read and who may write, as three bits.
fn rights(fs: &dyn FileSystem, ino: u64, user: u32, group: u32) -> u32 {
    let attrs = fs.getattr(ino).unwrap().attrs;
    [4, 2, 1].into_iter().filter(|wanted| may(&Credentials::user(user, group), fs, ino, attrs, *wanted)).sum()
}

#[test]
fn an_access_list_gives_the_rights_that_it_names_and_no_others() {
    let fs = lists("rights");
    let fs = &*fs;
    let (shared, masked) = (find(fs, b"shared"), find(fs, b"masked"));
    for (user, group, open, narrow) in [
        (3, 4, 6, 6),     // The owner.
        (1000, 9, 4, 4),  // A named user.
        (1000, 50, 4, 4), // Its own entry is the one that counts.
        (8, 4, 0, 0),     // The file's group, which the mode's bits would let read and write.
        (8, 50, 2, 0),    // A named group, and the mask takes its right away.
        (8, 9, 0, 0),     // Everyone else.
        (0, 0, 6, 6),
    ] {
        let (user, group) = (user, group);
        if user == 0 {
            // root's rights come from its capabilities.
            let attrs = fs.getattr(shared).unwrap().attrs;
            assert!(may(&Credentials::kernel(), fs, shared, attrs, 6));
            continue;
        }
        assert_eq!((rights(fs, shared, user, group), rights(fs, masked, user, group)), (open, narrow), "{user}:{group}");
    }
    assert_eq!(rights(fs, find(fs, b"plain"), 8, 4), 6, "a file without a list");
    // A list that does not go with the mode gives nobody but the owner a right.
    let wrong = find(fs, b"wrong");
    assert_eq!(fs.posix_acl(wrong, false).err(), Some(Errno(EIO)));
    assert_eq!([rights(fs, wrong, 3, 4), rights(fs, wrong, 1000, 9), rights(fs, wrong, 8, 4)], [6, 0, 0]);
}

/// getxattr(2) and listxattr(2) show the lists. None is written: a change that
/// would need it is refused, or gives less.
#[test]
fn a_list_is_shown_and_not_changed() {
    let fs = lists("shown");
    let fs = &*fs;
    let (shared, folder) = (find(fs, b"shared"), find(fs, b"folder"));
    let mut bytes = [0; 256];
    for (ino, name) in [(shared, posix_acl::ACCESS_NAME), (folder, posix_acl::DEFAULT_NAME)] {
        let read = fs.read_attribute(ino, Xattr::Get { name, value: &mut bytes }, None).unwrap();
        assert_eq!(Acl::parse(&bytes[..read]).unwrap(), Acl::parse(&mixed(6)).unwrap());
        let read = fs.read_attribute(ino, Xattr::List { names: &mut bytes }, None).unwrap();
        assert_eq!(&bytes[..read], [name, b"\0"].concat());
    }
    let mode = |ino| fs.getattr(ino).unwrap().attrs.mode & 0o7777;
    let set = |mode| fs.setattr(shared, SetAttr { mode: Some(mode), ..SetAttr::default() });
    assert_eq!(set(0o644), Err(Errno(EOPNOTSUPP)));
    assert_eq!(mode(shared), 0o660);
    set(0o1660).unwrap();
    assert_eq!(mode(shared), 0o1660);
    // A new file, as `vfs::acl` makes one below a default list: its owner has
    // what the list says, and others what all of them would have.
    let new = fs.create(folder, b"new", NewNode::Regular { attrs: InodeAttrs::new(0o600, 3, 4) }).unwrap();
    fs.inherit_acls(folder, new, 0o666).unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(mode(new) & 0o077, 0);
    assert_eq!([rights(fs, new, 3, 4), rights(fs, new, 1000, 9), rights(fs, new, 8, 50)], [6, 0, 0]);
}

/// utimensat(2) to the second that a file has already: the fraction that
/// another system left does not stay with it.
#[test]
fn a_time_that_is_set_to_the_same_second_has_no_old_fraction() {
    let fs = made("fractions", &[("empty", Vec::new())], "write empty f\n\
        set_inode_field f mtime 20200101000000\nset_inode_field f mtime_extra 2000000000\n\
        set_inode_field f atime 20200101000000\nset_inode_field f atime_extra 2000000000\n");
    let ino = find(&*fs, b"f");
    let times = || fs.getattr(ino).unwrap().times;
    let was = times();
    assert_eq!((was.mtime.nsec, was.atime.nsec), (500_000_000, 500_000_000));
    let whole = Timestamp { nsec: 0, ..was.mtime };
    fs.setattr(ino, SetAttr { mtime: Some(whole), ..SetAttr::default() }).unwrap();
    assert_eq!((times().mtime, times().atime), (whole, was.atime), "only the one that was set");
    fs.setattr(ino, SetAttr { atime: Some(whole), ..SetAttr::default() }).unwrap();
    assert_eq!((times().mtime, times().atime), (whole, whole));
}

/// st_blocks counts the pointer blocks too, so it can be more than the size of
/// a file that has a hole.
#[test]
fn a_file_with_a_hole_is_not_whole() {
    let mut bytes = vec![7; 600 * 1024];
    let full = bytes.clone();
    bytes[300 * 1024..301 * 1024].fill(0);
    let mut end = full.clone();
    end[599 * 1024..].fill(0);
    let fs = made("holes", &[("full", full), ("hole", bytes), ("end", end)], "write full full\nwrite hole hole\nwrite end end\n");
    for (name, whole) in [(&b"full"[..], true), (b"hole", false), (b"end", false)] {
        let node = fs.open(find(&*fs, name)).unwrap();
        let attrs = fs.getattr(node.ino).unwrap();
        assert!(attrs.blocks * 512 >= attrs.size);
        assert_eq!(fs.is_whole(&node), Ok(whole), "{}", String::from_utf8_lossy(name));
    }
}
