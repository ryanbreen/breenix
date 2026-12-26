use bu_case::{Case, Suite};
use std::{
    fs,
    io::{self, Read, Write},
};

/// Require a non-loopback gateway from the guest's active IPv4 default route.
pub fn gateway() -> io::Result<std::net::Ipv4Addr> {
    let mut routes = String::new();
    fs::File::open("/proc/net/route")?
        .take(65536)
        .read_to_string(&mut routes)?;
    for line in routes.lines().skip(1) {
        let row: Vec<_> = line.split_ascii_whitespace().collect();
        if row.len() == 11
            && row[1] == "00000000"
            && row[7] == "00000000"
            && u32::from_str_radix(row[3], 16).is_ok_and(|flags| flags & 3 == 3)
        {
            let n = u32::from_str_radix(row[2], 16).map_err(io::Error::other)?;
            let ip = std::net::Ipv4Addr::from(n.to_le_bytes());
            if !ip.is_unspecified() && !ip.is_loopback() {
                return Ok(ip);
            }
        }
    }
    Err(io::Error::other("no IPv4 gateway"))
}

pub fn privileged(suite: &Suite) -> Result<bool, String> {
    let count = suite
        .cases
        .iter()
        .filter(|c| c.env.contains_key("BTEST_ROOT"))
        .count();
    if count == 0 {
        return Ok(false);
    }
    if !suite
        .cases
        .iter()
        .all(|c| c.env.get("BTEST_ROOT").is_some_and(|v| v == "1"))
    {
        return Err("BTEST_ROOT=1 must cover the entire privileged suite".into());
    }
    Ok(true)
}

/// Identify loopback independently of hostname's flags lookup.
/// Breenix names the loopback interface lo and its aliases lo:LABEL.
pub fn interface_list() -> io::Result<Vec<u8>> {
    use libbreenix::{
        netdev::{self, InterfaceRequest},
        types::Fd,
    };
    use std::{
        net::{Ipv4Addr, Ipv6Addr, UdpSocket},
        os::fd::AsRawFd,
    };

    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let mut rows = [InterfaceRequest::new(""); 16];
    let fd = Fd::from_raw(socket.as_raw_fd() as u64);
    let count = netdev::configured(fd, &mut rows).map_err(|e| io::Error::other(e.to_string()))?;
    if count >= rows.len() {
        return Err(io::Error::other("truncated interface fixture"));
    }
    let mut expected = Vec::new();
    for row in &rows[..count] {
        if row.name() != "lo" && !row.name().starts_with("lo:") {
            let mut flags = *row;
            netdev::interface(fd, netdev::SIOCGIFFLAGS, &mut flags)
                .map_err(|e| io::Error::other(e.to_string()))?;
            if flags.half() & netdev::IFF_UP != 0 {
                write!(expected, "{} ", Ipv4Addr::from(row.ip()))?;
            }
        }
    }
    // proc(5): address, index, prefix, scope, flags, and name. hostname(1) -I
    // leaves out the link-local addresses, whose scope is 20.
    for line in fs::read_to_string("/proc/net/if_inet6")?.lines() {
        let row: Vec<_> = line.split_ascii_whitespace().collect();
        if row.len() == 6 && row[3] != "20" && row[5] != "lo" {
            let bits = u128::from_str_radix(row[0], 16).map_err(io::Error::other)?;
            write!(expected, "{} ", Ipv6Addr::from(bits))?;
        }
    }
    if expected.is_empty() {
        return Err(io::Error::other(
            "address case requires a configured network",
        ));
    }
    Ok(expected)
}

/// Hold the snapshot outside the case process group. Check the kernel through
/// uname even when the child fails, and restore before returning any error.
pub fn hostname<T>(case: &Case, run: impl FnOnce() -> T) -> io::Result<T> {
    let saved = bu_sys::system_fields()?;
    let original = &saved[1];
    let initial = case.env.get("BTEST_HOST_INITIAL").unwrap_or(original);
    let expected = case.env.get("BTEST_HOST_EXPECT").unwrap_or(initial);
    if initial != expected && original == expected {
        return Err(io::Error::other("trial name already in use"));
    }
    if initial != original {
        bu_sys::set_hostname(initial.as_encoded_bytes())?;
    }
    let result = run();
    let observed = bu_sys::system_fields();
    bu_sys::set_hostname(original.as_encoded_bytes())?;
    if &bu_sys::system_fields()?[1] != original {
        return Err(io::Error::other("hostname restoration failed"));
    }
    if &observed?[1] != expected {
        return Err(io::Error::other("unexpected node name after command"));
    }
    Ok(result)
}
