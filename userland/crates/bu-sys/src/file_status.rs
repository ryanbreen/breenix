pub use libbreenix::fs::Statfs;
use std::{collections::HashMap, fs, io, os::fd::BorrowedFd, path::Path, sync::OnceLock};

pub fn statfs(path: &Path) -> io::Result<Statfs> {
    use std::os::unix::ffi::OsStrExt;
    extern "C" {
        #[link_name = "statfs"]
        fn path_statfs(path: *const std::ffi::c_char, buf: *mut Statfs) -> i32;
    }
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut result = Statfs::default();
    // SAFETY: name is terminated and the writable C-layout result lives through the call.
    if unsafe { path_statfs(name.as_ptr(), &mut result) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(result)
}

pub fn fstatfs(fd: BorrowedFd<'_>) -> io::Result<Statfs> {
    libbreenix::fs::fstatfs(super::descriptor(fd))
        .map_err(|libbreenix::error::Error::Os(errno)| io::Error::from_raw_os_error(errno as i32))
}

pub struct Mount {
    pub source: String,
    pub target: String,
    pub kind: String,
}

/// Decode the separators escaped in the procfs mount table. Decode backslash
/// last, so a literal backslash followed by digits stays literal.
fn mount_field(value: &str) -> String {
    value
        .replace("\\040", " ")
        .replace("\\011", "\t")
        .replace("\\012", "\n")
        .replace("\\134", "\\")
}

pub fn mounts() -> io::Result<Vec<Mount>> {
    fs::read_to_string("/proc/mounts")?
        .lines()
        .map(|line| {
            let mut fields = line.split_ascii_whitespace();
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

// Read each account table once per command even for a long directory listing.
fn account_names(
    path: &str,
    parse: impl Fn(&[u8]) -> Option<(u32, &[u8])>,
) -> HashMap<u32, String> {
    let mut names = HashMap::new();
    if let Ok(data) = fs::read_to_string(path) {
        for line in data.lines() {
            if let Some((id, name)) = parse(line.as_bytes()) {
                names
                    .entry(id)
                    .or_insert_with(|| String::from_utf8_lossy(name).into_owned());
            }
        }
    }
    names
}

pub fn owner_name(uid: u32) -> Option<String> {
    static USERS: OnceLock<HashMap<u32, String>> = OnceLock::new();
    USERS
        .get_or_init(|| {
            account_names("/etc/passwd", |line| {
                super::accounts::parse::Passwd::parse(line).map(|p| (p.uid, p.fields[0]))
            })
        })
        .get(&uid)
        .cloned()
}

pub fn group_name(gid: u32) -> Option<String> {
    static GROUPS: OnceLock<HashMap<u32, String>> = OnceLock::new();
    GROUPS
        .get_or_init(|| {
            account_names("/etc/group", |line| {
                super::accounts::parse::Group::parse(line).map(|g| (g.gid, g.fields[0]))
            })
        })
        .get(&gid)
        .cloned()
}

/// File kind and rwx triads, including set-ID and sticky bits.
pub fn mode_string(mode: u32) -> String {
    let mut result = String::with_capacity(10);
    result.push(match mode & 0o170000 {
        0o010000 => 'p',
        0o020000 => 'c',
        0o040000 => 'd',
        0o060000 => 'b',
        0o100000 => '-',
        0o120000 => 'l',
        0o140000 => 's',
        _ => '?',
    });
    for (shift, special, letter) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let triad = mode >> shift;
        result.push(if triad & 4 != 0 { 'r' } else { '-' });
        result.push(if triad & 2 != 0 { 'w' } else { '-' });
        result.push(match (triad & 1 != 0, mode & special != 0) {
            (true, true) => letter,
            (false, true) => letter.to_ascii_uppercase(),
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    result
}
