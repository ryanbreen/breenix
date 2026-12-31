//! IP_PKTINFO, SO_TIMESTAMP, SO_BINDTODEVICE, and SO_REUSEPORT on UDP, through
//! the production option, control message, and UDP code. The rules are
//! socket(7)'s and ip(7)'s.
use super::tests::serial;
use super::*;
use crate::net::interface::Link;
use crate::net::ipv4::Ipv4Packet;
use crate::process::privilege::EUID;
use crate::socket::addr::SockAddr;
use crate::socket::control::PktInfo;
use crate::socket::object::{OptBuf, SendMsg, Socket};
use crate::socket::opts::{
    self, IPPROTO_IP, IP_PKTINFO, SOL_SOCKET, SO_BINDTODEVICE, SO_REUSEADDR, SO_REUSEPORT,
    SO_TIMESTAMP,
};

const ANY: [u8; 4] = [0; 4];
const LO: [u8; 4] = [127, 0, 0, 1];
const HOST: [u8; 4] = [10, 0, 2, 15];

fn inet(addr: [u8; 4], port: u16) -> SockAddr {
    SockAddr::Inet { addr, port }
}

fn on(sk: &Arc<Socket>, level: i32, name: i32) {
    opts::setsockopt(sk, level, name, &1i32.to_ne_bytes()).unwrap();
}

fn device(sk: &Arc<Socket>, name: &[u8]) -> Result<(), i32> {
    opts::setsockopt(sk, SOL_SOCKET, SO_BINDTODEVICE, name)
}

fn device_of(sk: &Arc<Socket>) -> Vec<u8> {
    let mut out = OptBuf::new();
    opts::getsockopt(sk, SOL_SOCKET, SO_BINDTODEVICE, &mut out).unwrap();
    out.bytes[..out.len].to_vec()
}

/// A datagram from the network.
fn arrive(src: [u8; 4], dst: [u8; 4], port: u16, data: &[u8]) {
    let udp = net::udp::try_build_udp_packet(src, dst, 5000, port, data).unwrap();
    let packet = Ipv4Packet::try_build(src, dst, 17, 61, &udp).unwrap();
    let frame = net::ethernet::EthernetFrame {
        src_mac: [1; 6],
        dst_mac: [2; 6],
        ethertype: net::ethernet::ETHERTYPE_IPV4,
        payload: &packet,
    };
    net::ipv4::handle_ipv4(&frame, &Ipv4Packet::parse(&packet).unwrap());
}

fn send_with(sk: &Arc<Socket>, dest: SockAddr, info: &[u8]) -> Result<usize, i32> {
    let info = Some(PktInfo::parse(info)?);
    sk.ops().sendmsg(
        sk,
        &mut SendMsg {
            data: b"s", dest: Some(dest), flags: 0, nonblock: true, rights: Vec::new(), cred: (), info, control6: Default::default(),
        },
    )
}

/// struct in_pktinfo.
fn pktinfo(index: i32, local: [u8; 4], dst: [u8; 4]) -> Vec<u8> {
    [&index.to_ne_bytes()[..], &local, &dst].concat()
}

#[test]
fn each_datagram_tells_when_and_where_it_arrived() {
    let _serial = serial();
    let sk = endpoint();
    sk.ops().bind(&sk, &inet(ANY, 45401)).unwrap();
    on(&sk, SOL_SOCKET, SO_TIMESTAMP);
    on(&sk, IPPROTO_IP, IP_PKTINFO);
    let controls = || {
        // The read comes later than the arrival, which the stamp tells.
        time::SECONDS.fetch_add(5, std::sync::atomic::Ordering::Relaxed);
        let (_, msg) = recv(&sk, 16, 0);
        msg.control.iter().map(|c| (c.level, c.kind, c.data().to_vec())).collect::<Vec<_>>()
    };
    // What a datagram that arrives now tells, the time as a struct timeval.
    let expect = |info: Vec<u8>| {
        let (seconds, ns) = time::get_real_time_ns();
        let stamp = [seconds.to_ne_bytes(), (ns / 1000).to_ne_bytes()].concat();
        [(SOL_SOCKET, SO_TIMESTAMP, stamp), (IPPROTO_IP, IP_PKTINFO, info)]
    };
    let expected = expect(pktinfo(2, HOST, HOST));
    arrive([10, 0, 2, 2], HOST, 45401, b"lan");
    assert_eq!(controls(), expected);
    let expected = expect(pktinfo(2, HOST, [255; 4]));
    arrive([10, 0, 2, 2], [255; 4], 45401, b"all");
    assert_eq!(controls(), expected);
    let expected = expect(pktinfo(1, [127, 0, 0, 5], [127, 0, 0, 5]));
    send(&endpoint(), b"lo", Some(inet([127, 0, 0, 5], 45401))).unwrap();
    assert_eq!(controls(), expected);
}

