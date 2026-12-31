//! Interface renames, link-layer multicast lists, path MTU discovery with
//! send-side fragmentation, packet sockets, and the tunnel stub, for the users
//! suite: netdevice(7), IP_MTU_DISCOVER(2const) and IP_MTU(2const), and
//! packet(7). Numbers and layouts are the libc crate's; the tunnel requests,
//! which it lacks, are SIOCDEVPRIVATE plus 0 to 3 from the published header.
//!
//! What these cases leave alone: no case renames `eth0` or takes it down, and
//! no request goes to `eth0`'s DHCP client. The rename case takes `lo` down for
//! its renames and brings it back up as `lo`, also after an earlier run left it
//! renamed. The multicast case removes the group it adds. The probes that
//! leave the machine are an ARP request to the default gateway and UDP
//! datagrams to a documentation address (RFC 5737).
use super::{as_user, ok, refused, sc, want, Checked, B};
use breenix_suite::suite::{fail, CaseError, CaseResult};
use libbreenix::syscall::nr;
use std::time::{Duration, Instant};

const AF_INET: u64 = 2;
pub(super) const AF_PACKET: u64 = 17;
pub(super) const SOCK_STREAM: u64 = 1;
pub(super) const SOCK_DGRAM: u64 = 2;
pub(super) const SOCK_RAW: u64 = 3;
const SOCK_SEQPACKET: u64 = 5;
pub(super) const ETH_P_ALL: u16 = 0x0003;
const ETH_P_ARP: u16 = 0x0806;

const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const ENXIO: i64 = 6;
const EAGAIN: i64 = 11;
const EBUSY: i64 = 16;
const EEXIST: i64 = 17;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const EMSGSIZE: i64 = 90;
const ENOPROTOOPT: i64 = 92;
const ESOCKTNOSUPPORT: i64 = 94;
const EOPNOTSUPP: i64 = 95;
const ENOTCONN: i64 = 107;

// netdevice(7) requests (the libc crate's SIOC* numbers).
const SIOCGIFNAME: u64 = 0x8910;
const SIOCGIFFLAGS: u64 = 0x8913;
const SIOCSIFFLAGS: u64 = 0x8914;
const SIOCGIFMTU: u64 = 0x8921;
const SIOCSIFNAME: u64 = 0x8923;
const SIOCGIFHWADDR: u64 = 0x8927;
const SIOCADDMULTI: u64 = 0x8931;
const SIOCDELMULTI: u64 = 0x8932;
const SIOCGIFINDEX: u64 = 0x8933;
const SIOCDEVPRIVATE: u64 = 0x89F0;
const SIOCGETTUNNEL: u64 = SIOCDEVPRIVATE;
const SIOCADDTUNNEL: u64 = SIOCDEVPRIVATE + 1;
const SIOCDELTUNNEL: u64 = SIOCDEVPRIVATE + 2;
const SIOCCHGTUNNEL: u64 = SIOCDEVPRIVATE + 3;
const IFF_UP: u16 = 0x1;

const IPPROTO_IP: i32 = 0;
const IP_RECVERR: i32 = 11;
const IP_MTU_DISCOVER: i32 = 10;
const IP_MTU: i32 = 14;
const PMTUDISC_DONT: i32 = 0;
const PMTUDISC_WANT: i32 = 1;
const PMTUDISC_DO: i32 = 2;
const PMTUDISC_PROBE: i32 = 3;
const SOL_PACKET: i32 = 263;
const PACKET_ADD_MEMBERSHIP: i32 = 1;
const PACKET_DROP_MEMBERSHIP: i32 = 2;
const PACKET_STATISTICS: i32 = 6;
const PACKET_MR_PROMISC: u16 = 1;
const SOL_SOCKET: i32 = 1;
const SO_RCVBUF: i32 = 8;
const SO_ATTACH_FILTER: i32 = 26;
const SO_DETACH_FILTER: i32 = 27;
const SO_TIMESTAMPNS: i32 = 35;
const SO_LOCK_FILTER: i32 = 44;
const PACKET_HOST: u8 = 0;
const PACKET_BROADCAST: u8 = 1;
const PACKET_OUTGOING: u8 = 4;
const ARPHRD_ETHER: u16 = 1;
const MSG_DONTWAIT: u64 = 0x40;
const MSG_ERRQUEUE: u64 = 0x2000;
/// SO_EE_ORIGIN_LOCAL (ip(7)).
const ORIGIN_LOCAL: u8 = 1;

