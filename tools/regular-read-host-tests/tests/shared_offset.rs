//! Drive the actual syscall arms with a controllable host backend and wait queue.
use std::{fs, path::PathBuf, process::Command};

mod kernel_source;
use kernel_source::item;

const HANDLERS: &str = include_str!("../../../kernel/src/syscall/handlers.rs");
const FS: &str = include_str!("../../../kernel/src/syscall/fs.rs");
const FD: &str = include_str!("../../../kernel/src/ipc/fd.rs");
const UFS: &str = include_str!("../../../kernel/src/fs/ufs/mod.rs");
const UFS_NAMES: &str = include_str!("../../../kernel/src/fs/ufs/path.rs");

fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    source
        .split_once(start)
        .unwrap()
        .1
        .split_once(end)
        .unwrap()
        .0
}

#[test]
fn shared_description_transfers_are_atomic() {
    run_fixture("scalar", None);
}

#[test]
fn regular_file_vectors_are_atomic() {
    run_fixture("vector", Some("vector_"));
}

fn run_fixture(kind: &str, filter: Option<&str>) {
    let kernel = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../kernel/src");
    let temporary = std::env::temp_dir().join(format!(
        "breenix-shared-offset-{}-{kind}",
        std::process::id()
    ));
    // A failed run keeps its directory for inspection; a later run that gets
    // the same process ID starts over in it.
    if temporary.exists() {
        fs::remove_dir_all(&temporary).unwrap();
    }
    fs::create_dir(&temporary).unwrap();

    let variant = FD
        .lines()
        .find(|line| line.trim_start().starts_with("RegularFile(Arc<"))
        .unwrap();
    let read = between(HANDLERS, "fn read_target(", "FdKind::Directory(_) =>");
    let read = read
        .split_once("FdKind::RegularFile(file_ref) => {")
        .unwrap()
        .1;
    let constructor = between(FS, "fn prepare_open_descriptor(", "/// A descriptor slot")
        .split_once("} else {")
        .unwrap()
        .1
        .split_once("\n    };")
        .unwrap()
        .0;
    let gate = if kernel.join("ipc/sleep_mutex.rs").exists() {
        format!(
            "#[path = {:?}] pub mod sleep_mutex;",
            kernel.join("ipc/sleep_mutex.rs")
        )
    } else {
        String::new()
    };

    let fixture = include_str!("fixtures/shared_offset.rs")
        .replace("// SLEEP_MUTEX", &gate)
        .replace(
            "STAGING_PATH",
            &format!("{:?}", kernel.join("syscall/staging.rs")),
        )
        .replace("PLAIN_DATA_PATH", &format!("{:?}", kernel.join("syscall/plain_data.rs")))
        .replace(
            "IOVEC_RANGE_PATH",
            &format!("{:?}", kernel.join("syscall/iovec_range.rs")),
        )
        .replace(
            "IOVEC_PATH",
            &format!("{:?}", kernel.join("syscall/iovec.rs")),
        )
        .replace(
            "REGULAR_READ_PATH",
            &format!("{:?}", kernel.join("syscall/regular_read.rs")),
        )
        .replace(
            "READAHEAD_PATH",
            &format!("{:?}", kernel.join("memory/readahead.rs")),
        )
        .replace(
            "NOTIFY_PATH",
            &format!("{:?}", kernel.join("../../tools/test-support/notify.rs")),
        )
        .replace("INODE_ATTRS_PATH", &format!("{:?}", kernel.join("fs/attrs.rs")))
        .replace("UFS_FILE_PATH", &format!("{:?}", kernel.join("fs/ufs/file.rs")))
        .replace("UFS_TABLE_PATH", &format!("{:?}", kernel.join("fs/ufs/table.rs")))
        .replace("// UFS_CALL", &["call", "table_errno"].map(|name| item(UFS, name)).join("\n"))
        .replace("// UFS_REQUEST", &["request", "request_until"].map(|name| item(UFS_NAMES, name)).join("\n"))
        .replace("DIRECT_IO_PATH", &format!("{:?}", kernel.join("syscall/direct_io.rs")))
        .replace("IO_SPLIT_PATH", &format!("{:?}", kernel.join("fs/ufs/io_split.rs")))
        .replace("OBJECT_PATH", &format!("{:?}", kernel.join("ipc/object.rs")))
        .replace("FD_FLAGS_PATH", &format!("{:?}", kernel.join("ipc/fd_flags.rs")))
        .replace("ERRNO_PATH", &format!("{:?}", kernel.join("syscall/errno.rs")))
        .replace("SYNCED_PATH", &format!("{:?}", kernel.join("syscall/synced.rs")))
        .replace("SENDFILE_PATH", &format!("{:?}", kernel.join("syscall/sendfile.rs")))
        .replace(
            "// REGULAR_FILE",
            &format!(
                "pub struct RegularFile {{{}}}",
                between(FD, "pub struct RegularFile {", "\n}")
            ),
        )
        .replace("// REGULAR_VARIANT", variant)
        .replace("// CONSTRUCTOR", &constructor.replacen("writes,", "writes: true,", 1))
        .replace("// READ_ARM", read)
        .replace(
            "// FILE_HANDLERS",
            &[
                "write_regular_file",
                "write_entered_file",
                "write_user_file",
                "append_user_file",
                "write_from",
                "may_write_contents",
                "write_positional_file",
                "write_with_memory",
                "room",
                "zeros",
            ]
            .map(|name| item(HANDLERS, name))
            .join("\n"),
        )
        .replace(
            "// READ_FILE_AT",
            &["direct_read", "read_file_at", "read_file_once"].map(|name| item(HANDLERS, name)).join("\n"),
        )
        .replace(
            "OOM_PATH",
            &format!("{:?}", PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../test-support/oom_once.rs")),
        )
        .replace(
            "HELD_PAGES_PATH",
            &format!("{:?}", PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/held_pages.rs")),
        )
        .replace("WRITE_BYTES_PATH", &format!("{:?}", kernel.join("fs/vfs/write_bytes.rs")))
        .replace("USER_BYTES_PATH", &format!("{:?}", kernel.join("syscall/user_bytes.rs")))
        .replace(
            "// GETDENTS",
            &["with_cookie", "list_generated", "handle_devfs_getdents64", "push_dirent64", "copy_dirents_to_user", "list_directory", "sys_getdents64"]
                .map(|name| item(FS, name))
                .join("\n"),
        )
        .replace("// NEXT_ENTRY", FS.lines().find(|line| line.starts_with("type NextEntry")).unwrap())
        .replace("// LSEEK", item(FS, "sys_lseek"));
    let source = temporary.join("fixture.rs");
    let binary = temporary.join("fixture");
    fs::write(&source, fixture).unwrap();
    let abi = temporary.join("libufs_abi.rlib");
    let built = Command::new("rustc")
        .args(["--edition=2021", "--crate-type=rlib", "--crate-name=ufs_abi"])
        .arg(kernel.join("../../libs/ufs-abi/src/lib.rs"))
        .arg("-o")
        .arg(&abi)
        .status()
        .unwrap();
    assert!(built.success(), "could not compile ufs-abi");
    let compiled = Command::new("rustc")
        .args(["--edition=2021", "--test", "-Dwarnings"])
        .arg("--extern")
        .arg(format!("ufs_abi={}", abi.display()))
        .arg(&source)
        .arg("-o")
        .arg(&binary)
        .status()
        .unwrap();
    assert!(compiled.success(), "could not compile {}", source.display());
    let mut command = Command::new(&binary);
    match filter {
        Some(filter) => command.arg(filter),
        None => command.args(["--skip", "vector_"]),
    };
    let status = command.status().unwrap();
    fs::remove_dir_all(&temporary).unwrap();
    assert!(status.success(), "fixed interleavings failed");
}
