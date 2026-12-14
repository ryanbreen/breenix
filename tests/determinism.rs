//! Opt-in Mac twin comparison. See "Opt-in Mac determinism checks" in docs/host-tests.md.
use std::fs;
use std::process::Command;

const OUTPUTS: [&str; 7] = ["bas", "bld", "bar", "bnm", "bmake", "bcc", "libbobj.rlib"];

/// Ruling 161 Mac run: 138.343 s; both roots and refreshed receipt matched.
#[test]
#[ignore = "opt-in Mac twin comparison; ruling 161"]
fn two_directories_same_bytes() {
    let fixture = std::env::var_os("BREENIX_SELFHOST_FIXTURE_X86_64").expect(
        "missing staged selfhost-fixtures/x86_64 (BREENIX_SELFHOST_FIXTURE_X86_64). \
         Run the staging and port-check commands in docs/host-tests.md",
    );
    let root = std::env::current_dir().unwrap();
    let work = std::env::temp_dir().join(format!("breenix-selfhost-{}", std::process::id()));
    fs::create_dir(&work).unwrap();
    let runner = work.join("selfhost-mac");
    assert!(Command::new("rustc")
        .current_dir(&root)
        .args([
            "--edition=2021",
            "-Dwarnings",
            "scripts/rust-host/selfhost-mac.rs",
            "-o"
        ])
        .arg(&runner)
        .status()
        .unwrap()
        .success());
    assert!(
        Command::new(&runner)
            .arg("x86_64")
            .arg(&root)
            .arg(&fixture)
            .arg(&work)
            .status()
            .unwrap()
            .success(),
        "Mac twin build failed; evidence retained in {}",
        work.display()
    );
    for name in OUTPUTS {
        let left = work
            .join("one/run/target/x86_64-breenix/selfhost")
            .join(name);
        let right = work
            .join("two/run/target/x86_64-breenix/selfhost")
            .join(name);
        assert_eq!(
            fs::read(&left).unwrap(),
            fs::read(&right).unwrap(),
            "different output: {name}; evidence retained in {}",
            work.display()
        );
    }
    assert!(
        Command::new("python3")
            .arg(root.join("tests/selfhost_mac_receipt.py"))
            .arg(root.join("toolchain/rust-host/selfhost/x86_64-mac.json"))
            .arg(&work)
            .arg("x86_64")
            .args(OUTPUTS)
            .status()
            .unwrap()
            .success(),
        "Mac twin receipt check failed; evidence retained in {}",
        work.display()
    );
    println!("comparison artifacts: {}", work.display());
}

/// Ruling 161 Mac run: 146.245 s; both roots and receipt matched.
#[test]
#[ignore = "opt-in Mac twin comparison; ruling 161"]
fn two_directories_same_bytes_aarch64() {
    let fixture = std::env::var_os("BREENIX_SELFHOST_FIXTURE_AARCH64").expect(
        "missing staged selfhost-fixtures/aarch64 (BREENIX_SELFHOST_FIXTURE_AARCH64). \
         Run the staging and port-check commands in docs/host-tests.md",
    );
    let root = std::env::current_dir().unwrap();
    let work = std::env::temp_dir().join(format!("breenix-selfhost-{}", std::process::id()));
    fs::create_dir(&work).unwrap();
    let runner = work.join("selfhost-mac");
    assert!(Command::new("rustc")
        .current_dir(&root)
        .args([
            "--edition=2021",
            "-Dwarnings",
            "scripts/rust-host/selfhost-mac.rs",
            "-o"
        ])
        .arg(&runner)
        .status()
        .unwrap()
        .success());
    assert!(
        Command::new(&runner)
            .arg("aarch64")
            .arg(&root)
            .arg(&fixture)
            .arg(&work)
            .status()
            .unwrap()
            .success(),
        "Mac twin build failed; evidence retained in {}",
        work.display()
    );
    for name in OUTPUTS {
        let left = work
            .join("one/run/target/aarch64-breenix/selfhost")
            .join(name);
        let right = work
            .join("two/run/target/aarch64-breenix/selfhost")
            .join(name);
        assert_eq!(
            fs::read(&left).unwrap(),
            fs::read(&right).unwrap(),
            "different output: {name}; evidence retained in {}",
            work.display()
        );
    }
    assert!(
        Command::new("python3")
            .arg(root.join("tests/selfhost_mac_receipt.py"))
            .arg(root.join("toolchain/rust-host/selfhost/aarch64-mac.json"))
            .arg(&work)
            .arg("aarch64")
            .args(OUTPUTS)
            .status()
            .unwrap()
            .success(),
        "Mac twin receipt check failed; evidence retained in {}",
        work.display()
    );
    println!("comparison artifacts: {}", work.display());
}
