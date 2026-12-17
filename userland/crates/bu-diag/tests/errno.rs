//! Provoke errors on the host filesystem without assuming Linux's numbering.
use bu_diag::file_error;
use std::{fs, io, os::unix::fs::symlink};

#[test]
fn path_failures() -> io::Result<()> {
    let dir = std::env::temp_dir().join(format!("bu-diag-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let link = dir.join("loop");
    symlink("loop", &link)?;
    let cycle = fs::metadata(link).unwrap_err();
    let nonempty = fs::remove_dir(&dir).unwrap_err();
    let long = fs::metadata(dir.join("x".repeat(4096))).unwrap_err();
    fs::remove_dir_all(dir)?;
    assert_eq!(file_error(&cycle), "Too many levels of symbolic links");
    assert_eq!(file_error(&nonempty), "Directory not empty");
    assert_eq!(file_error(&long), "File name too long");
    Ok(())
}

#[test]
fn kind_and_custom_message() {
    use io::ErrorKind::DirectoryNotEmpty;
    assert_eq!(file_error(&DirectoryNotEmpty.into()), "Directory not empty");
    let custom = io::Error::new(DirectoryNotEmpty, "cannot replace destination");
    assert_eq!(file_error(&custom), "cannot replace destination");
}

#[cfg(target_os = "macos")]
#[test]
fn unrelated_socket_errors() {
    // intro(2): EINPROGRESS, EDESTADDRREQ, and EMSGSIZE.
    for n in [36, 39, 40] {
        let error = io::Error::from_raw_os_error(n);
        assert_eq!(file_error(&error), error.to_string());
    }
}
