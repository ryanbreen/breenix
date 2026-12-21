//! One inetd connection, one controlling terminal, and one ordinary login.
#![forbid(unsafe_code)]
use bu_login::session::{return_terminal, terminal_name};
use bu_opt::{Arg, Spec};
use bu_sys::accounts::session::{wait_ready, Ready};
use bu_sys::terminal::{set_window_size, window_size, TCSANOW};
use bu_sys::Termios;
use bu_telnet::server::Server;
use bu_utmp::session::{Origin, Store};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Write},
    net::TcpStream,
    os::{fd::AsFd, unix::ffi::OsStrExt},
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
        let mut fd = [Ready::new(stream.as_fd(), true, false)];
        if wait_ready(&mut fd, Some(left))? == 0 {
            break;
        }
        if !receive(&config, &mut server, &mut stream, &mut first)? {
            return Ok(());
        }
    }

    bu_sys::default_sigchld()?;
    let (mut master, slave) = bu_sys::process::terminal_pair()?;
    let line =
        terminal_name(slave.as_fd()).ok_or_else(|| io::Error::other("cannot identify terminal"))?;
    resize(&mut server, &master)?;
    if let Some((tx, rx)) = server.speed {
        let mut attrs = bu_sys::terminal_attributes(slave.as_fd())?;
        if set_speed(&mut attrs, tx, rx) {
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
    return_terminal(slave.as_fd()).map_err(io::Error::other)?;
    waited?;
    ended?;
    result
}

/// The nonzero wire speeds a terminal can take, in termios(3) order.
const RATES: [u32; 30] = [
    50, 75, 110, 134, 150, 200, 300, 600, 1200, 1800, 2400, 4800, 9600, 19200, 38400, 57600,
    115200, 230400, 460800, 500000, 576000, 921600, 1000000, 1152000, 1500000, 2000000, 2500000,
    3000000, 3500000, 4000000,
];

// termios(3) CBAUD and CIBAUD encodings for a nonzero wire speed.
#[cfg(any(target_os = "breenix", target_os = "linux"))]
fn baud(rate: u32) -> Option<u32> {
    let n = RATES.iter().position(|&v| v == rate)? as u32 + 1;
    Some(if n <= 15 { n } else { 0x1000 + n - 15 })
}

/// Apply the client's TSPEED report; false leaves the terminal unchanged.
#[cfg(any(target_os = "breenix", target_os = "linux"))]
fn set_speed(attrs: &mut Termios, tx: u32, rx: u32) -> bool {
    let (Some(input), Some(output)) = (baud(tx), baud(rx)) else {
        return false;
    };
    attrs.c_cflag = (attrs.c_cflag & !0x100f_100f) | input << 16 | output;
    true
}

/// BSD terminals keep each speed as its rate.
#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
fn set_speed(attrs: &mut Termios, tx: u32, rx: u32) -> bool {
    if !RATES.contains(&tx) || !RATES.contains(&rx) {
        return false;
    }
    (attrs.c_ispeed, attrs.c_ospeed) = (tx, rx);
    true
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
        // The second entry is the network while no input is pending, and
        // otherwise the PTY's room for that input.
        let waiting = !pending.is_empty();
        let mut fds = [
            Ready::new(master.as_fd(), true, false),
            if waiting {
                Ready::new(master.as_fd(), false, true)
            } else {
                Ready::new(stream.as_fd(), true, false)
            },
        ];
        // A child exit may be the only event, as the parent holds the slave.
        wait_ready(&mut fds, Some(Duration::from_millis(500)))?;
        let (output, second) = (fds[0].ready, fds[1].ready);
        if output {
            let n = match master.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => 0,
                Err(e) => return Err(e),
            };
            if n > 0 {
                if config.ptydata {
                    write!(stream, "ptydata {n} bytes\r\n")?;
                }
                stream.write_all(&server.send(&buf[..n]))?;
            }
        } else if child.try_wait()?.is_some() {
            return Ok(());
        }
        if !waiting && second {
            if !receive(config, &mut server, &mut stream, &mut pending)? {
                return Ok(());
            }
            resize(&mut server, master)?;
        }
        if waiting && second {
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
