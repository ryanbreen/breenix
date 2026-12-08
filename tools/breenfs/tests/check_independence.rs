//! breenfs-check is written from docs/fs/breenfs-format.md alone. Its sources may share the
//! CRC-32C and SipHash primitives with the writer. This test refuses a checker source that
//! names a codec, B-tree or formatter path.

use std::fs;
use std::path::{Path, PathBuf};

const BINARY: &str = "src/bin/breenfs-check.rs";

fn checker_sources() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = vec![root.join(BINARY)];
    let mut dirs = vec![root.join("src/check")];
    while let Some(dir) = dirs.pop() {
        let entries = fs::read_dir(&dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display()));
        for entry in entries {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// The line with any `//` comment removed, so prose naming the format document is allowed.
fn code_of(line: &str) -> &str {
    match line.find("//") {
        Some(at) => &line[..at],
        None => line,
    }
}

/// Why one line of checker source reaches beyond the shared primitives, if it does.
/// `binary` is true for the breenfs-check binary, false for a format check under src/check.
fn line_violations(binary: bool, line: &str) -> Vec<String> {
    let code = code_of(line);
    let mut violations = Vec::new();
    for banned in ["format::", "btree::", "mkfs", "include!", "include_str!", "include_bytes!"] {
        if code.contains(banned) {
            violations.push(format!("names `{banned}`"));
        }
    }
    let mut rest = code;
    while let Some(i) = rest.find("breenfs::") {
        let after = &rest[i + "breenfs::".len()..];
        if !(after.starts_with("crc32c") || after.starts_with("siphash")) {
            violations.push("breenfs path other than crc32c or siphash".to_string());
        }
        rest = after;
    }
    // RS1 and RS2 are by design the writer's recovery-service verdict
    // (src/recovery_space.rs, DEV-225(4a) and DEV-246(4)). The binary may
    // declare that one module and call it by path. It may not re-export it,
    // and the format checks under src/check may not name it at all: the
    // binary's declaration would otherwise let them reach the writer's code
    // as `crate::recovery_space`.
    if code.contains("recovery_space") && (!binary || code.contains("use ")) {
        violations.push("names the writer's recovery_space module".to_string());
    }
    if code.contains("#[path") {
        let target = code.split('"').nth(1).unwrap_or("");
        let inside_check = target == "../check/mod.rs"
            || (!target.contains("..") && !target.starts_with('/'));
        let recovery_verdict = binary && target == "../recovery_space.rs";
        if !inside_check && !recovery_verdict {
            violations.push("module path leaves src/check".to_string());
        }
    }
    violations
}

#[test]
fn checker_sources_use_only_shared_primitives() {
    let files = checker_sources();
    assert!(files.len() >= 2, "checker sources missing: {files:?}");
    let mut violations = Vec::new();
    for file in &files {
        let binary = file.ends_with(BINARY);
        let text = fs::read_to_string(file).unwrap_or_else(|e| panic!("read {}: {e}", file.display()));
        for (n, line) in text.lines().enumerate() {
            for why in line_violations(binary, line) {
                violations.push(format!("{}:{}: {why}: {line}", file.display(), n + 1));
            }
        }
    }
    assert!(violations.is_empty(), "checker reaches beyond the shared primitives:\n{}", violations.join("\n"));
}

/// The binary's exemption covers the binary only: a format check that calls
/// the writer's verdict through the binary's module declaration is refused.
#[test]
fn recovery_verdict_exemption_stays_in_the_binary() {
    let declaration = "#[path = \"../recovery_space.rs\"]";
    let call = "        if let Some(f) = crate::recovery_space::finding(path) {";
    assert!(line_violations(true, declaration).is_empty());
    assert!(line_violations(true, "recovery_space::finding(&image)").is_empty());
    assert!(!line_violations(true, "pub use recovery_space as verdict;").is_empty());
    assert!(!line_violations(false, declaration).is_empty());
    assert!(!line_violations(false, call).is_empty());
    assert!(!line_violations(false, "use crate::recovery_space as verdict;").is_empty());
}
