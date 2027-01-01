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
    vfs::{acl::may, FileSystem, NewNode, SetAttr, Timestamp, Xattr, XattrSet},
};
use std::{
    process::Command,
    sync::{Arc, Mutex},
};

/// The bytes of a disk, and how many writes come before the one that lands and
/// says that it did not.
#[derive(Clone)]
struct Image(Arc<Mutex<Vec<u8>>>, Arc<Mutex<Option<usize>>>);

impl Image {
    fn new(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(bytes)), Arc::default())
    }
}

impl BlockDevice for Image {
    fn read_block(&self, block: u64, bytes: &mut [u8]) -> Result<(), BlockError> {
        let at = block as usize * 512;
        bytes[..512].copy_from_slice(self.0.lock().unwrap().get(at..at + 512).ok_or(BlockError::OutOfBounds)?);
        Ok(())
    }
    fn write_block(&self, block: u64, bytes: &[u8]) -> Result<(), BlockError> {
        let at = block as usize * 512;
        self.0.lock().unwrap().get_mut(at..at + 512).ok_or(BlockError::OutOfBounds)?.copy_from_slice(&bytes[..512]);
        let mut left = self.1.lock().unwrap();
        let fails = *left == Some(0);
        *left = left.and_then(|left| left.checked_sub(1));
        if fails { Err(BlockError::IoError) } else { Ok(()) }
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

/// Run programs of e2fsprogs in a new folder with `files`, and give what is in
/// its file `image` then. Each must end with status 0.
fn e2fsprogs(name: &str, files: &[(&str, Vec<u8>)], programs: &[(&str, &[&str])]) -> Vec<u8> {
    let folder = std::env::temp_dir().join(format!("imported-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    for (name, bytes) in files {
        std::fs::write(folder.join(name), bytes).unwrap();
    }
    let path = format!("{}:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin:/usr/sbin", std::env::var("PATH").unwrap());
    for (program, args) in programs {
        let done = Command::new(program).args(*args).current_dir(&folder).env("PATH", &path).output().unwrap();
        assert!(done.status.success(), "{program}: {}", String::from_utf8_lossy(&[done.stdout, done.stderr].concat()));
    }
    let image = std::fs::read(folder.join("image")).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    image
}

/// A filesystem that mke2fs made and `commands` of debugfs(8) changed, which
/// find `files` by their names here. Its inodes have `inode` bytes.
fn image(name: &str, inode: &str, files: &[(&str, Vec<u8>)], commands: &str) -> Vec<u8> {
    let files = [files, &[("commands", commands.into()), ("image", vec![0; 4 << 20])]].concat();
    e2fsprogs(name, &files, &[
        ("mke2fs", &["-q", "-t", "ext2", "-b", "1024", "-I", inode, "image"]),
        ("debugfs", &["-w", "-f", "commands", "image"]),
    ])
}

pub fn made(name: &str, files: &[(&str, Vec<u8>)], commands: &str) -> Arc<Ext2Adapter> {
    mount(&Image::new(image(name, "256", files, commands)))
}

fn mount(image: &Image) -> Arc<Ext2Adapter> {
    mount_adapter(Box::new(image.clone())).unwrap()
}

/// e2fsck finds nothing to say about the disk.
fn check(name: &str, image: &Image) {
    let bytes = image.0.lock().unwrap().clone();
    e2fsprogs(name, &[("image", bytes)], &[("e2fsck", &["-fn", "image"])]);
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

/// getxattr(2) and listxattr(2) show the lists, and chmod(2) changes the
/// entries that are the permission bits.
#[test]
fn a_list_is_shown_and_goes_with_the_mode() {
    let fs = lists("shown");
    let fs = &*fs;
    let (shared, folder) = (find(fs, b"shared"), find(fs, b"folder"));
    let mut bytes = [0; 256];
    for (ino, name) in [(shared, posix_acl::ACCESS_NAME), (folder, posix_acl::DEFAULT_NAME)] {
        let read = fs.attribute(ino, Xattr::Get { name, value: &mut bytes }, None).unwrap();
        assert_eq!(Acl::parse(&bytes[..read]).unwrap(), Acl::parse(&mixed(6)).unwrap());
        let read = fs.attribute(ino, Xattr::List { names: &mut bytes }, None).unwrap();
        assert_eq!(&bytes[..read], [name, b"\0"].concat());
    }
    for mode in [0o1660, 0o644, 0o000, 0o4775] {
        chmod(fs, shared, mode).unwrap();
        let mut list = Acl::parse(&mixed(6)).unwrap().unwrap();
        list.set_mode(mode.into());
        assert_eq!((mode_of(fs, shared), access(fs, shared)), (mode.into(), list));
    }
    // The bits that a damaged pair has come together again.
    let wrong = find(fs, b"wrong");
    chmod(fs, wrong, 0o660).unwrap();
    assert_eq!(access(fs, wrong), Acl::parse(&mixed(6)).unwrap().unwrap());
}

/// setxattr(2) and removexattr(2) of an attribute and of a list, by who may and who may
/// not. What each leaves passes e2fsck.
#[test]
fn attributes_and_lists_are_set_and_removed() {
    let owner = "set_inode_field f uid 3\nset_inode_field f gid 4\nset_inode_field f mode 0102770\n";
    let disk = Image::new(image("set", "256", &[("empty", Vec::new())], &format!("write empty f\nmkdir d\n{owner}")));
    let fs = &*mount(&disk);
    let (file, folder) = (find(fs, b"f"), find(fs, b"d"));
    let (root, user, other) = (Credentials::kernel(), Credentials::user(3, 9), Credentials::user(1000, 9));
    let set = |cred: &Credentials, ino, name: &[u8], value: &[u8], mode| fs.xattr_as(ino, Xattr::Set { name, value, mode }, Some(cred));
    let remove = |cred: &Credentials, ino, name: &[u8]| fs.xattr_as(ino, Xattr::Remove { name }, Some(cred));
    let get = |cred: &Credentials, name: &[u8]| {
        let mut value = [0; 64];
        fs.xattr_as(file, Xattr::Get { name, value: &mut value }, Some(cred)).map(|length| value[..length].to_vec())
    };
    use XattrSet::{Create, Replace, Upsert};
    assert_eq!(set(&user, file, b"user.a", b"one", Replace), Err(Errno(61)));
    assert_eq!(set(&user, file, b"user.a", b"one", Create), Ok(0));
    assert_eq!(set(&user, file, b"user.a", b"two", Create), Err(Errno(EEXIST)));
    assert_eq!((set(&other, file, b"user.b", b"", Upsert), get(&other, b"user.a")), (Err(Errno(EACCES)), Err(Errno(EACCES))));
    // The list lets user 1000 read, and the owner, who is not in the group, loses the
    // set-group-ID bit.
    assert_eq!(set(&other, file, posix_acl::ACCESS_NAME, &mixed(6), Upsert), Err(Errno(EPERM)));
    assert_eq!(set(&user, file, posix_acl::ACCESS_NAME, &mixed(6), Upsert), Ok(0));
    assert_eq!((mode_of(fs, file), get(&other, b"user.a")), (0o660, Ok(b"one".to_vec())));
    assert_eq!(get(&other, posix_acl::ACCESS_NAME), Ok(mixed(6)));
    assert_eq!(remove(&user, file, posix_acl::ACCESS_NAME), Ok(0));
    assert_eq!((mode_of(fs, file), fs.posix_acl(file, false)), (0o600, Ok(None)));
    assert_eq!(remove(&user, file, posix_acl::ACCESS_NAME), Ok(0));
    assert_eq!(set(&user, file, posix_acl::DEFAULT_NAME, &mixed(6), Upsert), Err(Errno(EINVAL)));
    assert_eq!(set(&root, folder, posix_acl::DEFAULT_NAME, &mixed(6), Upsert), Ok(0));
    assert_eq!(fs.getattr(folder).unwrap().attrs.acl, posix_acl::DEFAULT);
    assert_eq!(remove(&user, file, b"user.a"), Ok(0));
    assert_eq!((remove(&user, file, b"user.a"), get(&user, b"user.a")), (Err(Errno(61)), Err(Errno(61))));
    fs.sync().unwrap();
    check("set-after", &disk);

    let files = [("image", vec![0; 4 << 20])];
    let without = Image::new(e2fsprogs("without", &files, &[("mke2fs", &["-q", "-t", "ext2", "-O", "^ext_attr", "image"])]));
    let fs = mount(&without);
    let op = Xattr::Set { name: b"user.a", value: b"1", mode: Upsert };
    assert_eq!(fs.xattr_as(2, op, Some(&root)), Err(Errno(EOPNOTSUPP)));
}

fn mode_of(fs: &dyn FileSystem, ino: u64) -> u32 {
    fs.getattr(ino).unwrap().attrs.mode & 0o7777
}

fn chmod(fs: &dyn FileSystem, ino: u64, mode: u16) -> Result<(), Errno> {
    fs.setattr(ino, SetAttr { mode: Some(mode), ..SetAttr::default() })
}

fn access(fs: &dyn FileSystem, ino: u64) -> Acl {
    fs.posix_acl(ino, false).unwrap().unwrap().1
}

/// A default list in which user 7 has nothing, and user 1000 everything.
fn default() -> Vec<u8> {
    list(&[
        (posix_acl::USER_OBJ, 7, NONE),
        (posix_acl::USER, 0, 7),
        (posix_acl::USER, 7, 1000),
        (posix_acl::GROUP_OBJ, 5, NONE),
        (posix_acl::GROUP, 5, 50),
        (posix_acl::MASK, 7, NONE),
        (posix_acl::OTHER, 5, NONE),
    ])
}

/// A disk whose folder `named` has `default`, and whose folder `plain` has a
/// default list without a named entry.
fn folders(name: &str, inode: &str) -> Image {
    let minimal = list(&[(posix_acl::USER_OBJ, 7, NONE), (posix_acl::GROUP_OBJ, 5, NONE), (posix_acl::OTHER, 1, NONE)]);
    Image::new(image(name, inode, &[("default", default()), ("minimal", minimal)], "mkdir named\nmkdir plain\n\
        ea_set -f default named system.posix_acl_default\nea_set -f minimal plain system.posix_acl_default\n"))
}

/// Make a node as the system calls do in a folder that has a default list.
fn make(fs: &dyn FileSystem, folder: u64, name: &[u8], bits: u32) -> u64 {
    let attrs = InodeAttrs::new(bits & 0o7700, 3, 4);
    let ino = match name[0] {
        b'd' => fs.create(folder, name, NewNode::Directory { attrs }),
        b'p' => fs.create(folder, name, NewNode::Fifo { attrs }),
        _ => fs.create(folder, name, NewNode::Regular { attrs }),
    };
    let ino = ino.unwrap();
    fs.inherit_acls(folder, ino, bits).unwrap_or_else(|error| panic!("{error:?}"));
    ino
}

/// acl(5), "OBJECT CREATION AND DEFAULT ACLs", with the modes and the lists that
/// Linux gives for the same steps. A user whom the list names keeps what it
/// says, whatever a chmod gives to the others.
#[test]
fn what_is_made_in_a_folder_with_a_default_list_has_its_own() {
    for inode in ["128", "256"] {
        let image = folders("inherited", inode);
        let fs = mount(&image);
        let fs = &*fs;
        let named = find(fs, b"named");
        for (name, bits, mode) in [(&b"file"[..], 0o666, 0o664), (b"dir", 0o777, 0o775), (b"pipe", 0o666, 0o664), (b"small", 0o4600, 0o4600)] {
            let ino = make(fs, named, name, bits);
            assert_eq!(mode_of(fs, ino), mode, "{}", String::from_utf8_lossy(name));
            let mut now = Acl::parse(&default()).unwrap().unwrap();
            now.set_mode(mode);
            assert_eq!(access(fs, ino), now);
            for change in [0o600, 0o777, 0o640, 0o4755] {
                chmod(fs, ino, change).unwrap();
                now.set_mode(change.into());
                assert_eq!((mode_of(fs, ino), access(fs, ino)), (change.into(), now.try_clone().unwrap()));
                assert_eq!(rights(fs, ino, 7, 7), 0, "user 7 after {change:o}");
                assert_eq!(rights(fs, ino, 1000, 9), u32::from(change >> 3 & 7), "user 1000 after {change:o}");
            }
            let kept = fs.posix_acl(ino, true).unwrap().map(|(_, list)| list);
            assert_eq!(kept, if name == b"dir" { Acl::parse(&default()).unwrap() } else { None });
        }
        // So it goes on below.
        let below = make(fs, find(fs, b"named"), b"deeper", 0o777);
        assert_eq!(rights(fs, make(fs, below, b"file", 0o666), 7, 7), 0);
        // A list without a named entry is the mode, but a folder has it for others.
        let plain = find(fs, b"plain");
        let (file, dir) = (make(fs, plain, b"file", 0o666), make(fs, plain, b"dir", 0o777));
        assert_eq!((mode_of(fs, file), mode_of(fs, dir)), (0o640, 0o751));
        assert!(fs.posix_acl(file, false).unwrap().is_none() && fs.posix_acl(dir, false).unwrap().is_none());
        assert!(fs.posix_acl(dir, true).unwrap().is_some());
        check("inherited-check", &image);
        // What another mount finds is on the disk.
        let again = mount(&image);
        let dir = again.lookup(named, b"dir").unwrap();
        assert_eq!((mode_of(&*again, dir), rights(&*again, dir, 7, 7)), (0o4755, 0));
    }
}

/// Other systems let inodes with the same lists share a block, as the two files
/// of this disk do.
fn sharing(name: &str) -> (Image, u64, u64) {
    let image = folders(name, "128");
    let fs = mount(&image);
    let named = find(&*fs, b"named");
    let (one, two) = (make(&*fs, named, b"one", 0o666), make(&*fs, named, b"two", 0o666));
    drop(fs);
    // The second block goes, and its inode has the first one.
    {
        let mut bytes = image.0.lock().unwrap();
        let block_of = |bytes: &[u8], ino: u64| {
            let table = u32::from_le_bytes(bytes[2 * 1024 + 8..][..4].try_into().unwrap()) as usize * 1024;
            let at = table + (ino as usize - 1) * 128 + 104;
            (at, u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()))
        };
        let ((_, first), (at, _)) = (block_of(&bytes, one), block_of(&bytes, two));
        bytes[at..at + 4].copy_from_slice(&first.to_le_bytes());
        bytes[first as usize * 1024 + 4] = 2;
    }
    let bytes = image.0.lock().unwrap().clone();
    // e2fsck gives the block free that nobody has now, and says so with status 1.
    let bytes = e2fsprogs(name, &[("image", bytes)], &[("sh", &["-c", "e2fsck -fy image; test $? = 1"])]);
    (Image::new(bytes), one, two)
}

#[test]
fn a_chmod_leaves_who_shares_the_block_alone() {
    let (image, one, two) = sharing("sharing");
    let fs = mount(&image);
    chmod(&*fs, one, 0o600).unwrap();
    assert_eq!((mode_of(&*fs, one), rights(&*fs, one, 1000, 9)), (0o600, 0));
    assert_eq!((mode_of(&*fs, two), rights(&*fs, two, 1000, 9)), (0o664, 6));
    chmod(&*fs, two, 0o644).unwrap();
    assert_eq!((rights(&*fs, one, 1000, 9), rights(&*fs, two, 1000, 9)), (0, 4));
    check("sharing-check", &image);
}

/// Whichever write fails, the mode and the list say the same, and the checker
/// finds a disk without a fault.
#[test]
fn a_mode_and_its_list_change_together_or_not_at_all() {
    let (whole, one, _) = sharing("failing");
    let named = find(&*mount(&whole), b"named");
    let own = Image::new(whole.0.lock().unwrap().clone());
    chmod(&*mount(&own), one, 0o600).unwrap();
    chmod(&*mount(&own), one, 0o664).unwrap();
    for (what, start, file) in [("shared", &whole, Some(one)), ("own", &own, Some(one)), ("new", &own, None)] {
        for fails in 0.. {
            let image = Image::new(start.0.lock().unwrap().clone());
            let fs = mount(&image);
            let ino = file.unwrap_or_else(|| {
                fs.create(named, b"new", NewNode::Regular { attrs: InodeAttrs::new(0o600, 3, 4) }).unwrap()
            });
            *image.1.lock().unwrap() = Some(fails);
            let done = if file.is_some() { chmod(&*fs, ino, 0o640) } else { fs.inherit_acls(named, ino, 0o666) };
            let past = image.1.lock().unwrap().take().is_some();
            assert_eq!(done.is_ok(), past, "{what}, write {fails}");
            let mode = match (file, past) {
                (Some(_), true) => 0o640,
                (None, false) => 0o600,
                _ => 0o664,
            };
            assert_eq!(mode_of(&*fs, ino), mode, "{what}, write {fails}");
            match fs.posix_acl(ino, false).unwrap() {
                Some((_, list)) => assert_eq!(list.mode_bits(), mode, "{what}, write {fails}"),
                None => assert!(file.is_none() && !past),
            }
            check("failing-check", &image);
            if past {
                break;
            }
        }
    }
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

/// Who shut out a user in a list, and did it so that the mode says otherwise,
/// does not let the user in when the list is damaged. `at` is where a byte of the
/// attributes is, and `seen` whether damage there can be seen at all.
#[test]
fn damaged_attributes_are_never_the_absence_of_a_list() {
    let files = [("empty", Vec::new()), ("mixed", mixed(6))];
    // In an inode of 256 bytes, and in a block.
    for (inode, first) in [("256", 4), ("128", 32)] {
        let made = image("damaged", inode, &files, "write empty f\nset_inode_field f uid 3\nset_inode_field f gid 4\n\
            set_inode_field f mode 0100660\nea_set f user.color blue\nea_set -f mixed f system.posix_acl_access\n");
        let long = |at: usize| u32::from_le_bytes(made[at..at + 4].try_into().unwrap()) as usize;
        let ino = find(&*mount(&Image::new(made.clone())), b"f") as usize;
        let size: usize = inode.parse().unwrap();
        let own = long(2 * 1024 + 8) * 1024 + (ino - 1) * size;
        let base = if size == 256 { own + 160 } else { long(own + 104) * 1024 };
        assert_eq!(long(base), 0xea02_0000);
        // Values count from the start of a block, and from behind the magic of an inode.
        let (start, room) = if size == 256 { (base + 4, 92) } else { (base, 1024) };
        // Of 24 bytes, and of 16, in the order that they have here.
        let color = base + first;
        assert_eq!((made[color], &made[color + 16..color + 21]), (5, &b"color"[..]));
        let list = color + 24;
        assert_eq!((made[list], made[list + 1], long(list + 16)), (0, 2, 0));
        let word = |at: usize| usize::from(u16::from_le_bytes([made[at], made[at + 1]]));
        let (offset, length) = (word(list + 2), long(list + 8));
        let (other, short) = (word(color + 2), long(color + 8));
        assert_eq!((length, short), (4 + 4 * 4 + 2 * 8, 4));

        let mut cases: Vec<(String, usize, usize, usize, bool)> = Vec::new();
        let mut case = |what: &str, at, bytes, value: usize, seen| cases.push((format!("{what} {value}"), at, bytes, value, seen));
        for value in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 12, 16, 20, 24, 25, 28, 44, 45, 64, 92, 200, 255] {
            if value != 5 {
                // A name that is some bytes shorter hides nothing.
                case("the length of the first name", color, 1, value, value > 5);
            }
            if value != 0 {
                case("the length of the list's name", list, 1, value, true);
            }
        }
        for (what, at, was, seen) in [("the list's offset", list + 2, offset, true), ("the other offset", color + 2, other, false)] {
            for value in [0, first, list - start, list - start + 16, was - 4, was - 1, was + 1, was + 4, room - 3, room, 0xfffc, 0xffff] {
                if value != was {
                    let within = value >= list - start + 20 && value + 4 <= room && (value + 4 <= offset || value >= offset + length);
                    case(what, at, 2, value, seen || !within);
                }
            }
        }
        for (what, at, was, seen) in [("the list's size", list + 8, length, true), ("the other size", color + 8, short, false)] {
            for value in [0, 1, was - 1, was + 1, was - 4, was + 4, room, 1 << 16, 0x7fff_ffff, 0xffff_fffc, 0xffff_ffff] {
                case(what, at, 4, value, seen || value > was);
            }
        }
        case("the list's inode", list + 4, 4, 13, true);
        case("the other inode", color + 4, 4, 13, true);
        case("the list's index", list + 1, 1, 1, true);
        case("the end", list + 16, 1, 1, true);
        case("the list's version", start + offset, 4, 2, true);
        case("a tag of the list", start + offset + 4, 2, 0x40, true);
        if size == 256 {
            for value in [30, 34] {
                case("how much longer the inode is", own + 128, 2, value, true);
            }
        }
        let whole = Acl::parse(&mixed(6)).unwrap().unwrap();
        let ino = ino as u64;
        if size == 256 {
            // With more than it has, nothing of the inode counts.
            for value in [132u16, 0xfffc, 0xffff] {
                let mut now = made.clone();
                now[own + 128..own + 130].copy_from_slice(&value.to_le_bytes());
                let fs = mount(&Image::new(now));
                assert_eq!((fs.getattr(ino).err(), chmod(&*fs, ino, 0o644)), (Some(Errno(EIO)), Err(Errno(EIO))), "{value}");
            }
        }
        for (what, at, bytes, value, seen) in cases {
            let mut now = made.clone();
            now[at..at + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
            let image = Image::new(now);
            let fs = mount(&image);
            let fs = &*fs;
            let what = format!("{inode}: {what}");
            let (named, group) = (rights(fs, ino, 1000, 9), rights(fs, ino, 8, 4));
            let attrs = fs.getattr(ino).unwrap().attrs;
            assert!(may(&Credentials::kernel(), fs, ino, attrs, 6), "{what}: root");
            let before = image.0.lock().unwrap().clone();
            match fs.posix_acl(ino, false) {
                Err(error) => {
                    assert_eq!((error, named, group), (Errno(EIO), 0, 0), "{what}");
                    assert_eq!(chmod(fs, ino, 0o644), Err(Errno(EIO)), "{what}");
                    assert!(*image.0.lock().unwrap() == before, "{what}: a refused chmod wrote");
                }
                Ok(list) => {
                    assert!(!seen, "{what}: it was not seen");
                    let list = list.unwrap_or_else(|| panic!("{what}: no list")).1;
                    assert_eq!((list, named, group), (whole.try_clone().unwrap(), 4, 0), "{what}");
                }
            }
            // The rest of the volume goes on.
            let folder = fs.root().unwrap();
            fs.create(folder, b"new", NewNode::Regular { attrs: InodeAttrs::new(0o600, 3, 4) }).unwrap_or_else(|error| panic!("{what}: {error:?}"));
        }
    }
}

/// A list in the inode and a damaged block besides: the block is found before the
/// list in the inode is changed.
#[test]
fn damage_in_the_block_stops_a_chmod_before_the_inode() {
    let mut long = vec![7; 700];
    long[0] = 1;
    let files = [("empty", Vec::new()), ("mixed", mixed(6)), ("long", long)];
    let made = image("both", "256", &files, "write empty f\nset_inode_field f uid 3\nset_inode_field f gid 4\n\
        set_inode_field f mode 0100660\nea_set -f mixed f system.posix_acl_access\nea_set -f long f user.long\n");
    let ino = find(&*mount(&Image::new(made.clone())), b"f");
    let long = |at: usize| u32::from_le_bytes(made[at..at + 4].try_into().unwrap()) as usize;
    let block = long(long(2 * 1024 + 8) * 1024 + (ino as usize - 1) * 256 + 104) * 1024;
    assert_eq!((long(block), made[block + 32]), (0xea02_0000, 4));
    let mut now = made.clone();
    now[block + 32] = 200;
    let image = Image::new(now.clone());
    let fs = mount(&image);
    assert_eq!(chmod(&*fs, ino, 0o644), Err(Errno(EIO)));
    assert_eq!((fs.posix_acl(ino, false).err(), rights(&*fs, ino, 1000, 9)), (Some(Errno(EIO)), 0));
    let (table, bytes) = (long(2 * 1024 + 8) * 1024, image.0.lock().unwrap());
    assert!(bytes[table..table + 64 * 256] == now[table..table + 64 * 256], "an inode was written");
    drop(bytes);
    fs.create(fs.root().unwrap(), b"new", NewNode::Regular { attrs: InodeAttrs::new(0o600, 3, 4) }).unwrap();
}
