use std::{fs, process::Command};
#[test]
fn failed_pass_keeps_target_and_success_does_not_replace_neighbor() {
    let dir = std::env::temp_dir().join(format!("shred-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_shred"));
        cmd.current_dir(&dir);
        cmd
    };
    fs::write(dir.join("item"), b"abc").unwrap();
    fs::write(dir.join("short"), b"").unwrap();
    fs::write(dir.join("0000"), b"neighbor").unwrap();
    let failed = command()
        .args(["-uxn1", "--random-source=short", "item"])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(dir.join("item").exists());
    fs::write(dir.join("source"), b"XYZ").unwrap();
    assert!(command()
        .args(["-xn1", "--random-source=source", "item"])
        .status()
        .unwrap()
        .success());
    assert_eq!(fs::read(dir.join("item")).unwrap(), b"XYZ");
    assert!(command()
        .args(["-uzn0", "item"])
        .status()
        .unwrap()
        .success());
    assert!(!dir.join("item").exists());
    assert_eq!(fs::read(dir.join("0000")).unwrap(), b"neighbor");
    fs::remove_dir_all(dir).unwrap();
}
