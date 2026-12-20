//! RFC 959 §4.1.3 and RFC 3659 §7. Only LIST and NLST expand names.
//! Match native path components without invoking a shell.
use super::{facts, path, timestamp};
use std::{
    ffi::OsStr,
    fs,
    io::{self, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};

fn show(entry: &Path, name: &[u8], verb: &[u8], out: &mut impl Write) -> io::Result<()> {
    if name.iter().any(|&b| matches!(b, 10 | 13)) {
        return Ok(());
    }
    if verb == b"MLSD" {
        return facts(&fs::metadata(entry)?, name, out);
    }
    if verb != b"NLST" {
        let m = fs::symlink_metadata(entry)?;
        write!(
            out,
            "{} {} {} {} {} {} ",
            bu_sys::mode_string(m.mode()),
            m.nlink(),
            m.uid(),
            m.gid(),
            m.len(),
            timestamp(&m, "%b %e %H:%M")?
        )?;
    }
    out.write_all(name)?;
    out.write_all(b"\r\n")
}

pub(super) fn directory(dir: fs::ReadDir, verb: &[u8], mut out: impl Write) -> io::Result<()> {
    for item in dir {
        let item = item?;
        show(&item.path(), item.file_name().as_bytes(), verb, &mut out)?;
    }
    Ok(())
}

pub(super) fn list(file: &Path, home: &Path, verb: &[u8], mut out: impl Write) -> io::Result<()> {
    if verb == b"MLSD" {
        return directory(fs::read_dir(file)?, verb, out);
    }
    let mut arg = file.as_os_str().as_bytes();
    // Prefer a literal pathname, even if it looks like a flag or a pattern.
    while arg.starts_with(b"-") && !file_exists(path(arg))? {
        let mut fields = arg.splitn(2, |&b| b == b' ');
        let flag = fields.next().unwrap();
        if flag == b"-" {
            break;
        }
        arg = fields.next().unwrap_or_default();
        while let Some(tail) = arg.strip_prefix(b" ") {
            arg = tail
        }
        if arg.is_empty() {
            arg = b"."
        }
        if flag == b"--" {
            break;
        }
    }
    let mut found = false;
    // Charge intermediate paths and brace alternatives against one budget.
    // Direct directory listings and final wildcard matches stream to the peer.
    let mut pending = vec![arg.to_vec()];
    let mut budget = 4096usize;
    while let Some(name) = pending.pop() {
        let literal = path(&name);
        if file_exists(literal)? {
            if literal.is_dir() {
                directory(fs::read_dir(literal)?, verb, &mut out)?
            } else {
                show(literal, &name, verb, &mut out)?
            }
            found = true;
            continue;
        }
        if let Some((start, end)) = braces(&name) {
            for alt in name[start + 1..end].split(|&b| b == b',') {
                charge(&mut budget)?;
                pending.push([&name[..start], alt, &name[end + 1..]].concat());
            }
            continue;
        }
        let mut parents = vec![];
        let tail = if name == b"~" || name.starts_with(b"~/") {
            parents.push(home.to_owned());
            &name[1..]
        } else {
            parents.push(
                if name.starts_with(b"/") {
                    Path::new("/")
                } else {
                    Path::new("")
                }
                .to_owned(),
            );
            &name[..]
        };
        let mut parts = tail
            .split(|&b| b == b'/')
            .filter(|s| !s.is_empty())
            .peekable();
        if parts.peek().is_none() {
            directory(fs::read_dir(&parents[0])?, verb, &mut out)?;
            found = true;
        }
        while let Some(part) = parts.next() {
            let last = parts.peek().is_none();
            let pattern = OsStr::from_bytes(part);
            let mut next = Vec::new();
            for parent in parents {
                let mut visit = |child: std::path::PathBuf| -> io::Result<()> {
                    if last {
                        show(&child, child.as_os_str().as_bytes(), verb, &mut out)?;
                        found = true;
                    } else if child.is_dir() {
                        charge(&mut budget)?;
                        next.push(child);
                    }
                    Ok(())
                };
                if part.iter().any(|b| b"*?[".contains(b)) {
                    let dir = if parent.as_os_str().is_empty() {
                        Path::new(".")
                    } else {
                        &parent
                    };
                    let entries = match fs::read_dir(dir) {
                        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => continue,
                        result => result?,
                    };
                    for item in entries {
                        let base = item?.file_name();
                        if base.as_bytes().starts_with(b".") && !part.starts_with(b".") {
                            continue;
                        }
                        if bu_walk::matches(pattern, &base) {
                            visit(parent.join(base))?
                        }
                    }
                } else {
                    let child = parent.join(pattern);
                    match file_exists(&child) {
                        Ok(true) => visit(child)?,
                        Ok(false) => (),
                        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => continue,
                        Err(e) => return Err(e),
                    }
                }
            }
            parents = next;
            if parents.is_empty() {
                break;
            }
        }
    }
    if !found {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(())
}

#[test]
fn wildcard_crosses_private_directory() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::env::temp_dir().join(format!("glob-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    for dir in ["a", "b", "c"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    for file in ["a/d.txt", "c/d.txt"] {
        fs::write(root.join(file), []).unwrap();
    }
    fs::set_permissions(root.join("b"), fs::Permissions::from_mode(0o000)).unwrap();
    let results = ["*/d.txt", "*/*.txt"].map(|pattern| {
        let mut out = Vec::new();
        list(&root.join(pattern), &root, b"NLST", &mut out).map(|()| out)
    });
    fs::set_permissions(root.join("b"), fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_dir_all(&root).unwrap();
    for result in results {
        let out = result.unwrap();
        for name in [b"a/d.txt\r\n", b"c/d.txt\r\n"] {
            assert!(out.windows(name.len()).any(|w| w == name));
        }
    }
}

fn file_exists(file: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(file) {
        Ok(_) => Ok(true),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

fn charge(budget: &mut usize) -> io::Result<()> {
    *budget = budget.checked_sub(1).ok_or(io::ErrorKind::InvalidInput)?;
    Ok(())
}

fn braces(arg: &[u8]) -> Option<(usize, usize)> {
    let mut start = None;
    for (i, b) in arg.iter().enumerate() {
        match b {
            b'{' => start = Some(i),
            b'}' => {
                if let Some(j) = start.take() {
                    if arg[j + 1..i].contains(&b',') {
                        return Some((j, i));
                    }
                }
            }
            _ => (),
        }
    }
    None
}
