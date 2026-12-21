//! Socket activation following GNU inetutils, chapter 19.
#![forbid(unsafe_code)]
mod config;
mod worker;
use bu_opt::{Arg, Spec};
use bu_sys::signal::{sigaction, Sigaction, SIGCHLD, SIGHUP};
use config::Service;
use std::{
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket},
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    process::{Child, Command, ExitCode, Stdio},
    time::{Duration, Instant},
};

const HELP: &str = "Usage: inetd [-d] [FILE | DIRECTORY]...
Start configured services when their sockets receive requests.
  -d, --debug   stay in the foreground and report bound sockets
      --once    serve one request in the foreground and wait for its child
  -?, --help    display this description
  -V, --version display the package version
Defaults to /etc/inetd.conf and /etc/inetd.d. Send SIGHUP to reload.";
fn bad(msg: &str) -> io::Error {
    io::Error::other(msg)
}
fn number<T: std::str::FromStr>(bytes: &[u8]) -> Option<T> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

enum Socket {
    Tcp(TcpListener),
    Udp(UdpSocket),
}
impl AsFd for Socket {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Tcp(s) => s.as_fd(),
            Self::Udp(s) => s.as_fd(),
        }
    }
}
impl Socket {
    fn bind(s: &Service) -> io::Result<Self> {
        if s.udp {
            UdpSocket::bind(s.address).map(Self::Udp)
        } else {
            let listener = TcpListener::bind(s.address)?;
            listener.set_nonblocking(!s.wait)?;
            Ok(Self::Tcp(listener))
        }
    }
    fn addr(&self) -> io::Result<SocketAddr> {
        match self {
            Self::Tcp(s) => s.local_addr(),
            Self::Udp(s) => s.local_addr(),
        }
    }
    fn start(&self, s: &Service) -> io::Result<Child> {
        let (fd, kind) = match self {
            Self::Tcp(listener) if !s.wait => {
                let stream = listener.accept()?.0;
                stream.set_nonblocking(false)?;
                (OwnedFd::from(stream), "connected")
            }
            Self::Tcp(_) => (self.as_fd().try_clone_to_owned()?, "accept"),
            Self::Udp(_) => (self.as_fd().try_clone_to_owned()?, "udp"),
        };
        let mut child = Command::new(std::env::current_exe()?);
        child
            .arg0("inetd")
            .arg("--dispatch")
            .arg(&s.user)
            .arg(kind)
            .arg(&s.program)
            .args(&s.args)
            .stdin(fd.try_clone()?)
            .stdout(fd.try_clone()?)
            .stderr(fd)
            .spawn()
    }
}

type Key = (SocketAddr, bool);
struct Listener {
    config: Service,
    socket: Socket,
    window: Instant,
    starts: usize,
}
impl Listener {
    fn key(&self) -> Key {
        (self.config.address, self.config.udp)
    }
}

fn report(msg: &str) {
    eprintln!("inetd: {msg}");
    let _ = bu_syslog::local(27, b"inetd", msg.as_bytes());
}

fn reload(paths: &[&OsStr], active: &mut Vec<Listener>, debug: bool) -> io::Result<()> {
    // File errors leave the live listeners alone. As at startup, report
    // each invalid entry or unavailable socket and apply the others.
    let services = config::load(paths)?;
    let mut added = Vec::new();
    for s in &services {
        if !active.iter().any(|l| l.key() == (s.address, s.udp)) {
            let socket = match Socket::bind(s) {
                Ok(socket) => socket,
                Err(e) => {
                    report(&format!("bind {}: {e}", s.address));
                    continue;
                }
            };
            added.push(Listener {
                config: s.clone(),
                socket,
                window: Instant::now(),
                starts: 0,
            });
        }
    }
    for l in active.iter() {
        if let Socket::Tcp(listener) = &l.socket {
            if let Some(s) = services.iter().find(|s| l.key() == (s.address, s.udp)) {
                if s.wait != l.config.wait {
                    listener.set_nonblocking(!s.wait)?;
                }
            }
        }
    }
    if active.is_empty() && added.is_empty() && !services.is_empty() {
        return Err(bad("no service could bind"));
    }
    active.append(&mut added);
    active.retain_mut(|l| {
        if let Some(s) = services.iter().find(|s| l.key() == (s.address, s.udp)) {
            l.config = s.clone();
            true
        } else {
            false
        }
    });
    if debug {
        for l in active {
            eprintln!("inetd: listening on {}", l.socket.addr()?);
        }
    }
    Ok(())
}
fn capacity<T>(key: Key, wait: bool, children: &[(Key, T)]) -> bool {
    let limit = if wait || key.1 { 1 } else { 256 };
    children
        .iter()
        .filter(|(k, _)| *k == key)
        .take(limit)
        .count()
        < limit
}

