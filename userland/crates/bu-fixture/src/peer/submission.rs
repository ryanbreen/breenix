//! Scripted loopback peers shared by capture, replay, and the guest.
use super::{check, TIME};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
};

fn read(input: &mut BufReader<TcpStream>) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    input.take(4096).read_until(b'\n', &mut line)?;
    check(line.ends_with(b"\r\n"))?;
    line.truncate(line.len() - 2);
    Ok(line)
}

pub(super) fn ftp(stream: TcpStream, port: u16) -> io::Result<()> {
    let mut input = BufReader::new(stream);
    input.get_mut().write_all(b"220 Ready\r\n")?;
    let files: [(&[u8], &[u8]); 6] = [
        (b"RETR raw", b"\xff\r\n\0"),
        (b"STOR copy", b"\xff\r\n\0"),
        (b"LIST", b"raw\r\n"),
        (b"NLST *.dat", b"a.dat\r\nb.dat\r\n"),
        (b"RETR a.dat", b"a"),
        (b"RETR b.dat", b"b"),
    ];
    let mut data = None;
    let mut count = 0;
    let mut binary = false;
    let mut cwd = false;
    let mut login = false;
    loop {
        let cmd = read(&mut input)?;
        let out = input.get_mut();
        match cmd.as_slice() {
            b"USER sample" => {
                login = true;
                out.write_all(b"230 Welcome\r\n")?;
            }
            b"SYST" => out.write_all(b"215 OTHER\r\n")?,
            b"CWD files" if login => {
                cwd = true;
                out.write_all(b"250 Changed\r\n")?;
            }
            b"CWD archive" if port == 49364 => {
                cwd = true;
                out.write_all(b"250 Changed\r\n")?;
            }
            b"TYPE I" | b"TYPE A" => {
                binary = cmd == b"TYPE I";
                out.write_all(b"200 OK\r\n")?;
            }
            b"PASV" | b"EPSV" if cwd && count < 6 => {
                let p = 49369 + count as u16;
                data = Some(TcpListener::bind((Ipv4Addr::LOCALHOST, p))?);
                if cmd == b"EPSV" {
                    write!(out, "229 Passive (|||{p}|)\r\n")?;
                } else {
                    let ip = Ipv4Addr::LOCALHOST.to_string().replace('.', ",");
                    write!(out, "227 Passive ({ip},{},{})\r\n", p / 256, p % 256)?;
                }
            }
            b"QUIT" => {
                check(match port {
                    49363 => count == 6,
                    49364 => cwd,
                    _ => true,
                })?;
                return out.write_all(b"221 Goodbye\r\n");
            }
            _ => {
                let &(expected, bytes) = files
                    .get(count)
                    .ok_or_else(|| io::Error::other("extra transfer"))?;
                if cmd != expected {
                    return Err(io::Error::other(format!("unexpected FTP command {cmd:?}")));
                }
                check(binary == matches!(&cmd[..4], b"RETR" | b"STOR"))?;
                let listener = data
                    .take()
                    .ok_or_else(|| io::Error::other("passive mode required"))?;
                listener.set_nonblocking(true)?;
                let (mut socket, _) = listener.accept()?;
                socket.set_nonblocking(false)?;
                socket.set_read_timeout(Some(TIME))?;
                socket.set_write_timeout(Some(TIME))?;
                out.write_all(b"150 Start\r\n")?;
                if cmd.starts_with(b"STOR") {
                    let mut payload = Vec::new();
                    socket.take(1024).read_to_end(&mut payload)?;
                    check(payload == bytes)?;
                } else {
                    socket.write_all(bytes)?;
                    drop(socket);
                }
                count += 1;
                out.write_all(b"226 Done\r\n")?;
            }
        }
    }
}

/// ftp remove and remove-verbose: SIZE and DELE of a file that exists, one
/// that does not, and a name that is not UTF-8, whose refusal is not either.
pub(super) fn ftp_remove(stream: TcpStream) -> io::Result<()> {
    let mut input = BufReader::new(stream);
    input.get_mut().write_all(b"220 Ready\r\n")?;
    let script: [(&[u8], &[u8]); 5] = [
        (b"SIZE kept", b"213 5\r\n"),
        (b"SIZE gone", b"550 No such file.\r\n"),
        (b"DELE kept", b"250 Deleted.\r\n"),
        (b"DELE caf\xe9", b"550 No caf\xe9 here.\r\n"),
        (b"DELE gone", b"550 No such file.\r\n"),
    ];
    let mut step = 0;
    loop {
        let cmd = read(&mut input)?;
        let out = input.get_mut();
        match cmd.as_slice() {
            b"USER sample" => out.write_all(b"230 Welcome\r\n")?,
            b"SYST" => out.write_all(b"215 OTHER\r\n")?,
            b"QUIT" => {
                check(step == script.len())?;
                return out.write_all(b"221 Goodbye\r\n");
            }
            _ => {
                let &(expected, reply) = script
                    .get(step)
                    .ok_or_else(|| io::Error::other("extra FTP command"))?;
                if cmd != expected {
                    return Err(io::Error::other(format!("unexpected FTP command {cmd:?}")));
                }
                step += 1;
                out.write_all(reply)?;
            }
        }
    }
}

pub(super) fn smtp(stream: TcpStream, port: u16) -> io::Result<()> {
    let mut input = BufReader::new(stream);
    input.get_mut().write_all(b"220 ready\r\n")?;
    let hello = read(&mut input)?;
    check(hello.starts_with(b"EHLO ") || hello.starts_with(b"HELO "))?;
    input.get_mut().write_all(b"250-accepted\r\n250 OK\r\n")?;
    check(read(&mut input)?.eq_ignore_ascii_case(b"MAIL FROM:<return@example.invalid>"))?;
    let mut recipients = Vec::new();
    loop {
        input.get_mut().write_all(b"250 OK\r\n")?;
        let cmd = read(&mut input)?.to_ascii_lowercase();
        if cmd == b"data" {
            break;
        }
        check(recipients.len() < 3)?;
        recipients.push(cmd);
    }
    recipients.sort();
    let mut expected = vec![b"rcpt to:<one@example.invalid>".to_vec()];
    if port == 49366 {
        expected.insert(0, b"rcpt to:<hidden@example.invalid>".to_vec());
        expected.push(b"rcpt to:<two@example.invalid>".to_vec());
    }
    check(recipients == expected)?;
    input.get_mut().write_all(b"354 Continue\r\n")?;
    let mut subject = false;
    for _ in 0..64 {
        let header = read(&mut input)?;
        if header.is_empty() {
            break;
        }
        check(
            !header.to_ascii_lowercase().starts_with(b"bcc:")
                && !header.windows(7).any(|s| s == b"hidden@"),
        )?;
        subject |= header == b"Subject: test";
    }
    check(subject && read(&mut input)? == b"..text")?;
    if port != 49368 {
        check(read(&mut input)? == b".." && read(&mut input)? == b"after")?;
    }
    check(read(&mut input)? == b".")?;
    input.get_mut().write_all(b"250 Accepted\r\n")?;
    check(read(&mut input)? == b"QUIT")?;
    input.get_mut().write_all(b"221 Bye\r\n")
}
