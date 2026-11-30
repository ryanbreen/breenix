//! The kernel and boot never depend on the Developer SDK (docs/suites/README.md,
//! "Developer SDK"). Only the SDK suite builds it: `scripts/sdk-suite.py` runs
//! `scripts/build-sdk.sh`, and the hooks below run the suite's host side.
//! claim-lint:ok: tests/sdk_isolation.rs, `only_the_sdk_suite_reaches_the_sdk`, checks the tracked files.
//!
//! A tracked file outside the SDK's own sources, historical Markdown and the suite's measurement files fails
//! this test if it names `build-sdk.sh` or a path of the SDK's sources or build, and a
//! file other than the hooks, the suite's own and the ones that only name it fails it if it
//! names `sdk-suite.py`.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The SDK's sources and the suite's measurement files: these may name anything SDK.
fn is_sdk_or_suite(path: &str) -> bool {
    const PREFIXES: &[&str] = &["sdk/", "docs/sdk/", "userspace/sdk-suite/"];
    const FILES: &[&str] = &[
        "scripts/build-sdk.sh",
        "scripts/sdk-suite.py",
        "docs/suites/README.md",
        "docs/suites/sdk.json",
        "userspace/programs/src/suite_sdk.rs",
        "tests/sdk_isolation.rs",
    ];
    PREFIXES.iter().any(|p| path.starts_with(p)) || FILES.contains(&path)
}

/// The boot paths that run the suite's host side, and the manifest check that reads it.
const HOOKS: &[&str] = &[
    "run.sh",
    "scripts/boot-interactive.sh",
    "docker/qemu/run-x86-gate.sh",
    "scripts/metal/metal-build",
    "tests/suite_manifests.rs",
];

/// Files that name `sdk-suite.py` without running it: the image-inputs test reads the harness's
/// recipes in its foreign-libc check, leaving out only the block of marks its clean-room scan
/// rejects, and the metal tools test checks that the metal build calls it.
const NAMES_ONLY: &[&str] = &["tests/metal_tools_test.py", "tests/utilities_image_inputs_test.py"];

/// Paths of the SDK's sources, its build root and its installed layout, matched only where a
/// path component starts (so `wasi-sdk/bin/` is not `sdk/bin/`).
const SDK_PATHS: &[&str] = &[
    "sdk/build/",
    "sdk/builder/",
    "sdk/bin/",
    "sdk/libexec/",
    "sdk/templates/",
    "sdk/sdk.toml",
    "sdk/Cargo.toml",
    "sdk/build.rs",
    "sdk/src/",
    "breenix-sdk-build",
    "share/breenix-sdk",
];

fn names_at_component(data: &[u8], needle: &str) -> bool {
    let needle = needle.as_bytes();
    data.windows(needle.len()).enumerate().any(|(at, window)| {
        window == needle
            && (at == 0 || {
                let before = data[at - 1];
                !(before.is_ascii_alphanumeric() || matches!(before, b'-' | b'_' | b'.'))
            })
    })
}

fn contains(data: &[u8], needle: &str) -> bool {
    data.windows(needle.len()).any(|w| w == needle.as_bytes())
}

fn is_executable(mode: u32, data: &[u8]) -> bool {
    mode & 0o111 != 0 || data.starts_with(b"#!")
}

fn cargo_path_reaches_sdk(value: &toml::Value) -> bool {
    match value {
        toml::Value::Table(table) => table.iter().any(|(name, value)| {
            (name == "path" && value.as_str().is_some_and(|path| {
                path.starts_with("sdk/") || path.split('/').any(|component| component == "sdk")
            })) || cargo_path_reaches_sdk(value)
        }),
        toml::Value::Array(values) => values.iter().any(cargo_path_reaches_sdk),
        _ => false,
    }
}

fn git_paths(args: &[&str]) -> Vec<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo_root())
        .args(args)
        .output()
        .expect("git grep runs");
    // git grep exits 1 when nothing matches.
    assert!(out.status.code().is_some_and(|c| c <= 1), "git {args:?} failed");
    out.stdout
        .split(|&b| b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect()
}

