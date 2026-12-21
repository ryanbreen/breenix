//! Failures with no reference capture keep zstd's earlier wording; only the
//! captured ones (missing input, unsupported format) use the reference's.
use std::{fs, path::PathBuf, process::Command};

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zstd-{name}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    dir
}

fn zstd(dir: &PathBuf, args: &[&str]) -> (String, Option<i32>) {
    let out = Command::new(env!("CARGO_BIN_EXE_zstd"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    (String::from_utf8(out.stderr).unwrap(), out.status.code())
}

#[test]
fn damaged_frame_keeps_the_earlier_wording() {
    let dir = scratch("damaged");
    // A frame header whose reserved bit is set.
    fs::write(dir.join("bad.zst"), [0x28, 0xb5, 0x2f, 0xfd, 0x08]).unwrap();
    let result = zstd(&dir, &["-dc", "bad.zst"]);
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        result,
        ("zstd: bad.zst: invalid Zstandard frame\n".into(), Some(1))
    );
}

#[test]
fn output_creation_failure_keeps_the_earlier_wording() {
    let dir = scratch("create");
    let frame = [
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x48, 0x89, 0x00, 0x00, 0x54, 0x68, 0x72, 0x65, 0x65, 0x0a,
        0x66, 0x6f, 0x75, 0x72, 0x0a, 0x54, 0x48, 0x52, 0x45, 0x45, 0x0a, 0xab, 0xd3, 0xef, 0x5f,
    ];
    fs::write(dir.join("text.zst"), frame).unwrap();
    let result = zstd(&dir, &["-d", "text.zst", "-o", "absent/text"]);
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        result,
        (
            "zstd: text.zst: No such file or directory (os error 2)\n".into(),
            Some(1)
        )
    );
}
