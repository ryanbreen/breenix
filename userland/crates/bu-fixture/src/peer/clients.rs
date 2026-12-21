//! Loopback peers for the network client suites' daily and failing cases.
use super::{check, TIME};
use std::{
    io::{self, Read, Write},
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket},
};

/// The end of the question name and the question type. The type and
/// class (four bytes) must follow the name, since callers echo both.
fn question(q: &[u8]) -> io::Result<(usize, u16)> {
    let mut end = 12;
    loop {
        let len = *q.get(end).ok_or_else(|| io::Error::other("short query"))?;
        end += 1;
        if len == 0 {
            break;
        }
        end += len as usize;
    }
    let ty = q
        .get(end..end + 4)
        .ok_or_else(|| io::Error::other("short query"))?;
    Ok((end, u16::from_be_bytes([ty[0], ty[1]])))
}

/// dig +trace: the root query asks for recursion and gets one NS record
/// whose name is the loopback address, with no glue, so the client
/// resolves it without the system resolver. The second query goes to that
/// server without recursion and gets an authoritative MX answer.
pub(super) fn trace(s: UdpSocket) -> io::Result<()> {
    s.set_read_timeout(Some(TIME))?;
    let mut packet = [0; 4096];
    let steps: [(&[u8], u16, bool); 2] = [(b"\0", 2, true), (b"\x04test\0", 15, false)];
    for (name, ty, recursive) in steps {
        let (n, client) = s.recv_from(&mut packet)?;
        let q = &packet[..n];
        let (end, kind) = question(q)?;
        check(&q[12..end] == name && kind == ty && (q[2] & 1 == 1) == recursive)?;
        let mut a = q[..end + 4].to_vec();
        if recursive {
            a[2..12].copy_from_slice(&[0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0]);
            a.extend([192, 12, 0, 2, 0, 1, 0, 0, 0, 60, 0, 11]);
            a.extend(b"\x03127\x010\x010\x011\0");
        } else {
            a[2..12].copy_from_slice(&[0x84, 0x00, 0, 1, 0, 1, 0, 0, 0, 0]);
            a.extend([192, 12, 0, 15, 0, 1, 0, 0, 0, 60, 0, 3, 0, 5, 0]);
        }
        s.send_to(&a, client)?;
    }
    Ok(())
}

/// nc -z: accept the probe and close.
pub(super) fn probe(stream: TcpStream) -> io::Result<()> {
    drop(stream);
    Ok(())
}

/// telnet end-of-input: say nothing and read until the client closes,
/// which it must do without sending anything.
pub(super) fn telnet_silent(stream: TcpStream) -> io::Result<()> {
    let mut data = Vec::new();
    stream.take(1024).read_to_end(&mut data)?;
    check(data.is_empty())
}

/// telnet hangup: one line, then, once the client sends a line of its own
/// (after the case has seen the terminal in session mode), the server closes
/// its side first.
pub(super) fn telnet_hangup(mut stream: TcpStream) -> io::Result<()> {
    stream.write_all(b"welcome\r\n")?;
    let mut byte = [0];
    let mut seen = 0;
    while seen < 1024 {
        check(stream.read(&mut byte)? == 1)?;
        seen += 1;
        if matches!(byte[0], b'\r' | b'\n') {
            break;
        }
    }
    stream.shutdown(Shutdown::Write)?;
    io::copy(&mut stream.take(1024), &mut io::sink()).map(drop)
}

/// tftp missing: refuse a netascii read of `gone` with error 1, from a new
/// transfer ID as RFC 1350 section 4 has it. The message is not UTF-8.
pub(super) fn tftp_missing(q: &[u8], client: SocketAddr) -> io::Result<()> {
    check(q == b"\0\x01gone\0netascii\0")?;
    let tid = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    tid.send_to(b"\0\x05\0\x01File \xffnot found\0", client)?;
    Ok(())
}

/// wget --spider -S: a HEAD request for an existing plain file.
pub(super) fn spider(stream: TcpStream, _listener: TcpListener) -> io::Result<()> {
    let mut stream = stream;
    super::download::fields(&stream, b"HEAD", b"/here")?;
    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\n")
}

#[cfg(test)]
mod tests {
    use super::question;

    #[test]
    fn question_needs_its_type_and_class() {
        let mut q = vec![0; 12];
        q.extend([4, b't', b'e', b's', b't', 0, 0, 15]);
        assert!(question(&q).is_err(), "class missing");
        q.push(0);
        assert!(question(&q).is_err(), "class truncated");
        q.push(1);
        assert_eq!(question(&q).unwrap(), (18, 15));
    }
}
