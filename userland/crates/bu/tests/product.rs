//! The portable core names its product and license the same way everywhere.
use std::path::Path;
use std::process::{Command, Stdio};
use std::{env, fs};

const LICENSE: &str = "license = \"MIT OR Apache-2.0\"";
// These commands print the command name and release alone.
const PLAIN: &[&str] = &[
    "chroot",
    "flock",
    "ftp",
    "hexedit",
    "inetd",
    "kill",
    "lesskey",
    "logger",
    "mesg",
    "nice",
    "nohup",
    "nologin",
    "pinky",
    "renice",
    "run-parts",
    "setsid",
    "syslogd",
    "tftpd",
    "time",
    "timeout",
    "tload",
    "users",
    "utmpdump",
    "wall",
    "who",
    "write",
];

/// Each row is a package directory. Rows with a slash are support crates.
fn core() -> impl Iterator<Item = &'static str> {
    include_str!("../../../core.tsv")
        .lines()
        .filter(|s| !s.starts_with('#'))
}

#[test]
fn core_manifests_declare_the_license() {
    let userland = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for file in ["LICENSE-MIT", "LICENSE-APACHE", "NOTICE"] {
        assert!(userland.join(file).is_file(), "missing {file}");
    }
    let missing: Vec<_> = core()
        .filter(|package| {
            let manifest = userland.join(package).join("Cargo.toml");
            let manifest = fs::read_to_string(manifest).unwrap();
            !manifest.lines().any(|s| s == LICENSE)
        })
        .collect();
    assert!(missing.is_empty(), "no license field: {missing:?}");
}

#[test]
fn core_text_names_the_product_and_each_command_version() {
    let dir = env::temp_dir().join(format!("bu-product-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let text = |name: &str, option: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_bu"))
            .args([name, option])
            .current_dir(&dir)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        String::from_utf8([out.stdout, out.stderr].concat()).unwrap()
    };
    let mut wrong = Vec::new();
    let mut plain = Vec::new();
    let mut versions = Vec::new();
    for name in core().filter(|s| !s.contains('/')) {
        let option = match name {
            "clear" | "reset" => "-V",
            "resize" => "-v",
            _ => "--version",
        };
        let version = text(name, option);
        // Commands that share an implementation still have their own release.
        // test and unzip have no --version.
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let manifest = fs::read_to_string(manifest.join(name).join("Cargo.toml")).unwrap();
        let release = manifest
            .lines()
            .find_map(|s| s.strip_prefix("version = \"")?.strip_suffix('"'))
            .unwrap();
        let prints = |line: &str| line.split(' ').next_back() == Some(release);
        if matches!(name, "test" | "unzip") {
            assert!(!version.contains("(Breenix Wonderland) "));
        } else if version == format!("{name} {release}\n") {
            plain.push(name);
        } else if !version.contains("(Breenix Wonderland) ") || !version.lines().any(prints) {
            versions.push(format!("{name}: expected {release}: {version}"));
        }
        // Other hosts must not read about the Breenix system.
        for text in [version, text(name, "--help")] {
            for line in text.lines() {
                if line.replace("Breenix Wonderland", "").contains("Breenix") {
                    wrong.push(format!("{name}: {line}"));
                }
            }
        }
    }
    fs::remove_dir_all(&dir).unwrap();
    if !cfg!(target_os = "breenix") {
        assert!(wrong.is_empty(), "{wrong:#?}");
    }
    assert!(versions.is_empty(), "{versions:#?}");
    assert_eq!(plain, PLAIN);
}
