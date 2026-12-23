//! Running bprefs-helper for one change without blocking the window: start
//! it, wait for its answer in a job, and write its fields once into its
//! standard input straight from the sheet's buffers.
use crate::wire::Op;
use breengel::job::Job;
use std::io::{self, Write};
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
    answer: Job<Result<(), String>>,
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
        // The thread comes first: without one to hear the answer, the helper gets no request.
        let answer = Job::start("helper-answer", move |_| answer(child)).map_err(|e| format!("{HELPER}: {e}"))?;
        // A write fails only when the helper has already exited, and then its
        // status and message are the answer.
        let _ = frame(&mut stdin, fields);
        Ok(Pending { answer })
    }

    /// The helper's answer once it has exited: done, or the line it wrote.
    pub fn poll(&mut self) -> Option<Result<(), String>> {
        let answer = self.answer.poll()?;
        Some(answer.unwrap_or_else(|_| Err(format!("{HELPER}: its answer was lost"))))
    }
}

/// Wait for the helper to exit.
fn answer(child: Child) -> Result<(), String> {
    let out = child.wait_with_output().map_err(|e| format!("{HELPER}: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr);
    let line = text.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("");
    let line = line.strip_prefix("bprefs-helper: ").unwrap_or(line);
    Err(if line.is_empty() { format!("{HELPER}: {}", out.status) } else { line.to_string() })
}
