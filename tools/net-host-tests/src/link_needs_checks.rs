//! Kernel wave 2 networking needs, checked on the kernel's own files: K64's
//! interface rename (netdevice(7) SIOCSIFNAME), K65's link-layer multicast
//! list (SIOCADDMULTI, SIOCDELMULTI, /proc/net/dev_mcast), K66's tunnel stub,
//! K80's fragmentation (RFC 791) and path MTU estimates (RFC 1191), and K43's
//! `sockaddr_ll` and frame classes (packet(7)). The errnos expected are what a
//! Linux container answered to the same requests, except where a comment
//! names the man page the kernel follows instead.
use super::config_rows;
use super::fragment::{self, Piece, MORE_FRAGMENTS};
use super::interface::{name, Link, Names, Table};
use super::ip::Ip;
use super::link_layer::*;
use super::netdevice::*;
use super::only;
use super::pmtu::{self, Send};
use crate::syscall::errno::*;

const MAC: [u8; 6] = [2, 0, 0, 0, 0, 1];
const DEVICE: Devices = only(Device { mac: Some(MAC), carrier: true });
const GROUP: [u8; 6] = [0x01, 0x00, 0x5e, 0x00, 0x00, 0xfb];

fn ifreq(label: &str, data: &[u8]) -> [u8; IFREQ_SIZE] {
    let mut ifreq = [0; IFREQ_SIZE];
    ifreq[..16].copy_from_slice(&name(label));
    ifreq[16..16 + data.len()].copy_from_slice(data);
    ifreq
}

fn rename(table: &mut Table, from: &str, to: &str) -> Result<Change, i32> {
    interface_request(table, &DEVICE, SIOCSIFNAME, &mut ifreq(from, &name(to)))
}

fn down(table: &mut Table, label: &str) {
    let mut request = ifreq(label, &0u16.to_ne_bytes());
    interface_request(table, &DEVICE, SIOCSIFFLAGS, &mut request).unwrap();
}

fn index_of(table: &mut Table, label: &str) -> Result<i32, i32> {
    let mut request = ifreq(label, &[]);
    interface_request(table, &DEVICE, SIOCGIFINDEX, &mut request)?;
    Ok(i32::from_ne_bytes(request[16..20].try_into().unwrap()))
}

#[test]
fn a_downed_interface_takes_a_new_name_every_request_then_uses() {
    let mut table = Table::new();
    table.set_static(Link::Ethernet(0), [10, 0, 2, 15], [255, 255, 255, 0], [10, 0, 2, 2]).unwrap();
    table.set_address(&name("eth0:1"), [198, 51, 100, 7]).unwrap();
    // netdevice(7): only while the interface is down.
    assert_eq!(rename(&mut table, "eth0", "net0"), Err(EBUSY));
    down(&mut table, "eth0");
    assert_eq!(rename(&mut table, "eth0", "lo"), Err(EEXIST));
    for bad in ["", ".", "..", "a/b", "a b", "a:b", "e%d"] {
        assert_eq!(rename(&mut table, "eth0", bad), Err(EINVAL), "{bad:?}");
    }
    assert_eq!(rename(&mut table, "nosuch", "x"), Err(ENODEV));
    assert_eq!(rename(&mut table, "eth0:1", "x"), Err(ENODEV));
    assert_eq!(rename(&mut table, "eth0", "eth0"), Ok(Change::None));
    assert_eq!(rename(&mut table, "eth0", "net0"), Ok(Change::None));
    assert_eq!(index_of(&mut table, "net0"), Ok(Link::Ethernet(0).index()));
    assert_eq!(index_of(&mut table, "eth0"), Err(ENODEV));
    // The alias follows, and SIOCGIFNAME and the route rows say the new name.
    assert_eq!(table.address(&name("net0:1")).unwrap().ip, [198, 51, 100, 7]);
    assert_eq!(table.address(&name("eth0:1")), Err(ENODEV));
    let mut by_index = ifreq("", &Link::Ethernet(0).index().to_ne_bytes());
    interface_request(&mut table, &DEVICE, SIOCGIFNAME, &mut by_index).unwrap();
    assert_eq!(&by_index[..5], b"net0\0");
    let mut flags = ifreq("net0", &IFF_UP.to_ne_bytes());
    interface_request(&mut table, &DEVICE, SIOCSIFFLAGS, &mut flags).unwrap();
    let mut rows = String::new();
    config_rows::routes(&mut rows, table.routes(), table.names(), |_| true).unwrap();
    assert!(rows.contains("\nnet0\t"), "{rows}");
    // The name its own interface had is free again.
    down(&mut table, "lo");
    assert_eq!(rename(&mut table, "lo", "eth0"), Ok(Change::None));
    assert_eq!(index_of(&mut table, "eth0"), Ok(Link::Loopback.index()));
    // An alias label the new name would make longer than 15 bytes refuses it.
    assert_eq!(rename(&mut table, "net0", "abcdefghijklm"), Err(EBUSY));
    let mut table = Table::new();
    table.set_address(&name("eth0:12345"), [198, 51, 100, 9]).unwrap();
    down(&mut table, "eth0");
    assert_eq!(rename(&mut table, "eth0", "abcdefghij"), Err(EINVAL));
    assert_eq!(rename(&mut table, "eth0", "abcdefghi"), Ok(Change::None));
    assert!(privileged(SIOCSIFNAME));
}

