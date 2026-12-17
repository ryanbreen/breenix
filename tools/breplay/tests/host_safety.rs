//! A portable command can shed its libbreenix edge. The guest runner keeps it.
#![cfg(any(target_os = "macos", target_os = "freebsd"))]

use std::{env, path::Path, process::Command};

#[test]
fn refuses_linked_packages_and_mismatched_artifacts() {
    let root = env::temp_dir().join(format!("breplay-guard-{}", std::process::id()));
    for (package, reason) in [("btest", "libbreenix"), ("clear", "artifact")] {
        let suite = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../userland")
            .join(package)
            .join("suite");
        // Use the safe runner as the mismatched input so a missed refusal
        // can only launch another copy of the runner.
        let result = Command::new(env!("CARGO_BIN_EXE_breplay"))
            .arg(env!("CARGO_BIN_EXE_breplay"))
            .arg(suite)
            .arg(&root)
            .output()
            .unwrap();
        let error = String::from_utf8(result.stderr).unwrap();
        assert_eq!(result.status.code(), Some(2), "{error}");
        assert!(error.contains(reason), "{error}");
        assert!(!root.exists());
    }
}
