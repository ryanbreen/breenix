//! The environment does not choose the proc(5) tree that bu-activity's
//! reporters read; iostat stands for them here.
use std::{fs, path::PathBuf, process::Command};

#[test]
fn sysroot_variable_redirects_nothing() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("sysroot-{}", std::process::id()));
    let proc = root.join("proc");
    fs::create_dir_all(&proc).unwrap();
    // The suite's snapshot, with a device name no host has.
    fs::write(proc.join("stat"), "cpu  100 0 100 800 0 0 0 0 0 0\ncpu0 100 0 100 800 0 0 0 0 0 0\n").unwrap();
    fs::write(proc.join("uptime"), "10.00 8.00\n").unwrap();
    fs::write(proc.join("diskstats"), "8 0 planted0 100 0 2000 10 300 0 4000 20 0 20 30 0 0 0 0 0 0\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_iostat"))
        .args(["-d", "ALL"])
        .env("BREENIX_SYSROOT", &root)
        .output()
        .unwrap();
    fs::remove_dir_all(&root).unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains("planted0"), "{out:?}");
}
