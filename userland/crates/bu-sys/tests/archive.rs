//! Probe the host filesystem using private names and pinned parents.
#![cfg(any(target_os = "macos", target_os = "linux", target_os = "freebsd"))]

use bu_sys::Entry;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::{
        fs::{symlink, MetadataExt},
        net::UnixListener,
    },
    path::{Path, PathBuf},
};

struct Temp(PathBuf);
impl Temp {
    fn new(label: &str) -> io::Result<Self> {
        let root = std::env::temp_dir().join(format!("a3-{label}-{}", std::process::id()));
        fs::create_dir(&root)?;
        Ok(Self(root))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn archive_output() -> io::Result<()> {
    let tmp = Temp::new("open")?;
    let dir = File::open(&tmp.0)?;
    let leaf = Entry {
        parent: Some(&dir),
        name: Path::new("data"),
    };
    let mut out = leaf.create_new(0o600)?;
    out.write_all(b"keep")?;
    assert!(out.read(&mut [0]).is_err());
    assert_eq!(
        leaf.create_new(0o600).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    let link = Entry {
        parent: Some(&dir),
        name: Path::new("link"),
    };
    symlink("data", tmp.0.join("link"))?;
    assert!(link.open_write_nofollow().is_err());
    assert_eq!(leaf.open_write_nofollow()?.metadata()?.len(), 4);
    assert_eq!(fs::read(tmp.0.join("data"))?, b"keep");
    fs::remove_file(tmp.0.join("data"))?;
    let metadata = dir.metadata()?;
    link.set_owner_nofollow(metadata.uid(), metadata.gid())?;
    assert_eq!(
        link.create_new(0o600).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    let _socket = UnixListener::bind(tmp.0.join("sock"))?;
    assert_eq!(
        fs::symlink_metadata(tmp.0.join("sock"))?.mode() & bu_sys::S_IFMT,
        bu_sys::S_IFSOCK
    );
    Ok(())
}

#[test]
fn bounded_names() -> io::Result<()> {
    let tmp = Temp::new("names")?;
    let path = tmp.0.join("old");
    fs::create_dir(&path)?;
    let dir = File::open(&path)?;
    for name in ["one", "two", "three"] {
        fs::write(path.join(name), [])?;
    }
    fs::rename(&path, tmp.0.join("moved"))?;
    fs::create_dir(&path)?;
    let mut names = Vec::new();
    bu_sys::visit_directory(dir, |name| {
        names.push(name.to_owned());
        Ok(names.len() < 2)
    })?;
    assert_eq!(names.len(), 2);
    assert_ne!(names[0], names[1]);
    assert!(names.iter().all(|n| tmp.0.join("moved").join(n).is_file()));
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn archive_reads() -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::time::UNIX_EPOCH;
    let tmp = Temp::new("read")?;
    let path = tmp.0.join("input");
    fs::write(&path, b"data")?;
    File::open(&path)?.set_times(fs::FileTimes::new().set_accessed(UNIX_EPOCH))?;
    let mut file = File::options()
        .read(true)
        .custom_flags(bu_sys::OpenFlags::NOATIME as i32)
        .open(&path)?;
    file.read_exact(&mut [0; 4])?;
    assert_eq!(file.metadata()?.accessed()?, UNIX_EPOCH);
    assert_eq!(bu_sys::seek_extent(&file, 0, false)?, Some(0));
    assert_eq!(bu_sys::seek_extent(&file, 0, true)?, Some(4));
    assert_eq!(bu_sys::seek_extent(&file, 4, false)?, None);
    Ok(())
}

#[test]
fn archive_signals() {
    for (name, n) in [
        ("SIGUSR1", bu_sys::signal::SIGUSR1),
        ("SIGUSR2", bu_sys::signal::SIGUSR2),
    ] {
        let signal = bu_sys::Signal::from_number(n).unwrap();
        assert_eq!(signal.name(), name);
        let mut set = bu_sys::SignalSet::default();
        set.insert(signal);
        assert!(set.contains(signal));
    }
}