#[test]
fn pktinfo_chooses_a_datagrams_source_and_interface() {
    let _serial = serial();
    let receiver = endpoint();
    receiver.ops().bind(&receiver, &inet(LO, 45402)).unwrap();
    let sk = endpoint();
    let local = [127, 0, 0, 9];
    assert_eq!(send_with(&sk, inet(LO, 45402), &pktinfo(0, local, ANY)), Ok(1));
    let Some(SockAddr::Inet { addr, .. }) = recv(&receiver, 8, 0).1.from else { panic!() };
    assert_eq!(addr, local);
    assert_eq!(send_with(&sk, inet(LO, 45402), &pktinfo(1, ANY, ANY)), Ok(1));
    assert_eq!(send_with(&sk, inet(LO, 45402), &pktinfo(2, ANY, ANY)), Err(errno::ENETUNREACH));
    let foreign = pktinfo(0, [203, 0, 113, 9], ANY);
    assert_eq!(send_with(&sk, inet(LO, 45402), &foreign), Err(errno::ENETUNREACH));
    assert_eq!(send_with(&sk, inet(LO, 45402), &pktinfo(77, ANY, ANY)), Err(errno::ENODEV));
    assert_eq!(send_with(&sk, inet(LO, 45402), &foreign[..8]), Err(errno::EINVAL));
}

#[test]
fn only_root_binds_a_socket_to_an_interface() {
    let _serial = serial();
    let sk = endpoint();
    assert_eq!(device_of(&sk), b"");
    EUID.set(1000);
    let refused = device(&sk, b"lo\0");
    EUID.set(0);
    assert_eq!(refused, Err(errno::EPERM));
    assert_eq!(device(&sk, b"eth7\0"), Err(errno::ENODEV));
    assert_eq!(device(&sk, b"eth0:1\0"), Err(errno::ENODEV));
    assert_eq!(device_of(&sk), b"");
    device(&sk, b"eth0").unwrap();
    assert_eq!(device_of(&sk), b"eth0\0");
    EUID.set(1000);
    let refused = device(&sk, b"");
    EUID.set(0);
    assert_eq!(refused, Err(errno::EPERM));
    for none in [&b""[..], b"\0"] {
        device(&sk, b"lo\0junk").unwrap();
        assert_eq!(device_of(&sk), b"lo\0");
        device(&sk, none).unwrap();
        assert_eq!(device_of(&sk), b"");
    }
}

#[test]
fn an_interface_binding_limits_both_directions() {
    let _serial = serial();
    let sk = endpoint();
    device(&sk, b"eth0\0").unwrap();
    sk.ops().bind(&sk, &inet(ANY, 45403)).unwrap();
    // This host's own address, but it came through lo.
    send(&endpoint(), b"lo", Some(inet(HOST, 45403))).unwrap();
    assert_eq!(recv(&sk, 8, 0).0, Err(errno::EAGAIN));
    arrive([10, 0, 2, 2], HOST, 45403, b"lan");
    assert_eq!(recv(&sk, 8, 0).1.data, b"lan");
    assert_eq!(send(&sk, b"x", Some(inet(LO, 9))), Err(errno::ENETUNREACH));
    assert_eq!(sk.ops().connect(&sk, &inet(LO, 9), false), Err(errno::ENETUNREACH));
    assert_eq!(send(&sk, b"x", Some(inet([10, 0, 2, 2], 9))), Ok(1));
    device(&sk, b"lo\0").unwrap();
    assert_eq!(send(&sk, b"x", Some(inet([203, 0, 113, 1], 9))), Err(errno::ENETUNREACH));
}

