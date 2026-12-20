//! An uncatchable signal skips destructors. Fork before acquiring the
//! process-local mutex, and let a pipe close notify a second lock holder.
//! The single-threaded command sends a one-byte completion signal.
use super::*;
use bu_sys::shell::{self, Fork};
use std::io::{self, Read, Write};

fn watch(root: &Path, mut reader: io::PipeReader, staged: bool) -> Result<()> {
    if reader.read(&mut [0]).map_err(ioerr)? != 0 {
        return Ok(());
    }
    // Writer exited without disarming. Serialize with any subsequent writer
    // before touching its scratch names. Leave the record-lock inode in place.
    // The lock also ends the journal of the writer, or fails and leaves it.
    let _lock = ac::Lock::acquire_prefix(root)?;
    if staged {
        ac::journal::scratch(root, &mut ac::journal::no_hook)?;
    }
    fs::File::open(root.join("etc"))
        .and_then(|f| f.sync_all())
        .map_err(ioerr)
}

/// For an operation that publishes without a journal. The cleaner removes its
/// staged files.
pub fn guarded(root: &Path, operation: impl FnOnce() -> Result<()>) -> Result<()> {
    with_cleaner(root, operation, true)
}

/// For an operation with a journal, which also accounts for the staged files.
pub fn journaled(root: &Path, operation: impl FnOnce() -> Result<()>) -> Result<()> {
    with_cleaner(root, operation, false)
}

fn with_cleaner(root: &Path, operation: impl FnOnce() -> Result<()>, staged: bool) -> Result<()> {
    let (reader, mut writer) = io::pipe().map_err(ioerr)?;
    let pid = match shell::fork().map_err(ioerr)? {
        Fork::Child => {
            drop(writer);
            std::process::exit(i32::from(watch(root, reader, staged).is_err()))
        }
        Fork::Parent(pid) => pid,
    };
    drop(reader);
    // A foreground process group signal must not kill the cleaner alongside
    // the writer. Establish its group before the first scratch creation.
    #[cfg(target_os = "breenix")]
    let ready = libbreenix::process::setpgid(pid, 0).map_err(|e| e.to_string());
    #[cfg(not(target_os = "breenix"))]
    let ready: Result<()> = Ok(());
    let result = ready.and_then(|_| operation());
    if result.is_ok() {
        let _ = writer.write_all(b".");
    }
    drop(writer);
    let (_, status) = shell::wait(pid, true, false)
        .map_err(ioerr)?
        .ok_or("missing account cleanup status")?;
    // After a failed operation, its own error says more.
    result?;
    if !status.success() {
        return Err("account cleanup failed".into());
    }
    Ok(())
}