fn multicast(table: &mut Table, request: u64, label: &str, family: u16, mac: [u8; 6]) -> Result<Change, i32> {
    let mut data = [0; 16];
    data[..2].copy_from_slice(&family.to_ne_bytes());
    data[2..8].copy_from_slice(&mac);
    interface_request(table, &DEVICE, request, &mut ifreq(label, &data))
}

#[test]
fn the_multicast_list_adds_once_deletes_once_and_prints_as_linux_does() {
    let mut table = Table::new();
    assert!(privileged(SIOCADDMULTI) && privileged(SIOCDELMULTI));
    assert_eq!(multicast(&mut table, SIOCADDMULTI, "eth0", 0, GROUP), Ok(Change::Multicast(true)));
    assert_eq!(multicast(&mut table, SIOCADDMULTI, "eth0", 0, GROUP), Ok(Change::None));
    assert_eq!(multicast(&mut table, SIOCADDMULTI, "eth0", 2, GROUP), Err(EINVAL));
    assert_eq!(multicast(&mut table, SIOCADDMULTI, "eth0", 1, GROUP), Err(EINVAL));
    assert_eq!(multicast(&mut table, SIOCADDMULTI, "lo", 0, GROUP), Err(EINVAL));
    assert_eq!(multicast(&mut table, SIOCADDMULTI, "nosuch", 0, GROUP), Err(ENODEV));
    assert_eq!(table.multicast(Link::Ethernet(0)), &[GROUP]);
    let mut row = String::new();
    // Added by SIOCADDMULTI, received for IPv6, and both, as Linux counts them.
    for users in [(true, false), (false, true), (true, true)] {
        config_rows::dev_mcast_row(&mut row, 11, "eth0", GROUP, users).unwrap();
    }
    let line = |users| format!("11   eth0            {users}     01005e0000fb\n");
    assert_eq!(row, line("1     1") + &line("1     0") + &line("2     1"));
    assert_eq!(multicast(&mut table, SIOCDELMULTI, "eth0", 0, GROUP), Ok(Change::Multicast(false)));
    assert_eq!(multicast(&mut table, SIOCDELMULTI, "eth0", 0, GROUP), Err(ENOENT));
    for n in 0..interface_max_multicast() {
        let mac = [1, 0, 0x5e, 0, 1, n as u8];
        assert_eq!(multicast(&mut table, SIOCADDMULTI, "eth0", 0, mac), Ok(Change::Multicast(true)));
    }
    assert_eq!(multicast(&mut table, SIOCADDMULTI, "eth0", 0, GROUP), Err(ENOBUFS));
    // The list decides which group frames packet sockets see.
    assert!(passes_multicast_list(&[1, 0, 0x5e, 0, 1, 3], table.multicast(Link::Ethernet(0))));
    assert!(!passes_multicast_list(&GROUP, table.multicast(Link::Ethernet(0))));
    assert!(passes_multicast_list(&[0xff; 6], &[]));
    assert!(passes_multicast_list(&MAC, &[]));
    assert!(config_rows::IGMP.starts_with("Idx\tDevice    : Count Querier\tGroup"));
}

fn interface_max_multicast() -> usize {
    super::interface::MAX_MULTICAST
}

