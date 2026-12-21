//! Interactive RFC 854 terminal.
#![forbid(unsafe_code)]
use bu_sys::terminal::{cc, iflag, lflag, oflag, TCSANOW};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Read, Write},
    os::fd::AsFd,
    process::ExitCode,
    time::Duration,
};
struct Tty(bu_sys::Termios);
impl Tty {
    /// The terminal while connected, or as it was (None). The terminal keeps
    /// echoing and mapping newlines unless the server echoes, as the
    /// reference's terminal does.
    fn mode(&self, session: Option<&bu_telnet::Session>) -> io::Result<()> {
        let mut t = self.0;
        if let Some(session) = session {
            t.c_iflag &= !iflag::IXON;
            t.c_cc[cc::VEOL] = 29;
            if session.echo() {
                t.c_oflag &= !oflag::ONLCR;
                t.c_lflag &= !lflag::ECHO;
            }
            if session.character_mode() {
                t.c_lflag &= !(lflag::ICANON | lflag::ISIG | lflag::IEXTEN);
                t.c_iflag &= !iflag::ICRNL;
                t.c_cc[cc::VMIN] = 1;
                t.c_cc[cc::VTIME] = 0;
            }
        }
        bu_sys::set_terminal_attributes(io::stdin().as_fd(), TCSANOW, &t)
    }
}
impl Drop for Tty {
    fn drop(&mut self) {
        let _ = self.mode(None);
    }
}
fn run(args: &[OsString]) -> io::Result<()> {
    if args.first().is_some_and(|v| v == "--version") {
        return writeln!(
            io::stdout(),
            "{}",
            bu_diag::version_line("telnet", env!("CARGO_PKG_VERSION"))
        );
    }
    if args.first().is_some_and(|v| v == "--help") {
        println!("Usage: telnet HOST [PORT]\nConnect a terminal to a remote service. Press ^] for commands, then enter quit to disconnect.");
        return Ok(());
    }
    if !(1..=2).contains(&args.len()) {
        return Err(io::Error::other("usage: telnet HOST [PORT]"));
    }
    let port = args
        .get(1)
        .map_or(Ok(23), |p| bu_inet::service(p.as_encoded_bytes(), b"tcp"))?;
    let addresses = bu_inet::endpoints(args[0].as_encoded_bytes(), port)?;
    let mut out = io::stdout().lock();
    let mut socket = bu_inet::try_addresses(&addresses, |addr| {
        writeln!(out, "Trying {}...", addr.ip())?;
        out.flush()?;
        bu_inet::connect(addr, None).map_err(refused)
    })?;
    let addr = socket.peer_addr()?;
    out.write_all(b"Connected to ")?;
    out.write_all(args[0].as_encoded_bytes())?;
    writeln!(out, ".\nEscape character is '^]'.")?;
    out.flush()?;
    let mut session = bu_telnet::Session::default();
    session.term = std::env::var_os("TERM")
        .unwrap_or_else(|| "unknown".into())
        .into_encoded_bytes();
    let mut input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
    let tty = bu_sys::terminal_attributes(input.as_fd()).ok().map(Tty);
    if let Some(t) = &tty {
        t.mode(Some(&session))?;
        session.size = bu_sys::terminal::window_size(input.as_fd())
            .ok()
            .map(|s| (s.ws_col, s.ws_row));
    }
    let mut buf = [0; 4096];
    loop {
        let (remote, local) = bu_inet::ready(&socket, true, None)?;
        if remote {
            let n = socket.read(&mut buf)?;
            if n == 0 {
                return closed(tty);
            }
            let before = (session.echo(), session.character_mode());
            let (text, reply) = session.receive(&buf[..n]);
            if before != (session.echo(), session.character_mode()) {
                if let Some(t) = &tty {
                    t.mode(Some(&session))?;
                }
            }
            socket.write_all(&reply)?;
            out.write_all(&text)?;
            out.flush()?;
        }
        if local {
            let n = input.read(&mut buf)?;
            if n == 0 {
                // End of input closes the connection at once, as the
                // reference does, after showing what the server has
                // already sent; it does not wait for more.
                while bu_inet::ready(&socket, false, Some(Duration::ZERO))?.0 {
                    let n = socket.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    out.write_all(&session.receive(&buf[..n]).0)?;
                }
                out.flush()?;
                return closed(tty);
            }
            let mut data = &buf[..n];
            if let Some(i) = data.iter().position(|&c| c == 29) {
                socket.write_all(&session.send(&data[..i]))?;
                if let Some(t) = &tty {
                    t.mode(None)?
                }
                out.write_all(b"\ntelnet> ")?;
                out.flush()?;
                let mut command = Vec::new();
                for b in data[i + 1..]
                    .iter()
                    .copied()
                    .map(Ok)
                    .chain(io::BufReader::new((&mut input).take(256)).bytes())
                {
                    let b = b?;
                    if matches!(b, 10 | 13) {
                        break;
                    }
                    if command.len() == 255 {
                        return Err(io::Error::other("command too long"));
                    }
                    command.push(b);
                }
                match command.trim_ascii() {
                    b"quit" | b"q" | b"close" => break,
                    b"status" => writeln!(out, "Connected to {}.", addr.ip())?,
                    b"send escape" => socket.write_all(&[29])?,
                    b"" => {}
                    _ => writeln!(out, "Commands: close, quit, status, and send escape")?,
                }
                if let Some(t) = &tty {
                    t.mode(Some(&session))?
                }
                continue;
            }
            if data.ends_with(b"\r\n") {
                data = &data[..data.len() - 1]
            }
            socket.write_all(&session.send(data))?;
        }
    }
    drop(tty);
    writeln!(out, "Connection closed.")
}
/// The connection ended other than by the quit command: the terminal is
/// restored, the notice goes to standard error, and the exit status is 0.
fn closed(tty: Option<Tty>) -> io::Result<()> {
    drop(tty);
    io::stderr().write_all(b"Connection closed by foreign host.\n")
}
/// Word a refused connect as the reference does; other errors are unchanged.
fn refused(e: io::Error) -> io::Error {
    match e.kind() {
        io::ErrorKind::ConnectionRefused => io::Error::new(
            e.kind(),
            format!(
                "telnet: Unable to connect to remote host: {}",
                bu_inet::reason(&e)
            ),
        ),
        _ => e,
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(&argv.skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests {
    use super::refused;
    use std::io;

    #[test]
    fn only_a_refused_connect_is_reworded() {
        let e = refused(io::ErrorKind::ConnectionRefused.into());
        assert_eq!(
            e.to_string(),
            "telnet: Unable to connect to remote host: Connection refused"
        );
        let timeout = io::Error::from(io::ErrorKind::TimedOut);
        let text = timeout.to_string();
        assert_eq!(refused(timeout).to_string(), text);
    }
}
