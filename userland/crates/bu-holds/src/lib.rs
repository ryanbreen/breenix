//! File references for fuser(1) and lsof(8). Keep the proc link text for
//! display and the object's device/inode for selection, even after unlink.
use bu_proc::Proc;
use std::{
    collections::HashSet,
    ffi::OsString,
    fs::{self, Metadata},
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
    pub fn of(m: &Metadata) -> Self {
        // Same dev_t decomposition as userland/stat (major(3), minor(3)).
        let d = m.dev();
        Self {
            device: (
                ((d >> 8) & 0xfff) | ((d >> 32) & 0xfffff000),
                (d & 0xff) | ((d >> 12) & 0xffffff00),
            ),
            inode: m.ino(),
        }
    }
}
pub struct File {
    pub fd: String,
    pub path: PathBuf,
    pub id: Option<Id>,
    pub kind: &'static str,
    pub inode: Option<u64>,
    pub size: Option<u64>,
    pub pos: Option<u64>,
    pub access: u8,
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
        let size = meta.filter(|m| m.is_file() || m.is_dir()).map(|m| m.len());
        Self {
            fd,
            path,
            id,
            kind,
            inode,
            size,
            pos: None,
            access,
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
                    if let Some(n) = number(value, 10) {
                        if self.id.is_some_and(|id| id.inode != n) {
                            self.id = None
                        }
                        self.inode = Some(n)
                    }
                }
                b"flags" => {
                    if let Some(flags) = number(value, 8) {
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
pub fn uid(p: &Proc, pid: u32) -> Option<u32> {
    // proc_pid_status(5), first Uid entry is the real ID.
    let fields = p.status(pid).ok()?;
    let raw = fields
        .get(b"Uid".as_slice())?
        .split(u8::is_ascii_whitespace)
        .next()?;
    number(raw, 10)?.try_into().ok()
}
pub fn user(p: &Proc, id: Option<u32>) -> Vec<u8> {
    id.map(|id| p.user(id).unwrap_or_else(|_| id.to_string().into_bytes()))
        .unwrap_or_else(|| b"?".to_vec())
}
pub fn files(p: &Proc, pid: u32) -> Vec<File> {
    let dir = p.process(pid);
    let mut files = vec![];
    let mut seen = HashSet::new();
    for (link, fd, access) in [
        ("cwd", "cwd", b'c'),
        ("root", "rtd", b'r'),
        ("exe", "txt", b'e'),
    ] {
        let link = dir.join(link);
        if let Ok(path) = fs::read_link(&link) {
            let file = File::new(fd.into(), path, fs::metadata(link).ok(), access);
            if let (b'e', Some(id)) = (access, file.id) {
                seen.insert(id);
            }
            files.push(file)
        }
    }
    for map in p.maps(pid).unwrap_or_default() {
        let id = Id {
            device: map.device,
            inode: map.inode,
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
    for (n, path) in p.fd(pid).unwrap_or_default() {
        let meta = fs::metadata(dir.join(format!("fd/{n}"))).ok();
        let mut file = File::new(n.to_string(), path, meta, b'f');
        if let Ok(info) = fs::read(dir.join(format!("fdinfo/{n}"))) {
            file.info(&info)
        }
        files.push(file)
    }
    files
}
