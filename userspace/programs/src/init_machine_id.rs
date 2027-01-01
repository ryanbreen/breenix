//! /etc/machine-id (machine-id(5)): a number that tells this installation from any other. Init makes
//! it at the first start, so an image that many machines are made of holds none, and then leaves it
//! alone. An empty file, and one that says `uninitialized`, are of an installation that has yet to
//! start.

use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Make `file` if the installation has no number yet, of the random one (RFC 9562, version 4) that
/// `source` gives. Whether it did.
pub fn keep(file: &Path, source: &Path) -> io::Result<bool> {
    match fs::read(file) {
        Ok(known) if !matches!(known.trim_ascii(), b"" | b"uninitialized") => return Ok(false),
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut id = fs::read_to_string(source)?;
    id.retain(|digit| digit.is_ascii_hexdigit());
    if id.len() != 32 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let fresh = file.with_file_name(".machine-id.new");
    let _ = fs::remove_file(&fresh);
    let mut out = OpenOptions::new().write(true).create_new(true).mode(0o444).open(&fresh)?;
    out.set_permissions(Permissions::from_mode(0o444))?;
    writeln!(out, "{id}")?;
    out.sync_all()?;
    fs::rename(&fresh, file)?;
    Ok(true)
}
