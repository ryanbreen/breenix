//! GNU tar 1.35 §4.4.2. Check collisions at the destination, including
//! symbolic links queued for publication after the last data write.
use super::*;
use policy::failed;

pub(super) enum Action {
    Skip,
    Create,
    Reuse(File),
}

pub(super) fn message(name: &[u8], reason: &str) -> io::Error {
    let mut err = io::stderr().lock();
    let _ = err.write_all(&[b"tar: ", name].concat());
    let _ = writeln!(err, ": {reason}");
    failed()
}

struct Old {
    kind: u32,
    time: (i64, i64),
}

fn inspect(dir: &File, name: &CStr) -> Result<Old> {
    #[cfg(target_os = "breenix")]
    {
        let m = bu_sys::Entry {
            parent: Some(dir),
            name: path(name.to_bytes()),
        }
        .status()?;
        Ok(Old {
            kind: m.st_mode & TYPE,
            time: (m.st_mtime, m.st_mtime_nsec),
        })
    }
    #[cfg(not(target_os = "breenix"))]
    {
        let m = open(dir, name, INSPECT)?.metadata()?;
        Ok(Old {
            kind: m.mode() & TYPE,
            time: (m.mtime(), m.mtime_nsec()),
        })
    }
}

fn overwrite(dir: &File, leaf: &CStr) -> Result<Option<File>> {
    // openat(2), O_WRONLY | O_NOFOLLOW | O_NONBLOCK in the Darwin
    // and Breenix ABIs. Never request truncation until after fstat.
    #[cfg(target_os = "macos")]
    let flags = 1 | 0x100 | 4;
    #[cfg(not(target_os = "macos"))]
    let flags = 1 | (bu_sys::OpenFlags::NOFOLLOW | bu_sys::OpenFlags::NONBLOCK) as i32;
    let file = open(dir, leaf, flags)?;
    let m = file.metadata()?;
    // Another link can point outside the destination. Replace this name
    // exclusively instead of modifying the shared inode.
    if !m.is_file() || m.nlink() != 1 {
        return Ok(None);
    }
    file.set_len(0)?;
    Ok(Some(file))
}

impl Root {
    pub(super) fn prepare(
        &mut self,
        o: &Options,
        e: &Entry,
        dir: &File,
        leaf: &CStr,
    ) -> Result<Action> {
        let p = &o.extraction;
        let old = if let Some(link) = self.symlinks.get(&e.name) {
            Old {
                kind: SYM,
                time: link.attr.time.unwrap_or((i64::MAX, 0)),
            }
        } else {
            match inspect(dir, leaf) {
                Ok(m) => m,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Action::Create),
                Err(err) => return Err(err),
            }
        };
        let is_dir = old.kind == DIR;
        let unlink_first = p.choice == Some("unlink-first") || p.recursive && p.choice.is_none();
        if e.kind() == DIR && is_dir && !unlink_first {
            return Ok(match p.choice {
                Some("no-overwrite-dir" | "keep-old-files" | "skip-old-files") => Action::Skip,
                _ => Action::Create,
            });
        }
        if !is_dir && !self.symlinks.contains_key(&e.name) && o.backup.save(dir, leaf)? {
            return Ok(Action::Create);
        }
        match p.choice {
            Some("keep-old-files") if e.kind() == DIR && old.kind == FILE => {
                return Ok(Action::Skip);
            }
            Some("keep-old-files") => return Err(message(&e.name, "Cannot open: File exists")),
            Some("skip-old-files") => {
                if o.warn("existing-file", false) {
                    io::stderr().write_all(
                        &[b"tar: ", &e.name[..], b": skipping existing file\n"].concat(),
                    )?;
                }
                return Ok(Action::Skip);
            }
            Some("keep-newer-files") if !is_dir && old.time >= e.mtime => {
                if !o.warn("ignore-newer", true) {
                    return Ok(Action::Skip);
                }
                io::stderr().write_all(
                    &[
                        "tar: Current ‘".as_bytes(),
                        &e.name,
                        "’ is newer or same age\n".as_bytes(),
                    ]
                    .concat(),
                )?;
                return Ok(Action::Skip);
            }
            Some("overwrite") if is_dir && e.kind() == FILE && !e.hard => {
                return Err(message(&e.name, "Cannot open: Is a directory"));
            }
            Some("overwrite") if old.kind == FILE && e.kind() == FILE && !e.hard => {
                if let Some(file) = overwrite(dir, leaf)? {
                    return Ok(Action::Reuse(file));
                }
            }
            _ => {}
        }
        let mut prefix = e.name.clone();
        prefix.push(b'/');
        if is_dir && p.recursive {
            clear(dir, leaf, 0)?;
        } else if is_dir
            && self
                .symlinks
                .range(prefix.clone()..)
                .next()
                .is_some_and(|(k, _)| k.starts_with(&prefix))
        {
            return Err(message(&e.name, "Cannot open: File exists"));
        }
        if let Err(err) = unlink(dir, leaf, true) {
            return Err(if err.kind() == io::ErrorKind::DirectoryNotEmpty {
                message(
                    &e.name,
                    if unlink_first {
                        "Cannot unlink: Directory not empty"
                    } else {
                        "Cannot open: File exists"
                    },
                )
            } else {
                message(
                    &e.name,
                    &format!("Cannot unlink: {}", bu_diag::file_error(&err)),
                )
            });
        }
        if is_dir && p.recursive {
            // Forget only the removed subtree, including deferred leaves.
            while let Some((key, _)) = self.symlinks.range(prefix.clone()..).next() {
                if !key.starts_with(&prefix) {
                    break;
                }
                self.symlinks.remove(&key.clone());
            }
            while let Some((key, _)) = self.dirs.range(prefix.clone()..).next() {
                if !key.starts_with(&prefix) {
                    break;
                }
                self.dirs.remove(&key.clone());
            }
            while let Some(key) = self.files.range(prefix.clone()..).next() {
                if !key.starts_with(&prefix) {
                    break;
                }
                self.files.remove(&key.clone());
            }
        }
        Ok(Action::Create)
    }

    // The default ordering assumes contiguous subtrees. Directories
    // containing deferred symlinks must stay writable until finish().
    pub(crate) fn restore_before(&mut self, next: &[u8], failure: &mut Option<io::Error>) {
        while let Some(name) = self.active.last() {
            if next
                .strip_prefix(name.as_slice())
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(b"/"))
            {
                break;
            }
            let name = self.active.pop().expect("active directory");
            let mut prefix = name.clone();
            prefix.push(b'/');
            if self
                .symlinks
                .range(prefix.clone()..)
                .next()
                .is_some_and(|(k, _)| k.starts_with(&prefix))
            {
                continue;
            }
            if let Some(attr) = self.dirs.remove(&name) {
                if let Err(err) = self.restore_directory(&name, &attr) {
                    failure.get_or_insert(err);
                }
            }
        }
    }
}

