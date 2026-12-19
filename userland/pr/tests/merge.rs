use std::{fs, process::Command};

#[test]
fn missing_operand_keeps_both_readable_columns() {
    let dir = std::env::temp_dir().join(format!("pr-merge-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("a"), b"a\n").unwrap();
    fs::write(dir.join("b"), b"b\n").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_pr"))
        .current_dir(&dir)
        .args(["-mtr", "-w7", "a", "missing", "b"])
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stderr.is_empty());
    assert_eq!(result.stdout, b"a   b\n");
}
