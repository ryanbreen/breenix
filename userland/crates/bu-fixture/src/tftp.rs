//! TFTP from RFC 1350. Each transfer runs from its own port (the server's
//! transfer ID); option requests (RFC 2347) are ignored, as the RFC allows.
//! There is no retransmission: a lost packet ends the transfer instead of
//! being sent again.
use crate::fixture::{Tree, IDLE};
use std::{
    io,
    net::{SocketAddr, UdpSocket},
};

const BLOCK: usize = 512;

pub(crate) enum Request {
    Read(String, bool),
    Write(String, bool),
}

/// Opcode 1 or 2, a file name, and a mode, each name ending in NUL.
pub(crate) fn request(packet: &[u8]) -> Option<Request> {
    let (op, rest) = packet.split_at_checked(2)?;
    let mut fields = rest.split(|&b| b == 0);
    let name = std::str::from_utf8(fields.next()?).ok()?.trim_start_matches('/');
    let mode = fields.next()?.to_ascii_lowercase();
    let ascii = match &mode[..] {
        b"netascii" => true,
        b"octet" => false,
        _ => return None,
    };
    let name = crate::ftp::resolve("", name);
    match op {
        [0, 1] => Some(Request::Read(name, ascii)),
        [0, 2] => Some(Request::Write(name, ascii)),
        _ => None,
    }
}

fn error(socket: &UdpSocket, to: SocketAddr, code: u8, message: &str) -> io::Result<()> {
    let mut packet = vec![0, 5, 0, code];
    packet.extend_from_slice(message.as_bytes());
    packet.push(0);
    socket.send_to(&packet, to).map(drop)
}

pub(crate) fn serve(socket: UdpSocket, mut tree: Tree) {
    let mut packet = [0; 4 + BLOCK];
    loop {
        let Ok((n, client)) = socket.recv_from(&mut packet) else {
            continue;
        };
        let _ = transfer(&socket, &packet[..n], client, &mut tree);
    }
}

fn transfer(socket: &UdpSocket, packet: &[u8], client: SocketAddr, tree: &mut Tree) -> io::Result<()> {
    let own = UdpSocket::bind(SocketAddr::new(socket.local_addr()?.ip(), 0))?;
    own.set_read_timeout(Some(IDLE))?;
    let Some(request) = request(packet) else {
        return error(&own, client, 4, "Illegal TFTP operation");
    };
    let mut buffer = [0; 4 + BLOCK];
    // Accept only packets from the client's own port (RFC 1350 section 4).
    let receive = |buffer: &mut [u8]| -> io::Result<usize> {
        loop {
            let (n, from) = own.recv_from(buffer)?;
            if from == client {
                return Ok(n);
            }
            error(&own, from, 5, "Unknown transfer ID")?;
        }
    };
    match request {
        Request::Read(name, ascii) => {
            let Some(bytes) = tree.files.get(&name) else {
                return error(&own, client, 1, "File not found");
            };
            let bytes = if ascii {
                bytes
                    .iter()
                    .flat_map(|&b| if b == b'\n' { vec![b'\r', b'\n'] } else { vec![b] })
                    .collect()
            } else {
                bytes.clone()
            };
            // A final short block, possibly empty, ends the transfer.
            for (index, chunk) in bytes.chunks(BLOCK).chain(
                (bytes.len() % BLOCK == 0).then_some(&[][..]),
            )
            .enumerate()
            {
                let block = (index + 1) as u16;
                let mut data = vec![0, 3];
                data.extend_from_slice(&block.to_be_bytes());
                data.extend_from_slice(chunk);
                own.send_to(&data, client)?;
                let n = receive(&mut buffer)?;
                if n < 4 || buffer[..2] != [0, 4] || buffer[2..4] != block.to_be_bytes() {
                    return Ok(());
                }
            }
            Ok(())
        }
        Request::Write(name, ascii) => {
            let mut received = Vec::new();
            let mut block: u16 = 0;
            own.send_to(&[0, 4, 0, 0], client)?;
            loop {
                let n = receive(&mut buffer)?;
                block = block.wrapping_add(1);
                if n < 4 || buffer[..2] != [0, 3] || buffer[2..4] != block.to_be_bytes() {
                    return Ok(());
                }
                received.extend_from_slice(&buffer[4..n]);
                let [hi, lo] = block.to_be_bytes();
                own.send_to(&[0, 4, hi, lo], client)?;
                if n - 4 < BLOCK {
                    break;
                }
            }
            if ascii {
                received = received
                    .iter()
                    .enumerate()
                    .filter(|&(i, &b)| !(b == b'\r' && received.get(i + 1) == Some(&b'\n')))
                    .map(|(_, &b)| b)
                    .collect();
            }
            tree.files.insert(name, received);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn requests_parse() {
        assert!(matches!(request(b"\0\x01/a/../b\0octet\0"), Some(Request::Read(n, false)) if n == "b"));
        assert!(matches!(request(b"\0\x02x\0NetASCII\0"), Some(Request::Write(n, true)) if n == "x"));
        assert!(request(b"\0\x01x\0mail\0").is_none());
        assert!(request(b"\0\x03x\0octet\0").is_none());
    }

    /// A 512-byte file needs a final empty block; an upload lands in the tree.
    #[test]
    fn transfers_over_loopback() -> io::Result<()> {
        let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = server.local_addr()?;
        let mut tree = Tree::default();
        tree.files.insert("f".into(), vec![7; 512]);
        std::thread::spawn(move || serve(server, tree));
        let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        client.set_read_timeout(Some(IDLE))?;
        let mut buf = [0; 516];
        client.send_to(b"\0\x01f\0octet\0", address)?;
        let (n, peer) = client.recv_from(&mut buf)?;
        assert_eq!((n, &buf[..4]), (516, &[0, 3, 0, 1][..]));
        client.send_to(&[0, 4, 0, 1], peer)?;
        let (n, _) = client.recv_from(&mut buf)?;
        assert_eq!(&buf[..n], [0, 3, 0, 2]);
        client.send_to(&[0, 4, 0, 2], peer)?;
        client.send_to(b"\0\x02g\0octet\0", address)?;
        let (n, peer) = client.recv_from(&mut buf)?;
        assert_eq!(&buf[..n], [0, 4, 0, 0]);
        client.send_to(b"\0\x03\0\x01hi", peer)?;
        let (n, _) = client.recv_from(&mut buf)?;
        assert_eq!(&buf[..n], [0, 4, 0, 1]);
        client.send_to(b"\0\x01g\0octet\0", address)?;
        let (n, _) = client.recv_from(&mut buf)?;
        assert_eq!(&buf[..n], b"\0\x03\0\x01hi");
        Ok(())
    }
}
