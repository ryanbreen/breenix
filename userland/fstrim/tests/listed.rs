use std::{
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    process::Command,
};

/// The mount point that holds `path`: its last ancestor on the same device.
fn mount_point(path: &Path) -> PathBuf {
    let dev = std::fs::metadata(path).unwrap().dev();
    let mut at = path.to_path_buf();
    while let Some(parent) = at.parent() {
        if std::fs::metadata(parent).unwrap().dev() != dev {
            break;
        }
        at = parent.to_path_buf();
    }
    at
}

// A table that names a device other than the one mounted at its target
// (a stale entry after a disk swap, say) must not trim what is mounted
// there: FITRIM would go to the wrong file system.
#[test]
fn listed_in_trims_only_the_device_mounted_there() {
    let dir = std::env::temp_dir().join(format!("fstrim-stale-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let dir = dir.canonicalize().unwrap();
    let target = mount_point(&dir);
    let mut line = b"/dev/wonderland-no-such-disk ".to_vec();
    for &b in target.as_os_str().as_bytes() {
        match b {
            b' ' => line.extend_from_slice(b"\\040"),
            b'\t' => line.extend_from_slice(b"\\011"),
            _ => line.push(b),
        }
    }
    line.extend_from_slice(b" ext4 defaults 0 0\n");
    let table = dir.join("table");
    std::fs::write(&table, line).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_fstrim"))
        .args(["-n", "-v", "-I"])
        .arg(&table)
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "", "{}", target.display());
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert!(out.status.success());
}