#[test]
fn tunnel_requests_find_no_tunnel_device_and_dhcp_keeps_its_names() {
    let names = super::interface::Names::DEFAULT;
    let ask = |request, label: &str, root| private_request(&names, request, &name(label), root);
    assert_eq!(ask(SIOCGETTUNNEL, "tunl0", false), Ok(Private::Tunnel(ENODEV)));
    assert_eq!(ask(SIOCGETTUNNEL, "gre0", true), Ok(Private::Tunnel(ENODEV)));
    assert_eq!(ask(SIOCADDTUNNEL, "gre0", true), Ok(Private::Tunnel(EOPNOTSUPP)));
    assert_eq!(ask(SIOCADDTUNNEL, "tunl0", false), Ok(Private::Tunnel(EPERM)));
    assert_eq!(ask(SIOCDELTUNNEL, "tunl0", true), Ok(Private::Tunnel(ENODEV)));
    assert_eq!(ask(SIOCCHGTUNNEL, "tunl0", true), Ok(Private::Tunnel(ENODEV)));
    assert_eq!(ask(BREENIX_DHCP_RENEW, "eth0", true), Ok(Private::Dhcp(Link::Ethernet(0))));
    assert_eq!(ask(SIOCDELTUNNEL, "eth0", true), Err(EOPNOTSUPP));
}

#[test]
fn an_oversize_datagram_is_cut_into_eight_octet_aligned_fragments() {
    // 3000 bytes of UDP data and its 8-byte header over a 1500-byte link.
    let pieces: Vec<Piece> = fragment::pieces(3008, 1500).unwrap().collect();
    assert_eq!(
        pieces,
        [
            Piece { start: 0, len: 1480, flags_offset: MORE_FRAGMENTS },
            Piece { start: 1480, len: 1480, flags_offset: MORE_FRAGMENTS | 185 },
            Piece { start: 2960, len: 48, flags_offset: 370 },
        ]
    );
    let whole: Vec<Piece> = fragment::pieces(1480, 1500).unwrap().collect();
    assert_eq!(whole, [Piece { start: 0, len: 1480, flags_offset: 0 }]);
    // RFC 791's smallest MTU carries 48 bytes per fragment; below it, no fragments.
    let small: Vec<Piece> = fragment::pieces(100, 68).unwrap().collect();
    assert_eq!(small.iter().map(|piece| piece.len).collect::<Vec<_>>(), [48, 48, 4]);
    assert!(fragment::pieces(100, 27).is_none());
    let largest: Vec<Piece> = fragment::pieces(65515, 1500).unwrap().collect();
    assert_eq!(largest.last().unwrap().flags_offset, (44 * 1480 / 8) as u16);
}

