//! A privileged parent records the session. The child handles file commands
//! after C3 sets supplementary groups, group IDs, and user IDs.
use super::{transfer, Options};
use bu_sys::{
    shell::{self, Fork},
    signal::{self, Sigaction, SIGCHLD},
};
use bu_utmp::session::{Origin, Store};
use bu_accounts::{self as accounts, parse::PasswordAge, Account};
use bu_login::session::{self, LoginDefs, Secret};
use std::{
    env,
    ffi::CString,
    fs::{self, File},
    io::{self, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, TcpListener, TcpStream},
    os::{fd::AsFd, unix::fs::MetadataExt},
    path::Path,
    time::{Duration, Instant},
};

pub(super) fn run(opts: Options) -> io::Result<()> {
    bu_sys::ignore_sigpipe()?;
    if !opts.daemon {
        let stream = TcpStream::from(io::stdin().as_fd().try_clone_to_owned()?);
        return login(stream, opts);
    }
    // Detach first, as the reference does: the command returns at once, and
    // the server reports a failure to listen through syslog.
    if let Fork::Parent(_) = shell::fork()? {
        return Ok(());
    }
    bu_sys::process::setsid()?;
    env::set_current_dir("/")?;
    let null = File::options().read(true).write(true).open("/dev/null")?;
    for fd in 0..3 {
        bu_sys::launch::redirect(&null, fd)?
    }
    let port = bu_inet::service(b"ftp", b"tcp").unwrap_or(21);
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).inspect_err(|e| {
        // LOG_FTP | LOG_ERR
        let _ = bu_syslog::local(
            91,
            b"ftpd",
            format!("cannot listen on port {port}: {e}").as_bytes(),
        );
    })?;
    signal::sigaction(SIGCHLD, Some(&Sigaction::default_action()), None)?;
    login(
        super::accept_session(listener, shell::fork, |hang| {
            shell::wait(-1, hang, false).map(|r| r.map(|(pid, _)| pid))
        })?,
        opts,
    )
}

fn denied(name: &str) -> bool {
    match bu_inet::config("/etc/ftpusers") {
        Ok(file) => file
            .split(|&b| b == 10)
            .any(|line| bu_inet::fields(line).next() == Some(name.as_bytes())),
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    }
}

struct Login {
    account: Account,
    anonymous: bool,
}

fn authenticate(
    user: &[u8],
    password: &Secret,
    only: bool,
    defs: &LoginDefs,
) -> Result<Login, String> {
    let anonymous = matches!(user, b"ftp" | b"anonymous");
    let name = if anonymous {
        "ftp"
    } else {
        std::str::from_utf8(user).unwrap_or_default()
    };
    let found = session::inspect(Path::new("/"), name);
    // Only log a database name. Unknown input may be a mistyped password.
    let shown = found
        .as_ref()
        .map_or("UNKNOWN", |s| &s.entry.account.name)
        .to_owned();
    let status = if anonymous {
        // Anonymous access requires an explicitly provisioned service account.
        // Its password can remain locked for ordinary logins.
        let s = found.map_err(|_| shown.clone())?;
        let a = &s.entry.account;
        if s.expired
            || !s.shell_listed
            || a.uid == 0
            || a.gid == 0
            || a.groups.contains(&0)
            || a.home == "/"
        {
            return Err(shown);
        }
        // Check each ancestor from the root down so an unprivileged account
        // cannot replace the selected root between validation and chroot.
        let mut path = std::path::PathBuf::new();
        for part in Path::new(&a.home).components() {
            path.push(part);
            let meta = fs::symlink_metadata(&path).map_err(|_| shown.clone())?;
            if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
                return Err(shown);
            }
        }
        s
    } else {
        let s = bu_login::su::check(found, password).map_err(|_| shown.clone())?;
        if only
            || s.age != PasswordAge::Current
            || (s.entry.account.uid == 0 && !session::root_may_log_in(defs, "ftp"))
        {
            return Err(shown);
        }
        s
    };
    if bu_sys::user_ids() != (0, 0)
        || denied(name)
        || Path::new("/etc/nologin").try_exists().unwrap_or(true)
    {
        return Err(shown);
    }
    Ok(Login {
        account: status.entry.account,
        anonymous,
    })
}

fn audit(origin: &Origin<'_>, name: &str, success: bool, logging: usize) {
    let _ = accounts::log(
        Path::new("/"),
        &accounts::session::Record {
            program: "ftpd",
            user: name,
            target: name,
            tty: "ftp",
            refused: (!success).then_some("login"),
            cmd: "",
        },
    );
    if logging != 0 {
        let result: &[u8] = if success { b"login" } else { b"refused" };
        let _ = bu_syslog::local(
            94,
            b"ftpd",
            &[result, b" ", name.as_bytes(), b" from ", origin.host].concat(),
        );
    }
}

