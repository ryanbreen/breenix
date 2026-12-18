//! GNU tar, Incremental Dumps and Dumpdir. Resolve every rename operand
//! from the extraction root. Only directory descriptors are used for purge.
use super::*;
use tar::dumpdir;

// POSIX renameat(2). Breenix exposes this through the raw syscall ABI.
#[cfg(not(target_os = "breenix"))]
extern "C" {
    fn renameat(
        from: i32,
        old: *const std::ffi::c_char,
        to: i32,
        new: *const std::ffi::c_char,
    ) -> i32;
}

pub(super) fn rename(from: &File, old: &CStr, to: &File, new: &CStr) -> Result<()> {
    // SAFETY: live directory descriptors and NUL-terminated components.
    #[cfg(target_os = "breenix")]
    {
        syscall_result(unsafe {
            raw::syscall4(
                nr::RENAMEAT,
                from.as_raw_fd() as u64,
                old.as_ptr() as u64,
                to.as_raw_fd() as u64,
                new.as_ptr() as u64,
            )
        })
    }
    #[cfg(not(target_os = "breenix"))]
    check(unsafe { renameat(from.as_raw_fd(), old.as_ptr(), to.as_raw_fd(), new.as_ptr()) })
}

pub(super) fn children(dir: &File, budget: &mut usize) -> Result<Vec<CString>> {
    let mut names = vec![];
    let mut push = |bytes: &[u8]| -> Result<()> {
        if matches!(bytes, b"." | b"..") {
            return Ok(());
        }
        if bytes.is_empty() || bytes.contains(&b'/') {
            return Err(bad("invalid directory entry"));
        }
        // Charge storage for the name, allocation, and pending traversal.
        *budget = budget
            .checked_sub(96 + bytes.len())
            .ok_or_else(|| bad("dumpdir purge limit exceeded"))?;
        names.push(CString::new(bytes)?);
        Ok(())
    };
    #[cfg(target_os = "breenix")]
    {
        // libbreenix::fs::Dirent64 ABI and bu_sys::directory's 32 KiB
        // batch size. Charge each name before collecting another batch.
        let fd = libbreenix::types::Fd::from_raw(dir.as_raw_fd() as u64);
        let mut buffer = vec![0; 32768];
        loop {
            let len = libbreenix::fs::getdents64(fd, &mut buffer)
                .map_err(|err| io::Error::other(err.to_string()))?;
            if len == 0 {
                break;
            }
            let invalid = || bad("invalid directory record");
            let mut rows = buffer.get(..len).ok_or_else(invalid)?;
            while !rows.is_empty() {
                let size = u16::from_ne_bytes(
                    rows.get(16..18)
                        .ok_or_else(invalid)?
                        .try_into()
                        .map_err(|_| invalid())?,
                ) as usize;
                let field = rows.get(19..size).ok_or_else(invalid)?;
                let end = field.iter().position(|&b| b == 0).ok_or_else(invalid)?;
                push(&field[..end])?;
                rows = &rows[size..];
            }
        }
    }
    #[cfg(not(target_os = "breenix"))]
    bu_sys::visit_directory(directory(dir, c".", false)?, |name| {
        push(name.as_bytes())?;
        Ok(true)
    })?;
    Ok(names)
}

