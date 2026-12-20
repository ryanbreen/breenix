//! The command search path of an interactive bsh.
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// `path` with the user's own `~/bin` at its end, when that is a change. The directory goes
/// last so that a program there does not replace the system's of that name.
pub fn with_user_bin(path: &OsStr, home: &Path) -> Option<OsString> {
    let bin = home.join("bin");
    if !home.is_absolute() || !bin.is_dir() { return None; }
    let mut directories: Vec<PathBuf> = std::env::split_paths(path).collect();
    if directories.contains(&bin) { return None; }
    directories.push(bin);
    std::env::join_paths(directories).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn user_bin_goes_last_once_and_only_if_it_exists() {
        let home = std::env::temp_dir().join(format!("bsh-path-{}", std::process::id()));
        let system = OsStr::new("/usr/bin:/bin");
        std::fs::create_dir(&home).unwrap();
        assert_eq!(with_user_bin(system, &home), None);
        std::fs::create_dir(home.join("bin")).unwrap();
        let path = with_user_bin(system, &home).unwrap();
        assert_eq!(path, OsString::from(format!("/usr/bin:/bin:{}/bin", home.display())));
        assert_eq!(with_user_bin(&path, &home), None);
        assert_eq!(with_user_bin(system, Path::new("")), None);
        std::fs::remove_dir_all(&home).unwrap();
    }
}
