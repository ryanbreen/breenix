//! The set-group-ID commands open only terminal devices from login records.
use crate::Record;
use std::{
    ffi::OsStr,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, IsTerminal},
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

/// Never join an operand to /dev. Accept numbered PTYs, local ttys, and the console.
pub fn terminal(record: &Record, nonblocking: bool) -> io::Result<(File, Metadata)> {
    let line = &record.line;
    let valid = line == b"console"
        || line
            .strip_prefix(b"pts/")
            .is_some_and(|s| !s.is_empty() && s.iter().all(u8::is_ascii_digit))
        || line
            .strip_prefix(b"tty")
            .is_some_and(|s| !s.is_empty() && s.iter().all(u8::is_ascii_alphanumeric));
    if !valid || !record.active() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = Path::new("/dev").join(OsStr::from_bytes(line));
    let before = fs::symlink_metadata(&path)?;
    if !before.file_type().is_char_device() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut flags = bu_sys::terminal::O_NOCTTY | bu_sys::OpenFlags::NOFOLLOW as i32;
    if nonblocking {
        flags |= bu_sys::OpenFlags::NONBLOCK as i32;
    }
    let file = OpenOptions::new()
        .write(true)
        .custom_flags(flags)
        .open(path)?;
    let meta = file.metadata()?;
    if !file.is_terminal()
        || (meta.dev(), meta.ino(), meta.rdev()) != (before.dev(), before.ino(), before.rdev())
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok((file, meta))
}

/// Use the real identity, never a name supplied through the environment.
pub fn sender() -> (Vec<u8>, Vec<u8>) {
    let uid = bu_sys::user_ids().0;
    let mut from = bu_sys::owner_name(uid)
        .unwrap_or_else(|| uid.to_string().into())
        .into_encoded_bytes();
    from.push(b'@');
    if let Ok(fields) = bu_sys::system_fields() {
        from.extend_from_slice(fields[1].as_bytes());
    }
    let line = (0..=2)
        .find_map(bu_sys::identity::session::terminal_name)
        .map_or_else(|| b"?".to_vec(), |s| OsStr::new(&s).as_bytes().to_vec());
    (printable(&from), printable(&line))
}

/// Quote invalid bytes and C1 controls byte by byte in octal.
pub fn printable(bytes: &[u8]) -> Vec<u8> {
    use io::Write;
    let mut out = Vec::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\n' | '\t' | '\x07' => out.push(c as u8),
                '\0'..='\x1f' | '\x7f' => out.extend([b'^', c as u8 ^ 64]),
                '\u{80}'..='\u{9f}' => write!(out, "\\302\\{:03o}", c as u8).unwrap(),
                _ => out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
            }
        }
        for b in chunk.invalid() {
            write!(out, "\\{b:03o}").unwrap();
        }
    }
    out
}
