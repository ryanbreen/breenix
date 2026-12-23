//! File references for fuser(1) and lsof(8). Keep the proc link text for
//! display and the object's device/inode for selection, even after unlink.
#![forbid(unsafe_code)]
use bu_proc::Proc;
pub mod net;
use std::{
    collections::HashSet,
    ffi::OsString,
    fs::Metadata,
    os::unix::{
        ffi::OsStringExt,
        fs::{FileTypeExt, MetadataExt},
    },
    path::PathBuf,
};

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
pub struct Id {
    pub device: (u64, u64),
    pub inode: u64,
}
impl Id {
    fn mapped(device: (u64, u64), inode: u64) -> Self {
        // Breenix maps prints 00:<mount> in hex. stat encodes the same
        // mount as the raw dev_t mount + 1, even across a minor rollover.
        let device = match device {
            (0, mount) if mount < u64::MAX => Self::device(mount + 1),
            pair => pair,
        };
        Self { device, inode }
    }
    pub fn of(m: &Metadata) -> Self {
        Self {
            device: Self::device(m.dev()),
            inode: m.ino(),
        }
    }
    fn device(d: u64) -> (u64, u64) {
        // Same dev_t decomposition as userland/stat (major(3), minor(3)).
        (
            ((d >> 8) & 0xfff) | ((d >> 32) & 0xfffff000),
            (d & 0xff) | ((d >> 12) & 0xffffff00),
        )
    }
}
pub struct File {
    pub fd: String,
    pub path: PathBuf,
    pub id: Option<Id>,
    pub rdev: Option<(u64, u64)>,
    pub kind: &'static str,
    pub inode: Option<u64>,
    pub size: Option<u64>,
    pub pos: Option<u64>,
    pub access: u8,
    /// The socket itself, where the descriptor's record holds its addresses.
    socket: Option<net::Socket>,
}
impl File {
    fn new(fd: String, path: PathBuf, meta: Option<Metadata>, access: u8) -> Self {
        let id = meta.as_ref().map(Id::of);
        let raw = path.as_os_str().as_encoded_bytes();
        let kind = if raw.starts_with(b"pipe:[") {
            "FIFO"
        } else if raw.starts_with(b"socket:[") {
            "sock"
        } else if raw.starts_with(b"anon_inode:") {
            "a_inode"
        } else if let Some(m) = &meta {
            let ty = m.file_type();
            if ty.is_dir() {
                "DIR"
            } else if ty.is_char_device() {
                "CHR"
            } else if ty.is_block_device() {
                "BLK"
            } else if ty.is_fifo() {
                "FIFO"
            } else if ty.is_socket() {
                "sock"
            } else {
                "REG"
            }
        } else {
            "unknown"
        };
        let inode = id.map(|v| v.inode).or_else(|| {
            let (_, s) = split(raw, b'[')?;
            number(s.strip_suffix(b"]")?, 10)
        });
        let rdev = meta
            .as_ref()
            .filter(|m| m.file_type().is_char_device() || m.file_type().is_block_device())
            .map(|m| Id::device(m.rdev()));
        let size = meta.filter(|m| m.is_file() || m.is_dir()).map(|m| m.len());
        Self {
            fd,
            path,
            id,
            kind,
            rdev,
            inode,
            size,
            pos: None,
            access,
            socket: None,
        }
    }
    // proc_pid_fdinfo(5) gives octal flags. open(2) defines the two low
    // access bits as read-only (0), write-only (1) or read-write (2).
    fn info(&mut self, bytes: &[u8]) {
        for line in bytes.split(|b| *b == b'\n') {
            let Some((key, value)) = split(line, b':') else {
                continue;
            };
            match key {
                b"pos" => self.pos = number(value, 10),
                b"ino" => {
                    // KB uses zero when the descriptor has no namespace node.
                    if let Some(n) = number(value, 10).filter(|&n| n != 0) {
                        if self.id.is_some_and(|id| id.inode != n) {
                            self.id = None
                        }
                        self.inode = Some(n)
                    }
                }
                b"flags" => {
                    if let Some(flags) = number(value, 8) {
                        // O_PATH has zero access bits but cannot read.
                        if flags & 0x0020_0000 != 0 {
                            continue;
                        }
                        match flags & 3 {
                            0 => self.fd.push('r'),
                            1 => {
                                self.fd.push('w');
                                self.access = b'F'
                            }
                            2 => {
                                self.fd.push('u');
                                self.access = b'F'
                            }
                            _ => (),
                        }
                    }
                }
                _ => (),
            }
        }
    }
}
fn split(s: &[u8], byte: u8) -> Option<(&[u8], &[u8])> {
    let i = s.iter().position(|&b| b == byte)?;
    Some((&s[..i], &s[i + 1..]))
}
fn number(s: &[u8], radix: u32) -> Option<u64> {
    u64::from_str_radix(std::str::from_utf8(s.trim_ascii()).ok()?, radix).ok()
}
/// Preserve path bytes, escaping controls that could change a terminal row.
pub fn escaped(bytes: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_control() {
            result.extend(std::ascii::escape_default(b));
        } else {
            result.push(b);
        }
    }
    result
}
pub fn uid(p: &Proc, pid: u32) -> Option<u32> {
    // proc_pid_status(5), second Uid entry is the effective ID.
    let fields = p.status(pid).ok()?;
    let raw = fields
        .get(b"Uid".as_slice())?
        .split(u8::is_ascii_whitespace)
        .filter(|field| !field.is_empty())
        .nth(1)?;
    number(raw, 10)?.try_into().ok()
}
pub fn user(p: &Proc, id: Option<u32>) -> Vec<u8> {
    id.map(|id| p.user(id).unwrap_or_else(|_| id.to_string().into_bytes()))
        .unwrap_or_else(|| b"?".to_vec())
}
fn denied(fd: &str, link: PathBuf, op: &str, error: std::io::Error) -> File {
    let mut name = link.into_os_string();
    name.push(format!(" ({op}: {error})"));
    File::new(fd.into(), name.into(), None, 0)
}
pub fn files(p: &Proc, pid: u32) -> Vec<File> {
    let dir = p.process(pid);
    let mut files = vec![];
    let mut seen = HashSet::new();
    for (name, fd, access) in [
        ("cwd", "cwd", b'c'),
        ("root", "rtd", b'r'),
        ("exe", "txt", b'e'),
    ] {
        let link = format!("{pid}/{name}");
        match p.read_link(&link) {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                files.push(denied(fd, dir.join(name), "readlink", e));
            }
            Err(_) => (),
            Ok(path) => {
                let file = File::new(fd.into(), path, p.metadata(link).ok(), access);
                if let (b'e', Some(id)) = (access, file.id) {
                    seen.insert(id);
                }
                files.push(file)
            }
        }
    }
    // macOS reports a process's mappings one region per call. A walk of 962
    // processes took 4.8 s of CPU, so there a mapped file is found only as
    // the executable.
    let maps = if p.native() {
        vec![]
    } else {
        p.maps(pid).unwrap_or_default()
    };
    for map in maps {
        let id = if cfg!(target_os = "linux") {
            Id {
                device: map.device,
                inode: map.inode,
            }
        } else {
            Id::mapped(map.device, map.inode)
        };
        if map.inode == 0 || !map.path.starts_with(b"/") || !seen.insert(id) {
            continue;
        }
        let path = PathBuf::from(OsString::from_vec(map.path));
        let mut file = File::new("mem".into(), path, None, b'm');
        file.id = Some(id);
        file.inode = Some(id.inode);
        file.kind = "REG";
        files.push(file)
    }
    let descriptors = match p.open_files(pid) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                files.push(denied("NOFD", dir.join("fd"), "opendir", e));
            }
            return files;
        }
    };
    for (n, open) in descriptors {
        let mut file = File::new(n.to_string(), open.path, open.metadata, b'f');
        if let Some(info) = open.info {
            file.info(&info)
        }
        file.socket = open.internet.map(Into::into);
        files.push(file)
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_device_matches_stat() {
        assert_eq!(Id::mapped((0, 0), 31).device, (0, 1));
        assert_eq!(Id::mapped((0, 0xff), 31).device, (1, 0));
    }

    #[test]
    fn path_handle_keeps_stat_identity_without_read_access() {
        let path = std::env::current_exe().unwrap();
        let meta = path.metadata().unwrap();
        let id = Id::of(&meta);
        let mut file = File::new("7".into(), path, Some(meta), b'f');
        file.info(b"pos:\t0\nflags:\t010000000\nmnt_id:\t0\nino:\t0\n");
        assert_eq!(file.fd, "7");
        assert!(file.id == Some(id));
        assert_eq!(file.inode, Some(id.inode));
    }
}
