//! Startup files. Each bsh REPL evaluates the system file (`/etc/bshrc`);
//! an interactive one then evaluates `~/.bshrc` from the account's home.
//! A missing file is silent. An error names the file and line and the shell
//! still starts. A personal file is skipped, with a message, when someone
//! other than the user or root owns it or anyone may write it.
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// The home directory of `uid` in passwd(5) text, if it is absolute.
pub fn account_home(passwd: &[u8], uid: u32) -> Option<PathBuf> {
    passwd.split(|&b| b == b'\n').find_map(|row| {
        let fields: Vec<&[u8]> = row.split(|&b| b == b':').collect();
        let id = std::str::from_utf8(fields.get(2)?).ok()?.parse::<u32>().ok()?;
        let home = std::str::from_utf8(fields.get(5)?).ok()?;
        (id == uid && home.starts_with('/')).then(|| PathBuf::from(home))
    })
}

/// The message for an error at `line` (0 when unknown) of `path`.
pub fn report(path: &Path, line: u32, message: &str) -> String {
    match line {
        0 => format!("bsh: {}: {message}", path.display()),
        line => format!("bsh: {}:{line}: {message}", path.display()),
    }
}

/// Read a file the user owns, if it exists.
fn read_personal(path: &Path, uid: u32) -> Result<Option<String>, String> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if meta.uid() != uid && meta.uid() != 0 {
        return Err(format!("owned by uid {}, not by you or root", meta.uid()));
    }
    if meta.mode() & 0o002 != 0 {
        return Err(String::from("writable by others"));
    }
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(|e| e.to_string())?;
    Ok(Some(text))
}

/// Evaluate the system file, then the personal one, with `eval`, which
/// returns an error's line (0 when unknown) and message. Problems go to `warn`.
pub fn load(
    system: &Path,
    personal: Option<&Path>,
    uid: u32,
    mut eval: impl FnMut(&str) -> Result<(), (u32, String)>,
    mut warn: impl FnMut(String),
) {
    // The system file is root's to protect, as it was before personal files.
    if let Ok(text) = std::fs::read_to_string(system) {
        if let Err((line, message)) = eval(&text) {
            warn(report(system, line, &message));
        }
    }
    let Some(path) = personal else { return };
    match read_personal(path, uid) {
        Ok(None) => {}
        Ok(Some(text)) => {
            if let Err((line, message)) = eval(&text) {
                warn(report(path, line, &message));
            }
        }
        Err(why) => warn(format!("bsh: not loading {}: {why}", path.display())),
    }
}
