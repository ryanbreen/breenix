//! The disks of /etc/fstab, mounted before the services start and without a network. What needs
//! the network (`_netdev`, and shares) waits for the service `shares`.
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// A line that is not of this machine's disks is for the service `shares`. The kinds stand for smb as
/// well, so that mount(1) does not read /etc/shares here.
const LOCAL: [&str; 6] = ["-a", "-v", "-O", "no_netdev", "-t", "nosmb,smb3,cifs,nfs,nfs4"];
const LIMIT: Duration = Duration::from_secs(30);

/// Mount them, print what is to say, and return it for the log. A disk that does not answer holds
/// the start up no longer than `LIMIT`.
pub fn mount() -> Vec<String> {
    let said = Path::new("/run/breenix/disks");
    let lines = mount_by("/sbin/mount", Path::new("/etc/fstab"), said, LIMIT);
    for line in &lines {
        println!("{line}");
    }
    lines
}

fn mount_by(program: &str, table: &Path, said: &Path, limit: Duration) -> Vec<String> {
    let table = fs::read(table).unwrap_or_default();
    let mut rows = table.split(|&b| b == b'\n').map(|row| row.trim_ascii());
    if !rows.any(|row| !row.is_empty() && !row.starts_with(b"#")) {
        return Vec::new();
    }
    let end = match run(program, said, limit) {
        Ok(Some(status)) if status.success() => None,
        Ok(Some(_)) => Some("not every disk of /etc/fstab is mounted; going on".into()),
        Ok(None) => {
            let limit = limit.as_secs();
            Some(format!("the disks of /etc/fstab are not all mounted after {limit} s; going on without them"))
        }
        Err(e) => Some(format!("the disks of /etc/fstab are not mounted: {program}: {e}")),
    };
    let text = String::from_utf8_lossy(&fs::read(said).unwrap_or_default()).into_owned();
    // Mount names each line that is not for now, too.
    let news = text.lines().filter(|line| !line.ends_with(": ignored"));
    news.map(String::from).chain(end).map(|line| format!("[init] {line}")).collect()
}

/// None if it still runs at the limit. Then it goes on, and init reaps it as any other child.
fn run(program: &str, said: &Path, limit: Duration) -> io::Result<Option<ExitStatus>> {
    let out = File::create(said)?;
    let mut mount = Command::new(program);
    mount.args(LOCAL).stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out);
    let mut child = mount.spawn()?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if start.elapsed() >= limit {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_disk_that_is_missing_or_does_not_answer_does_not_stop_the_start() {
        let folder = std::env::temp_dir().join(format!("init-disks-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let (table, said) = (folder.join("fstab"), folder.join("said"));
        let mount = |lines: &str, script: &str| {
            fs::write(&table, lines).unwrap();
            let program = folder.join("mount");
            fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            mount_by(program.to_str().unwrap(), &table, &said, Duration::from_secs(1))
        };
        let disk = "LABEL=photos /photos breenfs defaults 0 2\n";
        assert!(mount(" # a comment\n\n", "echo called").is_empty());
        assert_eq!(mount(disk, "echo \"$*\"; echo '/later : ignored'"), [format!("[init] {}", LOCAL.join(" "))]);
        assert_eq!(
            mount(disk, "echo 'mount: /photos: missing' >&2; exit 32"),
            ["[init] mount: /photos: missing", "[init] not every disk of /etc/fstab is mounted; going on"]
        );
        let start = Instant::now();
        assert_eq!(
            mount(disk, "exec sleep 5"),
            ["[init] the disks of /etc/fstab are not all mounted after 1 s; going on without them"]
        );
        assert!(start.elapsed() < Duration::from_secs(4));
        assert!(mount_by("/nowhere/mount", &table, &said, LIMIT)[0].contains("are not mounted"));
        fs::remove_dir_all(&folder).unwrap();
    }
}
