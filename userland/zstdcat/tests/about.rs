//! Our own text, which no capture of the reference holds.
use std::process::Command;

fn text(option: &str) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zstdcat"));
    cmd.env_remove("ZSTD_CLEVEL").env_remove("ZSTD_NBTHREADS");
    let out = cmd.arg(option).output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty());
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn help_and_version_name_the_command() {
    for option in ["-h", "-H", "--help"] {
        let help = include_str!("../../zstd/tests/help.txt");
        assert_eq!(text(option), help.replacen("zstd", "zstdcat", 1));
    }
    for option in ["-V", "--version"] {
        let line = concat!("zstdcat (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n");
        assert_eq!(text(option), line);
    }
}
