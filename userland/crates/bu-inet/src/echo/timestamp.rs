//! RFC 792 timestamp messages and RFC 791 prespecified timestamp slots.
use super::*;
const DAY: i64 = 86_400_000;
fn millis() -> io::Result<u32> {
    Ok((SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis()
        % DAY as u128) as u32)
}
fn offset([a, b, c, d]: [u32; 4]) -> Option<(i64, i64, i64)> {
    if [a, b, c, d].iter().any(|t| i64::from(*t) >= DAY) {
        return None;
    }
    let difference = |x, y| (i64::from(x) - i64::from(y) + DAY / 2).rem_euclid(DAY) - DAY / 2;
    Some((
        (difference(b, a) + difference(c, d)) / 2,
        (difference(b, a) + difference(b, d)) / 2,
        difference(d, a),
    ))
}
fn stamps(packet: &[u8], terms: u8, id: u16, orig: u32, end: u32) -> Option<[u32; 4]> {
    let body = if packet.first()? >> 4 == 4 {
        ipv4_body(packet, 1)?
    } else {
        packet
    };
    if body.len() != 20
        || word(body, 4) != id
        || word(body, 6) != 1
        || checksum(body) != 0
        || body[1] != 0
        || body[8..12] != orig.to_be_bytes()
    {
        return None;
    }
    let read = |b: &[u8], i| Some(u32::from_be_bytes(b.get(i..i + 4)?.try_into().ok()?));
    if terms == 0 {
        return (body[0] == 14).then_some([orig, read(body, 12)?, read(body, 16)?, end]);
    }
    if body[0] != 0 || packet.len() < 40 {
        return None;
    }
    let options = packet.get(20..packet.len() - body.len())?;
    let n = usize::from(terms) * 8 + 4;
    if options.len() < n
        || options[0] != 68
        || options[1] as usize != n
        || options[2] as usize != n + 1
        || options[3] & 15 != 3
    {
        return None;
    }
    let first = read(options, 8)?;
    let remote = read(options, 16)?;
    let last = read(options, n - 4)?;
    Some([
        first,
        remote,
        if terms == 3 {
            remote
        } else {
            read(options, 24)?
        },
        last,
    ])
}
pub fn measure(ip: Ipv4Addr, terms: u8) -> io::Result<(i64, i64, i64)> {
    let mut opts = Vec::new();
    if terms != 0 {
        if !matches!(terms, 3 | 4) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let route = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        route.connect((ip, 1))?;
        let SocketAddr::V4(local) = route.local_addr()? else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        opts.extend([68, 4 + 8 * terms, 5, 3]);
        for i in 0..terms {
            let addr = if i == 0 || i == terms - 1 {
                *local.ip()
            } else {
                ip
            };
            opts.extend(addr.octets());
            opts.extend([0; 4]);
        }
    }
    let sock = bu_sys::icmp::timestamp_socket(&opts)?;
    sock.set_nonblocking(true)?;
    let id = std::process::id() as u16;
    let mut packet = [0u8; 20];
    packet[0] = if terms == 0 { 13 } else { 8 };
    packet[4..6].copy_from_slice(&id.to_be_bytes());
    packet[7] = 1;
    let orig = millis()?;
    packet[8..12].copy_from_slice(&orig.to_be_bytes());
    let check = checksum(&packet);
    packet[2..4].copy_from_slice(&check.to_be_bytes());
    sock.send_to(&packet, (ip, 0))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut buf = [0; 512];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if !bu_sys::screen::poll_input(Some(sock.as_fd()), left)? {
            break;
        }
        let (n, source) = sock.recv_from(&mut buf)?;
        if source.ip() != ip {
            continue;
        }
        if let Some(result) = stamps(&buf[..n], terms, id, orig, millis()?).and_then(offset) {
            return Ok(result);
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn midnight_and_bad_stamp() {
        let mut reply = [0u8; 20];
        reply[0] = 14;
        reply[5] = 42;
        reply[7] = 1;
        reply[8..12].copy_from_slice(&86_399_990u32.to_be_bytes());
        reply[15] = 4;
        reply[19] = 6;
        let sum = checksum(&reply);
        reply[2..4].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(
            stamps(&reply, 0, 42, 86_399_990, 10).and_then(offset),
            Some((5, 4, 20))
        );
        reply[15] ^= 1;
        assert!(stamps(&reply, 0, 42, 86_399_990, 10).is_none());
        assert!(offset([0, 1 << 31, 0, 0]).is_none());
    }
}
