//! Probe the native flag directly, including the null-times form.
use super::{abi, utimensat};

use std::{
    fs::{self, File},
    io,
    os::{fd::AsRawFd, unix::fs::symlink},
    time::{SystemTime, UNIX_EPOCH},
};

#[test]
fn nofollow_updates_the_link_only() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("bu-utimens-{}", std::process::id()));
    fs::create_dir(&root)?;
    let file = root.join("file");
    File::create_new(&file)?.set_modified(UNIX_EPOCH)?;
    let dir = File::open(&root)?;
    let link = root.join("link");
    symlink("file", &link)?;
    let before = SystemTime::now();
    // SAFETY: utimensat(2) only reads the static terminated name. A null
    // pointer requests the current time. Std cannot set a link's times.
    let rc = unsafe {
        utimensat(
            dir.as_raw_fd(),
            c"link".as_ptr(),
            std::ptr::null(),
            abi::AT_SYMLINK_NOFOLLOW,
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
