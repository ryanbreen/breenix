//! The environment does not choose the tree sysctl reads or writes. A
//! variable that redirected -w could aim a privileged write at any file.
//!
//! Both keys exist only in the planted tree, so on a live system, privileged
//! or not, the read and the write find no key and leave the system as it was.
use std::{fs, path::PathBuf, process::Command};

#[test]
fn sysroot_variable_redirects_nothing() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("sysroot-{}", std::process::id()));
    let planted = root.join("proc/sys/btest_fixture_only");
    fs::create_dir_all(&planted).unwrap();
    fs::write(planted.join("readable"), "planted-value\n").unwrap();
    fs::write(planted.join("writable"), "20\n").unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_sysctl"))
            .args(args)
            .env("BREENIX_SYSROOT", &root)
            .output()
            .unwrap()
    };
    let read = run(&["-n", "btest_fixture_only.readable"]);
    let write = run(&["-w", "btest_fixture_only.writable=30"]);
    let kept = fs::read_to_string(planted.join("writable")).unwrap();
    fs::remove_dir_all(&root).unwrap();
    assert!(!String::from_utf8_lossy(&read.stdout).contains("planted"), "{read:?}");
    assert_eq!(kept, "20\n", "{write:?}");
    assert!(!write.status.success(), "{write:?}");
}
