//! Host-only comparison with a pinned repository history and GNU diff.
use std::{env, path::Path, process::Command};

#[test]
fn unified_history() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap();
    let scratch = env::var_os("BU_HISTORY_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| repo.join("userland/target/bu-diff-history"));
    let run = |action: &str| {
        let result = Command::new("python3")
            .current_dir(&repo)
            .arg("userland/crates/bu-diff/tests/history.py")
            .arg(&scratch)
            .arg(env::var_os("BCAPTURE").unwrap_or_else(|| "bcapture".into()))
            .arg(action)
            .env("BU_HISTORY_EXE", env!("CARGO_BIN_EXE_bu-diff"))
            .status()
            .unwrap();
        assert!(result.success(), "{action} failed");
    };
    if !scratch.join("diff/golden/ORACLE").exists() {
        run("diff");
    }
    run("check-diff");
}
