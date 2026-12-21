//! RFC 1350. Stop-and-wait transfers use one block of storage.
//! No option request means a 512-byte DATA payload and a short final block.
#![forbid(unsafe_code)]
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, UdpSocket},
    time::Duration,
};
fn invalid() -> io::Error {
    io::Error::other("unexpected TFTP packet")
}
/// An ERROR packet from the server (RFC 1350 section 5): its code and its
/// message, the bytes before the terminating NUL, which need not be UTF-8.
#[derive(Debug)]
pub struct Refused {
    pub code: u16,
    pub message: Vec<u8>,
}
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Error code {}: {}", self.code, self.message.escape_ascii())
    }
}
impl std::error::Error for Refused {}
pub fn request(put: bool, name: &[u8], binary: bool) -> io::Result<Vec<u8>> {
    let mode: &[u8] = if binary { b"octet" } else { b"netascii" };
    if name.is_empty() || name.contains(&0) || name.len() + mode.len() + 4 > 512 {
        return Err(invalid());
    }
    Ok([&[0, 1 + put as u8], name, &[0], mode, &[0]].concat())
}
pub fn encode(bytes: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    for &b in bytes {
        match b {
            13 => v.extend([13, 0]),
            10 => v.extend([13, 10]),
            _ => v.push(b),
        }
    }
    v
}
pub fn decode(bytes: &[u8], cr: &mut bool) -> Vec<u8> {
    let mut v = Vec::new();
    for &b in bytes {
        if *cr {
            *cr = false;
            if b == 10 {
                v.push(10);
                continue;
            }
            v.push(13);
            if b == 0 {
                continue;
            }
        }
        if b == 13 {
            *cr = true
        } else {
            v.push(b)
        }
    }
    v
}
struct Transfer {
    socket: UdpSocket,
    addr: SocketAddr,
    locked: bool,
}
impl Transfer {
    fn start(addr: SocketAddr) -> io::Result<Self> {
        let timeout = Some(Duration::from_secs(5));
        let socket = if addr.ip().is_loopback() {
            // A transfer changes the remote port. Keep the unconnected
            // receive socket local when the request stays on loopback.
            let s = UdpSocket::bind(SocketAddr::new(addr.ip(), 0))?;
            s.set_read_timeout(timeout)?;
            s.set_write_timeout(timeout)?;
            s
        } else {
            bu_inet::udp(addr, timeout)?
        };
        Ok(Self {
            socket,
            addr,
            locked: false,
        })
    }
    fn begin(
        addresses: &[SocketAddr],
        packet: &[u8],
        opcode: u8,
        block: u16,
    ) -> io::Result<(Self, Vec<u8>)> {
        let mut last = io::Error::other("no address");
        // Only the original request may move between addresses.
        for (index, &addr) in addresses.iter().take(5).enumerate() {
            let attempts = if index + 1 == addresses.len() {
                5 - index
            } else {
                1
            };
            let mut t = match Self::start(addr) {
                Ok(t) => t,
                Err(e) => {
                    last = e;
                    continue;
                }
            };
            match t.next(packet, opcode, block, attempts) {
                Ok(data) => return Ok((t, data)),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::NetworkUnreachable
                            | io::ErrorKind::HostUnreachable
                    ) =>
                {
                    last = e
                }
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }
    fn next(
        &mut self,
        packet: &[u8],
        opcode: u8,
        block: u16,
        attempts: usize,
    ) -> io::Result<Vec<u8>> {
        let mut buf = [0; 517];
        let mut send = true;
        for _ in 0..attempts {
            if send {
                self.socket.send_to(packet, self.addr)?;
            }
            let (n, peer) = match self.socket.recv_from(&mut buf) {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    send = true;
                    continue;
                }
                other => other?,
            };
            if !(4..=516).contains(&n)
                || peer.ip() != self.addr.ip()
                || self.locked && peer != self.addr
            {
                return Err(invalid());
            }
            if buf[..2] == [0, 5] {
                let text = &buf[4..n];
                let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
                return Err(io::Error::other(Refused {
                    code: u16::from_be_bytes([buf[2], buf[3]]),
                    message: text[..end].to_vec(),
                }));
            }
            if self.locked
                && buf[..2] == [0, opcode]
                && buf[2..4] == block.wrapping_sub(1).to_be_bytes()
            {
                // Repeat an ACK for duplicate DATA. Only a timeout retransmits DATA.
                send = opcode == 3;
                continue;
            }
            if buf[..2] != [0, opcode] || buf[2..4] != block.to_be_bytes() || opcode == 4 && n != 4
            {
                return Err(invalid());
            }
            self.addr = peer;
            self.locked = true;
            return Ok(buf[4..n].to_vec());
        }
        Err(io::ErrorKind::TimedOut.into())
    }
}
pub fn get(
    addresses: &[SocketAddr],
    name: &[u8],
    binary: bool,
    mut output: impl Write,
) -> io::Result<()> {
    let (mut t, mut data) = Transfer::begin(addresses, &request(false, name, binary)?, 3, 1)?;
    let mut cr = false;
    let mut block = 1u16;
    loop {
        if binary {
            output.write_all(&data)?
        } else {
            output.write_all(&decode(&data, &mut cr))?
        }
        if data.len() < 512 {
            if cr {
                output.write_all(b"\r")?
            }
            output.flush()?
        }
        let mut packet = vec![0, 4];
        packet.extend(block.to_be_bytes());
        if data.len() < 512 {
            t.socket.send_to(&packet, t.addr)?;
            return Ok(());
        }
        block = block.wrapping_add(1);
        data = t.next(&packet, 3, block, 5)?;
    }
}
pub fn put(
    addresses: &[SocketAddr],
    name: &[u8],
    binary: bool,
    mut input: impl Read,
) -> io::Result<()> {
    let (mut t, _) = Transfer::begin(addresses, &request(true, name, binary)?, 4, 0)?;
    let mut block = 0u16;
    let mut pending = Vec::new();
    let mut buf = [0; 512];
    loop {
        while pending.len() < 512 {
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            if binary {
                pending.extend(&buf[..n])
            } else {
                pending.extend(encode(&buf[..n]))
            }
        }
        block = block.wrapping_add(1);
        let n = pending.len().min(512);
        let mut packet = vec![0, 3];
        packet.extend(block.to_be_bytes());
        packet.extend(&pending[..n]);
        t.next(&packet, 4, block, 5)?;
        if n < 512 {
            return Ok(());
        }
        pending.drain(..n);
    }
}
