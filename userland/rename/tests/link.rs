use std::{fs, os::unix::fs::symlink, process::Command};

#[test]
fn retarget_keeps_link_and_leaves_original_referent_intact() {
    let root = std::env::temp_dir().join(format!("rename-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("old"), b"data").unwrap();
    let link = root.join("link");
    symlink("old", &link).unwrap();
    let status = Command::new(env!("CARGO_BIN_EXE_rename"))
        .current_dir(&root)
        .args(["-s", "old", "new", "link"])
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(fs::read_link(link).unwrap(), std::path::Path::new("new"));
    assert_eq!(fs::read(root.join("old")).unwrap(), b"data");
    assert!(!root.join("new").exists());
    fs::remove_dir_all(root).unwrap();
}
