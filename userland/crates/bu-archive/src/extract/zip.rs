//! ZIP publication using single-component names with *at.
//! Only a verified sibling can replace a destination, and only with -o.
use super::*;
use std::hash::{BuildHasher, RandomState};

pub(crate) struct Destination {
    base: Vec<u8>,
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
        let mut base = base.to_vec();
        if !base.is_empty() && !base.ends_with(b"/") {
            base.push(b'/');
        }
        Ok(Self {
            base,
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
        let parent = self.parent(parts.next().unwrap_or_default(), name, kind)?;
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
            entry(&parent, &tmp).symlink(OsStr::from_bytes(&target))?;
        } else {
            let mut f = create_new(&parent, &tmp)?;
            if let Err(err) = decode(&mut f).and_then(|_| attr.apply(&f)) {
                unlink(&parent, &tmp, false)?;
                return Err(err);
            }
        }
        let published = entry(&parent, &tmp).publish(&entry(&parent, &leaf), self.replace);
        if let Err(err) = published {
            unlink(&parent, &tmp, false)?;
            if err.kind() == io::ErrorKind::AlreadyExists && !self.replace {
                return Err(bad("destination exists (use -o to replace)"));
            }
            return Err(err);
        }
        Ok(())
    }

    /// Open the directory `parent` for a member. The message for a part that is
    /// not a directory is what the reference prints when a file is in the way.
    fn parent(&self, parent: &[u8], name: &[u8], kind: u32) -> Result<File> {
        let mut dir = self.root.try_clone()?;
        let mut shown = self.base.clone();
        for part in parent.split(|&b| b == b'/').filter(|p| !p.is_empty()) {
            shown.extend_from_slice(part);
            dir = directory(&dir, &CString::new(part)?, true).map_err(|err| {
                if err.kind() != io::ErrorKind::NotADirectory {
                    return err;
                }
                report(&[
                    b"checkdir error:  ",
                    &reporting::named(&shown),
                    b" exists but is not directory\n                 unable to process ",
                    &reporting::named(name),
                    if kind == DIR { b"/.\n" } else { b".\n" },
                ])
            })?;
            shown.push(b'/');
        }
        Ok(dir)
    }

    pub(crate) fn finish(self) -> Result<()> {
        for (name, attr) in self.dirs.into_iter().rev() {
            attr.apply(&walk(self.root.try_clone()?, &name, false)?)?;
        }
        Ok(())
    }
}
