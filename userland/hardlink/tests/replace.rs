use std::{
    fs,
    os::unix::fs::{symlink, MetadataExt},
    process::Command,
};
#[test]
fn compare_before_replacing() {
    let dir = std::env::temp_dir().join(format!("hardlink-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    for (name, end) in [("a", 0), ("b", 0), ("c", 1)] {
        let mut bytes = vec![0; 65537];
        bytes[65536] = end;
        fs::write(dir.join(name), bytes).unwrap();
    }
    symlink("a", dir.join("link")).unwrap();
    let inode = |name: &str| fs::symlink_metadata(dir.join(name)).unwrap().ino();
    let run = |args: &[&str]| {
        assert!(Command::new(env!("CARGO_BIN_EXE_hardlink"))
            .current_dir(&dir)
            .args(args)
            .arg(".")
            .status()
            .unwrap()
            .success())
    };
    run(&["-qcn"]);
    assert_ne!(inode("a"), inode("b"));
    run(&["-qc"]);
    assert_eq!(inode("a"), inode("b"));
    assert_ne!(inode("a"), inode("c"));
    assert_eq!(fs::read(dir.join("c")).unwrap()[65536], 1);
    assert_eq!(
        fs::read_link(dir.join("link")).unwrap(),
        std::path::Path::new("a")
    );
    fs::remove_dir_all(dir).unwrap();
}
