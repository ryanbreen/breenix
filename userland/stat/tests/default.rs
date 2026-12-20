#![cfg(target_os = "linux")]

use std::{fs, process::Command, time::UNIX_EPOCH};

#[test]
fn default_name_and_birth() {
    let dir = std::env::temp_dir().join(format!("stat-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let name = "a café";
    let path = dir.join(name);
    fs::write(&path, b"abc").unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_stat"))
            .current_dir(&dir)
            .env_clear()
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .args(args)
            .arg(name)
            .output()
            .unwrap();
        assert!(output.status.success());
        output.stdout
    };
    let default = run(&[]);
    let fields = run(&["-c", "%w\n%.9W"]);
    let created = fs::metadata(&path).unwrap().created();
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
    assert!(default.starts_with(b"  File: a caf\xc3\xa9\n  Size: 3 "));
    let birth = fields.split(|&b| b == b'\n').next().unwrap();
    assert!(default.ends_with(&[b" Birth: ", birth, b"\n"].concat()));
    match created {
        Ok(time) => {
            let t = time.duration_since(UNIX_EPOCH).unwrap();
            assert_ne!(birth, b"-");
            assert!(
                fields.ends_with(format!("\n{}.{:09}\n", t.as_secs(), t.subsec_nanos()).as_bytes())
            );
        }
        Err(_) => assert_eq!(fields, b"-\n0.000000000\n"),
    }
}
