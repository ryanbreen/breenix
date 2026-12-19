use bu_case::{Case, Suite};
use std::{
    fs,
    io::{self, Read, Write},
    os::unix::{fs::OpenOptionsExt, process::ExitStatusExt},
    path::Path,
    process::{Child, Command, Stdio},
};

/// Require a non-loopback gateway from the guest's active IPv4 default route.
pub fn gateway() -> io::Result<std::net::Ipv4Addr> {
    let mut routes = String::new();
    fs::File::open("/proc/net/route")?
        .take(65536)
        .read_to_string(&mut routes)?;
    for line in routes.lines().skip(1) {
        let row: Vec<_> = line.split_ascii_whitespace().collect();
        if row.len() == 11
            && row[1] == "00000000"
            && row[7] == "00000000"
            && u32::from_str_radix(row[3], 16).is_ok_and(|flags| flags & 3 == 3)
        {
            let n = u32::from_str_radix(row[2], 16).map_err(io::Error::other)?;
            let ip = std::net::Ipv4Addr::from(n.to_le_bytes());
            if !ip.is_unspecified() && !ip.is_loopback() {
                return Ok(ip);
            }
        }
    }
    Err(io::Error::other("no IPv4 gateway"))
}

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

/// Identify loopback independently of hostname's flags lookup.
/// Breenix names the loopback interface lo and its aliases lo:LABEL.
pub fn interface_list() -> io::Result<Vec<u8>> {
    use libbreenix::{
        netdev::{self, InterfaceRequest},
        types::Fd,
    };
    use std::{
        net::{Ipv4Addr, UdpSocket},
        os::fd::AsRawFd,
    };

    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let mut rows = [InterfaceRequest::new(""); 16];
    let fd = Fd::from_raw(socket.as_raw_fd() as u64);
    let count = netdev::configured(fd, &mut rows).map_err(|e| io::Error::other(e.to_string()))?;
    if count >= rows.len() {
        return Err(io::Error::other("truncated interface fixture"));
    }
    let mut expected = Vec::new();
    for row in &rows[..count] {
        if row.name() != "lo" && !row.name().starts_with("lo:") {
            let mut flags = *row;
            netdev::interface(fd, netdev::SIOCGIFFLAGS, &mut flags)
                .map_err(|e| io::Error::other(e.to_string()))?;
            if flags.half() & netdev::IFF_UP != 0 {
                write!(expected, "{} ", Ipv4Addr::from(row.ip()))?;
            }
        }
    }
    if expected.is_empty() {
        return Err(io::Error::other(
            "address case requires a configured network",
        ));
    }
    Ok(expected)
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
    pub fn check_nice(&self, expected: i32) -> io::Result<()> {
        use bu_sys::process::{getpriority, Scope};
        let actual = getpriority(Scope::Process, self.first.child.id())?;
        let peer = getpriority(Scope::Process, self.peer.child.id())?;
        if actual != expected || peer == expected {
            return Err(io::Error::other(format!(
                "expected nice {expected} on selected worker only, got {actual} and {peer}"
            )));
        }
        Ok(())
    }
    pub fn finish(mut self) -> io::Result<()> {
        self.first.finish(self.expected)?;
        self.peer.finish(None)
    }
}
