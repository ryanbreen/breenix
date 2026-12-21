//! Running bprefs-helper for one change without blocking the window: start
//! it, write its fields once into its standard input straight from the
//! sheet's buffers, then poll for its exit.
use crate::wire::Op;
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};

pub const HELPER: &str = "/usr/libexec/breenix/bprefs-helper";

/// Write the fields in the helper's framing (wire.rs): each a 4-byte
/// little-endian length and then its own bytes, so no copy of a secret is made
/// on the way.
pub fn frame(out: &mut impl Write, fields: &[&[u8]]) -> io::Result<()> {
    for field in fields {
        let len = u32::try_from(field.len()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        out.write_all(&len.to_le_bytes())?;
        out.write_all(field)?;
    }
    Ok(())
}

pub struct Pending {
    child: Child,
}

impl Pending {
    pub fn start(op: Op, fields: &[&[u8]]) -> Result<Pending, String> {
        let mut child = Command::new(HELPER)
            .arg(op.name())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("{HELPER}: {e}"))?;
        let mut stdin = child.stdin.take().ok_or("helper has no standard input")?;
        // A write fails only when the helper has already exited, and then its
        // status and message are the answer.
        let _ = frame(&mut stdin, fields);
        drop(stdin);
        Ok(Pending { child })
    }

    /// The helper's answer once it has exited: done, or the line it wrote.
    pub fn poll(&mut self) -> Option<Result<(), String>> {
        let status = match self.child.try_wait() {
            Ok(Some(status)) => status,
            Ok(None) => return None,
            Err(e) => return Some(Err(format!("{HELPER}: {e}"))),
        };
        if status.success() {
            return Some(Ok(()));
        }
        let mut text = String::new();
        if let Some(mut stderr) = self.child.stderr.take() {
            let _ = stderr.read_to_string(&mut text);
        }
        let line = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("");
        let line = line.strip_prefix("bprefs-helper: ").unwrap_or(line);
        Some(Err(if line.is_empty() { format!("{HELPER}: {status}") } else { line.to_string() }))
    }
}
