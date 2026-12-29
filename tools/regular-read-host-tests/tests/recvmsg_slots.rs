//! Exercise the production recvmsg slot and copyout path with fixed table failures.
use std::{fs, process::Command};

#[test]
fn recvmsg_distinguishes_slot_oom_from_control_truncation() {
    let source = include_str!("../../../kernel/src/syscall/socket.rs");
    let section = |start, end| {
        source
            .split_once(start)
            .unwrap()
            .1
            .split_once(end)
            .unwrap()
            .0
    };
    let staging = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../kernel/src/syscall/staging.rs");
    let fixture = include_str!("fixtures/recvmsg_slots.rs.in")
        .replace("STAGING_PATH", &format!("{staging:?}"))
        .replace(
            "// HOLD_PREFIX",
            &format!(
                "fn hold_prefix{}",
                section("fn hold_prefix", "/// A step of a call on `sk`")
            ),
        )
        .replace(
            "// DELIVER_RIGHTS",
            &format!(
                "fn deliver_rights{}",
                section("fn deliver_rights", "/// recvmsg(fd")
            ),
        )
        .replace(
            "// RECVMSG",
            &format!(
                "pub fn sys_recvmsg{}",
                section("pub fn sys_recvmsg", "\n/// struct mmsghdr")
            ),
        )
        .replace("super::staging::", "staging::");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("recvmsg-slots-{}", std::process::id()));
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
