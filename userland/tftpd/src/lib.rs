//! TFTP exports over an inetd datagram socket or an explicit listener.
#![forbid(unsafe_code)]
mod wire;

use bu_opt::{Arg, Spec};
use bu_sys::{process, Entry};
use std::{
    ffi::{CString, OsString},
    fs::File,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    os::{
        fd::{AsFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    },
    path::{Component, Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
};

const HELP: &str = "Usage: tftpd [OPTIONS] DIRECTORY...
Serve TFTP requests from inetd or start a standalone server.
  -l, --listen          detach and listen on UDP port 69
  -L, --foreground      listen without detaching
  -a, --address=ADDR    listen at numeric ADDR[:PORT] or :PORT
  -s, --secure          change root to the single directory
  -c, --create          allow uploads to create new files
Files must be publicly readable for download or publicly writable for upload.";
const OPTIONS: &[Spec] = &[
    Spec::new("listen", Some('l'), Arg::Flag),
    Spec::new("foreground", Some('L'), Arg::Flag),
    Spec::new("address", Some('a'), Arg::Required),
    Spec::new("secure", Some('s'), Arg::Flag),
    Spec::new("create", Some('c'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

struct Exports {
    directories: Vec<(PathBuf, File)>,
    create: bool,
}

fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}

/// A failure reported through syslog, not standard error, with its own
/// exit status: sysexits(3) EX_USAGE (64) for a bad command line and
/// EX_NOINPUT (66) for a listener that cannot start, as the reference uses.
#[derive(Debug)]
struct Logged {
    status: u8,
    message: String,
}

impl std::fmt::Display for Logged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Logged {}

fn logged(status: u8, message: impl Into<String>) -> io::Error {
    io::Error::other(Logged {
        status,
        message: message.into(),
    })
}

impl Exports {
    fn open(&self, path: &Path, write: bool) -> io::Result<File> {
        for (prefix, root) in &self.directories {
            let relative = match path.strip_prefix(prefix) {
                Ok(tail) => tail,
                Err(_) if path.is_relative() => path,
                Err(_) => continue,
            };
            match self.resolve(root, relative, write) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                result => return result,
            }
        }
        Err(io::ErrorKind::NotFound.into())
    }

    fn resolve(&self, root: &File, path: &Path, write: bool) -> io::Result<File> {
        // Each component is a single openat relative to the pinned directory.
        // Inspect the resulting descriptor to avoid resolving a mutable path twice.
        let mut parent = root.try_clone()?;
        let mut components = path.components().peekable();
        while let Some(component) = components.next() {
            let Component::Normal(name) = component else {
                return Err(denied());
            };
            let entry = Entry {
                parent: Some(&parent),
                name: Path::new(name),
            };
            if components.peek().is_some() {
                parent = entry.open_directory()?;
                continue;
            }
            let file = if write {
                match entry.open_write_nofollow() {
                    Err(e) if self.create && e.kind() == io::ErrorKind::NotFound => {
                        return entry.create_new(0o666)
                    }
                    other => other?,
                }
            } else {
                entry.open_read_nofollow()?
            };
            let stat = file.metadata()?;
            let required = if write { 0o002 } else { 0o004 };
            if !stat.is_file() || stat.mode() & required == 0 {
                return Err(denied());
            }
            return Ok(file);
        }
        Err(denied())
    }
}

fn exports(paths: &[&std::ffi::OsStr], secure: bool, create: bool) -> io::Result<Exports> {
    let privileged = bu_sys::user_ids().1 == 0;
    let ids = if privileged {
        #[cfg(target_os = "breenix")]
        let account = bu_sys::identity::session::account_by_uid(Path::new("/"), 65534)
            .filter(|a| a.name == "nobody");
        #[cfg(not(target_os = "breenix"))]
        let account = bu_sys::identity::user_by_name(b"nobody");
        let account = account
            .filter(|a| a.uid != 0 && a.gid != 0)
            .ok_or_else(denied)?;
        Some((account.uid, account.gid))
    } else {
        None
    };
    if secure {
        process::chroot(&CString::new(paths[0].as_bytes())?)?;
        std::env::set_current_dir("/")?;
    }
    if let Some((uid, gid)) = ids {
        process::setgroups(&[])?;
        process::setgid(gid)?;
        process::setuid(uid)?;
    }
    if create {
        bu_sys::replace_umask(0);
    }
    let mut directories = Vec::new();
    for path in paths {
        let name = if secure {
            Path::new("/")
        } else {
            Path::new(path)
        };
        let dir = Entry { parent: None, name }.open_directory()?;
        directories.push((name.to_owned(), dir));
    }
    Ok(Exports {
        directories,
        create,
    })
}

fn inherited() -> io::Result<UdpSocket> {
    io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map(UdpSocket::from)
}

// RFC 1350 §4. The peer confirms receipt of our chosen TID with
// its first valid response. That response competes with eviction.
struct Worker {
    peer: std::net::IpAddr,
    claimed: Arc<AtomicBool>,
    wake: io::PipeWriter,
    thread: JoinHandle<()>,
}

fn admit(workers: &mut Vec<Worker>, peer: SocketAddr) -> bool {
    workers.retain(|w| !w.thread.is_finished());
    // Leave room for another address even if this one completes handshakes.
    let same = workers.iter().filter(|w| w.peer == peer.ip()).count() >= 7;
    if workers.len() < 8 && !same {
        return true;
    }
    let Some(index) = workers
        .iter()
        .position(|w| (!same || w.peer == peer.ip()) && !w.claimed.swap(true, Ordering::AcqRel))
    else {
        return false;
    };
    let old = workers.remove(index);
    drop(old.wake);
    // Join before spawning so the replacement uses the vacated slot.
    let _ = old.thread.join();
    true
}

fn run(args: &[OsString], parsed: bu_opt::Parsed<'_>) -> io::Result<()> {
    let has = |key| parsed.options.iter().any(|o| o.name == key);
    if has("help") {
        return writeln!(io::stdout(), "{HELP}");
    }
    if has("version") {
        return writeln!(
            io::stdout(),
            "{}",
            bu_diag::version_line("tftpd", env!("CARGO_PKG_VERSION"))
        );
    }
    if parsed.operands.is_empty() {
        return Err(io::Error::other(
            "specify export directories, exactly one with -s",
        ));
    }
    if has("secure") && parsed.operands.len() != 1 {
        return Err(logged(64, "-s exports exactly one directory"));
    }

    let foreground = has("foreground");
    let standalone = foreground || has("listen");
    let mut address = SocketAddr::from((Ipv4Addr::UNSPECIFIED, 69));
    if let Some(raw) = parsed
        .options
        .iter()
        .rev()
        .find(|o| o.name == "address")
        .and_then(|o| o.value)
    {
        if !standalone {
            return Err(io::Error::other("-a requires -l or -L"));
        }
        let invalid = || logged(66, "invalid listen address");
        let addr = raw.to_str().ok_or_else(invalid)?;
        address = if let Some(number) = addr.strip_prefix(':') {
            SocketAddr::from((
                Ipv4Addr::UNSPECIFIED,
                number.parse::<u16>().map_err(|_| invalid())?,
            ))
        } else if let Ok(ip) = addr.parse() {
            SocketAddr::new(ip, 69)
        } else {
            addr.parse().map_err(|_| invalid())?
        };
    }
    // Bind before detaching so the exit status reports a bind failure.
    let listener = if !standalone || (foreground && std::env::var_os("TFTPD_BOUND_FD0").is_some()) {
        inherited()?
    } else {
        UdpSocket::bind(address)
            .map_err(|e| logged(66, format!("cannot listen on {address}: {e}")))?
    };
    if standalone && !foreground {
        let mut child = Command::new(std::env::current_exe()?);
        child
            .arg0("tftpd")
            .arg("-L")
            .args(args)
            .env("TFTPD_BOUND_FD0", "1")
            .stdin(OwnedFd::from(listener))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        bu_sys::launch::new_session(&mut child, false);
        child.spawn()?;
        return Ok(());
    }
    let local = listener.local_addr()?;
    let exports = Arc::new(exports(&parsed.operands, has("secure"), has("create"))?);
    let mut workers = Vec::new();
    loop {
        let mut packet = [0; 513];
        let (n, peer) = listener.recv_from(&mut packet)?;
        // RFC 1350 §2. Leave excess requests unanswered so the peer
        // can retry when a worker finishes. ERROR ends the transfer.
        if admit(&mut workers, peer) {
            let exports = Arc::clone(&exports);
            let (cancel, wake) = io::pipe()?;
            let claimed = Arc::new(AtomicBool::new(false));
            let claim = claimed.clone();
            let thread = std::thread::Builder::new().spawn(move || {
                let _ = wire::serve(&exports, local, peer, &packet[..n], cancel, &claim);
            })?;
            workers.push(Worker {
                peer: peer.ip(),
                claimed,
                wake,
                thread,
            });
        }
        if !standalone {
            // inetd.conf(5) defaults to 40 launches per minute. Two idle
            // seconds between launches leave headroom for spaced requests.
            while !bu_sys::terminal::poll_inputs(&[listener.as_fd()], 2000)?[0] {
                if workers.iter().all(|w| w.thread.is_finished()) {
                    return Ok(());
                }
            }
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(parsed) => match run(&args, parsed) {
            Err(e) if e.get_ref().is_some_and(|inner| inner.is::<Logged>()) => {
                let failure = e
                    .into_inner()
                    .and_then(|inner| inner.downcast::<Logged>().ok());
                let Some(failure) = failure else {
                    return ExitCode::FAILURE;
                };
                // LOG_DAEMON | LOG_ERR
                let _ = bu_syslog::local(27, b"tftpd", failure.message.as_bytes());
                ExitCode::from(failure.status)
            }
            result => bu_sys::finish("tftpd", result),
        },
        Err(msg) => {
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"tftpd: ");
            let _ = err.write_all(msg.as_bytes());
            let _ = writeln!(err);
            ExitCode::from(74)
        }
    }
}
