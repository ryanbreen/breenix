//! GNU tar 1.35 §4.3.2, Extended File Attributes. The x-list, x-mask,
//! x-implicit, and x-global captures cover the read-side namespace
//! default, ordering of filters, implicit enablement, and local scope.
use super::*;
use std::fs::File;

mod fd;

// xattr(7) and Breenix K26. Lists include the NUL after each name.
const NAME_MAX: usize = 255;
const SIZE_MAX: usize = 64 * 1024;
// GNU tar 1.35 pax keyword and escapes, checked by the x-escaped capture.
pub(super) const PREFIX: &[u8] = b"SCHILY.xattr.";

#[derive(Default)]
pub(crate) struct Policy {
    pub enabled: bool,
    pub quiet: bool,
    pub include: Vec<Vec<u8>>,
    pub exclude: Vec<Vec<u8>>,
}

#[derive(Clone)]
pub(crate) struct Attribute {
    pub name: Vec<u8>,
    pub value: Vec<u8>,
}

impl Policy {
    fn selected(&self, name: &[u8], writing: bool) -> bool {
        let matches = |p: &Vec<u8>| bu_walk::matches_bytes(p, name, false);
        let included = if self.include.is_empty() {
            writing || name.starts_with(b"user.")
        } else {
            self.include.iter().any(matches)
        };
        included && !self.exclude.iter().any(matches)
    }

    pub fn collect(&self, file: &File) -> Result<Vec<Attribute>> {
        let mut names = vec![0; SIZE_MAX];
        let n = fd::list(file, &mut names)?;
        let mut attrs = Vec::new();
        let mut budget = EXT_LIMIT;
        let mut buf = Vec::new();
        for name in names[..n].split(|&c| c == 0) {
            if name.is_empty() || !self.selected(name, true) {
                continue;
            }
            buf.resize(SIZE_MAX, 0);
            let len = fd::get(file, name, &mut buf)?;
            budget = budget
                .checked_sub(name.len() + len + PREFIX.len())
                .ok_or_else(|| bad("excess tar metadata"))?;
            attrs.push(Attribute {
                name: name.to_vec(),
                value: buf[..len].to_vec(),
            });
        }
        Ok(attrs)
    }

    pub fn clear_old(&self, file: &File, e: &Entry) {
        let mut names = vec![0; SIZE_MAX];
        let n = match fd::list(file, &mut names) {
            Ok(n) => n,
            Err(_) if self.quiet => return,
            Err(err) => return warn(e, b"listxattrat: Cannot list", &err),
        };
        for name in names[..n].split(|&c| c == 0).filter(|n| !n.is_empty()) {
            // Filters choose incoming values. Only touch privileged namespaces
            // when the caller explicitly requested them.
            if name.starts_with(b"user.") || self.selected(name, false) {
                if let Err(err) = fd::remove(file, name) {
                    if self.quiet {
                        continue;
                    }
                    warn(
                        e,
                        &[b"removexattrat: Cannot remove '", name, b"'"].concat(),
                        &err,
                    );
                }
            }
        }
    }

    pub(super) fn decode(&self, mut encoded: &[u8], value: &[u8]) -> Result<Option<Attribute>> {
        let mut name = Vec::new();
        while let Some((&c, rest)) = encoded.split_first() {
            let (byte, tail) = match encoded {
                [b'%', b'3', b'D', tail @ ..] => (b'=', tail),
                [b'%', b'2', b'5', tail @ ..] => (b'%', tail),
                _ => (c, rest),
            };
            if byte == 0 || name.len() == NAME_MAX {
                return Err(bad("invalid extended attribute name"));
            }
            name.push(byte);
            encoded = tail;
        }
        if !self.selected(&name, false) {
            return Ok(None);
        }
        if name.is_empty() || value.len() > SIZE_MAX {
            return Err(bad("invalid extended attribute"));
        }
        Ok(Some(Attribute {
            name,
            value: value.to_vec(),
        }))
    }
}

impl Attribute {
    pub(super) fn keyword(&self) -> Vec<u8> {
        let mut key = PREFIX.to_vec();
        for &b in &self.name {
            match b {
                b'=' => key.extend_from_slice(b"%3D"),
                b'%' => key.extend_from_slice(b"%25"),
                _ => key.push(b),
            }
        }
        key
    }
}

pub(crate) fn restore(o: &Options, file: &File, e: &Entry) {
    // A refused attribute must not prevent later sets, metadata, or hard links.
    for attr in &e.xattrs {
        if let Err(err) = fd::set(file, &attr.name, &attr.value) {
            if o.xattrs.quiet {
                continue;
            }
            warn(
                e,
                &[b"setxattrat: Cannot set '".as_slice(), &attr.name, b"'"].concat(),
                &err,
            );
        }
    }
}

fn warn(e: &Entry, action: &[u8], err: &io::Error) {
    let name = if e.name.is_empty() {
        b".".as_slice()
    } else {
        &e.name
    };
    let _ = io::stderr().write_all(
        &[
            b"tar: ",
            action,
            b" extended attribute for file '",
            name,
            b"': ",
            bu_diag::file_error(err).as_bytes(),
            b"\n",
        ]
        .concat(),
    );
}
