//! The account lock is visible to another process: a child's F_GETLK names
//! the parent while it holds the lock, and nobody after it releases it. Runs
//! on the main thread because the child is a fork of this process.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn main() -> std::io::Result<()> {
    use bu_sys::{accounts::lock_whole_file, procinfo::record_lock_owner, shell};
    use std::os::fd::AsFd;

    let path = std::env::temp_dir().join(format!("bu-sys-pwd-lock-{}", std::process::id()));
    let file = std::fs::File::create(&path)?;
    let parent = std::process::id() as i32;
    // 0: the child saw the expected owner; 1: another owner; 2: the probe failed.
    let probe = |expected: Option<i32>| -> std::io::Result<i32> {
        match shell::fork()? {
            shell::Fork::Child => {
                let code = match record_lock_owner(file.as_fd()) {
                    Ok(owner) if owner == expected => 0,
                    Ok(_) => 1,
                    Err(_) => 2,
                };
                std::process::exit(code)
            }
            shell::Fork::Parent(pid) => {
                let (_, status) = shell::wait(pid, true, false)?.expect("child status");
                Ok(status.code().unwrap_or(-1))
            }
        }
    };
    lock_whole_file(file.as_fd(), true)?;
    assert_eq!(probe(Some(parent))?, 0, "a second process sees the lock");
    lock_whole_file(file.as_fd(), false)?;
    assert_eq!(probe(None)?, 0, "the release frees the file");
    std::fs::remove_file(&path)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {}
