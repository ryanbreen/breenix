use std::{fs, process::Command};

// FSTAB_FILE steers only the -A table walk. An explicit image operand takes
// its type from -t or from the probe, so an inherited environment variable
// cannot choose the checker that repairs it.
#[test]
fn fstab_file_does_not_choose_an_operand_checker() {
    let root = std::env::temp_dir().join(format!("fsck-operand-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("disk"), vec![0u8; 65536]).unwrap();
    fs::write(root.join("table"), "disk /some minix defaults 0 2\n").unwrap();
    let run = Command::new(env!("CARGO_BIN_EXE_fsck"))
        .args(["-TN", "disk"])
        .env("FSTAB_FILE", "table")
        .current_dir(&root)
        .output()
        .unwrap();
    fs::remove_dir_all(&root).unwrap();
    // The probe finds no filesystem in zeros, so fsck proposes no checker.
    assert_eq!(String::from_utf8_lossy(&run.stdout), "");
    assert_eq!(run.status.code(), Some(8));
}
