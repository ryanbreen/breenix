use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
/// The table at `path`. A mount's source in `/proc/mounts` has any bytes that
/// mount(2) was given.
fn table(path: &std::path::Path) -> std::io::Result<String> {
    let mut text = Vec::new();
    std::fs::File::open(path)?
        .take(1048577)
        .read_to_end(&mut text)?;
    if text.len() > 1048576 {
        return Err(std::io::Error::other("oversized table"));
    }
    Ok(String::from_utf8_lossy(&text).into_owned())
}

/// The directory that `path` leads to, as `/proc/mounts` names it.
fn resolved(path: &str) -> String {
    let path = Path::new(path);
    // The root of a mounted share cannot be read while its server is away.
    // The name in the directory above it can.
    let above = || -> Option<PathBuf> {
        Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?))
    };
    let found = path.canonicalize().ok().or_else(above);
    found.as_deref().unwrap_or(path).to_string_lossy().into_owned()
}

pub fn mount_all_from(path: &std::path::Path) -> Result<(), String> {
    let contents = match table(path) {
        Ok(table) => table,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("read /etc/shares: {e}")),
    };
    let (shares, errors) = smbfs::shares::parse_shares(&contents);
    let mut failed = !errors.is_empty();
    for error in errors {
        eprintln!("mount: /etc/shares line {}: {}", error.line, error.message);
    }
    let mounts = table(std::path::Path::new("/proc/mounts"))
        .map_err(|e| format!("read /proc/mounts: {e}"))?;
    let mut mounted_now = Vec::new();
    for (directory, share) in smbfs::shares::plan_mount_all(&shares, &mounts, resolved) {
        if mounted_now.contains(&directory) {
            continue;
        }
        if let Err(cause) = mount_smb(&share.source, &share.directory, &share.options) {
            eprintln!("mount: failed to mount {}: {cause}", share.directory);
            failed = true;
        } else {
            mounted_now.push(directory);
        }
    }
    if failed {
        Err(String::new())
    } else {
        Ok(())
    }
}

/// Start the daemon of a share and wait until it has mounted it. The error is
/// what the daemon said. The daemon keeps none of the caller's outputs, so who
/// reads them to their end does not wait for the unmount.
pub fn mount_smb(source: &str, directory: &str, options: &str) -> Result<(), String> {
    smbfs::parse_mount_options(source, options).map_err(str::to_owned)?;
    let mut command = Command::new("/sbin/smbfsd");
    command
        .args(["--serve", source, directory, options])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("start smbfsd: {e}"))?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().ok_or("missing daemon output")?)
        .take(4096)
        .read_line(&mut line)
        .map_err(|e| format!("daemon output: {e}"))?;
    if !line.starts_with("READY dialect=") || !line.ends_with('\n') {
        let mut said = String::new();
        if let Some(errors) = child.stderr.take() {
            let _ = errors.take(4096).read_to_string(&mut said);
        }
        let _ = child.wait();
        let said = said.trim().trim_start_matches("smbfsd: ");
        return Err(if said.is_empty() { "smbfsd failed before mounting" } else { said }.into());
    }
    print!("{line}");
    Ok(())
}
