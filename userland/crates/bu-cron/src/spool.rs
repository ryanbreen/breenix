//! A private directory with a single writer interface. Installed tables
//! belong to the administrator. No component comes from a user's HOME.
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
};
pub const ROOT: &str = "/var/spool/cron/crontabs";
pub const LIMIT: u64 = 1024 * 1024;
pub fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
pub fn directory(path: &Path, owner: u32) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != owner || meta.mode() & 0o077 != 0 {
        return Err(denied());
    }
    Ok(())
}
pub fn account(wanted: Option<&OsStr>, uid: u32) -> io::Result<(PathBuf, u32)> {
    use bu_sys::identity::parse::Passwd;
    for line in fs::read("/etc/passwd")?.split(|&b| b == b'\n') {
        if let Some(p) = Passwd::parse(line) {
            let name = OsStr::from_bytes(p.fields[0]);
            if wanted.map_or(p.uid == uid, |n| n == name) {
                return Ok((Path::new(ROOT).join(name), p.uid));
            }
        }
    }
    Err(denied())
}
pub fn read(path: &Path, owner: u32) -> io::Result<Vec<u8>> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags((bu_sys::OpenFlags::NOFOLLOW | bu_sys::OpenFlags::NONBLOCK) as i32)
        .open(path)?;
    let m = f.metadata()?;
    if !m.is_file() || m.uid() != owner || m.nlink() != 1 || m.mode() & 0o177 != 0 {
        return Err(denied());
    }
    bounded(f)
}
pub fn bounded(input: impl Read) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    input.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.len() as u64 > LIMIT {
        return Err(io::Error::other("crontab too large"));
    }
    Ok(data)
}
