//! A tunnel device of `/dev/net/tun` for the users suite: the case is the program
//! at its end, and so the other host. The requests' numbers are the libc crate's
//! (Documentation/networking/tuntap), and the errnos what Linux answered in a
//! container. Its network is one of RFC 5737's, which leads nowhere else.
use super::suite_net_needs::{control, ifreq, index_of, Fd};
use super::suite_net_raw::{checksum, message};
use super::{as_user, ok, open, refused, sc, want, write_fd, Checked, A, B, O_RDWR, UA};
use breenix_suite::suite::{CaseError, CaseResult};
use libbreenix::io::{poll, poll_events, PollFd};
use libbreenix::syscall::nr;
use std::net::UdpSocket;
use std::time::Duration;

/// Its number is the same on both processors.
const O_NONBLOCK: u64 = 0o4000;
const TUNSETIFF: u64 = 0x4004_54ca;
const TUNSETPERSIST: u64 = 0x4004_54cb;
const TUNSETOWNER: u64 = 0x4004_54cc;
const TUN: u16 = 0x0001 | 0x1000;
const SIOCSIFFLAGS: u64 = 0x8914;
const SIOCSIFADDR: u64 = 0x8916;
const SIOCSIFNETMASK: u64 = 0x891c;
const EPERM: i64 = 1;
const EIO: i64 = 5;
const EAGAIN: i64 = 11;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const EBADFD: i64 = 77;

const HERE: [u8; 4] = [203, 0, 113, 1];
const PEER: [u8; 4] = [203, 0, 113, 2];
const PORT: u16 = 4177;
const ICMP: u8 = 1;
const UDP: u8 = 17;

fn device() -> Result<Fd, String> {
    ok("open /dev/net/tun", open("/dev/net/tun", O_RDWR | O_NONBLOCK, 0)).map(Fd::of)
}

/// TUNSETIFF for a TUN that is called `name`.
fn take(tun: &Fd, name: &str) -> Result<String, i64> {
    let mut request = ifreq(name);
    request[16..18].copy_from_slice(&TUN.to_ne_bytes());
    let ret = tun.ioctl(TUNSETIFF, &mut request);
    if ret < 0 {
        return Err(ret);
    }
    Ok(request[..16].iter().take_while(|byte| **byte != 0).map(|byte| *byte as char).collect())
}

fn setting(tun: &Fd, request: u64, value: u32) -> i64 {
    sc(nr::IOCTL, &[tun.raw(), request, value.into()])
}

fn address(control: &Fd, name: &str, request: u64, addr: [u8; 4]) -> Checked {
    let mut asked = ifreq(name);
    asked[16] = 2;
    asked[20..24].copy_from_slice(&addr);
    ok("an address of the tunnel", control.ioctl(request, &mut asked)).map(drop)
}

fn turn(control: &Fd, name: &str, up: bool) -> Checked {
    let mut asked = ifreq(name);
    asked[16] = up.into();
    ok("SIOCSIFFLAGS", control.ioctl(SIOCSIFFLAGS, &mut asked)).map(drop)
}

/// A packet of `protocol` from the other host.
fn packet(protocol: u8, payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0x45, 0, 0, 0, 0, 1, 0, 0, 64, protocol, 0, 0];
    bytes[2..4].copy_from_slice(&((20 + payload.len()) as u16).to_be_bytes());
    bytes.extend(PEER);
    bytes.extend(HERE);
    let sum = checksum(&bytes);
    bytes[10..12].copy_from_slice(&sum.to_be_bytes());
    bytes.extend(payload);
    bytes
}

/// The next packet of `protocol` to the other host, within two seconds.
fn next(tun: &Fd, protocol: u8) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0u8; 65_536];
    loop {
        let mut waits = [PollFd::new(libbreenix::types::Fd::from_raw(tun.raw()), poll_events::POLLIN)];
        if poll(&mut waits, 2000).map_err(|e| format!("poll: {e:?}"))? == 0 {
            return Err(format!("no packet of protocol {protocol} came"));
        }
        let got = ok("read a packet", sc(nr::READ, &[tun.raw(), bytes.as_mut_ptr() as u64, bytes.len() as u64]))?;
        // IPv6 has its own to say.
        if got >= 20 && bytes[0] == 0x45 && bytes[9] == protocol {
            return Ok(bytes[..got as usize].to_vec());
        }
    }
}

/// An echo of `len` bytes from the other host is answered whole.
fn echoes(tun: &Fd, len: usize) -> Checked {
    let body: Vec<u8> = (0..len).map(|at| at as u8).collect();
    let asked = packet(ICMP, &message(8, [0, 1, 0, 2], &body));
    want(write_fd(tun.raw() as i64, &asked) == asked.len() as i64, "the write of an echo request was cut")?;
    let answer = next(tun, ICMP)?;
    want(answer[12..20] == [HERE, PEER].concat() && answer[20] == 0, "the answer is no echo reply to its sender")?;
    want(answer[24..] == asked[24..], format!("an echo of {len} bytes came back as another"))
}

