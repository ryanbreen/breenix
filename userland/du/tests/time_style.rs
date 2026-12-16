use std::{fs::File, process::Command, time::SystemTime};

#[test]
fn time_style_environment_and_option() {
    let dir = env!("CARGO_TARGET_TMPDIR");
    let file = File::create(std::path::Path::new(dir).join("f")).unwrap();
    file.set_len(3).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
    let run = |style: &str, options: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_du"))
            .current_dir(dir)
            .env("TZ", "UTC")
            .env("TIME_STYLE", style)
            .args(["-sb", "--time"])
            .args(options)
            .arg("f")
            .output()
            .unwrap()
    };
    for (style, expected) in [("locale", "1970-01-01 00:00"), ("posix-iso", "1970-01-01")] {
        let out = run(style, &[]);
        assert!(out.status.success(), "{out:?}");
        assert!(out.stderr.is_empty());
        assert_eq!(out.stdout, format!("3\t{expected}\tf\n").as_bytes());
    }
    let invalid = run("iso", &["--time-style=locale"]);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(invalid.stdout.is_empty());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("invalid argument ‘locale’"));
}
