//! Production procfs metadata with only names, identities and owners supplied.
use crate::fs::attrs::{Kgid, Kuid};
use crate::syscall_errno::ENOENT;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;
const S_IFMT: u32 = 0o170000;
include!(concat!(env!("OUT_DIR"), "/proc_stat.rs"));
#[path = "../../../kernel/src/syscall/fs/statx.rs"]
mod statx;

use crate::fs::procfs;
use crate::statfs_support::mount::PROCFS_DEVICE;

mod virtual_node {
    use super::Stat;
    use std::rc::Rc;
    use std::cell::Cell;

    thread_local! {
        pub static NAME: Cell<Rc<Cell<i64>>> = Cell::new(Rc::new(Cell::new(0)));
    }

    pub struct SyntheticNode(Rc<Cell<i64>>);

    impl SyntheticNode {
        pub fn current_stat(&self, _: &str) -> Result<Stat, u64> {
            let mut st = Stat::zeroed();
            st.st_mode = super::S_IFREG | 0o600;
            st.st_size = self.0.get();
            Ok(st)
        }
    }

    pub fn lookup(path: &str) -> Result<(Stat, SyntheticNode), u64> {
        let file = NAME.take();
        NAME.set(file.clone());
        let held = SyntheticNode(file);
        Ok((held.current_stat(path)?, held))
    }
}

/// The name of a file on a disk, which no file here is.
type HeldName = ();
include!(concat!(env!("OUT_DIR"), "/path_file.rs"));

#[test]
fn path_file_follows_size_changes_across_name_replacement() {
    let original = std::rc::Rc::new(std::cell::Cell::new(5));
    virtual_node::NAME.set(original.clone());
    let held = PathFile::lookup("/dev/shm/x".into()).unwrap();
    assert_eq!(held.kind, S_IFREG);
    assert!(held.name.is_none());
    assert_eq!(held.current_stat().unwrap().st_size, 5);
    virtual_node::NAME.set(Default::default());
    original.set(37);
    assert_eq!(held.current_stat().unwrap().st_size, 37);
}

#[test]
fn teardown_directory_has_no_short_alias() {
    let mut st = Stat::zeroed();
    fill_proc(&mut st, "/proc/trace/teardown").unwrap();
    assert_eq!(st.st_mode, S_IFDIR | 0o555);
    assert_eq!(fill_proc(&mut st, "/proc/teardown"), Err(ENOENT as u64));
}

#[test]
fn diagnostics_need_no_content() {
    for (path, ino, mode) in [
        ("/proc/boot-serial", 3, 0o100444),
        ("/proc/display-crc", 4, 0o100444),
        ("/proc/kmsg", 2, 0o100400),
        ("/proc/1", 1, 0o040555),
    ] {
        let mut st = Stat::zeroed();
        fill_proc(&mut st, path).unwrap();
        assert_eq!((st.st_ino, st.st_mode, st.st_uid, st.st_gid), (ino, mode, Kuid::stored(42), Kgid::stored(7)));
        // SAFETY: Statx uses explicit spare fields in place of padding.
        // The conversion initializes those fields through Default.
        let bytes = unsafe { core::mem::transmute::<statx::Statx, [u8; 256]>(statx::Statx::to(&st, &crate::process::user_ns::UserNs::FIRST)) };
        assert_eq!(bytes[28..30], (mode as u16).to_ne_bytes());
        assert_eq!(bytes[32..40], ino.to_ne_bytes());
    }
    assert_eq!(fill_proc(&mut Stat::zeroed(), "/proc/missing"), Err(ENOENT as u64));
}

#[test]
fn kc_descriptor_link_permissions_and_size() {
    for (fd, perms) in [(0, 0o500), (1, 0o300), (2, 0o700)] {
        let mut st = Stat::zeroed();
        fill_proc(&mut st, &format!("/proc/1/fd/{fd}")).unwrap();
        assert_eq!((st.st_mode, st.st_size), (S_IFLNK | perms, 64));
    }
}