pub(super) fn tunnel() -> CaseResult {
    let control = control()?;
    let tun = device()?;
    let mut byte = [0u8; 1];
    let read = |byte: &mut [u8; 1]| sc(nr::READ, &[tun.raw(), byte.as_mut_ptr() as u64, 1]);
    refused("a read before TUNSETIFF", read(&mut byte), EBADFD)?;
    as_user(B, || {
        let ret = device().map(|tun| take(&tun, "tun%d").err().unwrap_or(0))?;
        refused("TUNSETIFF as a user", ret, EPERM)
    })?;
    let name = take(&tun, "suite%d").map_err(|ret| format!("TUNSETIFF: {ret}"))?;
    want(name == "suite0", format!("suite%d became {name}"))?;
    refused("a write while it is down", write_fd(tun.raw() as i64, &packet(ICMP, &[0; 8])), EIO)?;

    address(&control, &name, SIOCSIFADDR, HERE)?;
    address(&control, &name, SIOCSIFNETMASK, [255, 255, 255, 0])?;
    turn(&control, &name, true)?;
    [0, 56, 1472].iter().try_for_each(|len| echoes(&tun, *len))?;

    // A datagram each way, by a socket that knows nothing of the tunnel.
    let io = |what: &'static str| move |e: std::io::Error| CaseError::from(format!("{what}: {e}"));
    let socket = UdpSocket::bind((std::net::Ipv4Addr::from(HERE), PORT)).map_err(io("bind to the tunnel's address"))?;
    socket.set_read_timeout(Some(Duration::from_secs(2))).map_err(io("a timeout"))?;
    socket.send_to(b"there", (std::net::Ipv4Addr::from(PEER), 9)).map_err(io("send by the tunnel"))?;
    want(next(&tun, UDP)?[28..] == *b"there", "the datagram read is another")?;
    let mut datagram = [0u8, 9, 0, 0, 0, 13, 0, 0].to_vec();
    datagram[2..4].copy_from_slice(&PORT.to_be_bytes());
    datagram.extend(b"again");
    ok("write a datagram", write_fd(tun.raw() as i64, &packet(UDP, &datagram)))?;
    let mut buffer = [0u8; 16];
    let (len, from) = socket.recv_from(&mut buffer).map_err(io("receive by the tunnel"))?;
    want(buffer[..len] == *b"again" && from.ip() == std::net::Ipv4Addr::from(PEER), format!("{len} bytes from {from}"))?;

    // What is no packet, is cut, or says more than it has goes nowhere.
    let whole = packet(ICMP, &message(8, [0, 1, 0, 2], &[7; 56]));
    refused("a write of nothing known", write_fd(tun.raw() as i64, &[0x15; 40]), EINVAL)?;
    for len in 1..whole.len() {
        want(write_fd(tun.raw() as i64, &whole[..len]) == len as i64, format!("a write of {len} bytes was refused"))?;
    }
    let mut long = whole.clone();
    long[2..4].copy_from_slice(&u16::MAX.to_be_bytes());
    ok("write a packet that says more", write_fd(tun.raw() as i64, &long))?;
    echoes(&tun, 8)?;
    refused("a read with nothing there", read(&mut byte), EAGAIN)?;

    // Once it stays, its owner may take it, and no other user.
    ok("TUNSETOWNER", setting(&tun, TUNSETOWNER, UA))?;
    ok("TUNSETPERSIST", setting(&tun, TUNSETPERSIST, 1))?;
    drop(tun);
    let taken = as_user(B, || {
        let ret = device().map(|tun| take(&tun, "suite0").err().unwrap_or(0))?;
        refused("another user's TUNSETIFF", ret, EPERM)
    });
    let owned = as_user(A, || {
        let tun = device()?;
        take(&tun, "suite0").map_err(|ret| format!("its owner's TUNSETIFF: {ret}"))?;
        // Who has it next is for who may make one. What is so already is no change.
        refused("its owner's TUNSETPERSIST off", setting(&tun, TUNSETPERSIST, 0), EPERM)?;
        refused("its owner's TUNSETOWNER", setting(&tun, TUNSETOWNER, UA + 1), EPERM)?;
        ok("its owner's TUNSETPERSIST on", setting(&tun, TUNSETPERSIST, 1))?;
        echoes(&tun, 56)
    });
    let tun = device()?;
    take(&tun, "suite0").map_err(|ret| format!("root's TUNSETIFF: {ret}"))?;
    ok("TUNSETPERSIST off", setting(&tun, TUNSETPERSIST, 0))?;
    drop(tun);
    taken.and(owned)?;
    refused("the closed tunnel's index", index_of(&control, "suite0"), ENODEV)?;
    want(!std::path::Path::new("/sys/class/net/suite0").exists(), "/sys/class/net keeps a closed tunnel")?;
    Ok(())
}
