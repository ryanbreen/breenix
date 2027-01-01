//! /etc/machine-id (machine-id(5)): a number that tells this installation from any other. Init makes
//! it at the first start, so an image that many machines are made of holds none, and then leaves it
//! alone. An empty file, and one that says `uninitialized`, are of an installation that has yet to
//! start. Where such a file is there and cannot be written, the number is one for this start alone.

use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

#[derive(Debug, PartialEq)]
pub enum Number {
    /// The installation has one.
    Known,
    /// It has one from now on.
    Made,
    /// It has one until it is turned off.
    ForThisStart,
}

/// Make `file` if the installation has no number yet, of the random one (RFC 9562, version 4) that
/// `source` gives. If an empty file is there and cannot be written, `start`, which does not outlive
/// this start, gets the number, and `bind` puts that over it.
pub fn keep(file: &Path, source: &Path, start: &Path, bind: impl FnOnce(&Path, &Path) -> io::Result<()>) -> io::Result<Number> {
    let empty = match fs::read(file) {
        Ok(known) if !matches!(known.trim_ascii(), b"" | b"uninitialized") => return Ok(Number::Known),
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    let mut id = fs::read_to_string(source)?;
    id.retain(|digit| digit.is_ascii_hexdigit());
    if id.len() != 32 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    match write(file, &id) {
        Ok(()) => Ok(Number::Made),
        Err(_) if empty => write(start, &id).and_then(|()| bind(start, file)).map(|()| Number::ForThisStart),
        Err(error) => Err(error),
    }
}

/// The whole number is in `file`, or nothing changes.
fn write(file: &Path, id: &str) -> io::Result<()> {
    let fresh = file.with_file_name(".machine-id.new");
    let _ = fs::remove_file(&fresh);
    let mut out = OpenOptions::new().write(true).create_new(true).mode(0o444).open(&fresh)?;
    out.set_permissions(Permissions::from_mode(0o444))?;
    writeln!(out, "{id}")?;
    out.sync_all()?;
    fs::rename(&fresh, file)
}
