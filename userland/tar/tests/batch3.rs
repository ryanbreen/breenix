// Expected streams from bcapture, bytes-tar/golden/records.
use std::process::Command;

#[test]
fn member_diagnostics_in_c_locale() {
    use std::fs;
    let dir = std::env::temp_dir().join(format!("tar-messages-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::create_dir_all(dir.join("seeds/src")).unwrap();
    fs::create_dir(dir.join("proj")).unwrap();
    fs::write(dir.join("proj/README"), b"file").unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tar"))
            .current_dir(&dir)
            .env("LC_ALL", "C")
            .args(args)
            .output()
            .unwrap()
    };
    assert!(run(&["-cf", "a.tar", "proj/README", "seeds/src"])
        .status
        .success());
    let extract = run(&["-xf", "a.tar", "--keep-newer-files", "proj/README"]);
    fs::remove_dir(dir.join("seeds/src")).unwrap();
    let compare = run(&["--compare", "-f", "a.tar"]);
    fs::remove_dir_all(dir).unwrap();
    assert!(extract.status.success());
    assert_eq!(compare.status.code(), Some(1));
    assert_eq!(
        String::from_utf8(extract.stderr).unwrap().trim_end(),
        "tar: Current 'proj/README' is newer or same age"
    );
    assert_eq!(
        String::from_utf8(compare.stderr).unwrap().trim_end(),
        "tar: seeds/src: Warning: Cannot stat: No such file or directory"
    );
}
