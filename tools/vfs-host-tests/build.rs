use std::{env, fs, path::PathBuf};

mod mappings {
    include!("../breenfs-host-tests/build.rs");
    pub fn generate() { main(); }
}

fn main() {
    mappings::generate();
    let fd = "../../kernel/src/ipc/fd.rs";
    println!("cargo:rerun-if-changed={fd}");
    let fd = fs::read_to_string(fd).unwrap();
    let start = fd.find("pub struct DirectoryFile {").unwrap();
    let end = start + fd[start..].find("\n}").unwrap() + 2;
    // Use the production open description without the kernel's descriptor table.
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("directory_file.rs"),
        &fd[start..end],
    )
    .unwrap();
    let block = "../../kernel/src/block/mod.rs";
    println!("cargo:rerun-if-changed={block}");
    let block = fs::read_to_string(block).unwrap();
    let root_functions = ["fn named_root(", "fn report_root_record(", "fn test_root_fixtures("].map(|marker| {
        let start = block.find(marker).unwrap();
        let end = start + block[start..].find("\n}").unwrap() + 2;
        &block[start..end]
    });
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("named_root.rs"),
        root_functions.join("\n").replace("crate::boot::intent::", "intent::"),
    )
    .unwrap();
    let source = "../../kernel/src/syscall/fs.rs";
    println!("cargo:rerun-if-changed={source}");
    let text = fs::read_to_string(source).unwrap();
    // Run the metadata path with a proc registry that has no content backend.
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::write(out.join("path_file.rs"), &text[text.find("struct PathFile {").unwrap()
        ..text.find("impl core::fmt::Debug for PathFile").unwrap()]).unwrap();
    // Run fsync, syncfs, and the freeze over descriptors that the host fixture supplies.
    let source = "../../kernel/src/syscall/file_ioctl.rs";
    println!("cargo:rerun-if-changed={source}");
    let ioctls = fs::read_to_string(source).unwrap();
    let sync = [
        (&text, "pub fn sys_fsync("), (&text, "pub fn sys_syncfs("), (&text, "pub(super) fn held_filesystem("),
        (&ioctls, "pub fn freeze("), (&ioctls, "fn answer("),
    ].map(|(text, marker)| {
        let start = text.find(marker).unwrap();
        &text[start..start + text[start..].find("\n}").unwrap() + 2]
    });
    fs::write(out.join("syncfs.rs"), sync.join("\n").replace("crate::fs::ufs::", "super::ufs::")
        .replace("crate::ipc::fd::", "super::").replace("super::fs::", "")
        .replace("crate::fs::vfs::mount::", "crate::statfs_support::mount::").replace("crate::fs::vfs::", "crate::vfs::")).unwrap();
    let stat = &text[text.find("/// stat structure (Linux").unwrap()
        ..text.find("use crate::fs::permissions::Credentials as FileCredentials").unwrap()];
    let source = "../../kernel/src/syscall/fs/virtual_node.rs";
    println!("cargo:rerun-if-changed={source}");
    let nodes = fs::read_to_string(source).unwrap();
    let fill = &nodes[nodes.find("pub(super) fn proc_mode").unwrap()..];
    fs::write(out.join("proc_stat.rs"), format!("{stat}\n{fill}")).unwrap();
    let source = "../../kernel/src/fs/procfs/mod.rs";
    println!("cargo:rerun-if-changed={source}");
    let procfs = fs::read_to_string(source).unwrap();
    let lookup = &procfs[procfs.find("pub fn file_entry(").unwrap()..];
    fs::write(out.join("file_entry.rs"), &lookup[..lookup.find("\n}").unwrap()+2]).unwrap();
    // How a mount that is gone gives its filesystem back.
    let source = "../../kernel/src/fs/ext2/volume.rs";
    println!("cargo:rerun-if-changed={source}");
    let volume = fs::read_to_string(source).unwrap();
    let release = &volume[volume.find("fn release(slot").unwrap()..];
    fs::write(out.join("ext2_release.rs"), &release[..release.find("\n}").unwrap() + 2]).unwrap();
    let start = text
        .find("#[repr(C)]\n#[derive(Clone, Copy, Default)]\nstruct Statfs")
        .unwrap();
    let end = text[start..].find("pub fn sys_statfs(").unwrap() + start;
    let user = text.find("fn user_statfs(").unwrap();
    let user_end = user + text[user..].find("\n}").unwrap() + 2;
    // Compile the production dispatch and UFS decoder, with namespace and
    // daemon transport supplied by the host fixture.
    let code = format!("{}\n{}", &text[start..end], &text[user..user_end])
        .replace("crate::fs::vfs::mount::", "crate::statfs_support::mount::");
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("statfs_dispatch.rs"),
        code,
    )
    .unwrap();
}
