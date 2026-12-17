//! Exercise the transitional Linux backend in the pinned container.
#![cfg(target_os = "linux")]

use bu_sys::{
    terminal, Access, Entry, FsStatus, OpenFlags, Signal, SignalSet, Status, Termios, Timespec,
};
use std::{
    fs::{self, File},
    io,
    os::{
        fd::AsFd,
        unix::{
            ffi::OsStrExt,
            fs::{symlink, MetadataExt, OpenOptionsExt},
        },
    },
    path::Path,
};

#[test]
fn status_preserves_link_and_timestamp_fields() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("bu-status-{}", std::process::id()));
    fs::create_dir(&root)?;
    let file = root.join("file");
    fs::write(&file, b"123")?;
    let link = root.join(std::ffi::OsStr::from_bytes(b"link\xff"));
    symlink("file", &link)?;
    let dir = File::open(&root)?;
    let stamp = Timespec {
        tv_sec: 1234567890,
        tv_nsec: 123456789,
    };
    bu_sys::set_link_times_at(dir.as_fd(), c"file", stamp)?;
    assert_eq!(fs::metadata(&file)?.mtime_nsec(), stamp.tv_nsec);
    let other = Timespec {
        tv_sec: stamp.tv_sec - 1,
        tv_nsec: 987654321,
    };
    let name = std::ffi::CString::new(link.file_name().unwrap().as_bytes())?;
    bu_sys::set_link_times_at(dir.as_fd(), &name, other)?;
    assert_eq!(fs::symlink_metadata(&link)?.mtime_nsec(), other.tv_nsec);
    assert_eq!(fs::metadata(&file)?.mtime_nsec(), stamp.tv_nsec);
    let fifo = root.join("fifo");
    bu_sys::make_node(&fifo, bu_sys::S_IFIFO | 0o600, 0)?;
    for path in [&root, &file, &link, &fifo] {
        let s: Status = Entry {
            name: path,
            parent: None,
        }
        .status()?;
        let m = fs::symlink_metadata(path)?;
        assert_eq!(
            (s.st_dev, s.st_ino, s.st_nlink),
            (m.dev(), m.ino(), m.nlink())
        );
        assert_eq!(
            (s.st_mode, s.st_uid, s.st_gid, s.st_rdev),
            (m.mode(), m.uid(), m.gid(), m.rdev())
        );
        assert_eq!(
            (s.st_size, s.st_blksize, s.st_blocks),
            (m.size() as i64, m.blksize() as i64, m.blocks() as i64)
        );
        assert_eq!((s.st_atime, s.st_atime_nsec), (m.atime(), m.atime_nsec()));
        assert_eq!((s.st_mtime, s.st_mtime_nsec), (m.mtime(), m.mtime_nsec()));
        assert_eq!((s.st_ctime, s.st_ctime_nsec), (m.ctime(), m.ctime_nsec()));
    }
    let volume: FsStatus = bu_sys::statfs(&root)?;
    let by_fd = bu_sys::fstatfs(dir.as_fd())?;
    assert_eq!(
        (volume.f_type, volume.f_blocks, volume.f_bsize),
        (by_fd.f_type, by_fd.f_blocks, by_fd.f_bsize)
    );
    assert!(volume.f_blocks > 0 && volume.f_bfree <= volume.f_blocks);
    bu_sys::check_access(link.as_os_str().as_bytes(), Access::READ)?;
    let open = |path: &Path, flags: u32| {
        File::options()
            .read(true)
            .custom_flags(flags as i32)
            .open(path)
    };
    assert!(open(&link, OpenFlags::NOFOLLOW).is_err());
    let pipe = open(&fifo, OpenFlags::NONBLOCK)?;
    assert_eq!(std::io::Read::read(&mut &pipe, &mut [0])?, 0);
    assert_eq!(
        open(&file, OpenFlags::DIRECTORY).unwrap_err().kind(),
        io::ErrorKind::NotADirectory
    );
    fs::remove_dir_all(root)
}

#[test]
fn terminal_attributes_survive_a_mode_change() -> io::Result<()> {
    let (_master, slave) = bu_sys::process::terminal_pair()?;
    let fd = slave.as_fd();
    let mut attrs: Termios = bu_sys::terminal_attributes(fd)?;
    attrs.c_lflag ^= terminal::lflag::ECHO;
    attrs.c_cc[terminal::cc::VERASE] = 0xff;
    bu_sys::set_terminal_attributes(fd, terminal::TCSANOW, &attrs)?;
    assert_eq!(bu_sys::terminal_attributes(fd)?, attrs);
    let error = bu_sys::terminal_attributes(File::open("/")?.as_fd()).unwrap_err();
    assert!(error.raw_os_error().is_some());
    Ok(())
}

#[test]
fn signal_set_restores_the_calling_threads_mask() -> io::Result<()> {
    let signal = Signal::USR1;
    assert_eq!(signal.name(), "SIGUSR1");
    let mut set = SignalSet::default();
    set.insert(signal);
    let saved = set.block()?;
    let blocked = SignalSet::current();
    saved.restore()?;
    assert!(blocked?.contains(signal));
    assert_eq!(SignalSet::current()?, saved);
    Ok(())
}