fn tracked_files_mentioning(needle: &str) -> Vec<String> {
    git_paths(&["grep", "-l", "-z", "-F", "-e", needle, "--"])
}

// DEV-117(1): treat a Markdown filename referenced by a tracked build or
// test input as a dependency. Use path suffixes for full paths and joined
// components. Resolve paths with parent components relative to the reader.
// A bare, ambiguous basename can identify a file alongside the reader or at
// the repository root.
fn markdown_inputs(root: &Path) -> HashSet<String> {
    let markdown = git_paths(&["ls-files", "-z", "--", "*.md"]);
    let mut by_name: HashMap<&str, Vec<&str>> = HashMap::new();
    for path in &markdown {
        by_name.entry(path.rsplit('/').next().unwrap()).or_default().push(path);
    }
    let mut inputs = HashSet::new();
    for path in git_paths(&["grep", "-I", "-l", "-z", "-F", "-e", ".md", "--"]) {
        let full = root.join(&path);
        if full.is_symlink() || !full.is_file() {
            continue;
        }
        let data = std::fs::read(&full).expect("tracked file reads");
        let code = matches!(
            full.extension().and_then(|ext| ext.to_str()),
            Some("rs" | "py" | "sh" | "bash" | "c" | "h" | "cpp" | "cc" | "toml" | "mk" | "cmake" | "js" | "ts" | "swift" | "yml" | "yaml")
        ) || matches!(full.file_name().and_then(|name| name.to_str()), Some("Makefile" | "CMakeLists.txt"));
        if !code && !is_executable(full.metadata().unwrap().permissions().mode(), &data) {
            continue;
        }
        add_markdown_inputs(&path, &String::from_utf8_lossy(&data), &by_name, &mut inputs);
    }
    inputs
}

fn add_markdown_inputs(
    path: &str,
    source: &str,
    by_name: &HashMap<&str, Vec<&str>>,
    inputs: &mut HashSet<String>,
) {
    let dir = path.rsplit_once('/').map_or("", |(dir, _)| dir);
    let rust_source = path.ends_with(".rs");
    for line in source.lines().map(str::trim_start) {
        if ["//", "/*", "*"].iter().any(|prefix| line.starts_with(prefix))
            || (!rust_source && line.starts_with('#'))
            || !line.contains(".md")
        {
            continue;
        }
        let joined = line.replace("\" / \"", "/").replace("' / '", "/")
            .replace("\").join(\"", "/").replace("').join('", "/");
        for spelling in joined.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))) {
            let Some(paths) = by_name.get(spelling.rsplit('/').next().unwrap()) else {
                continue;
            };
            let relative = Path::new(spelling);
            if relative.components().any(|part| part == Component::ParentDir) {
                if let Some(resolved) = resolve_reader_path(dir, relative) {
                    if let Some(&candidate) = paths.iter().find(|&&path| Path::new(path) == resolved) {
                        inputs.insert(candidate.to_owned());
                        continue;
                    }
                }
                // A string appended to CARGO_MANIFEST_DIR can start with
                // `/../` and still end in a tracked repository path.
            }
            let spelling = spelling.trim_start_matches(['.', '/']);
            for &candidate in paths {
                let matches = if spelling.contains('/') {
                    candidate == spelling || candidate.strip_suffix(spelling).is_some_and(|prefix| prefix.ends_with('/'))
                } else {
                    paths.len() == 1 || candidate == spelling
                        || candidate.rsplit_once('/').is_some_and(|(parent, _)| parent == dir)
                };
                if matches {
                    inputs.insert(candidate.to_owned());
                }
            }
        }
    }
}

fn resolve_reader_path(dir: &str, relative: &Path) -> Option<PathBuf> {
    let mut resolved = PathBuf::from(dir);
    for part in relative.components() {
        match part {
            Component::Normal(name) => resolved.push(name),
            Component::CurDir => {}
            Component::ParentDir if resolved.pop() => {}
            _ => return None,
        }
    }
    Some(resolved)
}

