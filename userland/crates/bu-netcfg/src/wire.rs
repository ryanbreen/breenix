//! netlink(7) acknowledgements and rtnetlink(7) IPv4 unicast requests.
use super::*;
pub(super) fn length(b: &[u8]) -> Result<usize> {
    let len = u32::from_ne_bytes(b.get(..4).ok_or_else(invalid)?.try_into().unwrap()) as usize;
    if !(16..=b.len()).contains(&len) {
        return Err(invalid());
    }
    Ok(len)
}
pub fn ack(b: &[u8]) -> Result<()> {
    if length(b)? < 36 || b[4..6] != 2u16.to_ne_bytes() || b[8..12] != 1u32.to_ne_bytes() {
        return Err(invalid());
    }
    match i32::from_ne_bytes(b[16..20].try_into().unwrap()) {
        0 => Ok(()),
        n @ -4095..=-1 => Err(io::Error::from_raw_os_error(-n)),
        _ => Err(invalid()),
    }
}
pub(super) fn route(
    add: bool,
    dest: Cidr,
    gw: Option<Ip>,
    index: Option<u32>,
    metric: Option<u32>,
) -> Result<Vec<u8>> {
    let std::net::IpAddr::V4(ip) = dest.address() else {
        return Err(invalid());
    };
    let mut b = vec![0; 16];
    b[4..6].copy_from_slice(&(if add { 24u16 } else { 25 }).to_ne_bytes());
    // REQUEST | ACK and, on add, CREATE | EXCL.
    b[6..8].copy_from_slice(&(if add { 0x605u16 } else { 5 }).to_ne_bytes());
    b[8..12].copy_from_slice(&1u32.to_ne_bytes());
    let scope = if !add {
        255
    } else if gw.is_some() {
        0
    } else {
        253
    };
    b.extend([
        2,
        dest.prefix_len(),
        0,
        0,
        254,
        if add { 3 } else { 0 },
        scope,
        1,
        0,
        0,
        0,
        0,
    ]);
    let mut attr = |k: u16, data: [u8; 4]| {
        b.extend(8u16.to_ne_bytes());
        b.extend(k.to_ne_bytes());
        b.extend(data);
    };
    if dest.prefix_len() != 0 {
        attr(1, ip.octets())
    }
    if let Some(i) = index {
        attr(4, i.to_ne_bytes())
    }
    if let Some(ip) = gw {
        attr(5, ip.octets())
    }
    if let Some(n) = metric {
        attr(6, n.to_ne_bytes())
    }
    let len = b.len() as u32;
    b[..4].copy_from_slice(&len.to_ne_bytes());
    Ok(b)
}

// ioctl_list(2) names rtentry, route(8) defines the flags and metric.
// K16 is LP64. Keep the unused compatibility slots zero and store addresses
// as sockaddr_in. A zero metric means unspecified in the ioctl interface.
pub(super) fn route_entry(dst: Cidr, gw: Option<Ip>, metric: Option<u32>) -> Result<[u8; 120]> {
    let mut buf = [0; 120];
    for (i, ip) in [
        (8, dst.address()),
        (24, gw.unwrap_or(Ip::UNSPECIFIED).into()),
        (40, dst.netmask()),
    ] {
        let std::net::IpAddr::V4(a) = ip else {
            return Err(invalid());
        };
        buf[i..i + 2].copy_from_slice(&2u16.to_ne_bytes());
        buf[i + 4..i + 8].copy_from_slice(&a.octets());
    }
    let flags = 1u16 | (u16::from(gw.is_some()) << 1) | (u16::from(dst.prefix_len() == 32) << 2);
    buf[56..58].copy_from_slice(&flags.to_ne_bytes());
    if let Some(m) = metric {
        let value = i16::try_from(m)
            .ok()
            .and_then(|v| v.checked_add(1))
            .ok_or_else(invalid)?;
        buf[80..82].copy_from_slice(&value.to_ne_bytes());
    }
    Ok(buf)
}
