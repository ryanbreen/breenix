//! The environment does not choose the interrupt table lsirq reads. A test
//! table comes through -i, the documented option.
use std::{fs, path::PathBuf, process::Command};

#[test]
fn sysroot_variable_redirects_nothing() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("sysroot-{}", std::process::id()));
    let proc = root.join("proc");
    fs::create_dir_all(&proc).unwrap();
    fs::write(proc.join("interrupts"), "            CPU0\n  7:          40   GIC   7  planted\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_lsirq"))
        .env("BREENIX_SYSROOT", &root)
        .output()
        .unwrap();
    let named = Command::new(env!("CARGO_BIN_EXE_lsirq"))
        .arg("-i")
        .arg(proc.join("interrupts"))
        .output()
        .unwrap();
    fs::remove_dir_all(&root).unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains("planted"), "{out:?}");
    assert!(String::from_utf8_lossy(&named.stdout).contains("planted"), "{named:?}");
}
