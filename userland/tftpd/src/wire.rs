//! RFC 1350 packets with RFC 2347, 2348, and 2349 negotiation.
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    net::{SocketAddr, UdpSocket},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use super::Exports;

const ERROR: u8 = 5;
const DATA: u8 = 3;
const ACK: u8 = 4;
const OACK: u8 = 6;

struct Request<'a> {
    path: &'a Path,
    write: bool,
    binary: bool,
    block: usize,
    timeout: Duration,
    options: Vec<(&'a [u8], &'a [u8])>,
}

fn parse(packet: &[u8]) -> Result<Request<'_>, u8> {
    let [0, op @ (1 | 2), body @ .., 0] = packet else {
        return Err(4);
    };
    if packet.len() > 512 {
        return Err(4);
    }
    let mut fields = body.split(|&x| x == 0);
    let name = fields.next().filter(|x| !x.is_empty()).ok_or(4u8)?;
    let mode = fields.next().ok_or(4u8)?;
    let binary = mode.eq_ignore_ascii_case(b"octet");
    if !binary && !mode.eq_ignore_ascii_case(b"netascii") {
        return Err(4);
    }
    let mut req = Request {
        path: Path::new(OsStr::from_bytes(name)),
        write: *op == 2,
        binary,
        block: 512,
        timeout: Duration::from_secs(1),
        options: Vec::new(),
    };
    while let Some(key) = fields.next() {
        let value = fields.next().ok_or(8u8)?;
        if key.is_empty()
            || value.is_empty()
            || req.options.iter().any(|(k, _)| k.eq_ignore_ascii_case(key))
        {
            return Err(8u8);
        }
        let number = || {
            if !value.iter().all(u8::is_ascii_digit) {
                return Err(8u8);
            }
            std::str::from_utf8(value)
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or(8u8)
        };
        if key.eq_ignore_ascii_case(b"blksize") {
            let size = number()?;
            if !(8..=65464).contains(&size) {
                return Err(8u8);
            }
            req.block = size as usize;
        } else if key.eq_ignore_ascii_case(b"timeout") {
            let seconds = number()?;
            if !(1..=255).contains(&seconds) {
                return Err(8u8);
            }
            // Decline the option rather than echoing a different interval.
            if seconds > 5 {
                continue;
            }
            req.timeout = Duration::from_secs(seconds);
        } else if binary && key.eq_ignore_ascii_case(b"tsize") {
            if number()? != 0 && !req.write {
                return Err(8u8);
            }
        } else {
            continue;
        }
        req.options.push((key, value));
    }
    Ok(req)
}
impl Request<'_> {
    fn oack(&self, length: u64) -> Vec<u8> {
        let mut reply = vec![0, OACK];
        for &(key, value) in &self.options {
            reply.extend(key);
            reply.push(0);
            if !self.write && key.eq_ignore_ascii_case(b"tsize") {
                reply.extend(length.to_string().as_bytes());
            } else {
                reply.extend(value);
            }
            reply.push(0);
        }
        reply
    }
}

struct Transfer<'a> {
    pending: std::cell::Cell<Option<&'a AtomicBool>>,
    cancel: io::PipeReader,
    socket: UdpSocket,
    peer: SocketAddr,
    timeout: Duration,
}

pub(super) fn error(socket: &UdpSocket, peer: SocketAddr, code: u8) {
    let msg: &[u8] = match code {
        1 => b"File not found",
        2 => b"Access violation",
        3 => b"Storage error",
        4 => b"Illegal TFTP operation",
        5 => b"Unknown transfer ID",
        8 => b"Option negotiation failed",
        _ => b"Transfer failed",
    };
    let _ = socket.send_to(&[&[0, ERROR, 0, code], msg, b"\0"].concat(), peer);
}

