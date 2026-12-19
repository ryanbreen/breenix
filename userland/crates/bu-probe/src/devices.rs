//! Byte-oriented enumeration from /proc/partitions and bounded sysfs attributes.
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};
pub struct Device {
    pub major: u32,
    pub minor: u32,
    pub bytes: u64,
    pub name: OsString,
}
impl Device {
    pub fn path(&self, root: &Path) -> PathBuf {
        root.join("dev").join(&self.name)
    }
}
pub fn read(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut v = Vec::new();
    let limit = limit.min(1024 * 1024);
    File::open(path)?.take(limit + 1).read_to_end(&mut v)?;
    if v.len() as u64 > limit {
        return Err(io::Error::other("oversized device record"));
    }
    Ok(v)
}
pub fn number(bytes: &[u8]) -> io::Result<u64> {
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .ok_or_else(|| io::Error::other("invalid device number"))
}
pub fn list(root: &Path) -> io::Result<Vec<Device>> {
    let data = read(&root.join("proc/partitions"), 1024 * 1024)?;
    let mut items = Vec::new();
    for line in data.split(|&b| b == b'\n') {
        let mut fields = line
            .split(u8::is_ascii_whitespace)
            .filter(|v| !v.is_empty());
        let Some(first) = fields.next() else { continue };
        if first == b"major" {
            continue;
        }
        let bad = || io::Error::other("invalid or oversized partition table");
        let major = number(first)?.try_into().map_err(|_| bad())?;
        let minor = number(fields.next().ok_or_else(bad)?)?
            .try_into()
            .map_err(|_| bad())?;
        let bytes = number(fields.next().ok_or_else(bad)?)?
            .checked_mul(1024)
            .ok_or_else(bad)?;
        let name = fields.next().ok_or_else(bad)?;
        if items.len() >= 4096
            || name.len() > 255
            || name.contains(&b'/')
            || matches!(name, b"." | b"..")
            || fields.next().is_some()
        {
            return Err(bad());
        }
        items.push(Device {
            major,
            minor,
            bytes,
            name: OsStr::from_bytes(name).to_owned(),
        });
    }
    Ok(items)
}
pub fn resolve(root: &Path, tag: &OsStr) -> io::Result<Option<PathBuf>> {
    let b = tag.as_bytes();
    let (uuid, key) = if let Some(k) = b.strip_prefix(b"UUID=") {
        (true, k)
    } else if let Some(k) = b.strip_prefix(b"LABEL=") {
        (false, k)
    } else {
        return Ok(None);
    };
    if key.is_empty() {
        return Ok(None);
    }
    for dev in list(root)? {
        let Ok(mut f) = File::open(dev.path(root)) else {
            continue;
        };
        let Ok(sigs) = super::probe(&mut f) else {
            continue;
        };
        if sigs.iter().any(|s| {
            !s.partition
                && if uuid {
                    s.uuid.as_bytes().eq_ignore_ascii_case(key)
                } else {
                    s.label == key
                }
        }) {
            return Ok(Some(dev.path(Path::new("/"))));
        }
    }
    Ok(None)
}