fn login(stream: TcpStream, opts: Options) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(60);
    bu_sys::default_sigchld()?;
    let peer = stream.peer_addr()?.ip();
    let mut address = [0; 16];
    match peer {
        IpAddr::V4(ip) => address[..4].copy_from_slice(&ip.octets()),
        IpAddr::V6(ip) => address = ip.octets(),
    }
    let line = format!("ftp/{}", std::process::id());
    let host = peer.to_string();
    let origin = Origin {
        line: line.as_bytes(),
        host: host.as_bytes(),
        address,
    };
    let root = Path::new("/");
    let store = Store(root);
    let defs = LoginDefs::read(root);
    // Poll for input against one deadline. Nonblocking writes keep a
    // peer that ignores Telnet refusals from stalling login.
    stream.set_nonblocking(true)?;
    let mut input = BufReader::new(stream);
    input.get_mut().write_all(b"220 FTP service ready\r\n")?;
    let mut user = None;
    let mut binary = false;
    loop {
        let mut command = Secret(Vec::with_capacity(4097));
        if !transfer::login_line(&mut input, &mut command.0, deadline)? {
            return Ok(());
        }
        let (verb, arg) = transfer::split(&command.0);
        let response: &[u8] = match verb.as_slice() {
            b"QUIT" => return input.get_mut().write_all(b"221 Goodbye\r\n"),
            b"USER" => {
                user = (!arg.is_empty()).then(|| arg.to_vec());
                if user.is_some() {
                    b"331 Password required\r\n"
                } else {
                    b"501 Name required\r\n"
                }
            }
            b"PASS" => {
                let Some(name) = user.take() else {
                    input.get_mut().write_all(b"503 Send USER first\r\n")?;
                    continue;
                };
                let result = authenticate(&name, &Secret(arg.to_vec()), opts.anonymous_only, &defs);
                drop(command);
                let shown = match result {
                    Ok(accepted) => {
                        transfer::remaining(deadline)?;
                        input.get_ref().set_nonblocking(false)?;
                        input
                            .get_ref()
                            .set_read_timeout(Some(Duration::from_secs(900)))?;
                        input
                            .get_ref()
                            .set_write_timeout(Some(Duration::from_secs(60)))?;
                        return supervise(input, accepted, &defs, &origin, opts.logging, binary);
                    }
                    Err(shown) => shown,
                };
                audit(&origin, &shown, false, opts.logging);
                let _ = store.refused(&origin, std::process::id(), shown.as_bytes());
                defs.fail_wait();
                b"530 Login incorrect\r\n"
            }
            _ => transfer::common(&verb, arg, &mut binary).unwrap_or(b"530 Login required\r\n"),
        };
        transfer::remaining(deadline)?;
        input.get_mut().write_all(response)?;
    }
}

fn supervise(
    mut input: BufReader<TcpStream>,
    login: Login,
    defs: &LoginDefs,
    origin: &Origin<'_>,
    logging: usize,
    binary: bool,
) -> io::Result<()> {
    let (mut ready, mut notify) = io::pipe()?;
    let account = &login.account;
    let child = match shell::fork()? {
        Fork::Child => {
            drop(ready);
            if login.anonymous {
                bu_sys::process::chroot(&CString::new(account.home.as_bytes())?)?;
                env::set_current_dir("/")?;
            }
            session::take_identity(account).map_err(io::Error::other)?;
            bu_sys::replace_umask(defs.umask);
            if !login.anonymous {
                env::set_current_dir(&account.home)?;
            }
            notify.write_all(&[1])?;
            drop(notify);
            input.get_mut().write_all(b"230 Logged in\r\n")?;
            return transfer::serve(input, logging > 1, binary);
        }
        Fork::Parent(pid) => pid,
    };
    drop(notify);
    let started = ready.read_exact(&mut [0]).is_ok();
    let store = Store(Path::new("/"));
    audit(origin, &account.name, started, logging);
    if started {
        let _ = store.started(origin, child as u32, account.name.as_bytes());
        let _ = store.last_login(origin, account.uid);
    } else {
        let _ = store.refused(origin, std::process::id(), account.name.as_bytes());
        let _ = input.get_mut().write_all(b"530 Cannot start session\r\n");
    }
    let result = shell::wait(child, true, false);
    if started {
        let _ = store.ended(origin);
    }
    result.map(|_| ())
}
