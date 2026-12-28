//! Launch bookkeeping independent of process and window system calls.

/// The programs bwm started that have not shown a window yet, each with its path. However long
/// one takes, it is waited for: it leaves the list with its first frame, or when it ends.
#[derive(Default)]
pub struct Children { pending: Vec<(u32, Vec<u8>)> }

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchError {
    Missing,
    Fork,
    /// Another error number.
    Other(i32),
    /// It ended without showing a window, and its wait status is not that of success.
    Ended(i32),
}

/// A window that a frame was composed from.
pub struct Shown { pub id: u64, pub owner: u32 }
/// What the frame's record says of a window.
pub struct Composed { pub id: u64, pub commit: u64, pub pixels: u64 }
/// A child that ended, with its wait status.
pub enum Wait { Exited(u32, i32), Interrupted, Empty }

impl LaunchError {
    pub fn from_errno(errno: i32) -> Self {
        match errno { 2 => Self::Missing, 11 | 12 => Self::Fork, _ => Self::Other(errno) }
    }

    /// Why the program at `path` did not open, as a sentence.
    pub fn reason(&self, path: &str) -> String {
        match self {
            Self::Missing => format!("There is no program at {path}."),
            Self::Fork => format!("There is not enough memory to start {path}, or too many programs are running."),
            Self::Other(errno) => {
                let error = std::io::Error::from_raw_os_error(*errno).to_string();
                format!("{path} could not be started: {}.", error.split(" (os error").next().unwrap_or_default())
            }
            Self::Ended(status) => match status & 0x7f {
                0 => format!("{path} ended with status {} before it opened a window.", status >> 8 & 0xff),
                // SIGILL, SIGTRAP, SIGABRT, SIGBUS, SIGFPE, and SIGSEGV.
                signal @ (4..=8 | 11) => format!("{path} crashed with signal {signal} before it opened a window."),
                signal => format!("{path} was stopped by signal {signal} before it opened a window."),
            },
        }
    }
}

impl Children {
    pub fn track(&mut self, pid: u32, path: &[u8]) {
        self.pending.push((pid, path.to_vec()));
    }
    pub fn is_empty(&self) -> bool { self.pending.is_empty() }
    /// Whether one of the `owners` of windows is still waited for.
    pub fn awaits(&self, mut owners: impl Iterator<Item = u32>) -> bool {
        !self.is_empty() && owners.any(|owner| self.pending.iter().any(|p| p.0 == owner))
    }
    /// Take the children that ended, and return the launches that failed. A program that ended
    /// well without a window did what it was started for.
    pub fn reap(&mut self, mut wait: impl FnMut() -> Wait) -> Vec<(Vec<u8>, LaunchError)> {
        let mut failed = Vec::new();
        loop {
            match wait() {
                Wait::Exited(pid, status) => if let Some(at) = self.pending.iter().position(|p| p.0 == pid) {
                    let (_, path) = self.pending.remove(at);
                    if status != 0 { failed.push((path, LaunchError::Ended(status))); }
                },
                Wait::Interrupted => continue,
                Wait::Empty => return failed,
            }
        }
    }
    pub fn acknowledge(&mut self, windows: &[Shown], frame: &[Composed]) -> Vec<u32> {
        let mut acknowledged = Vec::new();
        self.pending.retain(|(pid, _)| {
            let found = windows.iter().any(|w| w.owner == *pid &&
                frame.iter().any(|e| e.id == w.id && e.commit != 0 && e.pixels != 0));
            if found { acknowledged.push(*pid); }
            !found
        });
        acknowledged
    }
}
