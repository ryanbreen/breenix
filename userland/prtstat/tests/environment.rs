//! The environment does not choose the proc(5) tree prtstat reports.
use std::{fs, path::PathBuf, process::Command};

#[test]
fn sysroot_variable_redirects_nothing() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("sysroot-{}", std::process::id()));
    let process = root.join("proc/1");
    fs::create_dir_all(&process).unwrap();
    let mut stat = String::from("1 (planted) S 0 1 1 0 -1 4194560 100 0 0 0 100 50 0 0 20 0 1 0 10 1000 10");
    for _ in 0..30 {
        stat.push_str(" 0");
    }
    fs::write(process.join("stat"), stat + "\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_prtstat"))
        .arg("1")
        .env("BREENIX_SYSROOT", &root)
        .output()
        .unwrap();
    fs::remove_dir_all(&root).unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains("planted"), "{out:?}");
}