#[test]
fn path_mtu_modes_and_estimates_follow_rfc_1191() {
    use pmtu::{DO, DONT, PROBE, WANT};
    assert_eq!(pmtu::plan(DONT, 3028, 1500, 1400), Send::Fragments(1500));
    assert_eq!(pmtu::plan(DONT, 1000, 1500, 576), Send::Whole { df: false });
    assert_eq!(pmtu::plan(WANT, 1450, 1500, 1400), Send::Fragments(1400));
    assert_eq!(pmtu::plan(WANT, 1400, 1500, 1400), Send::Whole { df: true });
    assert_eq!(pmtu::plan(DO, 1450, 1500, 1400), Send::TooBig(1400));
    assert_eq!(pmtu::plan(DO, 1400, 1500, 9000), Send::Whole { df: true });
    assert_eq!(pmtu::plan(PROBE, 1450, 1500, 1400), Send::Whole { df: true });
    assert_eq!(pmtu::plan(PROBE, 1501, 1500, 1400), Send::TooBig(1500));

    let dst = Ip::from([198, 51, 100, 1]);
    let mut table = pmtu::Table::new();
    assert_eq!(table.get(dst, 5), None);
    assert_eq!(table.learn(dst, 1500, 1400, 5), Some(1400));
    assert_eq!(table.get(dst, 6), Some(1400));
    // A report does not raise it, set it below 68, or set it to the quoted size.
    assert_eq!(table.learn(dst, 1400, 1450, 7), None);
    assert_eq!(table.learn(dst, 1400, 67, 7), None);
    assert_eq!(table.learn(dst, 1400, 1400, 7), None);
    assert_eq!(table.get(dst, 8), Some(1400));
    // An older router's report: the plateau below the quoted length.
    assert_eq!(table.learn(dst, 1400, 0, 9), Some(1006));
    // Forgotten after ten minutes.
    assert_eq!(table.get(dst, 9 + pmtu::LIFETIME_NS), None);
    // A full table gives the oldest destination's slot to a new one.
    for n in 0..pmtu::ENTRIES as u8 {
        table.learn([192, 0, 2, n].into(), 1500, 1280, 100 + u64::from(n));
    }
    assert_eq!(table.get(dst, 200), None);
    assert_eq!(table.get([192, 0, 2, 0].into(), 200), Some(1280));
    table.learn([192, 0, 2, 99].into(), 1500, 1280, 300);
    assert_eq!(table.get([192, 0, 2, 0].into(), 301), None);
    assert_eq!(table.get([192, 0, 2, 1].into(), 301), Some(1280));
    // IPv6: no less than its minimum, and no report without an MTU (RFC 8201).
    let far = Ip::from([0x20, 1, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!((table.learn(far, 1500, 0, 400), table.learn(far, 1500, 1279, 400)), (None, None));
    assert_eq!((table.learn(far, 1500, 1280, 400), table.get(far, 401)), (Some(1280), Some(1280)));
    // net.ipv4.route.flush is IPv4's alone.
    table.forget_v4();
    assert_eq!((table.get([192, 0, 2, 99].into(), 401), table.get(far, 401)), (None, Some(1280)));
}

#[test]
fn link_addresses_and_frames_read_as_packet_7_gives_them() {
    let mut bytes = [0u8; SOCKADDR_LL_SIZE];
    bytes[..2].copy_from_slice(&AF_PACKET.to_ne_bytes());
    bytes[2..4].copy_from_slice(&0x0806u16.to_be_bytes());
    bytes[4..8].copy_from_slice(&2i32.to_ne_bytes());
    bytes[11] = 6;
    bytes[12..18].copy_from_slice(&[0xff; 6]);
    let addr = LinkAddr::decode(&bytes).unwrap();
    assert_eq!((addr.protocol, addr.ifindex, addr.mac()), (0x0806, 2, Some([0xff; 6])));
    assert_eq!(LinkAddr::decode(&bytes[..12]), Err(EINVAL));
    bytes[0] = 2;
    assert_eq!(LinkAddr::decode(&bytes), Err(EINVAL));
    let unbound = LinkAddr { protocol: 0x0806, whole: false, ..LinkAddr::default() };
    assert_eq!(unbound.encode().1, 12);
    assert_eq!(LinkAddr { halen: 6, ..unbound }.encode().1, 18);
    assert_eq!(addr.encode().1, SOCKADDR_LL_SIZE);
    assert_eq!(&addr.encode().0[2..4], &[0x08, 0x06]);

    let mut frame = [0u8; 60];
    frame[..6].copy_from_slice(&MAC);
    frame[6..12].copy_from_slice(&[2, 0, 0, 0, 0, 9]);
    frame[12..14].copy_from_slice(&0x0806u16.to_be_bytes());
    let host = Frame::of(&frame, MAC, false).unwrap();
    assert_eq!((host.pkttype, host.ethertype), (PACKET_HOST, 0x0806));
    assert!(host.wanted_by(0x0806) && host.wanted_by(ETH_P_ALL));
    assert!(!host.wanted_by(0x0800) && !host.wanted_by(0));
    assert_eq!(host.source(2, ARPHRD_ETHER).addr[..6], [2, 0, 0, 0, 0, 9]);
    assert_eq!(host.data(false).len(), 46);
    let sent = Frame::of(&frame, MAC, true).unwrap();
    assert_eq!(sent.pkttype, PACKET_OUTGOING);
    assert!(sent.wanted_by(ETH_P_ALL) && !sent.wanted_by(0x0806));
    frame[..6].copy_from_slice(&[0xff; 6]);
    assert_eq!(Frame::of(&frame, MAC, false).unwrap().pkttype, PACKET_BROADCAST);
    frame[..6].copy_from_slice(&GROUP);
    assert_eq!(Frame::of(&frame, MAC, false).unwrap().pkttype, PACKET_MULTICAST);
    frame[..6].copy_from_slice(&[2, 0, 0, 0, 0, 7]);
    assert_eq!(Frame::of(&frame, MAC, false).unwrap().pkttype, PACKET_OTHERHOST);
    assert!(Frame::of(&frame[..13], MAC, false).is_none());
    assert_eq!(header([0xff; 6], MAC, 0x0806)[12..], [0x08, 0x06]);
}

/// packet(7) bind: index 0 is any interface; another must name an interface
/// the machine has, so `eth0`'s index is ENODEV while no device is attached.
#[test]
fn a_packet_bind_names_any_interface_or_a_present_one() {
    let absent = only(Device { mac: None, carrier: false });
    assert_eq!(bound_link(&Names::DEFAULT, 0, &absent), Ok(None));
    assert_eq!(bound_link(&Names::DEFAULT, 1, &absent), Ok(Some(Link::Loopback)));
    assert_eq!(bound_link(&Names::DEFAULT, 2, &absent), Err(ENODEV));
    assert_eq!(bound_link(&Names::DEFAULT, 2, &DEVICE), Ok(Some(Link::Ethernet(0))));
    for index in [-1, 3, 999] {
        assert_eq!(bound_link(&Names::DEFAULT, index, &DEVICE), Err(ENODEV), "index {index}");
    }
}
