//! File work starts only after the requesting input's busy frame commits.
use super::{canvas::Canvas, save_barrier};
use breengel::job::Job;
use std::path::{Path, PathBuf};

#[path = "files.rs"]
mod files;

pub enum Request {
    Save { path: Option<PathBuf>, image: Canvas, width: usize, height: usize },
    /// Save to a path the picker chose; `replace` is whether the user agreed to replace a file
    /// there. Without it, a file already there is kept.
    SaveTo { path: PathBuf, image: Canvas, width: usize, height: usize, replace: bool },
    Open(PathBuf),
}
pub enum Completion {
    Saved { path: PathBuf, clean: [u8; 32] },
    Opened { path: PathBuf, image: Canvas, message: String },
    /// A new save found a file at its path, which it left alone: ask before replacing it.
    Exists(PathBuf),
}
const OPENING: &str = "Loading";
impl Request {
    fn status(&self) -> &'static str { if matches!(self, Self::Open(_)) { OPENING } else { "Saving" } }
    /// A failed save names its file, so a save to an unreachable share says which save failed.
    pub fn run(self) -> Result<Completion, String> {
        let what = match &self {
            Self::Open(_) => None,
            Self::Save { path: Some(path), .. } | Self::SaveTo { path, .. } => Some(format!("Save {}", path.display())),
            Self::Save { path: None, .. } => Some("Save".into()),
        };
        let Some(what) = what else { return self.perform() };
        self.perform().map_err(|e| format!("{what} failed: {e}"))
    }
    fn perform(self) -> Result<Completion, String> {
        match self {
            Self::Open(path) => {
                let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
                let (image, message) = files::decode(&path.to_string_lossy(), &bytes, 0, 0)?;
                Ok(Completion::Opened { path, image, message: message.unwrap_or_default() })
            }
            Self::SaveTo { path, image, width, height, replace } => {
                let bytes = files::encode(&path.to_string_lossy(), &image, width, height)?;
                // A new file is created by this save alone and written through that handle, so a
                // file another writer puts at the name, before or during the save, is left
                // as it is; the save then asks, as for a file the listing showed.
                if !replace {
                    let file = match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                        Ok(file) => file,
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(Completion::Exists(path)),
                        Err(e) => return Err(e.to_string()),
                    };
                    return Ok(if write_created(file, &path, &bytes)? {
                        Completion::Saved { path, clean: image.digest() }
                    } else {
                        Completion::Exists(path)
                    });
                }
                match save_barrier::save(&path, &bytes) {
                    libbreenix::atomic_file::SaveResult::Saved => Ok(Completion::Saved { path, clean: image.digest() }),
                    libbreenix::atomic_file::SaveResult::Failed(e) | libbreenix::atomic_file::SaveResult::Unconfirmed(e) => Err(e.to_string()),
                }
            }
            Self::Save { path: Some(path), image, width, height } => {
                let bytes = files::encode(&path.to_string_lossy(), &image, width, height)?;
                match save_barrier::save(&path, &bytes) {
                    libbreenix::atomic_file::SaveResult::Saved => Ok(Completion::Saved { path, clean: image.digest() }),
                    libbreenix::atomic_file::SaveResult::Failed(e) | libbreenix::atomic_file::SaveResult::Unconfirmed(e) => Err(e.to_string()),
                }
            }
            Self::Save { path: None, image, width, height } => {
                // Reserve the first free name atomically, retaining existing drawings.
                use std::io::Write;
                let bytes = files::encode("untitled.png", &image, width, height)?;
                let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
                for n in 1u64.. {
                    let path = home.join(format!("untitled-{n}.png"));
                    let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
                        Ok(file) => file,
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                        Err(e) => return Err(e.to_string()),
                    };
                    let result = file.write_all(&bytes).and_then(|()| file.sync_all());
                    drop(file);
                    if let Err(e) = result { let _ = std::fs::remove_file(&path); return Err(e.to_string()); }
                    std::fs::File::open(&home).and_then(|dir| dir.sync_all()).map_err(|e| e.to_string())?;
                    return Ok(Completion::Saved { path, clean: image.digest() });
                }
                Err("no free untitled filename".into())
            }
        }
    }
}