/// `eth0`'s and `lo`'s indexes.
pub(super) const ETHERNET: i32 = 2;
pub(super) const LOOPBACK: i32 = 1;
/// The name the rename case gives `lo`.
const RENAMED: &str = "lo-k64";
/// mDNS's group (RFC 6762) as an Ethernet multicast address.
const GROUP: [u8; 6] = [0x01, 0x00, 0x5e, 0x00, 0x00, 0xfb];
/// Beyond the gateway, and assigned to nobody (RFC 5737).
const REMOTE: [u8; 4] = [198, 51, 100, 1];
const DISCARD_PORT: u16 = 9;

/// A descriptor closed when dropped.
pub(super) struct Fd(i64);

impl Drop for Fd {
    fn drop(&mut self) {
        super::close(self.0);
    }
}

impl Fd {
    pub(super) fn socket(family: u64, kind: u64, protocol: u64) -> Result<Self, String> {
        ok("socket", sc(nr::SOCKET, &[family, kind, protocol])).map(Self)
    }

    pub(super) fn raw(&self) -> u64 {
        self.0 as u64
    }

    /// The descriptor `fd`, for it to close.
    pub(super) fn of(fd: i64) -> Self {
        Self(fd)
    }

    pub(super) fn ioctl(&self, request: u64, ifreq: &mut [u8; 40]) -> i64 {
        sc(nr::IOCTL, &[self.raw(), request, ifreq.as_mut_ptr() as u64])
    }

    pub(super) fn set(&self, level: i32, name: i32, value: &[u8]) -> i64 {
        sc(nr::SETSOCKOPT, &[self.raw(), level as u64, name as u64, value.as_ptr() as u64, value.len() as u64])
    }

    fn get(&self, level: i32, name: i32, room: u32) -> Result<Vec<u8>, i64> {
        let (mut value, mut len) = ([0u8; 16], room);
        let at = [self.raw(), level as u64, name as u64, value.as_mut_ptr() as u64, &mut len as *mut u32 as u64];
        let ret = sc(nr::GETSOCKOPT, &at);
        if ret < 0 { Err(ret) } else { Ok(value[..len as usize].to_vec()) }
    }

    pub(super) fn get_int(&self, level: i32, name: i32) -> Result<i32, i64> {
        self.get(level, name, 4).map(|v| i32::from_ne_bytes([v[0], v[1], v[2], v[3]]))
    }

    pub(super) fn named(&self, call: u64, addr: &[u8]) -> i64 {
        sc(call, &[self.raw(), addr.as_ptr() as u64, addr.len() as u64])
    }

    pub(super) fn sendto(&self, data: &[u8], to: Option<&[u8]>) -> i64 {
        let (addr, len) = to.map_or((0, 0), |to| (to.as_ptr() as u64, to.len() as u64));
        sc(nr::SENDTO, &[self.raw(), data.as_ptr() as u64, data.len() as u64, 0, addr, len])
    }

    /// One message and its source address, without waiting; Err(errno).
    fn try_recv(&self, flags: u64) -> Result<(Vec<u8>, Vec<u8>), i64> {
        let (mut data, mut from, mut len) = ([0u8; 4096], [0u8; 32], 32u32);
        let at = [self.raw(), data.as_mut_ptr() as u64, data.len() as u64, flags | MSG_DONTWAIT,
            from.as_mut_ptr() as u64, &mut len as *mut u32 as u64];
        let n = sc(nr::RECVFROM, &at);
        if n < 0 { Err(-n) } else { Ok((data[..n as usize].to_vec(), from[..len as usize].to_vec())) }
    }

    /// The messages within `wait` that `wanted` takes, up to `count`; the
    /// others are dropped.
    pub(super) fn collect(&self, wait: Duration, count: usize, wanted: impl Fn(&[u8], &[u8]) -> bool) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let end = Instant::now() + wait;
        let mut kept = Vec::new();
        while kept.len() < count && Instant::now() < end {
            match self.try_recv(0) {
                Ok((data, from)) => {
                    if wanted(&data, &from) {
                        kept.push((data, from));
                    }
                }
                Err(EAGAIN) => std::thread::sleep(Duration::from_millis(10)),
                Err(errno) => return Err(format!("recvfrom failed with errno {errno}")),
            }
        }
        Ok(kept)
    }
}

/// A `struct ifreq` naming `name`.
pub(super) fn ifreq(name: &str) -> [u8; 40] {
    let mut request = [0u8; 40];
    request[..name.len()].copy_from_slice(name.as_bytes());
    request
}

pub(super) fn control() -> Result<Fd, String> {
    Fd::socket(AF_INET, SOCK_DGRAM, 0)
}

