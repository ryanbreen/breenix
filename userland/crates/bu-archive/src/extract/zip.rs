//! ZIP publication using single-component names with *at.
//! Only a verified sibling can replace a destination, and only with -o.
use super::*;
use std::hash::{BuildHasher, RandomState};

pub(crate) struct Destination {
    root: File,
    replace: bool,
    mask: u32,
    dirs: BTreeMap<Vec<u8>, Attr>,
}

fn walk(mut dir: File, name: &[u8], create: bool) -> Result<File> {
    for part in name
        .split(|&b| b == b'/')
        .filter(|p| !p.is_empty() && *p != b".")
    {
        dir = directory(&dir, &CString::new(part)?, create)?;
    }
    Ok(dir)
}

impl Destination {
    pub(crate) fn new(base: &[u8], replace: bool) -> Result<Self> {
        let start = if base.starts_with(b"/") { "/" } else { "." };
        let root = walk(File::open(start)?, base, true)?;
        let mask = bu_sys::replace_umask(0);
        bu_sys::replace_umask(mask);
        Ok(Self {
            root,
            replace,
            mask,
            dirs: BTreeMap::new(),
        })
    }

    pub(crate) fn add(
        &mut self,
        name: &[u8],
        kind: u32,
        mode: u32,
        time: Option<i64>,
        decode: impl FnOnce(&mut dyn Write) -> Result<()>,
    ) -> Result<()> {
        // A cleaned name cannot start at the root or name its parent.
        let mut parts = name.rsplitn(2, |&b| b == b'/');
        let leaf = CString::new(parts.next().unwrap_or_default())?;
        let parent = walk(
            self.root.try_clone()?,
            parts.next().unwrap_or_default(),
            true,
        )?;
        let attr = Attr {
            mode: mode & 0o777 & !self.mask,
            owner: None,
            time: time.map(|t| (t, 0)),
        };
        if kind == DIR {
            decode(&mut io::sink())?;
            // Do not chmod a pre-existing directory selected by the archive.
            match directory(&parent, &leaf, false) {
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    directory(&parent, &leaf, true)?;
                    self.dirs.insert(name.to_vec(), attr);
                }
                Err(e) => return Err(e),
            }
            return Ok(());
        }
        // Exclusive creation also protects against a pre-planted symlink.
        // Cleanup starts only after creation succeeds.
        let id = RandomState::new().hash_one(name);
        let tmp = CString::new(format!(".unzip-{id:016x}"))?;
        if tmp == leaf {
            return Err(bad("temporary name collision"));
        }
        if kind == SYM {
            let mut target = Vec::new();
            decode(&mut target)?;
            if target.is_empty()
                || target.starts_with(b"/")
                || target.split(|&b| b == b'/').any(|p| p == b"..")
            {
                return Err(bad("unsafe ZIP symbolic link"));
            }
            let target = CString::new(target)?;
            // SAFETY: both terminated strings and the parent fd remain live.
            #[cfg(target_os = "breenix")]
            syscall_result(unsafe {
                raw::syscall3(
                    nr::SYMLINKAT,
                    target.as_ptr() as u64,
                    parent.as_raw_fd() as u64,
                    tmp.as_ptr() as u64,
                )
            })?;
            #[cfg(not(target_os = "breenix"))]
            check(unsafe { symlinkat(target.as_ptr(), parent.as_raw_fd(), tmp.as_ptr()) })?;
        } else {
            let mut f = create_new(&parent, &tmp)?;
            if let Err(err) = decode(&mut f).and_then(|_| attr.apply(&f)) {
                unlink(&parent, &tmp, false)?;
                return Err(err);
            }
        }
        if let Err(err) = publish(parent.as_raw_fd(), &tmp, &leaf, self.replace) {
            unlink(&parent, &tmp, false)?;
            if err.kind() == io::ErrorKind::AlreadyExists && !self.replace {
                return Err(bad("destination exists (use -o to replace)"));
            }
            return Err(err);
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<()> {
        for (name, attr) in self.dirs.into_iter().rev() {
            attr.apply(&walk(self.root.try_clone()?, &name, false)?)?;
        }
        Ok(())
    }
}

#[cfg(target_os = "breenix")]
fn publish(fd: i32, tmp: &CStr, leaf: &CStr, replace: bool) -> Result<()> {
    // renameat2(2): RENAME_NOREPLACE = 1 in the Breenix ABI.
    // SAFETY: live parent fd and two terminated, single-component names.
    syscall_result(unsafe {
        raw::syscall5(
            nr::RENAMEAT2,
            fd as u64,
            tmp.as_ptr() as u64,
            fd as u64,
            leaf.as_ptr() as u64,
            u64::from(!replace),
        )
    })
}

#[cfg(not(target_os = "breenix"))]
fn publish(fd: i32, tmp: &CStr, leaf: &CStr, replace: bool) -> Result<()> {
    extern "C" {
        fn renameat(
            old: i32,
            a: *const std::ffi::c_char,
            new: i32,
            b: *const std::ffi::c_char,
        ) -> i32;
    }
    // POSIX linkat(2) creates a new name without following the source
    // or replacing the leaf. Hosts need no nonportable rename flags.
    // SAFETY: both names are terminated and relative to the same open fd.
    unsafe {
        if replace {
            return check(renameat(fd, tmp.as_ptr(), fd, leaf.as_ptr()));
        }
        check(linkat(fd, tmp.as_ptr(), fd, leaf.as_ptr(), 0))?;
        check(unlinkat(fd, tmp.as_ptr(), 0))
    }
}
