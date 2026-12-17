//! Compare both ways of querying a volume and check the mount record stride.
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]

use std::{fs::File, io, os::fd::AsFd, path::Path};

#[test]
fn volume_fields() -> io::Result<()> {
    for path in [Path::new("/"), Path::new("/dev")] {
        let dir = File::open(path)?;
        let a = bu_sys::statfs(path)?;
        let b = bu_sys::fstatfs(dir.as_fd())?;
        assert_eq!(
            (a.f_type, a.f_fsid, a.f_flags),
            (b.f_type, b.f_fsid, b.f_flags)
        );
        assert_eq!(
            (a.f_bsize, a.f_frsize, a.f_blocks),
            (b.f_bsize, b.f_frsize, b.f_blocks)
        );
        assert_eq!(a.f_namelen, b.f_namelen);
        assert_eq!(Some(a.f_namelen), bu_sys::configuration::path(3, path)?);
        for s in [a, b] {
            assert!(s.f_bsize > 0 && s.f_frsize > 0 && s.f_blocks > 0);
            assert!(s.f_bavail <= s.f_bfree && s.f_bfree <= s.f_blocks);
            assert!(s.f_ffree <= s.f_files);
        }
    }
    let missing = Path::new("/dev/null/child");
    assert_eq!(
        bu_sys::statfs(missing).unwrap_err().kind(),
        io::ErrorKind::NotADirectory
    );
    Ok(())
}

#[test]
fn mounted_volumes() -> io::Result<()> {
    let mounts = bu_sys::mounts()?;
    let root = mounts.iter().find(|m| m.target == "/").unwrap();
    let dev = mounts.iter().find(|m| m.target == "/dev").unwrap();
    assert!(!root.source.is_empty() && !root.kind.is_empty());
    #[cfg(target_os = "linux")]
    {
        let proc = mounts.iter().find(|m| m.target == "/proc").unwrap();
        assert_eq!(proc.kind, "proc");
        assert_eq!(bu_sys::statfs(Path::new("/proc"))?.f_type, 0x9fa0);
        assert_eq!(
            bu_sys::statfs(Path::new("/proc"))?.type_name(),
            Some(proc.kind.as_os_str())
        );
        if root.kind == "overlay" {
            assert_eq!(
                bu_sys::statfs(Path::new("/"))?.type_name(),
                Some(root.kind.as_os_str())
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        assert_eq!(dev.kind, "devfs");
        assert_eq!(bu_sys::mount_target(Path::new("/dev/null"))?, dev.target);
        assert_eq!(
            bu_sys::statfs(Path::new("/"))?.type_name(),
            Some(root.kind.as_os_str())
        );
    }
    assert_eq!(
        bu_sys::statfs(Path::new("/dev/null"))?.type_name(),
        Some(dev.kind.as_os_str())
    );
    assert!(!dev.source.is_empty() && !dev.kind.is_empty());
    assert_ne!(
        bu_sys::statfs(Path::new("/"))?.f_fsid,
        bu_sys::statfs(Path::new("/dev"))?.f_fsid
    );
    Ok(())
}

#[test]
fn mount_bytes() -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let mounts = bu_sys::Mount::parse(b"a\xff\\040b /x\x0cy\\134040\\011\\012 tmpfs rw 0 0\n")?;
    assert_eq!(mounts[0].source.as_bytes(), b"a\xff b");
    assert_eq!(mounts[0].target.as_bytes(), b"/x\x0cy\\040\t\n");
    assert_eq!(mounts[0].kind, "tmpfs");
    Ok(())
}
