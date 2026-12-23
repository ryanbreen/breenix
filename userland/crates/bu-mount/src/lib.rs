//! fstab(5), proc_pid_mountinfo(5), and the six-column /proc/mounts fallback.
#![forbid(unsafe_code)]
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::Path,
};
pub mod columns;
pub struct Mount {
    pub id: Option<u64>,
    pub parent: Option<u64>,
    pub device: Option<(u64, u64)>,
    pub root: OsString,
    pub source: OsString,
    pub target: OsString,
    pub kind: OsString,
    pub options: OsString,
    pub vfs: OsString,
    pub super_options: OsString,
    pub propagation: &'static str,
    pub pass: u32,
}
/// Decode the octal escapes that fstab(5) and the kernel's tables write for
/// white space and backslashes.
pub fn unescape(field: &[u8]) -> OsString {
    self::field(field)
}
fn field(mut s: &[u8]) -> OsString {
    let mut b = Vec::new();
    while let Some((&first, rest)) = s.split_first() {
        if let [b'\\', a @ b'0'..=b'3', m @ b'0'..=b'7', z @ b'0'..=b'7', tail @ ..] = s {
            b.push((a - b'0') * 64 + (m - b'0') * 8 + (z - b'0'));
            s = tail;
        } else {
            b.push(first);
            s = rest;
        }
    }
    OsString::from_vec(b)
}
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid or oversized mount table",
    )
}
fn number(n: &[u8]) -> io::Result<u64> {
    std::str::from_utf8(n)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)
}
pub fn parse(data: &[u8], info: bool) -> io::Result<Vec<Mount>> {
    parse_rows(data, info, None)
}
/// `ignored` is there for an fstab file, and gets the number of each line that
/// does not parse.
fn parse_rows(
    data: &[u8],
    info: bool,
    mut ignored: Option<&mut dyn FnMut(usize)>,
) -> io::Result<Vec<Mount>> {
    if data.len() > LIMIT as usize {
        return Err(invalid());
    }
    let mut out = Vec::new();
    for (index, line) in data.split(|&c| c == 10).enumerate() {
        let mut f: Vec<_> = line
            .split(u8::is_ascii_whitespace)
            .filter(|s| !s.is_empty())
            .take_while(|s| info || !s.starts_with(b"#"))
            .take(1025)
            .collect();
        if f.is_empty() {
            continue;
        }
        if let Some(ignored) = &mut ignored {
            if f.len() == 3 {
                f.push(b"defaults");
            }
            if f.len() < 4
                || f.iter()
                    .skip(4)
                    .take(2)
                    .any(|s| number(s).ok().and_then(|n| u32::try_from(n).ok()).is_none())
            {
                ignored(index + 1);
                continue;
            }
        }
        if out.len() == 16384 || f.len() < 4 || f.len() > 1024 {
            return Err(invalid());
        }
        let row = if info {
            let sep = f.iter().position(|&s| s == b"-").ok_or_else(invalid)?;
            if sep < 6 || f.len() < sep + 4 {
                return Err(invalid());
            }
            let mut dev = f[2].split(|&b| b == b':');
            let major = number(dev.next().ok_or_else(invalid)?)?;
            let minor = number(dev.next().ok_or_else(invalid)?)?;
            if dev.next().is_some() {
                return Err(invalid());
            }
            let tags = &f[6..sep];
            let propagation = match (
                tags.iter().any(|t| t.starts_with(b"shared:")),
                tags.iter().any(|t| t.starts_with(b"master:")),
            ) {
                (true, true) => "shared,slave",
                (true, false) => "shared",
                (false, true) => "private,slave",
                _ if tags.contains(&&b"unbindable"[..]) => "private,unbindable",
                _ => "private",
            };
            let mut options = f[5].to_vec();
            for opt in f[sep + 3].split(|&b| b == b',') {
                match opt {
                    b"ro" if options.starts_with(b"rw") => options[1] = b'o',
                    b"rw" | b"ro" | b"" => (),
                    _ => {
                        options.push(b',');
                        options.extend_from_slice(opt);
                    }
                }
            }
            Mount {
                id: Some(number(f[0])?),
                parent: Some(number(f[1])?),
                device: Some((major, minor)),
                root: field(f[3]),
                target: field(f[4]),
                options: field(&options),
                vfs: field(f[5]),
                super_options: field(f[sep + 3]),
                propagation,
                kind: field(f[sep + 1]),
                source: field(f[sep + 2]),
                pass: 0,
            }
        } else {
            Mount {
                id: None,
                parent: None,
                device: None,
                root: "/".into(),
                source: field(f[0]),
                target: field(f[1]),
                kind: field(f[2]),
                options: field(f[3]),
                vfs: field(f[3]),
                super_options: OsString::new(),
                propagation: "",
                pass: f
                    .get(5)
                    .map(|s| number(s))
                    .transpose()?
                    .unwrap_or(0)
                    .try_into()
                    .map_err(|_| invalid())?,
            }
        };
        out.push(row);
    }
    Ok(out)
}
const LIMIT: u64 = 1024 * 1024;
pub fn read_fstab(path: &OsStr) -> io::Result<Vec<Mount>> {
    read_fstab_with(path, &mut |line| {
        eprintln!("mount: parse error at line {line} -- ignored")
    })
}
/// `read_fstab` for a command that reports the lines that do not parse itself.
pub fn read_fstab_with(path: &OsStr, ignored: &mut dyn FnMut(usize)) -> io::Result<Vec<Mount>> {
    let mut data = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut data)?;
    parse_rows(&data, false, Some(ignored))
}
pub fn read(path: &OsStr, info: bool) -> io::Result<Vec<Mount>> {
    let mut data = Vec::new();
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut data)?;
    parse(&data, info)
}
#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub fn mounts() -> io::Result<Vec<Mount>> {
    match read(OsStr::new("/proc/self/mountinfo"), true) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => read(OsStr::new("/proc/mounts"), false),
        other => other,
    }
}
/// macOS and FreeBSD list mounts through getmntinfo(3), which gives each
/// one's source, target, and type. The fields it does not give stay empty,
/// the root within the mounted file system included.
#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
pub fn mounts() -> io::Result<Vec<Mount>> {
    Ok(bu_sys::mounts()?
        .into_iter()
        .map(|m| Mount {
            id: None,
            parent: None,
            device: None,
            root: OsString::new(),
            source: m.source,
            target: m.target,
            kind: m.kind,
            options: OsString::new(),
            vfs: OsString::new(),
            super_options: OsString::new(),
            propagation: "",
            pass: 0,
        })
        .collect())
}
/// Children before parents, including stacked mounts. Without IDs use path components.
pub fn descendants(rows: &[Mount], base: usize) -> Vec<usize> {
    if rows[base].id.is_none() {
        let mut order: Vec<_> = (0..rows.len())
            .rev()
            .filter(|&i| Path::new(&rows[i].target).starts_with(&rows[base].target))
            .collect();
        order.sort_by_key(|&i| std::cmp::Reverse(rows[i].target.len()));
        return order;
    }
    let mut children = std::collections::HashMap::<u64, Vec<usize>>::new();
    for (i, r) in rows.iter().enumerate() {
        if let Some(p) = r.parent {
            children.entry(p).or_default().push(i)
        }
    }
    let mut seen = vec![false; rows.len()];
    let mut stack = vec![base];
    let mut out = Vec::new();
    while let Some(i) = stack.pop() {
        if std::mem::replace(&mut seen[i], true) {
            continue;
        }
        out.push(i);
        if let Some(list) = rows[i].id.and_then(|id| children.get(&id)) {
            stack.extend(list)
        }
    }
    out.reverse();
    out
}
pub fn matches(list: &OsStr, kind: &OsStr) -> bool {
    let s = list.as_bytes();
    let exclude = s.starts_with(b"no") || s.starts_with(b"!");
    s.split(|&b| b == b',').any(|p| {
        if exclude {
            p.strip_prefix(b"no")
                .or_else(|| p.strip_prefix(b"!"))
                .unwrap_or(p)
                == kind.as_bytes()
        } else {
            p == kind.as_bytes()
        }
    }) != exclude
}
pub fn device(dev: u64) -> (u64, u64) {
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    {
        (bu_sys::device::major(dev), bu_sys::device::minor(dev))
    }
    #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
    {
        (
            ((dev >> 8) & 0xfff) | ((dev >> 32) & 0xfffff000),
            (dev & 255) | ((dev >> 12) & 0xffffff00),
        )
    }
}
pub fn mounted(path: &Path) -> io::Result<Option<(u64, u64)>> {
    let meta = fs::metadata(path)?;
    let dev = device(meta.dev());
    let full = fs::canonicalize(path)?;
    if let Ok(rows) = mounts() {
        return Ok(rows
            .iter()
            .rev()
            .find(|m| Path::new(&m.target) == full)
            .map(|m| m.device.unwrap_or(dev)));
    }
    if !meta.is_dir() {
        return Ok(None);
    }
    let parent = fs::metadata(full.join(".."))?;
    Ok((meta.dev() != parent.dev() || meta.ino() == parent.ino()).then_some(dev))
}
