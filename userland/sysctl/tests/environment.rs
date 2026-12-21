//! The environment does not choose the tree sysctl reads or writes. A
//! variable that redirected -w could aim a privileged write at any file.
use std::{fs, path::PathBuf, process::Command};

#[test]
fn sysroot_variable_redirects_nothing() {
    let root = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("sysroot-{}", std::process::id()));
    let sys = root.join("proc/sys");
    fs::create_dir_all(sys.join("kernel")).unwrap();
    fs::create_dir_all(sys.join("vm")).unwrap();
    fs::write(sys.join("kernel/ostype"), "planted-ostype\n").unwrap();
    fs::write(sys.join("vm/dirty_ratio"), "20\n").unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_sysctl"))
            .args(args)
            .env("BREENIX_SYSROOT", &root)
            .output()
            .unwrap()
    };
    let read = run(&["-n", "kernel.ostype"]);
    let write = run(&["-w", "vm.dirty_ratio=30"]);
    let kept = fs::read_to_string(sys.join("vm/dirty_ratio")).unwrap();
    fs::remove_dir_all(&root).unwrap();
    assert!(!String::from_utf8_lossy(&read.stdout).contains("planted"), "{read:?}");
    assert_eq!(kept, "20\n", "{write:?}");
}
