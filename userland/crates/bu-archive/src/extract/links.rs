//! Resolve existing directory links only for --keep-directory-symlink.
//! Reopen the resulting path with the normal no-follow component walk.
//! Neither an archive-provided link nor a kernel-followed link can redirect it.
use super::*;

fn target(dir: &File, name: &CStr) -> Result<Vec<u8>> {
    let buf = entry(dir, name).read_link(PATH_LIMIT + 1)?;
    if buf.starts_with(b"/") || buf.is_empty() || buf.len() > PATH_LIMIT {
        return Err(bad("unsafe directory link target"));
    }
    Ok(buf)
}

impl Root {
    pub(crate) fn resolve_links(&self, name: &mut Vec<u8>, is_dir: bool) -> Result<()> {
        // Bound cumulative expansion independently of the final name.
        let mut budget = EXT_LIMIT;
        'expand: loop {
            let mut dir = self.root.try_clone()?;
            let mut resolved: Vec<&[u8]> = Vec::new();
            let mut parts = name.split(|&b| b == b'/').peekable();
            while let Some(part) = parts.next() {
                if part.is_empty() || part == b"." {
                    continue;
                }
                if part == b".." {
                    if resolved.pop().is_none() {
                        return Err(bad("directory link escapes extraction directory"));
                    }
                    // Reopen from the root to avoid a kernel lookup of "..".
                    dir = self.root.try_clone()?;
                    for p in &resolved {
                        dir = directory(&dir, &CString::new(*p)?, false)?;
                    }
                    continue;
                }
                if is_dir || parts.peek().is_some() {
                    let leaf = CString::new(part)?;
                    match directory(&dir, &leaf, false) {
                        Ok(child) => dir = child,
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {
                            resolved.push(part);
                            resolved.extend(parts);
                            break;
                        }
                        Err(e) => {
                            let link = target(&dir, &leaf).map_err(|_| e)?;
                            let mut components = resolved;
                            components.push(link.as_slice());
                            components.extend(parts);
                            let next = components.join(&b'/');
                            if next.len() > PATH_LIMIT {
                                return Err(bad("directory link too long"));
                            }
                            budget = budget
                                .checked_sub(next.len() + PATH_LIMIT)
                                .ok_or_else(|| bad("directory link loop"))?;
                            *name = next;
                            continue 'expand;
                        }
                    }
                }
                resolved.push(part);
            }
            if resolved.is_empty() || resolved.contains(&b"..".as_slice()) {
                return Err(bad("invalid directory link path"));
            }
            *name = resolved.join(&b'/');
            return Ok(());
        }
    }
}
