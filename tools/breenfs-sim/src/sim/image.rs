//! Fresh BreenFS images from the repository's breenfs-mkfs (an artifact
//! dependency, Cargo.toml; crash.rs runs breenfs-check on recovered images).
use std::path::PathBuf;
use std::process::Command;

fn scratch(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("breenfs-sim-{}-{name}", std::process::id()))
}

/// A freshly formatted volume of `bytes`, deterministic: fixed UUID, hash
/// key and time.
pub fn mkfs(bytes: u64) -> Result<Vec<u8>, String> {
    format(bytes, crate::breenfs::journal_apply::feature())
}

pub fn format(bytes: u64, journal: bool) -> Result<Vec<u8>, String> {
    let path = scratch("mkfs.img");
    let mut command = Command::new(env!("CARGO_BIN_FILE_BREENFS_breenfs-mkfs"));
    if !journal {
        command.arg("--no-journal");
    }
    let status = command
        .args(["--uuid", "00112233445566778899aabbccddeeff", "--hash-key", "0f1e2d3c4b5a69788796a5b4c3d2e1f0"])
        .args(["--time", "1765000000", "--size", &bytes.to_string()])
        .arg(&path)
        .output()
        .map_err(|e| format!("breenfs-mkfs: {e}"))?;
    if !status.status.success() {
        return Err(format!("breenfs-mkfs: {}", String::from_utf8_lossy(&status.stderr)));
    }
    let image = std::fs::read(&path).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&path);
    Ok(image)
}

