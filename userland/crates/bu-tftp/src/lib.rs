//! RFC 1350. Stop-and-wait transfers use one block of storage.
//! No option request means a 512-byte DATA payload and a short final block.
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, UdpSocket},
    time::Duration,
};
fn invalid() -> io::Error {
    io::Error::other("unexpected TFTP packet")
}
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
    fn start(addr: SocketAddr, put: bool, name: &[u8], binary: bool) -> io::Result<Self> {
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
        socket.send_to(&request(put, name, binary)?, addr)?;
        Ok(Self {
            socket,
            addr,
            locked: false,
        })
    }
    fn next(&mut self, opcode: u8, block: u16) -> io::Result<Vec<u8>> {
        let mut buf = [0; 517];
        let (n, peer) = self.socket.recv_from(&mut buf)?;
        if !(4..=516).contains(&n)
            || peer.ip() != self.addr.ip()
            || self.locked && peer != self.addr
        {
            return Err(invalid());
        }
        if buf[..2] == [0, 5] {
            return Err(io::Error::other(format!(
                "TFTP error {}",
                u16::from_be_bytes([buf[2], buf[3]])
            )));
        }
        if buf[..2] != [0, opcode] || buf[2..4] != block.to_be_bytes() || opcode == 4 && n != 4 {
            return Err(invalid());
        }
        self.addr = peer;
        self.locked = true;
        Ok(buf[4..n].to_vec())
    }
    fn send(&self, opcode: u8, block: u16, data: &[u8]) -> io::Result<()> {
        let packet = [&[0, opcode][..], &block.to_be_bytes(), data].concat();
        self.socket.send_to(&packet, self.addr)?;
        Ok(())
    }
}
pub fn get(addr: SocketAddr, name: &[u8], binary: bool, mut output: impl Write) -> io::Result<()> {
    let mut t = Transfer::start(addr, false, name, binary)?;
    let mut cr = false;
    let mut block = 1u16;
    loop {
        let data = t.next(3, block)?;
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
        t.send(4, block, &[])?;
        if data.len() < 512 {
            return Ok(());
        }
        block = block.wrapping_add(1);
    }
}
pub fn put(addr: SocketAddr, name: &[u8], binary: bool, mut input: impl Read) -> io::Result<()> {
    let mut t = Transfer::start(addr, true, name, binary)?;
    let mut block = 0u16;
    t.next(4, 0)?;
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
        t.send(3, block, &pending[..n])?;
        t.next(4, block)?;
        if n < 512 {
            return Ok(());
        }
        pending.drain(..n);
    }
}