#[test]
fn service_caps_are_independent() {
    let a = (SocketAddr::from((Ipv4Addr::LOCALHOST, 1)), false);
    let b = (SocketAddr::from((Ipv4Addr::LOCALHOST, 2)), false);
    let busy = vec![(a, ()); 256];
    assert!(!capacity(a, false, &busy));
    assert!(capacity(b, false, &busy));
    assert!(!capacity(a, true, &busy[..1]));
}

fn serve(paths: &[&OsStr], debug: bool, once: bool) -> io::Result<()> {
    sigaction(SIGHUP, Some(&Sigaction::counted()), None)?;
    sigaction(SIGCHLD, Some(&Sigaction::counted()), None)?;
    let mut generation = bu_sys::handlers::caught(SIGHUP);
    let mut listeners = Vec::new();
    reload(paths, &mut listeners, debug)?;
    // Only an empty startup exits. After a reload, even an empty poll
    // must keep reaping children and waiting for the next SIGHUP.
    if listeners.is_empty() {
        return Ok(());
    }
    let mut children: Vec<(Key, Child)> = Vec::new();
    loop {
        if generation != bu_sys::handlers::caught(SIGHUP) {
            generation = bu_sys::handlers::caught(SIGHUP);
            if let Err(e) = reload(paths, &mut listeners, debug) {
                report(&format!("reload: {e}"))
            }
        }
        for i in (0..children.len()).rev() {
            if children[i].1.try_wait()?.is_some() {
                drop(children.swap_remove(i))
            }
        }
        let mut eligible = Vec::new();
        for l in &mut listeners {
            if l.window.elapsed() >= Duration::from_secs(60) {
                l.starts = 0;
                l.window = Instant::now()
            }
            if l.starts < l.config.limit && capacity(l.key(), l.config.wait, &children) {
                eligible.push(l);
            }
        }
        let fds: Vec<_> = eligible.iter().map(|l| l.socket.as_fd()).collect();
        // Bound the wait even if CHLD or HUP arrived just before poll.
        let ready = match bu_sys::terminal::poll_inputs(&fds, 1000) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        for (l, readable) in eligible.into_iter().zip(ready) {
            if !readable {
                continue;
            }
            l.starts += 1;
            match l.socket.start(&l.config) {
                Ok(mut child) if once => {
                    return if child.wait()?.success() {
                        Ok(())
                    } else {
                        Err(bad("service failed"))
                    }
                }
                Ok(child) => children.push((l.key(), child)),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => l.starts -= 1,
                Err(e) if once => return Err(e),
                Err(e) => eprintln!("inetd: dispatch: {e}"),
            }
        }
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    if args.first().is_some_and(|a| a == "--dispatch") {
        // Standard error is the peer socket. Do not leak local errors.
        if let Err(e) = worker::run(&args[1..]) {
            let program = args.get(3).map_or(OsStr::new("?"), OsString::as_os_str);
            let msg = format!("dispatch {program:?}: {e}");
            let _ = bu_syslog::local(27, b"inetd", msg.as_bytes());
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    let specs = &[
        Spec::new("debug", Some('d'), Arg::Flag),
        Spec::new("once", None, Arg::Flag),
        Spec::new("help", Some('?'), Arg::Flag),
        Spec::new("usage", None, Arg::Flag),
        Spec::new("version", Some('V'), Arg::Flag),
    ];
    let p = match bu_opt::getopt_native(specs, &args) {
        Ok(p) => p,
        Err(e) => {
            let _ = io::stderr().write_all(
                &[
                    b"inetd: ".as_slice(),
                    e.as_bytes(),
                    b"\nTry 'inetd --help' or 'inetd --usage' for more information.\n",
                ]
                .concat(),
            );
            return 64.into();
        }
    };
    let has = |key| p.options.iter().any(|o| o.name == key);
    let result = if has("help") || has("usage") {
        writeln!(io::stdout(), "{HELP}")
    } else if has("version") {
        writeln!(
            io::stdout(),
            "{}",
            bu_diag::version_line("inetd", env!("CARGO_PKG_VERSION"))
        )
    } else if has("debug") || has("once") {
        serve(&p.operands, has("debug"), has("once"))
    } else {
        detach(&args, &p.operands)
    };
    bu_sys::finish("inetd", result)
}
fn detach(args: &[OsString], paths: &[&OsStr]) -> io::Result<()> {
    if config::load(paths)?.is_empty() {
        return Ok(());
    }
    let mut c = Command::new(std::env::current_exe()?);
    c.arg0("inetd")
        .arg("-d")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    bu_sys::launch::new_session(&mut c, false);
    c.spawn().map(|_| ())
}

#[test]
fn stale_readiness_does_not_block_dispatch() {
    let service = Service {
        address: (Ipv4Addr::LOCALHOST, 0).into(),
        udp: false,
        wait: false,
        limit: 40,
        user: "0".into(),
        program: "internal".into(),
        args: vec![],
    };
    let socket = Socket::bind(&service).unwrap();
    let address = socket.addr().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        let Socket::Tcp(listener) = socket else {
            unreachable!()
        };
        let _ = tx.send(listener.accept().err().map(|e| e.kind()));
    });
    let result = rx.recv_timeout(Duration::from_secs(2));
    if result.is_err() {
        let _ = std::net::TcpStream::connect(address);
    }
    thread.join().unwrap();
    assert_eq!(result.unwrap(), Some(io::ErrorKind::WouldBlock));
}

#[test]
fn startup_keeps_available_services() {
    let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let file = std::env::temp_dir().join(format!("inetd-start-{}", std::process::id()));
    let local = Ipv4Addr::LOCALHOST;
    std::fs::write(&file, format!(
        "{local}:\ninvalid\n{} stream tcp nowait 0 /bin/cat cat\n0 stream tcp nowait 0 /bin/cat cat\n",
        occupied.local_addr().unwrap().port()
    )).unwrap();
    let mut active = Vec::new();
    let result = reload(&[file.as_os_str()], &mut active, false);
    std::fs::remove_file(file).unwrap();
    result.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].socket.addr().unwrap().ip(), local);
}

