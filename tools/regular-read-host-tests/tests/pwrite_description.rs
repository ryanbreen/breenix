//! Drive the production pwrite64 arm with a close of its descriptor while the
//! write is pending (E3-3, docs/plans/e3-page-cache.md 10.3).
use std::{fs, process::Command};

mod kernel_source;
use kernel_source::item;

const HANDLERS: &str = include_str!("../../../kernel/src/syscall/handlers.rs");

#[test]
fn a_close_during_pwrite_keeps_write_access_until_the_write_returns() {
    let arm = [
        "copy_from_user", "room", "sys_pwrite64", "do_pwrite64", "may_write_contents", "write_positional_file",
        "write_with_memory",
    ]
        .map(|name| item(HANDLERS, name))
        .join("\n");
    let attrs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../kernel/src/fs/attrs.rs");
    let fixture = include_str!("fixtures/pwrite_description.rs")
        .replace("// PWRITE64", &arm)
        .replace("ATTRS_PATH", &format!("{attrs:?}"));
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let fixture = [
        ("HELD_PAGES_PATH", "tests/fixtures/held_pages.rs"),
        ("OOM_PATH", "../test-support/oom_once.rs"),
        ("WRITE_BYTES_PATH", "../../kernel/src/fs/vfs/write_bytes.rs"),
        ("USER_BYTES_PATH", "../../kernel/src/syscall/user_bytes.rs"),
        ("IOVEC_RANGE_PATH", "../../kernel/src/syscall/iovec_range.rs"),
        ("STAGING_PATH", "../../kernel/src/syscall/staging.rs"),
        ("REGULAR_READ_PATH", "../../kernel/src/syscall/regular_read.rs"),
    ]
    .into_iter()
    .fold(fixture, |text, (name, path)| text.replace(name, &format!("{:?}", root.join(path))));
    let temporary = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("target/breenix-pwrite-description-{}", std::process::id()));
    fs::create_dir_all(&temporary).unwrap();
    let source = temporary.join("fixture.rs");
    let binary = temporary.join("fixture");
    fs::write(&source, fixture).unwrap();
    let compiled = Command::new("rustc")
        .args(["--edition=2021", "--test", "-Dwarnings"])
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .status()
        .unwrap();
    assert!(compiled.success(), "could not compile {}", source.display());
    let status = Command::new(&binary).status().unwrap();
    fs::remove_dir_all(&temporary).unwrap();
    assert!(status.success(), "the fixed interleaving failed");
}