// Iterative postorder removal. A symlink cannot be opened as DIRECTORY,
// and unlinkat removes the leaf without resolving its target.
fn purge(parent: &File, name: CString, budget: &mut usize) -> Result<()> {
    let mut pending = vec![(Rc::new(parent.try_clone()?), name, false)];
    while let Some((parent, name, visited)) = pending.pop() {
        if !visited {
            match open(&parent, &name, DIRECTORY) {
                Ok(dir) => {
                    if dir.metadata()?.dev() != parent.metadata()?.dev() {
                        return Err(bad("dumpdir crosses filesystem boundary"));
                    }
                    let dir = Rc::new(dir);
                    pending.push((parent, name, true));
                    for child in children(&dir, budget)? {
                        pending.push((dir.clone(), child, false));
                    }
                    continue;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => (),
            }
        }
        unlink(&parent, &name, true)?;
    }
    Ok(())
}

impl Root {
    fn move_directory(&self, source: &[u8], target: &[u8]) -> Result<()> {
        let (from, old) = self.parent(source, false)?;
        let (to, new) = self.parent(target, false)?;
        // Refuse to move a symlink into a later traversal path.
        let _source = directory(&from, &old, false)?;
        rename(&from, &old, &to, &new)
    }

    fn moves(&self, o: &Options, data: &[u8]) -> Result<()> {
        let mut rows = dumpdir::records(data);
        let mut temp = Vec::new();
        let resolve = |raw: &[u8]| -> Result<Vec<u8>> {
            let mut name = clean(&o.rewrite(raw.to_vec(), 0)?, o.strip, false)?;
            o.extraction.relative(&mut name);
            Ok(name)
        };
        while let Some((code, name)) = rows.next() {
            if code == b'X' {
                temp = resolve(name)?;
                if !temp.is_empty() {
                    temp.push(b'/')
                }
                temp.extend_from_slice(format!(".tar-rename-{}", std::process::id()).as_bytes());
                let (parent, leaf) = self.parent(&temp, false)?;
                #[cfg(target_os = "breenix")]
                let existing = open(&parent, &leaf, INSPECT);
                #[cfg(not(target_os = "breenix"))]
                let existing = entry(&parent, &leaf).status();
                match existing {
                    Err(err) if err.kind() == io::ErrorKind::NotFound => (),
                    _ => return Err(bad("dumpdir temporary name already exists")),
                }
            } else if code == b'R' {
                let (_, target) = rows.next().ok_or_else(|| bad("missing dumpdir target"))?;
                let operand = |p: &[u8]| {
                    if p.is_empty() {
                        Ok(temp.clone())
                    } else {
                        resolve(p)
                    }
                };
                self.move_directory(&operand(name)?, &operand(target)?)?;
            }
        }
        Ok(())
    }

    pub(crate) fn restore(&self, o: &Options, e: &Entry) -> Result<()> {
        let Some(data) = &e.dumpdir else {
            return Ok(());
        };
        let dir = if e.name.is_empty() {
            directory(&self.root, c".", false)?
        } else {
            let (parent, leaf) = self.parent(&e.name, false)?;
            directory(&parent, &leaf, false)?
        };
        self.moves(o, data)
            .map_err(|err| io::Error::new(err.kind(), format!("dumpdir rename: {err}")))?;
        let keep = dumpdir::names(data);
        let mut budget = unpack::METADATA_LIMIT;
        for child in children(&dir, &mut budget)? {
            let leaf = child.to_bytes();
            let mut full = e.name.clone();
            if !full.is_empty() {
                full.push(b'/')
            }
            full.extend_from_slice(leaf);
            if o.selection.excluded_for_compare_or_delete(&full) {
                continue;
            }
            // A retained name can change type between levels. Leave
            // omitted files (N) untouched, even when they are symlinks.
            let remove = match keep.get(leaf) {
                None => true,
                Some(b'N') => false,
                Some(code) => {
                    let is_dir = match open(&dir, &child, DIRECTORY) {
                        Ok(_) => true,
                        Err(err) if err.kind() == io::ErrorKind::NotADirectory => false,
                        #[cfg(target_os = "breenix")]
                        Err(_) => open(&dir, &child, INSPECT)?.metadata()?.is_dir(),
                        #[cfg(not(target_os = "breenix"))]
                        Err(_) => entry(&dir, &child).status()?.is_dir(),
                    };
                    (*code == b'D') != is_dir
                }
            };
            if remove {
                if o.verbose {
                    let mut out = o.messages();
                    out.write_all("tar: Deleting ‘".as_bytes())?;
                    out.write_all(&full)?;
                    writeln!(out, "’")?;
                }
                purge(&dir, child, &mut budget)?;
            }
        }
        Ok(())
    }
}
