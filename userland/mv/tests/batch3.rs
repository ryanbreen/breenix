// Expected streams from bcapture, file-trees/golden/records.
use std::process::Command;

#[test]
fn backup_of_distinct_hard_link() {
    use std::{fs, os::unix::fs::MetadataExt};
    let dir = std::env::temp_dir().join(format!("mv-links-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("a"), b"payload").unwrap();
    fs::hard_link(dir.join("a"), dir.join("b")).unwrap();
    let run = |to: &str| {
        Command::new(env!("CARGO_BIN_EXE_mv"))
            .current_dir(&dir)
            .args(["--backup=numbered", "a", to])
            .output()
            .unwrap()
    };
    assert!(!run("./a").status.success());
    let result = run("b");
    let files = ["a", "b", "b.~1~"].map(|p| fs::metadata(dir.join(p)));
    fs::remove_dir_all(dir).unwrap();
    assert!(result.status.success());
    let [source, dest, backup] = files;
    assert!(source.is_err());
    assert_eq!(dest.unwrap().ino(), backup.unwrap().ino());
}