#[test]
fn markdown_inputs_include_rust_doc_attributes() {
    let by_name = HashMap::from([("guide.md", vec!["example/src/guide.md"])]);
    let mut inputs = HashSet::new();
    add_markdown_inputs(
        "example/src/lib.rs",
        r#"#[doc = include_str!("guide.md")]"#,
        &by_name,
        &mut inputs,
    );
    assert_eq!(inputs, HashSet::from(["example/src/guide.md".to_owned()]));
}

#[test]
fn markdown_inputs_resolve_parent_paths_from_the_reader() {
    let by_name = HashMap::from([("README.md", vec!["README.md", "example/README.md"])]);
    let mut inputs = HashSet::new();
    add_markdown_inputs(
        "example/src/lib.rs",
        r#"const README: &str = include_str!("../README.md");"#,
        &by_name,
        &mut inputs,
    );
    assert_eq!(inputs, HashSet::from(["example/README.md".to_owned()]));
}

#[test]
fn markdown_inputs_keep_manifest_dir_path_suffixes() {
    let by_name = HashMap::from([(
        "manifest-input.md",
        vec!["docs/fs/manifest-input.md", "archive/manifest-input.md"],
    )]);
    let mut inputs = HashSet::new();
    add_markdown_inputs(
        "tools/example/tests/format_doc.rs",
        r#"let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/fs/manifest-input.md");"#,
        &by_name,
        &mut inputs,
    );
    assert_eq!(inputs, HashSet::from(["docs/fs/manifest-input.md".to_owned()]));
}

#[test]
fn only_the_sdk_suite_reaches_the_sdk() {
    let root = repo_root();
    let inputs = markdown_inputs(&root);
    let mut offenders = Vec::new();
    // Prefilter by the shared part of the prohibited script and path names.
    for path in tracked_files_mentioning("sdk") {
        if is_sdk_or_suite(&path) {
            continue;
        }
        let full = root.join(&path);
        if full.is_symlink() || !full.is_file() {
            continue;
        }
        let data = std::fs::read(&full).expect("tracked file reads");
        let name = path.rsplit('/').next().unwrap();
        if name.ends_with(".md") && !inputs.contains(&path)
            && !is_executable(full.metadata().unwrap().permissions().mode(), &data)
        {
            continue;
        }
        if path.rsplit('/').next() == Some("Cargo.toml") {
            let manifest = std::str::from_utf8(&data).unwrap().parse().expect("valid Cargo manifest");
            if cargo_path_reaches_sdk(&manifest) {
                offenders.push(format!("{path} has a Cargo path into the SDK"));
            }
        }
        if contains(&data, "build-sdk.sh") {
            offenders.push(format!("{path} names build-sdk.sh"));
        }
        for needle in SDK_PATHS {
            if names_at_component(&data, needle) {
                offenders.push(format!("{path} names the SDK path {needle}"));
            }
        }
        if !HOOKS.contains(&path.as_str())
            && !NAMES_ONLY.contains(&path.as_str())
            && contains(&data, "sdk-suite.py")
        {
            offenders.push(format!("{path} runs or names scripts/sdk-suite.py but is not one of its hooks"));
        }
    }
    assert!(offenders.is_empty(), "files outside the SDK suite reach the SDK:\n{}", offenders.join("\n"));
}

#[test]
fn the_component_match_ignores_longer_names() {
    assert!(names_at_component(b"run sdk/bin/x", "sdk/bin/"));
    assert!(names_at_component(b"sdk/bin/x", "sdk/bin/"));
    assert!(!names_at_component(b"/opt/wasi-sdk/bin/clang", "sdk/bin/"));
    assert!(names_at_component(b"/opt/sdk/bin/clang", "sdk/bin/"));
}

#[test]
fn sdk_host_tools() {
    let root = repo_root();
    for test in ["sdk/tests/build_root_test.py", "sdk/tests/templates_test.py", "sdk/tests/image_test.py",
                 "sdk/tests/run_disk_test.py", "sdk/tests/rust_vendor_test.py", "tests/libc_spawn_host.py"] {
        let status = Command::new("python3").arg(root.join(test)).current_dir(&root)
            .status().expect("python3 runs");
        assert!(status.success(), "{test} failed");
    }
}
