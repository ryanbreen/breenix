use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
fn table(path: &std::path::Path) -> std::io::Result<String> {
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(1048577)
        .read_to_string(&mut text)?;
    if text.len() > 1048576 {
        return Err(std::io::Error::other("oversized table"));
    }
    Ok(text)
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
    for share in smbfs::shares::plan_mount_all(&shares, &mounts) {
        if mounted_now.contains(&share.directory) {
            continue;
        }
        if mount_smb(&share.source, &share.directory, &share.options, true).is_err() {
            eprintln!("mount: failed to mount {}", share.directory);
            failed = true;
        } else {
            mounted_now.push(share.directory.clone());
        }
    }
    if failed {
        Err(String::new())
    } else {
        Ok(())
    }
}

pub fn mount_smb(
    source: &str,
    directory: &str,
    options: &str,
    quiet_errors: bool,
) -> Result<(), String> {
    smbfs::parse_mount_options(source, options).map_err(str::to_owned)?;
    let mut command = Command::new("/sbin/smbfsd");
    command
        .args([source, directory, options])
        .stdout(Stdio::piped());
    if quiet_errors {
        command.stderr(Stdio::null());
    }
    let mut child = command.spawn().map_err(|e| format!("start smbfsd: {e}"))?;
    let mut line = String::new();
    BufReader::new(child.stdout.take().ok_or("missing daemon output")?)
        .take(4096)
        .read_line(&mut line)
        .map_err(|e| format!("daemon output: {e}"))?;
    if !line.starts_with("READY dialect=") || !line.ends_with('\n') {
        let _ = child.wait();
        return Err("smbfsd failed before mounting".into());
    }
    print!("{line}");
    Ok(())
}
