#[cfg(target_os = "freebsd")]
#[test]
fn refuse_system_atime() {
    // Cross-built tests run from deps/ beside the checked release directory.
    let exe = std::env::current_exe().unwrap();
    let tar = exe.parent().unwrap().parent().unwrap().join("tar");
    let output = std::process::Command::new(tar)
        .args(["-cf", "-", "--atime-preserve=system", "tar"])
        .current_dir(exe.parent().unwrap().parent().unwrap())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        output.stderr,
        b"tar: system atime preservation is unavailable\n"
    );
}
