use bu_case::{Case, Suite};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::{fs::OpenOptionsExt, process::ExitStatusExt},
    path::Path,
    process::{Child, Command, Stdio},
};

pub fn privileged(suite: &Suite) -> Result<bool, String> {
    let count = suite
        .cases
        .iter()
        .filter(|c| c.env.contains_key("BTEST_ROOT"))
        .count();
    if count == 0 {
        return Ok(false);
    }
    if !suite
        .cases
        .iter()
        .all(|c| c.env.get("BTEST_ROOT").is_some_and(|v| v == "1"))
    {
        return Err("BTEST_ROOT=1 must cover the entire privileged suite".into());
    }
    Ok(true)
}

/// Hold the snapshot outside the case process group. Check the kernel through
/// uname even when the child fails, and restore before returning any error.
pub fn hostname<T>(case: &Case, run: impl FnOnce() -> T) -> io::Result<T> {
    let saved = bu_sys::system_fields()?;
    let original = &saved[1];
    let initial = case.env.get("BTEST_HOST_INITIAL").unwrap_or(original);
    let expected = case.env.get("BTEST_HOST_EXPECT").unwrap_or(initial);
    if initial != expected && original == expected {
        return Err(io::Error::other("trial name already in use"));
    }
    if initial != original {
        bu_sys::set_hostname(initial.as_encoded_bytes())?;
    }
    let result = run();
    let observed = bu_sys::system_fields();
    bu_sys::set_hostname(original.as_encoded_bytes())?;
    if &bu_sys::system_fields()?[1] != original {
        return Err(io::Error::other("hostname restoration failed"));
    }
    if &observed?[1] != expected {
        return Err(io::Error::other("unexpected node name after command"));
    }
    Ok(result)
}

pub fn worker() -> io::Result<()> {
    io::stdout().write_all(b"+")?;
    io::stdout().flush()?;
    io::copy(&mut io::stdin(), &mut io::sink())?;
    Ok(())
}

struct Worker {
    child: Child,
    name: String,
    executable: std::path::PathBuf,
}
impl Worker {
    fn start(scratch: &Path, role: char) -> io::Result<Self> {
        let parent = std::process::id();
        let name = format!("bt{parent:x}{role}");
        let path = scratch.join(&name);
        {
            let mut dest = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o700)
                .open(&path)?;
            io::copy(&mut fs::File::open(std::env::current_exe()?)?, &mut dest)?;
        }
        let child = Command::new(&path)
            .arg("__fixture")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut worker = Self {
            child,
            name,
            executable: path,
        };
        let mut ready = [0];
        worker.child.stdout.take().unwrap().read_exact(&mut ready)?;
        let stat = bu_proc::Proc::new("/").stat(worker.child.id())?;
        if ready != [b'+']
            || stat.pid != worker.child.id()
            || stat.ppid != parent
            || stat.comm != worker.name.as_bytes()
        {
            return Err(io::Error::other("fixture identity mismatch"));
        }
        Ok(worker)
    }
    fn finish(&mut self, expected: Option<i32>) -> io::Result<()> {
        drop(self.child.stdin.take());
        let status = self.child.wait()?;
        if status.signal() != expected || (expected.is_none() && !status.success()) {
            return Err(io::Error::other(format!(
                "fixture {}: expected {expected:?}, got {status}",
                self.name
            )));
        }
        Ok(())
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if self.child.stdin.take().is_some() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub struct Tree {
    first: Worker,
    peer: Worker,
    expected: Option<i32>,
}
impl Tree {
    pub fn start(case: &Case, dir: &Path) -> io::Result<Option<Self>> {
        let Some(mode) = case.env.get("BTEST_PROCESS") else {
            return Ok(None);
        };
        let expected = if mode == "alive" {
            None
        } else {
            Some(
                mode.to_str()
                    .and_then(|v| v.parse().ok())
                    .filter(|n| (1..=64).contains(n))
                    .ok_or_else(|| io::Error::other("invalid fixture signal"))?,
            )
        };
        Ok(Some(Self {
            first: Worker::start(dir, 'a')?,
            peer: Worker::start(dir, 'b')?,
            expected,
        }))
    }
    pub fn expand(&self, data: &[u8]) -> Vec<u8> {
        let mut result = data.to_vec();
        for (key, value) in [
            ("{pid}", self.first.child.id().to_string()),
            ("{name}", self.first.name.clone()),
            ("{peer_pid}", self.peer.child.id().to_string()),
            ("{peer}", self.peer.name.clone()),
            ("{parent}", std::process::id().to_string()),
        ] {
            let mut pos = 0;
            while let Some(i) = result[pos..]
                .windows(key.len())
                .position(|w| w == key.as_bytes())
            {
                pos += i;
                result.splice(pos..pos + key.len(), value.bytes());
                pos += value.len();
            }
        }
        // The fixture argv[0] comes from the launch, independently of procfs.
        let key = b"{fixture_exe}";
        if let Some(i) = result.windows(key.len()).position(|w| w == key) {
            result.splice(
                i..i + key.len(),
                self.first
                    .executable
                    .as_os_str()
                    .as_encoded_bytes()
                    .iter()
                    .copied(),
            );
        }
        result
    }
    pub fn finish(mut self) -> io::Result<()> {
        self.first.finish(self.expected)?;
        self.peer.finish(None)
    }
}

/// Expand only explicitly requested numeric fields. Delimiters and
/// surrounding bytes must still compare exactly.
pub fn times(expected: &[u8], actual: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut rest = expected;
    while let Some(n) = rest.windows(6).position(|w| w == b"{time}") {
        out.extend_from_slice(&rest[..n]);
        let value = actual.get(out.len()..).unwrap_or_default();
        let digits = |s: &[u8]| s.iter().take_while(|v| v.is_ascii_digit()).count();
        let mut len = digits(value);
        if len == 0 {
            return Err("expected unsigned time".into());
        }
        if value.get(len) == Some(&b'.') && value.get(len + 1).is_some_and(u8::is_ascii_digit) {
            len += 1 + digits(&value[len + 1..]);
        }
        out.extend_from_slice(&value[..len]);
        rest = &rest[n + 6..];
    }
    out.extend_from_slice(rest);
    Ok(out)
}
