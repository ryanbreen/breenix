use std::{fs, path::Path, process::Command};

#[test]
fn negative_depth_counts_descendants_but_only_prints_the_operand() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(dir.join("d/a/b")).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_du"))
        .current_dir(dir)
        .args(["--inodes", "--max-depth=-1", "d"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"3\td\n");
}
