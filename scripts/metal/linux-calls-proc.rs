//! The parts of `linux-calls.rs` about errors, locked memory, and what the kernel says of
//! itself in files.
use super::*;

numbers! {
    MOUNT = 40, 165; UMOUNT2 = 39, 166;
}

const NOFOLLOW: u64 = 8;

/// Errors that a program tells its user, or decides by.
pub fn errors() {
    say("-- errors\n");
    let link = |target: &str, name: &str| call(SYMLINKAT, [at(target), AT_FDCWD, at(name)]);
    show("a link to nothing", link("\0", "s\0"));
    show("a link to nothing where there is a file", link("\0", "a\0"));
    show("a link where there is a file", link("x\0", "a\0"));
    call(MKDIRAT, [AT_FDCWD, at("m\0"), 0o755]);
    show("a link to a folder", link("m\0", "s\0"));
    show("a file system on the folder", call(MOUNT, [at("none\0"), at("m\0"), at("tmpfs\0"), 0, 0]));
    let unmount = |name: &str, flags: u64| call(UMOUNT2, [at(name), flags]);
    show("unmount a flag that is none", unmount("m\0", 0x10));
    show("unmount the link, not followed", unmount("s\0", NOFOLLOW));
    show("unmount the folder, not followed", unmount("m\0", NOFOLLOW));
    show("unmount it again", unmount("m\0", NOFOLLOW));
    show("a file system on the folder", call(MOUNT, [at("none\0"), at("m\0"), at("tmpfs\0"), 0, 0]));
    show("unmount the link, followed", unmount("s\0", 0));
    show("unmount what is not there", unmount("none\0", NOFOLLOW));
    call(UNLINKAT, [AT_FDCWD, at("s\0"), 0]);
    show("the folder is empty", call(UNLINKAT, [AT_FDCWD, at("m\0"), 0x200]));
}
