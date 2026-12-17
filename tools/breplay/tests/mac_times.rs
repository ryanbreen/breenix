//! Keep this probe outside the libbreenix closure during the host migration.
#![cfg(target_os = "macos")]
#[path = "../../../userland/crates/bu-sys/src/os/macos.rs"]
mod macos;

use std::{
    fs::{self, File},
    io,
    os::{fd::AsRawFd, unix::fs::symlink},
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn nofollow_updates_the_link_only() -> io::Result<()> {
    extern "C" {
        fn utimensat(
            dir: i32,
            path: *const std::ffi::c_char,
            times: *const std::ffi::c_void,
            flags: i32,
        ) -> i32;
    }
    let root = std::env::temp_dir().join(format!("bu-utimens-{}", std::process::id()));
    fs::create_dir(&root)?;
    let file = root.join("file");
    File::create_new(&file)?.set_modified(UNIX_EPOCH)?;
    let dir = File::open(&root)?;
    let link = root.join("link");
    symlink("file", &link)?;
    let before = SystemTime::now();
    // SAFETY: the borrowed directory and literal are live. Null requests the current time.
    let rc = unsafe {
        utimensat(
            dir.as_raw_fd(),
            c"link".as_ptr(),
            std::ptr::null(),
            macos::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let after = SystemTime::now();
    let changed = fs::symlink_metadata(&link)?.modified()?;
    let target = fs::metadata(&file)?.modified()?;
    fs::remove_dir_all(root)?;
    assert_eq!(target, UNIX_EPOCH);
    assert!((before..=after).contains(&changed));
    Ok(())
}