#[test]
fn a_links_index_decides_not_a_forged_source_address() {
    let _serial = serial();
    let sk = endpoint();
    device(&sk, b"lo\0").unwrap();
    sk.ops().bind(&sk, &inet(ANY, 45404)).unwrap();
    // A peer on the network claiming this host's own address.
    arrive(HOST, HOST, 45404, b"forged");
    assert_eq!(recv(&sk, 8, 0).0, Err(errno::EAGAIN));
    assert_eq!(crate::net::link_of(1), Some(Link::Loopback));
}

/// wire.py of tools/firewall-suite has Linux say the same, except that it takes a
/// packet from the address of everybody on its network.
#[test]
fn a_source_that_no_other_host_has_is_dropped() {
    let _serial = serial();
    let sk = endpoint();
    sk.ops().bind(&sk, &inet(ANY, 45407)).unwrap();
    let all = [255; 4];
    let dropped = || net::counters::value(net::counters::Mib::IpInAddrErrors);
    for (from, to, taken) in [
        (HOST, HOST, false),
        (HOST, all, false),
        (LO, HOST, false),
        (ANY, HOST, false),
        (ANY, all, true),
        ([224, 0, 0, 1], HOST, false),
        (all, HOST, false),
        ([10, 0, 2, 255], HOST, false),
        ([240, 0, 0, 1], HOST, true),
        ([10, 0, 2, 2], all, true),
    ] {
        let before = dropped();
        arrive(from, to, 45407, b"x");
        assert_eq!((recv(&sk, 8, 0).0.is_ok(), dropped() == before), (taken, taken), "{from:?} to {to:?}");
    }
}

fn shared(port: u16) -> Arc<Socket> {
    let sk = endpoint();
    on(&sk, SOL_SOCKET, SO_REUSEPORT);
    sk.ops().bind(&sk, &inet(LO, port)).unwrap();
    sk
}

#[test]
fn reuseport_is_for_one_user_and_every_socket() {
    let _serial = serial();
    let try_bind = |addr, options: &[i32]| {
        let sk = endpoint();
        for &name in options {
            on(&sk, SOL_SOCKET, name);
        }
        sk.ops().bind(&sk, &inet(addr, 45405))
    };
    let first = shared(45405);
    assert_eq!(try_bind(LO, &[]), Err(errno::EADDRINUSE));
    assert_eq!(try_bind(LO, &[SO_REUSEADDR]), Err(errno::EADDRINUSE));
    assert_eq!(try_bind(LO, &[SO_REUSEPORT]), Ok(()));
    assert_eq!(try_bind(ANY, &[SO_REUSEPORT]), Ok(()));
    // socket(7): the same effective user, to prevent port hijacking.
    EUID.set(1000);
    let hijack = [LO, ANY].map(|addr| try_bind(addr, &[SO_REUSEPORT, SO_REUSEADDR]));
    EUID.set(0);
    assert_eq!(hijack, [Err(errno::EADDRINUSE); 2]);
    drop(first);
    // The option counts as it stood at bind.
    let plain = endpoint();
    plain.ops().bind(&plain, &inet(LO, 45405)).unwrap();
    on(&plain, SOL_SOCKET, SO_REUSEPORT);
    assert_eq!(try_bind(LO, &[SO_REUSEPORT]), Err(errno::EADDRINUSE));
}

#[test]
fn reuseport_spreads_flows_and_keeps_each_on_one_socket() {
    let _serial = serial();
    let group: Vec<_> = (0..4).map(|_| shared(45406)).collect();
    let taken = || -> Vec<usize> {
        group.iter().map(|sk| std::iter::from_fn(|| recv(sk, 8, 0).0.ok()).count()).collect()
    };
    for _ in 0..64 {
        send(&endpoint(), b"x", Some(inet(LO, 45406))).unwrap();
    }
    let spread = taken();
    assert_eq!(spread.iter().sum::<usize>(), 64);
    assert!(spread.iter().all(|&n| n > 0), "{spread:?}");
    let sender = endpoint();
    for _ in 0..8 {
        send(&sender, b"x", Some(inet(LO, 45406))).unwrap();
    }
    let mut flow = taken();
    flow.sort();
    assert_eq!(flow, [0, 0, 0, 8]);
}
