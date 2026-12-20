use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

#[test]
fn link_fields_format_each_name_separately() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"));
    fs::write(dir.join("file"), b"").unwrap();
    if !dir.join("ln").is_symlink() {
        symlink("file", dir.join("ln")).unwrap();
    }
    for (format, expected) in [
        ("%5N|%.3N", " file|fil\n   ln ->  file|ln -> fil\n"),
        ("%5N|%N", "'file'|'file'\n 'ln' -> 'file'|'ln' -> 'file'\n"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_stat"))
            .current_dir(dir)
            .env_remove("QUOTING_STYLE")
            .args(["-c", format, "file", "ln"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, expected.as_bytes());
    }
    fs::remove_file(dir.join("ln")).unwrap();
}