pub(super) fn index_of(control: &Fd, name: &str) -> i64 {
    let mut request = ifreq(name);
    let ret = control.ioctl(SIOCGIFINDEX, &mut request);
    if ret < 0 { ret } else { i64::from(i32::from_ne_bytes([request[16], request[17], request[18], request[19]])) }
}

fn name_of(control: &Fd, index: i32) -> Result<String, String> {
    let mut request = [0u8; 40];
    request[16..20].copy_from_slice(&index.to_ne_bytes());
    ok("SIOCGIFNAME", control.ioctl(SIOCGIFNAME, &mut request))?;
    let end = request[..16].iter().position(|&b| b == 0).unwrap_or(16);
    Ok(String::from_utf8_lossy(&request[..end]).into_owned())
}

fn rename(control: &Fd, from: &str, to: &str) -> i64 {
    let mut request = ifreq(from);
    request[16..16 + to.len()].copy_from_slice(to.as_bytes());
    control.ioctl(SIOCSIFNAME, &mut request)
}

fn set_up(control: &Fd, name: &str, up: bool) -> Checked {
    let mut request = ifreq(name);
    ok("SIOCGIFFLAGS", control.ioctl(SIOCGIFFLAGS, &mut request))?;
    let flags = u16::from_ne_bytes([request[16], request[17]]);
    let flags = if up { flags | IFF_UP } else { flags & !IFF_UP };
    request[16..18].copy_from_slice(&flags.to_ne_bytes());
    ok("SIOCSIFFLAGS", control.ioctl(SIOCSIFFLAGS, &mut request)).map(drop)
}

pub(super) fn read(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))
}

/// Bring `lo` back under its name and up, whatever an earlier run left.
fn restore_loopback(control: &Fd) -> Checked {
    if index_of(control, RENAMED) == i64::from(LOOPBACK) {
        set_up(control, RENAMED, false)?;
        ok("rename back to lo", rename(control, RENAMED, "lo"))?;
    }
    set_up(control, "lo", true)
}

pub(super) fn rename_interface() -> CaseResult {
    let control = control()?;
    restore_loopback(&control)?;
    // netdevice(7): a rename is allowed only when the interface is not up.
    refused("rename lo while up", rename(&control, "lo", RENAMED), EBUSY)?;
    refused("rename a missing interface", rename(&control, "nope0", RENAMED), ENODEV)?;
    as_user(B, || refused("rename as a user", rename(&control, "lo", RENAMED), EPERM))?;
    set_up(&control, "lo", false)?;
    let renamed = (|| {
        refused("rename lo to eth0", rename(&control, "lo", "eth0"), EEXIST)?;
        refused("rename lo to a/b", rename(&control, "lo", "a/b"), EINVAL)?;
        ok("rename lo", rename(&control, "lo", RENAMED))?;
        want(index_of(&control, RENAMED) == i64::from(LOOPBACK), "the new name has another index")?;
        refused("the old name", index_of(&control, "lo"), ENODEV)?;
        let name = name_of(&control, LOOPBACK)?;
        want(name == RENAMED, format!("index 1 is named {name}"))?;
        let dev = read("/proc/net/dev")?;
        want(dev.contains(&format!("{RENAMED}:")), format!("/proc/net/dev has no {RENAMED}: {dev}"))
    })();
    let restored = restore_loopback(&control);
    renamed?;
    restored?;
    want(name_of(&control, LOOPBACK)? == "lo", "lo kept another name")?;
    Ok(())
}

fn multicast(control: &Fd, request: u64, name: &str, family: u16, mac: [u8; 6]) -> i64 {
    let mut ifr = ifreq(name);
    ifr[16..18].copy_from_slice(&family.to_ne_bytes());
    ifr[18..24].copy_from_slice(&mac);
    control.ioctl(request, &mut ifr)
}

/// /proc/net/dev_mcast's rows for `eth0`'s membership of `group`, in hex; the
/// groups `eth0` receives for IPv6 are listed there too.
fn mcast_rows(group: &str) -> Result<Vec<String>, String> {
    let text = read("/proc/net/dev_mcast")?;
    let ours = |line: &&str| {
        let mut fields = line.split_whitespace();
        fields.nth(1) == Some("eth0") && fields.last() == Some(group)
    };
    Ok(text.lines().filter(ours).map(String::from).collect())
}

