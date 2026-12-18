//! The portable core names its product and license the same way everywhere.
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::{env, fs};

const LICENSE: &str = "license = \"MIT OR Apache-2.0\"";
// These print the command and release alone, or have no --version.
const UNNAMED: &[&str] = &[
    "chroot", "flock", "kill", "nice", "nohup", "renice", "setsid", "test", "time", "timeout",
    "unzip",
];

fn core() -> impl Iterator<Item = &'static str> {
    include_str!("../../../core.tsv")
        .lines()
        .filter(|s| !s.starts_with('#'))
}

/// Return the packages in this directory that a manifest names by path.
fn dependencies(userland: &Path, package: &Path, manifest: &str) -> Vec<PathBuf> {
    manifest
        .lines()
        .filter_map(|s| s.split_once("path = \"")?.1.split_once('"'))
        .map(|(path, _)| package.join(path))
        .filter(|path| path.join("Cargo.toml").is_file())
        .map(|path| path.canonicalize().unwrap())
        .filter(|path| path.starts_with(userland))
        .collect()
}

#[test]
fn core_manifests_declare_the_license() {
    let bu = Path::new(env!("CARGO_MANIFEST_DIR"));
    let userland = bu.ancestors().nth(2).unwrap().canonicalize().unwrap();
    for file in ["LICENSE-MIT", "LICENSE-APACHE", "NOTICE"] {
        assert!(userland.join(file).is_file(), "missing {file}");
    }
    // bu also dispatches commands outside the core on Breenix.
    let manifest = fs::read_to_string(bu.join("Cargo.toml")).unwrap();
    let mut missing = Vec::new();
    if !manifest.lines().any(|s| s == LICENSE) {
        missing.push(bu.to_owned());
    }
    let mut seen = BTreeSet::new();
    let mut queue: Vec<_> = core().map(|name| userland.join(name)).collect();
    while let Some(package) = queue.pop() {
        if !seen.insert(package.clone()) {
            continue;
        }
        let manifest = fs::read_to_string(package.join("Cargo.toml")).unwrap();
        queue.extend(dependencies(&userland, &package, &manifest));
        if !manifest.lines().any(|s| s == LICENSE) {
            missing.push(package);
        }
    }
    assert!(seen.len() > core().count(), "no libraries found");
    assert!(missing.is_empty(), "no license field: {missing:?}");
}

#[test]
fn core_text_names_the_product() {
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
    let mut unnamed = Vec::new();
    for name in core() {
        let option = match name {
            "clear" | "reset" => "-V",
            "resize" => "-v",
            _ => "--version",
        };
        let version = text(name, option);
        if !version.contains("(Breenix Wonderland) ") {
            unnamed.push(name);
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
    assert_eq!(unnamed, UNNAMED);
}
