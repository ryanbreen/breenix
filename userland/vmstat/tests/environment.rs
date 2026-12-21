//! The environment does not choose the proc(5) tree vmstat reports.
use std::{fs, path::PathBuf, process::Command};

#[test]
fn sysroot_variable_redirects_nothing() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("sysroot-{}", std::process::id()));
    let proc = root.join("proc");
    fs::create_dir_all(&proc).unwrap();
    // A complete tree from the unit fixture, with a total no host has.
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("before/proc");
    for name in ["stat", "vmstat"] {
        fs::copy(fixture.join(name), proc.join(name)).unwrap();
    }
    let meminfo = fs::read_to_string(fixture.join("meminfo")).unwrap();
    fs::write(
        proc.join("meminfo"),
        meminfo.replace("MemTotal: 1024 kB", "MemTotal: 987654321 kB"),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_vmstat"))
        .arg("-s")
        .env("BREENIX_SYSROOT", &root)
        .output()
        .unwrap();
    fs::remove_dir_all(&root).unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains("987654321"), "{out:?}");
}
