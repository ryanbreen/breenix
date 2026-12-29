//! What a case leaves running. The end of a case ends its process group, but a server has a
//! session of its own, and its parent is soon init. Left alone, it would count towards the
//! account's processes and hold its port or socket, so that later cases fail.
//!
//! A process is a case's by where it is and by who started it, never by its name: the case's
//! own folder is a value in its environment, such as HOME, or it works or has its root below that
//! folder, or its parent or the leader of its session is such a process. Every folder is new and
//! has the run's ID, so no process from before has it.

use bu_proc::Proc;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// A process, and the time it started, because another can get its number.
type Found = (u32, Option<i128>);

/// proc_pid_stat(5): the session, and the start time.
const SESSION: usize = 6;
const STARTED: usize = 22;

/// Ends what a run's cases have left, however the run ends.
pub struct Leftovers(pub PathBuf);

impl Drop for Leftovers {
    fn drop(&mut self) {
        end(&self.0);
    }
}

/// End what the case with this folder has left.
pub fn end(folder: &Path) {
    let proc = Proc::new("/");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        // One of them can start another before it ends, so look until there is none.
        let left = match left(&proc, folder) {
            Ok(left) if left.is_empty() => return,
            Ok(left) => left,
            Err(e) => return eprintln!("btest: look for what {} left: {e}", folder.display()),
        };
        if Instant::now() >= deadline {
            let pids: Vec<_> = left.iter().map(|(pid, _)| pid.to_string()).collect();
            let folder = folder.display();
            return eprintln!(
                "btest: {folder} left processes that do not end: {}",
                pids.join(" ")
            );
        }
        for (pid, started) in left {
            let same = proc
                .stat(pid)
                .is_ok_and(|stat| stat.field(STARTED) == started);
            if let (true, Ok(pid)) = (same, i32::try_from(pid)) {
                let _ = bu_sys::process::kill(pid, bu_sys::signal::SIGKILL);
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// The processes of the case with this folder, and those that they started.
fn left(proc: &Proc, folder: &Path) -> std::io::Result<Vec<Found>> {
    // A zombie has ended, and only waits for its parent.
    let running = proc.select(|stat| !matches!(stat.state, b'Z' | b'X'))?;
    let own = std::process::id();
    let mut found: BTreeSet<u32> = running
        .iter()
        .map(|stat| stat.pid)
        .filter(|&pid| pid != own && within(proc, pid, folder))
        .collect();
    loop {
        let before = found.len();
        for stat in running.iter().filter(|stat| stat.pid != own) {
            let leader = stat.field(SESSION).and_then(|id| u32::try_from(id).ok());
            if found.contains(&stat.ppid) || leader.is_some_and(|id| found.contains(&id)) {
                found.insert(stat.pid);
            }
        }
        if found.len() == before {
            break;
        }
    }
    let ours = running.iter().filter(|stat| found.contains(&stat.pid));
    Ok(ours.map(|stat| (stat.pid, stat.field(STARTED))).collect())
}

/// Whether the process has the folder in its environment, or is in it. Of another account's
/// process neither can be read, and this one could not end it either.
fn within(proc: &Proc, pid: u32, folder: &Path) -> bool {
    let named = |text: Vec<u8>| {
        text.split(|&byte| byte == 0).any(|entry| {
            let value = entry
                .iter()
                .position(|&byte| byte == b'=')
                .map(|at| &entry[at + 1..]);
            value.is_some_and(|value| Path::new(OsStr::from_bytes(value)).starts_with(folder))
        })
    };
    proc.text(format!("{pid}/environ")).is_ok_and(named)
        || ["cwd", "root"].iter().any(|link| {
            proc.read_link(format!("{pid}/{link}"))
                .is_ok_and(|place| place.starts_with(folder))
        })
}

#[cfg(all(test, any(target_os = "linux", target_os = "breenix")))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    /// Run a script that prints the numbers of what it starts, as a case in `folder`.
    fn numbers(folder: &Path, script: &str) -> Vec<u32> {
        let mut shell = Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir("/")
            .env("HOME", folder)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(shell.stdout.take().unwrap()).lines();
        let numbers = lines
            .map(|line| line.unwrap().trim().parse().unwrap())
            .collect();
        shell.wait().unwrap();
        numbers
    }

    #[test]
    fn a_server_and_what_it_started_end_and_another_folder_s_stays() {
        let root = std::env::temp_dir().join(format!("btest-leftovers-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let root = crate::Stage(root);
        let (case, other) = (root.0.join("case"), root.0.join("case-2"));
        for folder in [&case, &other] {
            std::fs::create_dir(folder).unwrap();
        }
        // The server has its own session, and its worker has no trace of the case itself.
        let server = "setsid sh -c 'env -i sleep 300 > /dev/null & echo $!; echo $$; \
                      exec sleep 300 > /dev/null' &";
        let ours = [
            numbers(&case, server),
            // One without the folder in its environment, which works there.
            numbers(&case, "cd; env -i setsid sleep 300 > /dev/null & echo $!"),
        ]
        .concat();
        let theirs = numbers(&other, "setsid sleep 300 > /dev/null & echo $!");
        assert_eq!((ours.len(), theirs.len()), (3, 1));
        let proc = Proc::new("/");
        let runs = |pid: &u32| proc.stat(*pid).is_ok_and(|stat| stat.state != b'Z');
        assert!(ours.iter().chain(&theirs).all(runs));
        end(&case);
        assert!(!ours.iter().any(runs));
        assert!(theirs.iter().all(runs));
        drop(Leftovers(other));
        assert!(!theirs.iter().any(runs));
    }
}