#[test]
fn followup_reload_skips_bad_entries() {
    let local = Ipv4Addr::LOCALHOST;
    let busy = TcpListener::bind((local, 0)).unwrap();
    let file = std::env::temp_dir().join(format!("inetd-reload-{}", std::process::id()));
    let config = format!(
        "{local}:\nbogus line\n{} stream tcp nowait 0 cat cat\n0 stream tcp nowait 0 cat cat\n",
        busy.local_addr().unwrap().port()
    );
    let mut active = Vec::new();
    std::fs::write(&file, &config).unwrap();
    reload(&[file.as_os_str()], &mut active, false).unwrap();
    let before = active[0].socket.addr().unwrap();
    std::fs::write(&file, format!("{config}0 dgram udp wait 0 cat cat\n")).unwrap();
    let result = reload(&[file.as_os_str()], &mut active, false);
    std::fs::remove_file(file).unwrap();
    result.unwrap();
    assert_eq!(active.len(), 2);
    assert_eq!(active[0].socket.addr().unwrap(), before);
    assert!(active[1].config.udp);
}

#[test]
fn followup_unknown_identities_never_listen() {
    let file = std::env::temp_dir().join(format!("inetd-account-{}", std::process::id()));
    let uid = bu_sys::user_ids().1;
    for invalid in [
        "missing-service-account".to_string(),
        format!("{uid}:missing-service-group"),
        format!("{uid}:4294967295"),
    ] {
        std::fs::write(
            &file,
            format!(
                "{}:0 stream tcp nowait {invalid} echo echo\n",
                Ipv4Addr::LOCALHOST
            ),
        )
        .unwrap();
        let mut active = Vec::new();
        reload(&[file.as_os_str()], &mut active, false).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(active.is_empty());
    }
}