/// Writes a new file through the handle that created it, then reports whether `path` still names
/// that file. False means another writer's file took the name, and it was left as it is. A share
/// whose file numbers follow the name is checked by size as well.
fn write_created(mut file: std::fs::File, path: &Path, bytes: &[u8]) -> Result<bool, String> {
    use std::{io::Write, os::unix::fs::MetadataExt};
    let holds = |file: &std::fs::File| -> std::io::Result<bool> {
        let (open, named) = (file.metadata()?, std::fs::symlink_metadata(path)?);
        Ok((open.dev(), open.ino(), open.len()) == (named.dev(), named.ino(), named.len()))
    };
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        if holds(&file).unwrap_or(false) { let _ = std::fs::remove_file(path); }
        return Err(e.to_string());
    }
    match holds(&file) {
        Ok(true) => {}
        Ok(false) => return Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(format!("{} was moved or removed during the save", path.display())),
        Err(e) => return Err(e.to_string()),
    }
    drop(file);
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::File::open(dir).and_then(|dir| dir.sync_all()).map_err(|e| e.to_string())?;
    Ok(true)
}

#[derive(Default)]
pub enum State {
    #[default] Idle,
    Pending(Request),
    Running(&'static str, Job<Result<Completion, String>>),
}
impl State {
    pub fn status(&self) -> Option<&'static str> {
        match self { Self::Idle => None, Self::Pending(request) => Some(request.status()), Self::Running(status, _) => Some(status) }
    }
    pub fn busy(&self) -> bool { !matches!(self, Self::Idle) }
    pub fn queue(&mut self, request: Request) -> Result<&'static str, String> {
        if let Some(status) = self.status() { return Err(format!("{status}: file operation already in progress")); }
        let status = request.status();
        *self = Self::Pending(request);
        Ok(status)
    }
    pub fn start(&mut self) -> Result<(), String> {
        if !matches!(self, Self::Pending(_)) { return Ok(()); }
        let Self::Pending(request) = std::mem::take(self) else { unreachable!() };
        let status = request.status();
        let job = Job::start("guskit-file", move |_| request.run()).map_err(|e| e.to_string())?;
        *self = Self::Running(status, job);
        Ok(())
    }
    pub fn poll(&mut self) -> Option<Result<Completion, String>> {
        let Self::Running(_, job) = self else { return None };
        let result = job.poll()?;
        *self = Self::Idle;
        Some(result.unwrap_or_else(|_| Err("File worker failed".into())))
    }
    /// Give up an image being read, as from a share that does not answer. A save goes on: the
    /// file may already be half written. Returns whether there was one to give up.
    pub fn cancel_open(&mut self) -> bool {
        let opening = matches!(self, Self::Pending(Request::Open(_)) | Self::Running(OPENING, _));
        if opening { *self = Self::Idle; }
        opening
    }
}

#[cfg(test)]
mod tests {
    /// Another writer renames its file onto the name after this save created it and before the
    /// save writes: the other file is kept, and the save reports that the name is taken.
    #[test]
    fn a_new_save_keeps_a_file_renamed_onto_its_name_after_creating_it() {
        let dir = std::env::temp_dir().join(format!("guskit-new-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("drawing.png");
        let created = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
        std::fs::write(dir.join("other"), b"other").unwrap();
        std::fs::rename(dir.join("other"), &path).unwrap();
        assert_eq!(super::write_created(created, &path, b"\x89PNG ours"), Ok(false));
        assert_eq!(std::fs::read(&path).unwrap(), b"other");
        let fresh = dir.join("fresh.png");
        let created = std::fs::OpenOptions::new().write(true).create_new(true).open(&fresh).unwrap();
        assert_eq!(super::write_created(created, &fresh, b"\x89PNG ours"), Ok(true));
        assert_eq!(std::fs::read(&fresh).unwrap(), b"\x89PNG ours");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
