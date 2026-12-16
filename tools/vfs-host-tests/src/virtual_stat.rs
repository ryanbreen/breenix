//! Production procfs metadata with only names, identities and owners supplied.
use crate::syscall_errno::ENOENT;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;
const S_IFLNK: u32 = 0o120000;
include!(concat!(env!("OUT_DIR"), "/proc_stat.rs"));
#[path = "../../../kernel/src/syscall/fs/statx.rs"]
mod statx;

use crate::fs::procfs;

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
        assert_eq!((st.st_ino, st.st_mode, st.st_uid, st.st_gid), (ino, mode, 42, 7));
        // Both syscall ABIs have the same statx offsets. Every byte is
        // initialized, including the explicit spare and extension fields.
        let bytes = unsafe { core::mem::transmute::<statx::Statx, [u8; 256]>(statx::Statx::from(&st)) };
        assert_eq!(bytes[28..30], (mode as u16).to_ne_bytes());
        assert_eq!(bytes[32..40], ino.to_ne_bytes());
    }
    assert_eq!(fill_proc(&mut Stat::zeroed(), "/proc/missing"), Err(ENOENT as u64));
}
