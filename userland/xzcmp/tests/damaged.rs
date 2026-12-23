//! cmp stops at the first difference. Damage after it is still trouble, on
//! either side, which XZ Utils 5.8.1 does not notice.
use std::{fs, process::Command};

/// alpha, bravo, and charlie, one to a line.
const LINES: &[u8] = include_bytes!("../../xzgrep/suite/inputs/stdin.in");
/// 4 MiB of lines of 79 a's, which is more than a pipe holds.
const LONG: &[u8] = include_bytes!("../../xzgrep/tests/long.xz");

#[test]
fn damage_after_the_first_difference_is_trouble() {
    let dir = std::env::temp_dir().join(format!("xzcmp-late-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("a.xz"), LINES).unwrap();
    fs::write(dir.join("long.xz"), LONG).unwrap();
    fs::write(dir.join("cut.xz"), [LONG, &LINES[..44]].concat()).unwrap();
    let results = [["long.xz", "a.xz"], ["cut.xz", "a.xz"], ["a.xz", "cut.xz"]].map(|files| {
        Command::new(env!("CARGO_BIN_EXE_xzcmp"))
            .arg("-s")
            .args(files)
            .current_dir(&dir)
            .output()
            .unwrap()
    });
    fs::remove_dir_all(&dir).unwrap();
    let cut = b"xz: cut.xz: Unexpected end of input\n";
    for (out, (status, stderr)) in results.iter().zip([(1, &b""[..]), (2, cut), (2, cut)]) {
        assert_eq!(out.stderr, stderr);
        assert_eq!(out.status.code(), Some(status));
    }
}
