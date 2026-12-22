//! The files Copy and Cut put aside, shared by every file manager window of the user's: a
//! small file in the user's runtime folder holding the verb and the paths. A window pastes
//! whatever another window copied, and a Cut pasted once is used up.

use std::fs;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Copy,
    Cut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pasteboard {
    file: PathBuf,
}

impl Pasteboard {
    /// The pasteboard in `runtime` (XDG_RUNTIME_DIR), or a per-user file in /tmp.
    pub fn new(runtime: Option<&Path>, uid: u32) -> Self {
        let file = match runtime {
            Some(r) if r.is_absolute() => r.join("bfiles-pasteboard"),
            _ => PathBuf::from(format!("/tmp/bfiles-pasteboard-{uid}")),
        };
        Self { file }
    }

    /// Put `paths` aside to copy or move.
    pub fn put(&self, verb: Verb, paths: &[PathBuf]) -> io::Result<()> {
        let mut bytes = match verb {
            Verb::Copy => b"copy\0".to_vec(),
            Verb::Cut => b"cut\0".to_vec(),
        };
        for p in paths {
            bytes.extend_from_slice(p.as_os_str().as_bytes());
            bytes.push(0);
        }
        // Whole or not at all: another window may read it at any moment.
        let temp = self.file.with_extension(format!("tmp{}", std::process::id()));
        fs::write(&temp, &bytes)?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&temp, fs::Permissions::from_mode(0o600));
        }
        fs::rename(&temp, &self.file)
    }

    /// What is put aside, if anything.
    pub fn get(&self) -> Option<(Verb, Vec<PathBuf>)> {
        let bytes = fs::read(&self.file).ok()?;
        let mut fields = bytes.split(|&b| b == 0).filter(|f| !f.is_empty());
        let verb = match fields.next()? {
            b"copy" => Verb::Copy,
            b"cut" => Verb::Cut,
            _ => return None,
        };
        let paths: Vec<PathBuf> = fields.map(|f| PathBuf::from(std::ffi::OsString::from_vec(f.to_vec()))).collect();
        (!paths.is_empty()).then_some((verb, paths))
    }

    /// Empty it (after a Cut is pasted).
    pub fn clear(&self) {
        let _ = fs::remove_file(&self.file);
    }
}
