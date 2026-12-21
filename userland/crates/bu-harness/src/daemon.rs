//! Loopback clients for servers. Bind inherited sockets before spawn. For
//! inetd and nc -l, consume the foreground bind announcement before connecting.
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket},
    os::fd::{AsFd, OwnedFd},
    process::Command,
    thread::{self, JoinHandle},
    time::Duration,
};

const LOCAL: Ipv4Addr = Ipv4Addr::LOCALHOST;
const LIMIT: Duration = Duration::from_secs(8);

fn check(ok: bool) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other("unexpected server reply"))
    }
}
pub struct Client(Option<JoinHandle<io::Result<()>>>);
impl Client {
    pub fn prepare(cmd: &mut Command, program: &str, id: &str) -> io::Result<Self> {
        let worker = match (program, id) {
            ("inetd", "dispatch") => {
                let dir = cmd.get_current_dir().ok_or(io::ErrorKind::InvalidInput)?;
                let uid = bu_sys::user_ids().1;
                fs::write(
                    dir.join("services"),
                    format!("{LOCAL}:0 stream tcp nowait {uid} cat cat\n"),
                )?;
                let (reader, writer) = io::pipe()?;
                cmd.stderr(writer);
                thread::spawn(move || {
                    check(bu_sys::screen::poll_input(Some(reader.as_fd()), LIMIT)?)?;
                    let mut msg = String::new();
                    BufReader::new(reader.take(256)).read_line(&mut msg)?;
                    let addr = msg
                        .trim_end()
                        .strip_prefix("inetd: listening on ")
                        .and_then(|s| s.parse::<SocketAddr>().ok())
                        .ok_or(io::ErrorKind::InvalidData)?;
                    check(addr.ip() == LOCAL && addr.port() != 0)?;
                    let mut stream = TcpStream::connect_timeout(&addr, LIMIT)?;
                    stream.set_read_timeout(Some(LIMIT))?;
                    stream.write_all(b"dispatch\xff")?;
                    stream.shutdown(Shutdown::Write)?;
                    let mut got = Vec::new();
                    stream.take(16).read_to_end(&mut got)?;
                    check(got == b"dispatch\xff")
                })
            }
            ("nc", "listen") => {
                let (reader, writer) = io::pipe()?;
                cmd.stderr(writer);
                thread::spawn(move || listen(reader, 49388))
            }
            ("tftpd", "download") => {
                let server = UdpSocket::bind((LOCAL, 0))?;
                let addr = server.local_addr()?;
                cmd.stdin(OwnedFd::from(server));
                thread::spawn(move || {
                    let client = UdpSocket::bind((LOCAL, 0))?;
                    client.set_read_timeout(Some(LIMIT))?;
                    client.send_to(b"\0\x01data\0octet\0tsize\0\x30\0", addr)?;
                    let mut buf = [0; 513];
                    let (n, peer) = client.recv_from(&mut buf)?;
                    check(
                        peer.ip() == LOCAL && peer != addr && &buf[..n] == b"\0\x06tsize\0\x34\0",
                    )?;
                    client.send_to(&[0, 4, 0, 0], peer)?;
                    let (n, source) = client.recv_from(&mut buf)?;
                    check(peer == source && &buf[..n] == b"\0\x03\0\x01A\xffB\n")?;
                    client.send_to(&[0, 4, 0, 1], peer)?;
                    Ok(())
                })
            }
            ("tftpd", "upload") => {
                // RFC 1350: a write request for a file that does not exist,
                // one short DATA block, and the file holding its bytes.
                let dir = cmd.get_current_dir().ok_or(io::ErrorKind::InvalidInput)?;
                let target = dir.join("new");
                let server = UdpSocket::bind((LOCAL, 0))?;
                let addr = server.local_addr()?;
                cmd.stdin(OwnedFd::from(server));
                thread::spawn(move || {
                    let client = UdpSocket::bind((LOCAL, 0))?;
                    client.set_read_timeout(Some(LIMIT))?;
                    client.send_to(b"\0\x02new\0octet\0", addr)?;
                    let mut buf = [0; 516];
                    let (n, peer) = client.recv_from(&mut buf)?;
                    check(peer.ip() == LOCAL && peer != addr && buf[..n] == [0, 4, 0, 0])?;
                    client.send_to(b"\0\x03\0\x01up\xff\n", peer)?;
                    let (n, source) = client.recv_from(&mut buf)?;
                    check(peer == source && buf[..n] == [0, 4, 0, 1])?;
                    check(fs::read(&target)? == b"up\xff\n")
                })
            }
            ("ftpd" | "telnetd", "refusal") => {
                let ftp = program == "ftpd";
                let listener = TcpListener::bind((LOCAL, 0))?;
                let client = TcpStream::connect(listener.local_addr()?)?;
                client.set_read_timeout(Some(LIMIT))?;
                client.set_write_timeout(Some(LIMIT))?;
                let (server, peer) = listener.accept()?;
                check(peer == client.local_addr()?)?;
                cmd.stdin(OwnedFd::from(server));
                thread::spawn(move || {
                    let mut input = BufReader::new(&client);
                    let mut client = &client;
                    if ftp {
                        until(&mut input, b"220 FTP service ready\r\n")?;
                        client.write_all(b"USER !\r\n")?;
                        until(&mut input, b"331 Password required\r\n")?;
                        client.write_all(b"PASS -\r\n")?;
                        until(&mut input, b"530 Login incorrect\r\n")?;
                        client.write_all(b"QUIT\r\n")?;
                        until(&mut input, b"221 Goodbye\r\n")?;
                    } else {
                        let mut offer = [0; 18];
                        input.read_exact(&mut offer)?;
                        check(
                            offer
                                == [
                                    255, 251, 1, 255, 251, 3, 255, 253, 24, 255, 253, 31, 255, 253,
                                    32, 255, 253, 39,
                                ],
                        )?;
                        client.write_all(&[
                            255, 253, 1, 255, 253, 3, 255, 252, 24, 255, 252, 31, 255, 252, 32,
                            255, 252, 39,
                        ])?;
                        until(&mut input, b"WILL ECHO SGA")?;
                        until(&mut input, b"login: ")?;
                        client.write_all(b"!\r\n")?;
                        until(&mut input, b"Password: ")?;
                        client.write_all(b"-\r\n")?;
                        until(&mut input, b"Login incorrect")?;
                    }
                    client.shutdown(Shutdown::Write)?;
                    io::copy(&mut input.take(4096), &mut io::sink())?;
                    Ok(())
                })
            }
            _ => return Ok(Self(None)),
        };
        Ok(Self(Some(worker)))
    }
    pub fn finish(self) -> io::Result<()> {
        if let Some(worker) = self.0 {
            worker
                .join()
                .map_err(|_| io::Error::other("client panicked"))??
        }
        Ok(())
    }
}
/// The client for nc -lnv on PORT. nc announces its socket on stderr before
/// it accepts; connect only then, and check both lines. The client sends the
/// first FIN, so its port waits in TIME_WAIT after the case; an ephemeral
/// port keeps a rerun from colliding. btest holds its copy of the pipe's
/// write end until the client finishes, so read each line, not to the end.
fn listen(reader: io::PipeReader, port: u16) -> io::Result<()> {
    check(bu_sys::screen::poll_input(Some(reader.as_fd()), LIMIT)?)?;
    let mut err = BufReader::new(reader.take(256));
    let mut line = String::new();
    err.read_line(&mut line)?;
    check(line == format!("Listening on 127.0.0.1 {port}\n"))?;
    let server = SocketAddr::from((LOCAL, port));
    let mut stream = TcpStream::connect_timeout(&server, LIMIT)?;
    let client = stream.local_addr()?.port();
    stream.set_read_timeout(Some(LIMIT))?;
    let mut got = [0; 3];
    stream.read_exact(&mut got)?;
    check(got == *b"ok\xff")?;
    stream.write_all(b"hi\xff")?;
    stream.shutdown(Shutdown::Write)?;
    let mut rest = Vec::new();
    stream.take(16).read_to_end(&mut rest)?;
    check(rest.is_empty())?;
    line.clear();
    err.read_line(&mut line)?;
    check(line == format!("Connection received on 127.0.0.1 {client}\n"))
}
fn until(stream: &mut BufReader<&TcpStream>, token: &[u8]) -> io::Result<()> {
    let mut line = Vec::new();
    for byte in stream.take(4096).bytes() {
        line.push(byte?);
        if line.ends_with(token) {
            return Ok(());
        }
    }
    Err(io::Error::other("missing server response"))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// btest keeps the case's Command, and with it the stderr pipe's write
    /// end, until after the client finishes, so the client cannot wait for
    /// end of file on nc's stderr.
    #[test]
    fn listen_client_finishes_while_the_runner_holds_the_pipe() -> io::Result<()> {
        let (reader, writer) = io::pipe()?;
        let held = writer.try_clone()?;
        let server = TcpListener::bind((LOCAL, 0))?;
        let port = server.local_addr()?.port();
        let (done, result) = mpsc::channel();
        thread::spawn(move || done.send(listen(reader, port)));
        let mut nc = writer;
        writeln!(nc, "Listening on 127.0.0.1 {port}")?;
        let (mut socket, peer) = server.accept()?;
        writeln!(nc, "Connection received on 127.0.0.1 {}", peer.port())?;
        drop(nc);
        socket.write_all(b"ok\xff")?;
        let mut got = Vec::new();
        socket.read_to_end(&mut got)?;
        assert_eq!(got, b"hi\xff");
        drop(socket);
        let outcome = result
            .recv_timeout(Duration::from_secs(20))
            .expect("the client finishes while the runner holds its copy");
        drop(held);
        outcome
    }
}