pub(super) fn multicast_list() -> CaseResult {
    let control = control()?;
    let hex: String = GROUP.iter().map(|b| format!("{b:02x}")).collect();
    let listed = (|| {
        ok("SIOCADDMULTI", multicast(&control, SIOCADDMULTI, "eth0", 0, GROUP))?;
        ok("SIOCADDMULTI again", multicast(&control, SIOCADDMULTI, "eth0", 0, GROUP))?;
        let rows = mcast_rows(&hex)?;
        want(rows.len() == 1, format!("eth0 lists the group {} times: {rows:?}", rows.len()))?;
        let fields: Vec<&str> = rows[0].split_whitespace().collect();
        want(fields == ["2", "eth0", "1", "1", hex.as_str()], format!("row {:?}", rows[0]))?;
        ok("SIOCDELMULTI", multicast(&control, SIOCDELMULTI, "eth0", 0, GROUP))?;
        refused("SIOCDELMULTI again", multicast(&control, SIOCDELMULTI, "eth0", 0, GROUP), ENOENT)?;
        want(mcast_rows(&hex)?.is_empty(), "the group stayed listed")
    })();
    if listed.is_err() {
        multicast(&control, SIOCDELMULTI, "eth0", 0, GROUP);
    }
    listed?;
    refused("an AF_INET address", multicast(&control, SIOCADDMULTI, "eth0", 2, GROUP), EINVAL)?;
    refused("lo", multicast(&control, SIOCADDMULTI, "lo", 0, GROUP), EINVAL)?;
    refused("a missing interface", multicast(&control, SIOCADDMULTI, "nope0", 0, GROUP), ENODEV)?;
    as_user(B, || refused("as a user", multicast(&control, SIOCADDMULTI, "eth0", 0, GROUP), EPERM))?;
    let igmp = read("/proc/net/igmp")?;
    want(igmp.starts_with("Idx\tDevice    : Count Querier\tGroup    Users Timer\tReporter\n"), format!("/proc/net/igmp: {igmp:?}"))?;
    Ok(())
}

pub(super) fn tunnel_stub() -> CaseResult {
    let control = control()?;
    for (request, errno) in [(SIOCGETTUNNEL, ENODEV), (SIOCDELTUNNEL, ENODEV), (SIOCCHGTUNNEL, ENODEV), (SIOCADDTUNNEL, EOPNOTSUPP)] {
        refused(&format!("tunnel request {request:#x}"), control.ioctl(request, &mut ifreq("tunl0")), errno)?;
    }
    as_user(B, || refused("SIOCADDTUNNEL as a user", control.ioctl(SIOCADDTUNNEL, &mut ifreq("tunl0")), EPERM))?;
    Ok(())
}

/// A `struct sockaddr_ll`.
pub(super) fn link_addr(protocol: u16, ifindex: i32, mac: Option<[u8; 6]>) -> [u8; 20] {
    let mut addr = [0u8; 20];
    addr[..2].copy_from_slice(&(AF_PACKET as u16).to_ne_bytes());
    addr[2..4].copy_from_slice(&protocol.to_be_bytes());
    addr[4..8].copy_from_slice(&ifindex.to_ne_bytes());
    if let Some(mac) = mac {
        addr[11] = 6;
        addr[12..18].copy_from_slice(&mac);
    }
    addr
}

pub(super) fn own_mac(control: &Fd) -> Result<[u8; 6], String> {
    let mut request = ifreq("eth0");
    ok("SIOCGIFHWADDR", control.ioctl(SIOCGIFHWADDR, &mut request))?;
    Ok(request[18..24].try_into().unwrap())
}

/// eth0's address, once the boot's DHCP exchange has given it one: a case
/// can start before the lease (and the default route with it) is in place.
fn own_ip() -> Result<[u8; 4], CaseError> {
    super::suite_net_config::Control::open()?.wait_for_eth0()
}

/// The default route's gateway, from /proc/net/route.
fn gateway() -> Result<[u8; 4], String> {
    let text = read("/proc/net/route")?;
    for line in text.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() > 2 && fields[1] == "00000000" {
            let value = u32::from_str_radix(fields[2], 16).map_err(|e| e.to_string())?;
            return Ok(value.to_ne_bytes());
        }
    }
    Err("no default route".into())
}

fn sockname(fd: &Fd) -> Result<Vec<u8>, String> {
    let (mut addr, mut len) = ([0u8; 32], 32u32);
    ok("getsockname", sc(nr::GETSOCKNAME, &[fd.raw(), addr.as_mut_ptr() as u64, &mut len as *mut u32 as u64]))?;
    Ok(addr[..len as usize].to_vec())
}

