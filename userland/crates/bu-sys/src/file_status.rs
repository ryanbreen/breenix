#[cfg(target_os = "breenix")]
use crate::{os, FsStatus};
#[cfg(target_os = "breenix")]
use libbreenix::fs::Statfs;
#[cfg(any(test, target_os = "breenix"))]
use std::collections::HashMap;
#[cfg(target_os = "breenix")]
use std::os::fd::BorrowedFd;
#[cfg(target_os = "breenix")]
use std::sync::OnceLock;
use std::{ffi::OsString, io, os::unix::ffi::OsStringExt};
#[cfg(any(test, target_os = "breenix"))]
use std::{fs, path::Path};

#[cfg(target_os = "breenix")]
pub fn statfs(path: &Path) -> io::Result<FsStatus> {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        #[link_name = "statfs"]
        fn path_statfs(path: *const std::ffi::c_char, buf: *mut Statfs) -> i32;
    }
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut result = Statfs::default();
    // SAFETY: statfs(2) reads the terminated name and writes one C-layout
    // record to the exclusive local. Std does not report filesystem status.
    if unsafe { path_statfs(name.as_ptr(), &mut result) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(os::filesystem(result))
}

#[cfg(target_os = "breenix")]
pub fn fstatfs(fd: BorrowedFd<'_>) -> io::Result<FsStatus> {
    libbreenix::fs::fstatfs(super::descriptor(fd))
        .map(os::filesystem)
        .map_err(super::os_error)
}

pub struct Mount {
    pub source: OsString,
    pub target: OsString,
    pub kind: OsString,
}

// Decode once so an escaped backslash cannot introduce another escape.
fn mount_field(mut value: &[u8]) -> OsString {
    let mut out = Vec::with_capacity(value.len());
    while let Some((&byte, rest)) = value.split_first() {
        let decoded = match value.get(..4) {
            Some(b"\\040") => b' ',
            Some(b"\\011") => b'\t',
            Some(b"\\012") => b'\n',
            Some(b"\\134") => b'\\',
            _ => {
                out.push(byte);
                value = rest;
                continue;
            }
        };
        out.push(decoded);
        value = &value[4..];
    }
    OsString::from_vec(out)
}

#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub fn mounts() -> io::Result<Vec<Mount>> {
    Mount::parse(&std::fs::read("/proc/mounts")?)
}

impl Mount {
    /// Parse proc-style mount records without interpreting path bytes as text.
    pub fn parse(data: &[u8]) -> io::Result<Vec<Mount>> {
        data.split(|&b| b == b'\n')
            .filter(|s| !s.is_empty())
            .map(|line| {
                #[cfg(target_os = "breenix")]
                let separator = u8::is_ascii_whitespace;
                // fstab(5) separates fields with spaces and tabs. A form
                // feed can be a literal byte in the mount point.
                #[cfg(not(target_os = "breenix"))]
                let separator = |b: &u8| matches!(*b, b' ' | b'\t');
                let mut fields = line.split(separator).filter(|s| !s.is_empty());
                let mut field = || {
                    fields.next().map(mount_field).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "incomplete mount record")
                    })
                };
                Ok(Mount {
                    source: field()?,
                    target: field()?,
                    kind: field()?,
                })
            })
            .collect()
    }
}

// Display lookup is not login validation. Keep names as bytes while
// requiring a complete record and a numeric ID in the expected field.
#[cfg(any(test, target_os = "breenix"))]
enum Table {
    Users,
    Groups,
}

#[cfg(any(test, target_os = "breenix"))]
impl Table {
    fn entry<'a>(&self, line: &'a [u8]) -> Option<(u32, &'a [u8])> {
        use super::identity::parse::id;
        if line.iter().any(u8::is_ascii_control) {
            return None;
        }
        let mut fields = line.split(|&b| b == b':');
        let name = fields.next()?;
        fields.next()?; // Password data is irrelevant to display names.
        if name.is_empty() {
            return None;
        }
        let number = id(fields.next()?)?;
        match self {
            Self::Users => {
                id(fields.next()?)?;
                fields.next()?;
                fields.next()?;
                fields.next()?;
            }
            Self::Groups => {
                fields.next()?;
            }
        }
        fields.next().is_none().then_some((number, name))
    }
}

// Read each account table once per command even for a long directory listing.
#[cfg(any(test, target_os = "breenix"))]
fn account_names(path: impl AsRef<Path>, table: Table) -> HashMap<u32, OsString> {
    let mut names = HashMap::new();
    if let Ok(data) = fs::read(path) {
        for line in data.split(|&b| b == b'\n') {
            if let Some((id, name)) = table.entry(line.strip_suffix(b"\r").unwrap_or(line)) {
                names
                    .entry(id)
                    .or_insert_with(|| OsString::from_vec(name.to_vec()));
            }
        }
    }
    names
}

#[cfg(target_os = "breenix")]
pub fn owner_name(uid: u32) -> Option<OsString> {
    static USERS: OnceLock<HashMap<u32, OsString>> = OnceLock::new();
    USERS
        .get_or_init(|| account_names("/etc/passwd", Table::Users))
        .get(&uid)
        .cloned()
}

#[cfg(target_os = "breenix")]
pub fn group_name(gid: u32) -> Option<OsString> {
    static GROUPS: OnceLock<HashMap<u32, OsString>> = OnceLock::new();
    GROUPS
        .get_or_init(|| account_names("/etc/group", Table::Groups))
        .get(&gid)
        .cloned()
}

#[test]
fn account_bytes_do_not_discard_the_table() {
    use std::os::unix::ffi::OsStrExt;
    let path = std::env::temp_dir().join(format!("bu-accounts-{}", std::process::id()));
    let mut file = fs::File::create_new(&path).unwrap();
    std::io::Write::write_all(&mut file, b"a\xff:x:42:1::/:/\nb:x:43:1::/:/\n").unwrap();
    let names = account_names(&path, Table::Users);
    fs::remove_file(path).unwrap();
    assert_eq!(names[&42].as_bytes(), b"a\xff");
    assert_eq!(names[&43].as_bytes(), b"b");
}

#[test]
fn display_names_do_not_require_login_credentials() {
    assert_eq!(
        Table::Users.entry(b"n\xff:*:12:5::relative:"),
        Some((12, &b"n\xff"[..]))
    );
    assert_eq!(Table::Groups.entry(b"g\xe9::5:"), Some((5, &b"g\xe9"[..])));
}
