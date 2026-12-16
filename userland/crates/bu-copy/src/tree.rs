use super::*;
use bu_walk::{walk, Disk, Event, FileSystem, Node};
use std::cell::Cell;

pub(super) fn parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

// Resolve aliases before creating anything, including a move's staging area.
pub(super) fn check_destination(src: &Metadata, dst: &Path) -> io::Result<()> {
    for path in fs::canonicalize(parent(dst))?.ancestors() {
        if id(&fs::metadata(path)?) == id(src) {
            return Err(invalid("destination inside source"));
        }
    }
    if lookup(dst)?.as_ref().map(id) == Some(id(src)) {
        return Err(invalid("same directory"));
    }
    Ok(())
}

// bu-walk reports events through a callback. After failure, prevent it from
// descending further (especially into an output reached through -L).
#[derive(Default)]
struct Traversal {
    failed: Cell<bool>,
}
impl FileSystem for Traversal {
    fn stat(&self, path: &Path, follow: bool) -> io::Result<Node> {
        if self.failed.get() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Disk.stat(path, follow)
    }
    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        if self.failed.get() {
            return Ok(Vec::new());
        }
        Disk.children(path)
    }
}

impl Engine {
    pub(super) fn tree(
        &mut self,
        src: &Path,
        dst: &Path,
        confirm: Option<&mut Prompt<'_>>,
    ) -> io::Result<()> {
        // A private move payload never prompts and must abort on first error.
        let staging = confirm.is_none();
        let mut no_prompt = |_: &Path| unreachable!();
        let confirm = confirm.unwrap_or(&mut no_prompt);
        let mut stack = Vec::new();
        let mut root = None;
        let traversal = Traversal::default();
        let mut failure = None;
        let mut diagnostics = String::new();
        let options = bu_walk::Options {
            follow: self.options.follow,
            one_file_system: self.options.one_file_system,
            ..Default::default()
        };
        let mut visit = |path: &Path, event: io::Result<Event>| -> io::Result<()> {
            let out = if path == src {
                dst.to_owned()
            } else {
                dst.join(
                    path.strip_prefix(src)
                        .map_err(|_| invalid("walk left source tree"))?,
                )
            };
            match event? {
                Event::Enter => {
                    let m = fs::metadata(path)?;
                    if Some(id(&m)) == root {
                        return Err(invalid("encountered destination during traversal"));
                    }
                    let restore = match lookup(&out)? {
                        Some(existing) if existing.is_dir() && id(&existing) != id(&m) => None,
                        Some(_) => return Err(directory_conflict(path, &out, true)),
                        None => {
                            let mode = m.mode() & 0o1777;
                            fs::DirBuilder::new()
                                .mode(if self.options.preserve.mode {
                                    0o700
                                } else {
                                    mode | 0o700
                                })
                                .create(&out)?;
                            let created = fs::metadata(&out)?;
                            Some((created.mode() | 0o1000) & mode)
                        }
                    };
                    if path == src {
                        root = Some(id(&fs::metadata(&out)?))
                    }
                    stack.push((m, restore));
                    if let Some(report) = self.options.report.filter(|_| restore.is_some()) {
                        report(path, &out, None, Action::Copy);
                    }
                }
                Event::Leave => {
                    let (m, restore) = stack.pop().expect("unpaired walk event");
                    if !self.options.preserve.mode {
                        if let Some(mode) = restore {
                            fs::set_permissions(&out, fs::Permissions::from_mode(mode))?
                        }
                    }
                    self.attributes(&out, &m)?;
                }
                Event::Leaf(node) => {
                    let m = if node.symlink {
                        fs::symlink_metadata(path)?
                    } else {
                        fs::metadata(path)?
                    };
                    self.replace(path, &out, &m, confirm, false, None)?;
                }
                Event::Boundary => {
                    if lookup(&out)?.is_none() {
                        fs::create_dir(&out)?;
                        self.attributes(&out, &fs::metadata(path)?)?;
                    }
                }
                _ => return Err(invalid("cycle or traversal boundary")),
            }
            Ok(())
        };
        walk(&traversal, src, options, |path, event| {
            if traversal.failed.get() {
                // A rejected Enter gets no children and one matching Leave.
                // No stack frame was pushed for it.
                if !staging && matches!(event, Ok(Event::Leave)) {
                    traversal.failed.set(false);
                }
                return;
            }
            let entering = matches!(event, Ok(Event::Enter));
            if let Err(e) = visit(path, event) {
                traversal.failed.set(staging || entering);
                if !diagnostics.is_empty() {
                    diagnostics.push('\n');
                }
                if matches!(
                    e.kind(),
                    io::ErrorKind::IsADirectory | io::ErrorKind::NotADirectory
                ) && e.get_ref().is_some()
                {
                    diagnostics.push_str(&e.to_string());
                } else {
                    diagnostics.push_str(&format!(
                        "{}: {}",
                        bu_quote::diagnostic(path),
                        bu_diag::file_error(&e)
                    ));
                }
                failure.get_or_insert(e.kind());
            }
        });
        match failure {
            Some(kind) => Err(io::Error::new(kind, diagnostics)),
            None => Ok(()),
        }
    }

    // A true result commits the destination and leaves source removal to the
    // caller. Never roll back a committed copy if source removal partly fails.
    pub(super) fn move_file(
        &mut self,
        src: &Path,
        dst: &Path,
        m: &Metadata,
        cross: bool,
        first: Option<&Path>,
    ) -> io::Result<bool> {
        if !cross {
            match fs::rename(src, dst) {
                Ok(()) => return Ok(false),
                Err(e)
                    if e.kind() == io::ErrorKind::CrossesDevices && !self.options.rename_only => {}
                Err(e) => return Err(e),
            }
        }
        let stage = parent(dst).join(format!(".bu-copy-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&stage)?;
        let payload = stage.join("payload");
        let mut copier = Self::new(Options {
            preserve: Preserve::ALL,
            ..Options::recursive()
        });
        copier.links = std::mem::take(&mut self.links);
        let copied = if m.is_dir() {
            copier.tree(src, &payload, None)
        } else {
            copier.leaf(src, &payload, m, None, first)
        };
        let published = copied.and_then(|()| fs::rename(&payload, dst));
        self.links = copier.links;
        // Rebase the names recorded during traversal only after publication.
        // A later operand may be another name for a file in this tree.
        self.links.retain(|_, (path, _)| {
            if let Ok(relative) = path.strip_prefix(&payload) {
                if published.is_err() {
                    return false;
                }
                *path = dst.join(relative);
            }
            true
        });
        if let Err(e) = published {
            // Completed subtrees may already have their source's read-only
            // mode. Open them for cleanup in preorder, without following links.
            walk(&Disk, &stage, Default::default(), |path, event| {
                if matches!(event, Ok(Event::Enter)) {
                    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
                }
            });
            fs::remove_dir_all(&stage)?;
            return Err(e);
        }
        fs::remove_dir(&stage)?;
        Ok(true)
    }
}
