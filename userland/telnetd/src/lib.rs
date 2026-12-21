//! One inetd connection, one controlling terminal, and one ordinary login.
#![forbid(unsafe_code)]
use bu_opt::{Arg, Spec};
use bu_sys::terminal::{set_window_size, window_size, TCSANOW};
use bu_telnet::server::Server;
use bu_utmp::session::{Origin, Store};
use libbreenix::{
    accounts::session,
    error::Error,
    io::{
        poll,
        poll_events::{POLLIN, POLLOUT},
        PollFd,
    },
    types::Fd,
};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Write},
    net::TcpStream,
    os::{
        fd::{AsFd, AsRawFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
    process::{Child, Command, ExitCode},
    time::{Duration, Instant},
};

const HELP: &str = "\
Usage: telnetd [-h] [-a MODE] [-D[WHAT]]
Serve one Telnet connection passed by inetd. Passwords travel in clear text.

  -a, --authmode=MODE  use login for verification (none or off)
  -D, --debug[=WHAT]   report options, report, auth, encr, netdata, or ptydata
  -h, --no-hostinfo    omit the server name from the login prompt
  -?, --help           show this information
  -V, --version        show the version
";
const FLAGS: &[Spec] = &[
    Spec::new("authmode", Some('a'), Arg::Required),
    Spec::new("debug", Some('D'), Arg::Optional),
    Spec::new("no-hostinfo", Some('h'), Arg::Flag),
    Spec::new("help", Some('?'), Arg::Flag),
    Spec::new("usage", None, Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

#[derive(Default)]
struct Settings {
    plain: bool,
    options: bool,
    report: bool,
    auth: bool,
    encr: bool,
    netdata: bool,
    ptydata: bool,
}

fn usage(reason: &OsStr) -> ExitCode {
    let _ = io::stderr().lock().write_all(
        &[
            b"telnetd: ",
            reason.as_bytes(),
            b"\nTry 'telnetd --help' or 'telnetd --usage' for more information.\n",
        ]
        .concat(),
    );
    ExitCode::from(64)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args = argv.skip(1).collect::<Vec<_>>();
    let parsed = match bu_opt::getopt_native(FLAGS, &args) {
        Ok(p) => p,
        Err(reason) => return usage(&reason),
    };
    let mut config = Settings::default();
    for opt in parsed.options {
        let value = opt.value.map(OsStr::as_bytes);
        match opt.name {
            "help" | "usage" => {
                print!("{HELP}");
                return ExitCode::SUCCESS;
            }
            "version" => {
                println!(
                    "{}",
                    bu_diag::version_line("telnetd", env!("CARGO_PKG_VERSION"))
                );
                return ExitCode::SUCCESS;
            }
            "no-hostinfo" => config.plain = true,
            "authmode" => match value {
                Some(b"none" | b"off") => {}
                Some(b"user" | b"valid" | b"other") => {
                    eprintln!("telnetd: Telnet authentication unavailable");
                    return ExitCode::FAILURE;
                }
                _ => return usage(OsStr::new("invalid authentication mode")),
            },
            "debug" => match value {
                None | Some(b"report") => {
                    config.options = true;
                    config.report = true;
                }
                Some(b"options") => config.options = true,
                Some(b"auth") => config.auth = true,
                Some(b"encr") => config.encr = true,
                Some(b"netdata") => config.netdata = true,
                Some(b"ptydata") => config.ptydata = true,
                _ => return usage(OsStr::new("invalid debug mode")),
            },
            _ => unreachable!(),
        }
    }
    if !parsed.operands.is_empty() {
        return usage(OsStr::new("unexpected operand"));
    }
    bu_sys::finish("telnetd", serve(config))
}

fn serve(config: Settings) -> io::Result<()> {
    let mut stream = TcpStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let peer = stream.peer_addr()?.ip().to_string();
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut server = Server::default();
    server.debug = config.options;
    stream.write_all(&server.hello())?;
    if config.options {
        stream.write_all(b"WILL ECHO SGA, DO TTYPE NAWS TSPEED NEW-ENVIRON\r\n")?;
    }
    if config.encr {
        stream.write_all(b"Encryption unavailable\r\n")?;
    }

    // A client that ignores option requests still gets a login prompt.
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut first = Vec::new();
    while server.negotiating() && first.is_empty() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let mut fd = [PollFd::new(descriptor(&stream), POLLIN)];
        if wait(&mut fd, left.as_millis() as i32)? == 0 {
            break;
        }
        if !receive(&config, &mut server, &mut stream, &mut first)? {
            return Ok(());
        }
    }

    bu_sys::default_sigchld()?;
    let (mut master, slave) = bu_sys::process::terminal_pair()?;
    let line = session::terminal_name(slave.as_raw_fd())
        .ok_or_else(|| io::Error::other("cannot identify terminal"))?;
    resize(&mut server, &master)?;
    if let Some((tx, rx)) = server.speed {
        if let (Some(input), Some(output)) = (baud(tx), baud(rx)) {
            let mut attrs = bu_sys::terminal_attributes(slave.as_fd())?;
            attrs.c_cflag = (attrs.c_cflag & !0x100f_100f) | input << 16 | output;
            bu_sys::set_terminal_attributes(slave.as_fd(), TCSANOW, &attrs)?;
        }
    }
    bu_sys::nonblocking(master.as_fd())?;
    if config.auth || config.report {
        stream.write_all(b"Starting login on a pseudoterminal\r\n")?;
    }
    let mut command = Command::new("/bin/login");
    command.arg("-h").arg(peer).env_clear();
    if config.plain {
        command.arg("-H");
    }
    if !server.term.is_empty() {
        command.env("TERM", OsStr::from_bytes(&server.term));
    }
    command
        .stdin(slave.try_clone()?)
        .stdout(slave.try_clone()?)
        .stderr(slave.try_clone()?);
    bu_sys::launch::new_session(&mut command, false);
    bu_sys::launch::controlling_stdout(&mut command);
    let mut child = command.spawn()?;
    drop(command);

    let result = relay(&config, server, stream, &mut master, &mut child, first);
    // The open slave pins the line until both logout and ownership restoration.
    // Child::kill is a no-op when try_wait has already observed the exit.
    let _ = child.kill();
    let waited = child.wait();
    let ended = Store(Path::new("/")).ended(&Origin::local(line.as_bytes()));
    session::return_terminal(slave.as_raw_fd()).map_err(io::Error::other)?;
    waited?;
    ended?;
    result
}

// termios(3) CBAUD and CIBAUD encodings for a nonzero wire speed.
fn baud(rate: u32) -> Option<u32> {
    let rates = [
        50, 75, 110, 134, 150, 200, 300, 600, 1200, 1800, 2400, 4800, 9600, 19200, 38400, 57600,
        115200, 230400, 460800, 500000, 576000, 921600, 1000000, 1152000, 1500000, 2000000,
        2500000, 3000000, 3500000, 4000000,
    ];
    let n = rates.iter().position(|&v| v == rate)? as u32 + 1;
    Some(if n <= 15 { n } else { 0x1000 + n - 15 })
}

fn resize(server: &mut Server, master: &File) -> io::Result<()> {
    if let Some((w, h)) = server.size.take() {
        let mut size = window_size(master.as_fd())?;
        if w != 0 {
            size.ws_col = w;
        }
        if h != 0 {
            size.ws_row = h;
        }
        set_window_size(master.as_fd(), &size)?;
    }
    Ok(())
}

fn descriptor(file: &impl AsRawFd) -> Fd {
    Fd::from_raw(file.as_raw_fd() as u64)
}
fn wait(fds: &mut [PollFd], timeout: i32) -> io::Result<usize> {
    poll(fds, timeout).map_err(|Error::Os(errno)| io::Error::from_raw_os_error(errno as i32))
}

fn receive(
    config: &Settings,
    server: &mut Server,
    stream: &mut TcpStream,
    pending: &mut Vec<u8>,
) -> io::Result<bool> {
    let mut buf = [0; 4096];
    let n = stream.read(&mut buf)?;
    if n == 0 {
        return Ok(false);
    }
    let (input, reply) = server.receive(&buf[..n]);
    *pending = input;
    if config.netdata {
        write!(stream, "netdata {n} bytes\r\n")?;
    }
    stream.write_all(&reply)?;
    Ok(true)
}

fn relay(
    config: &Settings,
    mut server: Server,
    mut stream: TcpStream,
    master: &mut File,
    child: &mut Child,
    mut pending: Vec<u8>,
) -> io::Result<()> {
    let mut buf = [0; 4096];
    loop {
        // Backpressure at the PTY stops network reads, while output can drain.
        let mut fds = [
            PollFd::new(
                descriptor(master),
                POLLIN | if pending.is_empty() { 0 } else { POLLOUT },
            ),
            PollFd::new(descriptor(&stream), POLLIN),
        ];
        let count = if pending.is_empty() { 2 } else { 1 };
        // A child exit may be the only event, as the parent holds the slave.
        wait(&mut fds[..count], 500)?;
        if fds[0].revents & POLLIN != 0 {
            let n = master.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            if config.ptydata {
                write!(stream, "ptydata {n} bytes\r\n")?;
            }
            stream.write_all(&server.send(&buf[..n]))?;
        } else if child.try_wait()?.is_some() {
            return Ok(());
        }
        if count == 2 && fds[1].revents != 0 {
            if !receive(config, &mut server, &mut stream, &mut pending)? {
                return Ok(());
            }
            resize(&mut server, master)?;
        }
        if !pending.is_empty() && fds[0].revents & POLLOUT != 0 {
            match master.write(&pending) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    pending.drain(..n);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(e),
            }
        }
    }
}