impl Transfer<'_> {
    fn send(&self, packet: &[u8]) -> io::Result<()> {
        self.socket.send_to(packet, self.peer).map(|_| ())
    }

    // A duplicate DATA can only repeat its ACK. Neither duplicate packets
    // nor packets addressed to an unrelated TID extend the deadline.
    fn next(&self, packet: &[u8], op: u8, block: u16, buf: &mut [u8]) -> Result<usize, u8> {
        self.send(packet).map_err(|_| 0u8)?;
        let mut interval = self.timeout;
        let mut deadline = Instant::now() + interval;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                if interval >= self.timeout * 4
                    || interval > Duration::from_secs(4) && interval > self.timeout
                {
                    return Err(0);
                }
                self.send(packet).map_err(|_| 0u8)?;
                interval *= 2;
                deadline = Instant::now() + interval;
                continue;
            }
            if self.pending.get().is_some() {
                let ready = bu_sys::terminal::poll_inputs(
                    &[self.socket.as_fd(), self.cancel.as_fd()],
                    left.as_millis() as i32 + 1,
                )
                .map_err(|_| 0u8)?;
                if ready[1] {
                    return Err(0);
                }
                if !ready[0] {
                    continue;
                }
            }
            self.socket.set_read_timeout(Some(left)).map_err(|_| 0u8)?;
            let (len, source) = match self.socket.recv_from(buf) {
                Ok(received) => received,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue
                }
                Err(_) => return Err(0),
            };
            if source != self.peer {
                error(&self.socket, source, 5);
                continue;
            }
            if buf[..len].starts_with(&[0, ERROR]) {
                return Err(0);
            }
            if len < 4 || len == buf.len() || buf[..2] != [0, op] || (op == ACK && len != 4) {
                return Err(4);
            }
            let n = u16::from_be_bytes([buf[2], buf[3]]);
            if n == block {
                if self
                    .pending
                    .take()
                    .is_some_and(|claim| claim.swap(true, Ordering::AcqRel))
                {
                    return Err(0);
                }
                return Ok(len);
            }
            if n != block.wrapping_sub(1) {
                return Err(4);
            }
            if op == DATA {
                self.send(packet).map_err(|_| 0u8)?;
            }
        }
    }

    fn download(&self, req: &Request<'_>, mut file: File) -> Result<(), u8> {
        // One guard byte distinguishes oversized datagrams from a full block.
        let mut ack = [0; 5];
        if !req.options.is_empty() {
            self.next(
                &req.oack(file.metadata().map_err(|_| 2u8)?.len()),
                ACK,
                0,
                &mut ack,
            )?;
        }
        let mut buf = vec![0; req.block];
        let mut pending = Vec::new();
        let mut number = 1u16;
        loop {
            while pending.len() < req.block {
                let n = file.read(&mut buf).map_err(|_| 2u8)?;
                if n == 0 {
                    break;
                }
                if req.binary {
                    pending.extend_from_slice(&buf[..n])
                } else {
                    pending.extend(bu_tftp::encode(&buf[..n]))
                }
            }
            let n = req.block.min(pending.len());
            let mut packet = vec![0, DATA];
            packet.extend(number.to_be_bytes());
            packet.extend(pending.drain(..n));
            self.next(&packet, ACK, number, &mut ack)?;
            if n < req.block {
                return Ok(());
            }
            number = number.wrapping_add(1);
        }
    }
    fn upload(&self, req: &Request<'_>, mut file: File) -> Result<(), u8> {
        let mut ack = if req.options.is_empty() {
            vec![0, ACK, 0, 0]
        } else {
            req.oack(0)
        };
        let mut buf = vec![0; req.block + 5];
        let mut cr = false;
        let mut number = 1u16;
        let mut started = false;
        loop {
            let n = self.next(&ack, DATA, number, &mut buf)?;
            // A WRQ by itself must not truncate an existing file.
            if !started {
                file.set_len(0).map_err(|_| 3u8)?;
                started = true;
            }
            let data = &buf[4..n];
            if req.binary {
                file.write_all(data)
            } else {
                file.write_all(&bu_tftp::decode(data, &mut cr))
            }
            .map_err(|_| 3u8)?;
            ack.clear();
            ack.extend([0, ACK]);
            ack.extend(number.to_be_bytes());
            if data.len() < req.block {
                if cr {
                    file.write_all(b"\r").map_err(|_| 3u8)?
                }
                file.flush().map_err(|_| 3u8)?;
                return self.send(&ack).map_err(|_| 0u8);
            }
            number = number.wrapping_add(1);
        }
    }
}

pub(super) fn serve(
    exports: &Exports,
    mut local: SocketAddr,
    peer: SocketAddr,
    packet: &[u8],
    cancel: io::PipeReader,
    claim: &AtomicBool,
) -> io::Result<()> {
    local.set_port(0);
    if local.ip().is_unspecified() && peer.ip().is_loopback() {
        local.set_ip(peer.ip());
    }
    let socket = UdpSocket::bind(local)?;
    let mut transfer = Transfer {
        pending: std::cell::Cell::new(Some(claim)),
        cancel,
        socket,
        peer,
        timeout: Duration::from_secs(5),
    };
    let result = parse(packet).and_then(|req| {
        transfer.timeout = req.timeout;
        let file = exports.open(req.path, req.write).map_err(|e| -> u8 {
            if e.kind() == io::ErrorKind::NotFound {
                1
            } else {
                2
            }
        })?;
        if req.write {
            transfer.upload(&req, file)
        } else {
            transfer.download(&req, file)
        }
    });
    if let Err(code @ 1..) = result {
        error(&transfer.socket, peer, code)
    }
    Ok(())
}

#[test]
fn byte_names_and_bad_negotiation() {
    assert_eq!(
        parse(b"\0\x01a\xff\0octet\0")
            .unwrap()
            .path
            .as_os_str()
            .as_bytes(),
        b"a\xff"
    );
    assert!(matches!(parse(b"\0\x02a\0octet\0blksize\x007\0"), Err(8)));
    assert!(matches!(
        parse(b"\0\x01a\0octet\0timeout\x001\0TIMEOUT\x002\0"),
        Err(8)
    ));
}

#[test]
fn silent_peer_cannot_reserve_a_long_timeout() {
    let req = parse(b"\0\x01data\0octet\0timeout\x00255\0").unwrap();
    assert!(req.timeout <= Duration::from_secs(5));
    assert!(req.options.is_empty());
}
