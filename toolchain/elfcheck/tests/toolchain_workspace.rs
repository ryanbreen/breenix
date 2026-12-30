//! `toolchain_workspace::lock_has_only_path_packages` (plan section 2).
//!
//! The toolchain workspace takes no dependency outside this repository and std, so the
//! same sources build offline on any host, the box included (25.8). This
//! reads toolchain/Cargo.lock and the member manifests and requires:
//! - each locked package has no `source` and no `checksum` (a path package);
//! - the locked packages are exactly the workspace members plus the userland
//!   crates bar shares with the PATH ar and the libraries those link on Breenix
//!   (`SHARED`, DEV-571), so no other path dependency reaches outside the workspace;
//! - no member or shared crate has a build script or is a proc macro.
//!
//! It lives in the elfcheck crate because a virtual workspace manifest cannot
//! hold tests; it checks the whole workspace, not elfcheck alone.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// bar's GNU ar front end (bu-ar) and its path dependencies.
const SHARED: [&str; 10] = [
    "userland/crates/bu-ar",
    "userland/crates/bu-bytes",
    "userland/crates/bu-json",
    "userland/crates/bu-locale",
    "userland/crates/bu-quote",
    "userland/crates/bu-sys",
    "libs/breengel-abi",
    "libs/gpu-abi",
    "libs/input-abi",
    "libs/libbreenix",
];

fn toolchain() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("toolchain/elfcheck has a parent")
        .to_path_buf()
}

/// The quoted strings in `members = [...]` of the workspace manifest.
fn members(manifest: &str) -> Vec<String> {
    let start = manifest
        .find("members")
        .expect("toolchain/Cargo.toml declares members");
    let rest = &manifest[start..];
    let open = rest.find('[').expect("members is an array");
    let close = rest[open..].find(']').expect("members array is closed") + open;
    rest[open + 1..close]
        .split(',')
        .map(|item| item.trim().trim_matches('"').to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

/// The value of the first `key = "value"` line in a TOML table body.
fn string_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"'))
    })
}

#[test]
fn selfhost_profile_inherits_release() {
    let manifest = fs::read_to_string(toolchain().join("Cargo.toml")).expect("read Cargo.toml");
    let profile = manifest
        .split("\n[")
        .find_map(|table| table.strip_prefix("profile.selfhost]"))
        .expect("declare the selfhost profile");
    assert_eq!(string_value(profile, "inherits"), Some("release"));
    assert_eq!(
        profile
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .count(),
        1,
        "selfhost must inherit release without overrides"
    );
}

#[test]
fn lock_has_only_path_packages() {
    let root = toolchain();
    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("read toolchain/Cargo.toml");
    let lock =
        fs::read_to_string(root.join("Cargo.lock")).expect("toolchain/Cargo.lock is committed");
    let mut problems = Vec::new();

    let shared = SHARED
        .iter()
        .map(|path| (format!("../{path}"), path.rsplit('/').next()));
    let mut member_names = BTreeSet::new();
    for (member, expected) in members(&manifest)
        .into_iter()
        .map(|member| (member, None))
        .chain(shared)
    {
        let dir = root.join(&member);
        let text = fs::read_to_string(dir.join("Cargo.toml"))
            .unwrap_or_else(|e| panic!("read member {member}'s Cargo.toml: {e}"));
        // Each table body follows a "\n[" (the newline added for a table on line 1).
        let text = format!("\n{text}");
        let package = text
            .split("\n[")
            .find(|t| t.starts_with("package]"))
            .unwrap_or("");
        match string_value(package, "name") {
            Some(name) if expected.is_some_and(|expected| expected != name) => {
                problems.push(format!("shared crate {member} names package {name}"))
            }
            Some(name) => {
                member_names.insert(name.to_string());
            }
            None => problems.push(format!("member {member} names no package")),
        }
        if dir.join("build.rs").exists() || string_value(package, "build").is_some() {
            problems.push(format!("member {member} has a build script"));
        }
        if text.contains("proc-macro") {
            problems.push(format!("member {member} is or names a proc macro"));
        }
    }

    let mut locked = BTreeSet::new();
    for block in lock.split("[[package]]").skip(1) {
        let name = string_value(block, "name")
            .unwrap_or("<unnamed>")
            .to_string();
        for key in ["source", "checksum"] {
            if string_value(block, key).is_some() {
                problems.push(format!(
                    "locked package {name} has a {key}: it is not a path package"
                ));
            }
        }
        locked.insert(name);
    }

    if member_names.is_empty() {
        problems.push("the workspace has no members".to_string());
    }
    if locked != member_names {
        problems.push(format!(
            "locked packages {locked:?} are not exactly the workspace members and shared crates {member_names:?}"
        ));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