// The local traversal budget caps open descriptors and stack depth.
// Reopen after each batch so deletion cannot invalidate a directory cursor.
fn clear(parent: &File, name: &CStr, depth: usize) -> Result<()> {
    if depth >= 128 {
        return Err(bad("recursive unlink depth limit exceeded"));
    }
    let dir = directory(parent, name, false)?;
    if dir.metadata()?.dev() != parent.metadata()?.dev() {
        return Err(bad("refusing to remove a mounted directory"));
    }
    loop {
        let names = batch(&dir)?;
        if names.is_empty() {
            return Ok(());
        }
        for child in names {
            if inspect(&dir, &child)?.kind == DIR {
                clear(&dir, &child, depth + 1)?;
            }
            unlink(&dir, &child, true)?;
        }
    }
}

#[cfg(target_os = "breenix")]
fn batch(dir: &File) -> Result<Vec<CString>> {
    use libbreenix::{fs::getdents64, types::Fd};
    // Breenix directory_names uses a 32 KiB linux_dirent64 buffer.
    // getdents(2): d_reclen at 16 and d_name at 19, after d_type.
    let cursor = directory(dir, c".", false)?;
    let mut buffer = vec![0; 32768];
    let mut names = vec![];
    while names.is_empty() {
        let n = getdents64(Fd::from_raw(cursor.as_raw_fd() as u64), &mut buffer).map_err(
            |libbreenix::error::Error::Os(errno)| io::Error::from_raw_os_error(errno as i32),
        )?;
        if n == 0 {
            break;
        }
        let mut data = &buffer[..n];
        while !data.is_empty() {
            let len = u16::from_ne_bytes(
                data.get(16..18)
                    .ok_or_else(|| bad("short directory entry"))?
                    .try_into()
                    .unwrap(),
            ) as usize;
            let entry = data
                .get(19..len)
                .ok_or_else(|| bad("invalid directory entry"))?;
            let name =
                CStr::from_bytes_until_nul(entry).map_err(|_| bad("invalid directory name"))?;
            if !matches!(name.to_bytes(), b"." | b"..") {
                if name.to_bytes().is_empty() || name.to_bytes().contains(&b'/') {
                    return Err(bad("invalid directory component"));
                }
                names.push(name.to_owned());
            }
            data = &data[len..];
        }
    }
    Ok(names)
}

#[cfg(not(any(target_os = "breenix", target_os = "macos")))]
fn batch(dir: &File) -> Result<Vec<CString>> {
    // Native test hosts expose open descriptors through the fd directory.
    // Only enumerate through it. All mutations still use the pinned dirfd.
    std::fs::read_dir(format!("/dev/fd/{}", dir.as_raw_fd()))?
        .take(128)
        .map(|entry| Ok(CString::new(entry?.file_name().as_bytes())?))
        .collect()
}

#[cfg(target_os = "macos")]
fn batch(dir: &File) -> Result<Vec<CString>> {
    use std::ffi::{c_char, c_void};
    use std::os::fd::IntoRawFd;
    extern "C" {
        fn fdopendir(fd: i32) -> *mut c_void;
        #[cfg_attr(target_arch = "x86_64", link_name = "readdir$INODE64")]
        fn readdir(stream: *mut c_void) -> *const c_char;
        fn closedir(stream: *mut c_void) -> i32;
    }
    let cursor = directory(dir, c".", false)?;
    // SAFETY: fdopendir(3) takes ownership only on success. The stream
    // is private, and closedir releases both it and its descriptor.
    let stream = unsafe { fdopendir(cursor.as_raw_fd()) };
    if stream.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _ = cursor.into_raw_fd();
    let mut names = vec![];
    while names.len() < 128 {
        // SAFETY: Darwin dir(5), 64-bit inode layout. The terminated name
        // follows two u64s, two u16s, and d_type. Copy before advancing.
        let entry = unsafe { readdir(stream) };
        if entry.is_null() {
            break;
        }
        let name = unsafe { CStr::from_ptr(entry.add(21)) };
        if !matches!(name.to_bytes(), b"." | b"..") {
            names.push(name.to_owned());
        }
    }
    // SAFETY: this is the only close of the live stream.
    check(unsafe { closedir(stream) })?;
    Ok(names)
}