pub(super) fn packet_socket() -> CaseResult {
    let control = control()?;
    let arp = u64::from(ETH_P_ARP.to_be());
    for kind in [SOCK_STREAM, SOCK_SEQPACKET] {
        refused(&format!("socket type {kind}"), sc(nr::SOCKET, &[AF_PACKET, kind, arp]), ESOCKTNOSUPPORT)?;
    }
    as_user(B, || refused("socket as a user", sc(nr::SOCKET, &[AF_PACKET, SOCK_RAW, arp]), EPERM))?;
    let sock = Fd::socket(AF_PACKET, SOCK_DGRAM, arp)?;
    let name = sockname(&sock)?;
    let mut unbound = link_addr(ETH_P_ARP, 0, None).to_vec();
    unbound.truncate(12);
    want(name == unbound, format!("unbound getsockname {name:?}"))?;
    let eth0 = link_addr(0, ETHERNET, None);
    refused("bind a short address", sock.named(nr::BIND, &eth0[..8]), EINVAL)?;
    let mut inet = eth0;
    inet[..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
    refused("bind another family", sock.named(nr::BIND, &inet), EINVAL)?;
    refused("bind a missing index", sock.named(nr::BIND, &link_addr(0, 999, None)), ENODEV)?;
    refused("getpeername", sc(nr::GETPEERNAME, &[sock.raw(), 0, 0]), EOPNOTSUPP)?;
    refused("connect", sock.named(nr::CONNECT, &eth0), EOPNOTSUPP)?;
    refused("listen", sc(nr::LISTEN, &[sock.raw(), 1]), EOPNOTSUPP)?;
    refused("shutdown", sc(nr::SHUTDOWN, &[sock.raw(), 2]), EOPNOTSUPP)?;
    // packet(7) lists ENOTCONN for "no interface address passed", but a Linux
    // container answers ENXIO to an unbound send with no address, as it does to
    // index 0 and to an index no interface has.
    refused("send with no interface", sock.sendto(&[0; 28], None), ENXIO)?;
    // What goes out through `lo` comes in there, to its sender too.
    let lo = link_addr(ETH_P_ARP, LOOPBACK, Some([0xff; 6]));
    ok("send through lo", sock.sendto(&[7; 28], Some(&lo)))?;
    let back = sock.collect(Duration::from_secs(1), 1, |data, from| {
        data == [7; 28] && from[4..8] == LOOPBACK.to_ne_bytes() && from[10] == PACKET_BROADCAST
    })?;
    want(back.len() == 1, "a frame sent through lo did not come back")?;
    ok("bind eth0", sock.named(nr::BIND, &eth0))?;
    let mac = own_mac(&control)?;
    let mut bound = link_addr(ETH_P_ARP, ETHERNET, Some(mac)).to_vec();
    bound[8..10].copy_from_slice(&ARPHRD_ETHER.to_ne_bytes());
    bound.truncate(18);
    let name = sockname(&sock)?;
    want(name == bound, format!("bound getsockname {name:?}, expected {bound:?}"))?;
    // An ARP request (RFC 826) for the gateway, to the broadcast address.
    let (ip, gateway) = (own_ip()?, gateway()?);
    let mut request = vec![0, 1, 8, 0, 6, 4, 0, 1];
    request.extend_from_slice(&mac);
    request.extend_from_slice(&ip);
    request.extend_from_slice(&[0; 6]);
    request.extend_from_slice(&gateway);
    let sent = ok("send the ARP request", sock.sendto(&request, Some(&link_addr(ETH_P_ARP, ETHERNET, Some([0xff; 6])))))?;
    want(sent == 28, format!("sent {sent} bytes"))?;
    let replies = sock.collect(Duration::from_secs(3), 1, |data, _| {
        data.len() >= 28 && data[6..8] == [0, 2] && data[14..18] == gateway
    })?;
    let Some((reply, from)) = replies.first() else {
        return fail("no ARP reply from the gateway within 3 seconds");
    };
    want(from.len() == 20, format!("source address of {} bytes", from.len()))?;
    want(u16::from_ne_bytes([from[0], from[1]]) == AF_PACKET as u16, "source family")?;
    want(from[2..4] == ETH_P_ARP.to_be_bytes(), "source protocol")?;
    want(i32::from_ne_bytes(from[4..8].try_into().unwrap()) == ETHERNET, "source interface")?;
    want(u16::from_ne_bytes([from[8], from[9]]) == ARPHRD_ETHER && from[10] == PACKET_HOST && from[11] == 6, format!("source {from:?}"))?;
    want(from[12..18] == reply[8..14], "the source address is not the reply's sender")?;
    capture()
}

/// What tcpdump asks of a packet socket: the packets of `lo`, a filter in the
/// kernel, a count of what was lost, a time for each packet, and every frame.
fn capture() -> CaseResult {
    let sock = Fd::socket(AF_PACKET, SOCK_RAW, 0)?;
    // IPv4, UDP, and the discard port, for 42 bytes; else nothing.
    let program: [(u16, u8, u8, u32); 8] = [
        (0x28, 0, 0, 12), (0x15, 0, 5, 0x0800), (0x30, 0, 0, 23), (0x15, 0, 3, 17),
        (0x28, 0, 0, 36), (0x15, 0, 1, u32::from(DISCARD_PORT)), (0x06, 0, 0, 42), (0x06, 0, 0, 0),
    ];
    let program = program.map(|(code, yes, no, k)| {
        u64::from(code) | u64::from(yes) << 16 | u64::from(no) << 24 | u64::from(k) << 32
    });
    let attach = |sock: &Fd, count: u64| {
        let fprog = [count, program.as_ptr() as u64].map(u64::to_ne_bytes);
        sock.set(SOL_SOCKET, SO_ATTACH_FILTER, fprog.as_flattened())
    };
    refused("a filter that does not return", attach(&sock, 1), EINVAL)?;
    refused("SO_DETACH_FILTER without one", sock.set(SOL_SOCKET, SO_DETACH_FILTER, &[0; 4]), ENOENT)?;
    ok("SO_ATTACH_FILTER", attach(&sock, 8))?;
    let on = 1i32.to_ne_bytes();
    ok("SO_LOCK_FILTER", sock.set(SOL_SOCKET, SO_LOCK_FILTER, &on))?;
    refused("a filter over a locked one", attach(&sock, 8), EPERM)?;
    ok("SO_TIMESTAMPNS", sock.set(SOL_SOCKET, SO_TIMESTAMPNS, &on))?;
    ok("bind lo", sock.named(nr::BIND, &link_addr(ETH_P_ALL, LOOPBACK, None)))?;
    let udp = control()?;
    let to = inet([127, 0, 0, 1], DISCARD_PORT);
    let before = std::time::SystemTime::now();
    ok("a datagram", udp.sendto(&[0x5a; 100], Some(&to)))?;
    ok("a datagram for another port", udp.sendto(&[0x5a; 100], Some(&inet([127, 0, 0, 1], DISCARD_PORT + 1))))?;
    for kind in [PACKET_OUTGOING, PACKET_HOST] {
        let got = super::suite_net_ipv6::receive(&sock, "a packet of lo", 0, Duration::from_secs(2))?;
        want(got.data.len() == 42 && got.data[..12] == [0; 12] && got.data[14] == 0x45, format!("a packet of lo is {:?}", got.data))?;
        want(got.from[10] == kind, format!("a packet of kind {} and not {kind}", got.from[10]))?;
        let Some((_, _, time)) = got.control.iter().find(|(level, kind, _)| (*level, *kind) == (SOL_SOCKET, SO_TIMESTAMPNS)) else {
            return fail("no time with a packet");
        };
        let [seconds, nanos] = [0, 8].map(|at| u64::from_ne_bytes(std::array::from_fn(|i| time[at + i])));
        let since = (std::time::UNIX_EPOCH + Duration::new(seconds, nanos as u32)).duration_since(before);
        want(since.is_ok_and(|since| since < Duration::from_secs(5)), "a packet came at another time")?;
    }
    let statistics = || {
        let value = sock.get(SOL_PACKET, PACKET_STATISTICS, 8).map_err(|e| format!("PACKET_STATISTICS: {e}"))?;
        Ok::<_, String>([0, 4].map(|at| u32::from_ne_bytes(std::array::from_fn(|i| value[at + i]))))
    };
    let counts = [statistics()?, statistics()?];
    want(counts == [[2, 0], [0, 0]], format!("the statistics, twice, are {counts:?}"))?;
    ok("SO_RCVBUF", sock.set(SOL_SOCKET, SO_RCVBUF, &on))?;
    for _ in 0..100 {
        ok("a datagram", udp.sendto(&[0x5a; 100], Some(&to)))?;
    }
    let [packets, dropped] = statistics()?;
    let queued = sock.collect(Duration::from_millis(20), 200, |_, _| true)?.len();
    want(packets == 200 && dropped > 0 && queued == (packets - dropped) as usize, format!("{packets} packets, {dropped} dropped, {queued} queued"))?;
    // struct packet_mreq: an index, a type, and an address with its length.
    let mut every = [0u8; 16];
    every[4..6].copy_from_slice(&PACKET_MR_PROMISC.to_ne_bytes());
    refused("every frame of no interface", sock.set(SOL_PACKET, PACKET_ADD_MEMBERSHIP, &every), ENODEV)?;
    every[..4].copy_from_slice(&ETHERNET.to_ne_bytes());
    refused("a short membership", sock.set(SOL_PACKET, PACKET_ADD_MEMBERSHIP, &every[..12]), EINVAL)?;
    for name in [PACKET_ADD_MEMBERSHIP, PACKET_DROP_MEMBERSHIP] {
        ok("every frame of eth0", sock.set(SOL_PACKET, name, &every))?;
    }
    Ok(())
}

/// An IPv4 packet's identification, flags and offset word, source,
/// destination, and protocol.
struct Header {
    id: u16,
    flags_offset: u16,
    total: usize,
    src: [u8; 4],
    dst: [u8; 4],
    protocol: u8,
}

fn header(data: &[u8]) -> Option<Header> {
    (data.len() >= 20 && data[0] == 0x45).then(|| Header {
        total: usize::from(u16::from_be_bytes([data[2], data[3]])),
        id: u16::from_be_bytes([data[4], data[5]]),
        flags_offset: u16::from_be_bytes([data[6], data[7]]),
        protocol: data[9],
        src: data[12..16].try_into().unwrap(),
        dst: data[16..20].try_into().unwrap(),
    })
}

fn inet(addr: [u8; 4], port: u16) -> [u8; 16] {
    let mut bytes = [0u8; 16];
    bytes[..2].copy_from_slice(&(AF_INET as u16).to_ne_bytes());
    bytes[2..4].copy_from_slice(&port.to_be_bytes());
    bytes[4..8].copy_from_slice(&addr);
    bytes
}

/// The IPv4 packets to REMOTE from `ip` that eth0 sends within two seconds.
fn outgoing(tap: &Fd, ip: [u8; 4], count: usize) -> Result<Vec<Header>, String> {
    let got = tap.collect(Duration::from_secs(2), count, |data, from| {
        from.len() == 20 && from[10] == PACKET_OUTGOING && header(data).is_some_and(|h| h.src == ip && h.dst == REMOTE && h.protocol == 17)
    })?;
    Ok(got.iter().filter_map(|(data, _)| header(data)).collect())
}

pub(super) fn path_mtu() -> CaseResult {
    let control = control()?;
    let udp = Fd::socket(AF_INET, SOCK_DGRAM, 0)?;
    want(udp.get_int(IPPROTO_IP, IP_MTU_DISCOVER) == Ok(PMTUDISC_WANT), "IP_MTU_DISCOVER is not WANT by default")?;
    want(udp.get_int(IPPROTO_IP, IP_MTU) == Err(-ENOTCONN), "IP_MTU unconnected is not ENOTCONN")?;
    refused("setting IP_MTU", udp.set(IPPROTO_IP, IP_MTU, &1500i32.to_ne_bytes()), ENOPROTOOPT)?;
    for mode in [4i32, 6, -1] {
        refused(&format!("IP_MTU_DISCOVER {mode}"), udp.set(IPPROTO_IP, IP_MTU_DISCOVER, &mode.to_ne_bytes()), EINVAL)?;
    }
    ok("IP_MTU_DISCOVER as one byte", udp.set(IPPROTO_IP, IP_MTU_DISCOVER, &[PMTUDISC_DO as u8]))?;
    want(udp.get(IPPROTO_IP, IP_MTU_DISCOVER, 1) == Ok(vec![PMTUDISC_DO as u8]), "a one-byte read")?;
    let mut request = ifreq("eth0");
    ok("SIOCGIFMTU", control.ioctl(SIOCGIFMTU, &mut request))?;
    let mtu = i32::from_ne_bytes(request[16..20].try_into().unwrap());
    // Connecting to REMOTE needs the lease's default route.
    let ip = own_ip()?;
    ok("connect", udp.named(nr::CONNECT, &inet(REMOTE, DISCARD_PORT)))?;
    want(udp.get_int(IPPROTO_IP, IP_MTU) == Ok(mtu), format!("IP_MTU is not eth0's {mtu}"))?;
    // DO and PROBE refuse a datagram over the MTU, and report it with the MTU.
    ok("IP_RECVERR", udp.set(IPPROTO_IP, IP_RECVERR, &1i32.to_ne_bytes()))?;
    let big = vec![0x5a; 3000];
    for mode in [PMTUDISC_DO, PMTUDISC_PROBE] {
        ok("IP_MTU_DISCOVER", udp.set(IPPROTO_IP, IP_MTU_DISCOVER, &mode.to_ne_bytes()))?;
        refused(&format!("a 3000-byte send in mode {mode}"), udp.sendto(&big, None), EMSGSIZE)?;
        let report = error_report(&udp)?;
        want(report.0 == EMSGSIZE as u32 && report.1 == ORIGIN_LOCAL && report.2 == mtu as u32,
            format!("mode {mode} reported {report:?}"))?;
    }
    // DONT and WANT send it as fragments of the MTU (RFC 791).
    let tap = Fd::socket(AF_PACKET, SOCK_DGRAM, u64::from(ETH_P_ALL.to_be()))?;
    ok("bind the tap", tap.named(nr::BIND, &link_addr(0, ETHERNET, None)))?;
    let step = (mtu as usize - 20) & !7;
    let datagram = big.len() + 8;
    let pieces = datagram.div_ceil(step);
    for mode in [PMTUDISC_DONT, PMTUDISC_WANT] {
        ok("IP_MTU_DISCOVER", udp.set(IPPROTO_IP, IP_MTU_DISCOVER, &mode.to_ne_bytes()))?;
        let sent = ok(&format!("a 3000-byte send in mode {mode}"), udp.sendto(&big, None))?;
        want(sent == 3000, format!("sent {sent}"))?;
        let seen = outgoing(&tap, ip, pieces)?;
        want(seen.len() == pieces, format!("mode {mode}: {} of {pieces} fragments went out", seen.len()))?;
        for (n, fragment) in seen.iter().enumerate() {
            let more = if n + 1 < pieces { 0x2000 } else { 0 };
            let len = if n + 1 < pieces { step } else { datagram - step * n };
            want(fragment.id == seen[0].id, "fragments with two identifications")?;
            want(fragment.flags_offset == more | (n * step / 8) as u16, format!("fragment {n} flags {:#x}", fragment.flags_offset))?;
            want(fragment.total == 20 + len, format!("fragment {n} of {} bytes", fragment.total))?;
        }
    }
    // A datagram that fits leaves whole: with Don't Fragment under WANT, without under DONT.
    for (mode, flags) in [(PMTUDISC_WANT, 0x4000u16), (PMTUDISC_DONT, 0)] {
        ok("IP_MTU_DISCOVER", udp.set(IPPROTO_IP, IP_MTU_DISCOVER, &mode.to_ne_bytes()))?;
        ok("a 100-byte send", udp.sendto(&[1; 100], None))?;
        let seen = outgoing(&tap, ip, 1)?;
        want(seen.len() == 1 && seen[0].flags_offset == flags, format!("mode {mode}: {:?}", seen.iter().map(|h| h.flags_offset).collect::<Vec<_>>()))?;
    }
    Ok(())
}

/// The first error queued: ee_errno, ee_origin, and ee_info.
fn error_report(udp: &Fd) -> Result<(u32, u8, u32), String> {
    #[repr(C)]
    struct IoVec { base: *mut u8, len: usize }
    #[repr(C)]
    struct MsgHdr { name: *mut u8, namelen: u32, iov: *mut IoVec, iovlen: usize, control: *mut u64, controllen: usize, flags: i32 }
    let (mut data, mut control) = ([0u8; 64], [0u64; 16]);
    let mut part = IoVec { base: data.as_mut_ptr(), len: data.len() };
    let mut msg = MsgHdr { name: std::ptr::null_mut(), namelen: 0, iov: &mut part, iovlen: 1,
        control: control.as_mut_ptr(), controllen: std::mem::size_of_val(&control), flags: 0 };
    ok("recvmsg MSG_ERRQUEUE", sc(nr::RECVMSG, &[udp.raw(), &mut msg as *mut MsgHdr as u64, MSG_ERRQUEUE | MSG_DONTWAIT]))?;
    // struct cmsghdr: length, then level and type, then sock_extended_err.
    let (len, level, kind) = (control[0], control[1] as u32 as i32, (control[1] >> 32) as i32);
    want(len >= 16 + 16 && level == IPPROTO_IP && kind == IP_RECVERR, format!("control message {len} {level} {kind}"))?;
    let bytes: Vec<u8> = control[2..4].iter().flat_map(|w| w.to_ne_bytes()).collect();
    Ok((u32::from_ne_bytes(bytes[0..4].try_into().unwrap()), bytes[4], u32::from_ne_bytes(bytes[8..12].try_into().unwrap())))
}
