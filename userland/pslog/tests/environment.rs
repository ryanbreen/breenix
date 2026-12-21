//! The environment does not choose the proc(5) tree pslog reads.
use std::{fs, os::unix::fs::symlink, path::PathBuf, process::Command};

#[test]
fn sysroot_variable_redirects_nothing() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("sysroot-{}", std::process::id()));
    let fd = root.join("proc/1/fd");
    fs::create_dir_all(&fd).unwrap();
    symlink("/var/log/planted.log", fd.join("2")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pslog"))
        .arg("1")
        .env("BREENIX_SYSROOT", &root)
        .output()
        .unwrap();
    fs::remove_dir_all(&root).unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains("planted"), "{out:?}");
}
