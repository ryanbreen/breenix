use std::fs;
use std::os::unix::{fs::PermissionsExt, process::ExitStatusExt};
use std::process::Command;

#[test]
fn closed_pipe_stops_the_producer_silently() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let output = Command::new(env!("CARGO_BIN_EXE_gzip"))
        .arg("-c")
        .stdout(writer)
        .output()
        .unwrap();
    assert_eq!(output.status.signal(), Some(13), "{output:?}");
    assert!(output.stderr.is_empty());
}

#[test]
fn special_bits_prevent_replacement_but_allow_stdout() {
    let dir = std::env::temp_dir().join(format!("gzip-modes-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gzip"))
            .current_dir(&dir)
            .args(args)
            .output()
            .unwrap()
    };
    let file = dir.join("a");
    let archive = dir.join("a.gz");
    fs::write(&file, b"data").unwrap();
    for (mode, reason) in [
        (0o1755, "has the sticky bit set - file ignored"),
        (0o2755, "is set-group-ID on execution - ignored"),
        (0o4755, "is set-user-ID on execution - ignored"),
    ] {
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        let output = run(&["a"]);
        assert_eq!(output.status.code(), Some(2), "{output:?}");
        assert_eq!(output.stderr, format!("gzip: a {reason}\n").as_bytes());
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o7777,
            mode
        );
        assert!(!archive.exists());
    }
    let encoded = run(&["-c", "a"]);
    assert!(encoded.status.success());
    fs::write(&archive, &encoded.stdout).unwrap();
    fs::set_permissions(&archive, fs::Permissions::from_mode(0o4755)).unwrap();
    fs::remove_file(&file).unwrap();
    let decoded = run(&["-d", "a.gz"]);
    assert_eq!(decoded.status.code(), Some(2));
    assert!(!file.exists());
    assert_eq!(fs::read(&archive).unwrap(), encoded.stdout);
    fs::remove_dir_all(dir).unwrap();
}
