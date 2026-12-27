//! Drive the production PI wait and unlock calls with a fixed scheduler.
use std::{fs, path::Path, process::Command};

#[test]
fn pi_unlock_hands_off_with_heap_exhausted() {
    let futex = include_str!("../../../kernel/src/syscall/futex.rs");
    let (_, pi) = futex.split_once("/// A priority-inheritance futex word:").unwrap();
    let (pi, _) = pi.split_once("    fn prepare_queue(").unwrap();
    let (_, calls) = futex.split_once("/// FUTEX_LOCK_PI and FUTEX_TRYLOCK_PI:").unwrap();
    let (calls, _) = calls.split_once("/// Thread `tid` is exiting").unwrap();
    let staging = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kernel/src/syscall/staging.rs");
    let fixture = include_str!("fixtures/futex_pi_unlock.rs.in")
        .replace("STAGING_PATH", &format!("{staging:?}"))
        .replace("// PI_TABLE", &format!("/// A priority-inheritance futex word:{pi}}}"))
        .replace("// PI_CALLS", &format!("/// FUTEX_LOCK_PI and FUTEX_TRYLOCK_PI:{calls}"));
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("futex-pi-unlock-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let source = dir.join("fixture.rs");
    let binary = dir.join("fixture");
    fs::write(&source, fixture).unwrap();
    let compiled = Command::new("rustc")
        .args(["--edition=2021", "--test", "-Dwarnings"])
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .status()
        .unwrap();
    assert!(compiled.success());
    let result = Command::new(&binary).status().unwrap();
    fs::remove_dir_all(&dir).unwrap();
    assert!(result.success());
}
