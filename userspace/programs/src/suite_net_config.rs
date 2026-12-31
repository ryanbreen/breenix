//! Network configuration cases for the users suite, and spawn's long argument
//! list. The cases that change anything use an alias in a documentation
//! network (RFC 5737), so the address and routes the machine is reached
//! through stay as they were. The DHCP case reads the lease and leaves it.
use super::{as_user, A};
use breenix_suite::suite::{check, fail, CaseError, CaseResult};
use libbreenix::error::Error;
use libbreenix::netdev::{self, ArpRequest, InetAddress, InterfaceRequest, RouteEntry};
use libbreenix::types::Fd;
use libbreenix::syscall::nr;
use libbreenix::{process, Errno};
use std::collections::BTreeMap;
use std::ffi::CString;
use std::fs;
use std::net::UdpSocket;
use std::os::fd::AsRawFd;

const ALIAS: &str = "eth0:kg";
const ALIAS_IP: [u8; 4] = [192, 0, 2, 17];
const ALIAS_MASK: [u8; 4] = [255, 255, 255, 240];
const ALIAS_NET: [u8; 4] = [192, 0, 2, 16];
const ALIAS_BROADCAST: [u8; 4] = [192, 0, 2, 31];
const NEIGHBOR: [u8; 4] = [192, 0, 2, 18];
const NEIGHBOR_MAC: [u8; 6] = [2, 0, 0, 0, 0, 0x12];
const REMOTE_NET: [u8; 4] = [198, 51, 100, 0];

fn io_error(what: &str, error: std::io::Error) -> CaseError {
    format!("{what}: {error}").into()
}

/// A socket to configure through, with the interfaces' state behind it.
pub(super) struct Control(UdpSocket);

impl Control {
    pub(super) fn open() -> Result<Self, CaseError> {
        UdpSocket::bind("127.0.0.1:0").map(Self).map_err(|e| io_error("UDP socket", e))
    }

    fn fd(&self) -> Fd {
        Fd::from_raw(self.0.as_raw_fd() as u64)
    }

    fn get(&self, request: u64, name: &str) -> Result<InterfaceRequest, Error> {
        let mut about = InterfaceRequest::new(name);
        netdev::interface(self.fd(), request, &mut about).map(|()| about)
    }

    fn ip(&self, request: u64, name: &str) -> Result<[u8; 4], Error> {
        self.get(request, name).map(|about| about.ip())
    }

    fn set(&self, request: u64, mut about: InterfaceRequest) -> Result<(), Error> {
        netdev::interface(self.fd(), request, &mut about)
    }

    /// The configured (label, address) pairs.
    fn list(&self) -> Result<Vec<(String, [u8; 4])>, Error> {
        let mut rows = [InterfaceRequest::new(""); 16];
        let count = netdev::configured(self.fd(), &mut rows)?;
        Ok(rows[..count].iter().map(|row| (row.name().into(), row.ip())).collect())
    }

    /// eth0's address, once the boot's DHCP exchange has given it one.
    pub(super) fn wait_for_eth0(&self) -> Result<[u8; 4], CaseError> {
        for _ in 0..70 {
            match self.ip(netdev::SIOCGIFADDR, "eth0") {
                Err(Error::Os(Errno::EADDRNOTAVAIL)) => {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                other => return Ok(other?),
            }
        }
        Err("eth0 had no address after 7 seconds".into())
    }

    fn add_alias(&self) -> Result<(), CaseError> {
        self.set(netdev::SIOCSIFADDR, InterfaceRequest::with_ip(ALIAS, ALIAS_IP))?;
        self.set(netdev::SIOCSIFNETMASK, InterfaceRequest::with_ip(ALIAS, ALIAS_MASK))?;
        Ok(())
    }

    /// Taking an alias down removes its address and the routes through it.
    fn remove_alias(&self) -> Result<(), Error> {
        self.set(netdev::SIOCSIFFLAGS, InterfaceRequest::new(ALIAS))
    }

    /// Run `f` with the alias configured, and remove it however `f` ends.
    fn with_alias(&self, f: impl FnOnce() -> CaseResult) -> CaseResult {
        let result = self.add_alias().and_then(|()| f());
        let removed = self.remove_alias();
        result?;
        Ok(removed?)
    }
}

fn refused<T>(what: &str, result: Result<T, Error>, errno: Errno) -> CaseResult {
    match result {
        Err(Error::Os(got)) if got == errno => Ok(()),
        Err(error) => fail(format!("{what}: expected {errno:?}, got {error:?}")),
        Ok(_) => fail(format!("{what}: expected {errno:?}, but it succeeded")),
    }
}

fn read(path: &str) -> Result<String, CaseError> {
    fs::read_to_string(path).map_err(|e| io_error(path, e))
}

fn dotted([a, b, c, d]: [u8; 4]) -> String {
    format!("{a}.{b}.{c}.{d}")
}

/// An address as /proc/net/route prints it (proc_pid_net(5)).
fn hex(ip: [u8; 4]) -> String {
    format!("{:08X}", u32::from_ne_bytes(ip))
}

/// /proc/net/route's rows, without the padding.
pub(super) fn routes() -> Result<Vec<Vec<String>>, CaseError> {
    let text = read("/proc/net/route")?;
    check(text.starts_with("Iface\tDestination\tGateway \tFlags\t"), &text)?;
    let rows: Vec<Vec<String>> = text
        .lines()
        .skip(1)
        .map(|line| line.split_whitespace().map(String::from).collect())
        .collect();
    check(rows.iter().all(|row| row.len() == 11), &text)?;
    Ok(rows)
}

/// The flags of the route to `destination` under `mask`, if there is one.
fn route_flags(destination: [u8; 4], mask: [u8; 4]) -> Result<Option<String>, CaseError> {
    let (destination, mask) = (hex(destination), hex(mask));
    Ok(routes()?.iter().find(|row| row[1] == destination && row[7] == mask).map(|row| row[3].clone()))
}

pub(super) fn interfaces() -> CaseResult {
    let control = Control::open()?;
    let eth0 = control.wait_for_eth0()?;
    let list = control.list()?;
    for wanted in [("lo".into(), [127, 0, 0, 1]), ("eth0".into(), eth0)] {
        check(list.contains(&wanted), &format!("SIOCGIFCONF has no {wanted:?}: {list:?}"))?;
    }
    for (name, fixed, hardware) in [
        ("lo", netdev::IFF_UP | netdev::IFF_LOOPBACK | netdev::IFF_RUNNING, netdev::ARPHRD_LOOPBACK),
        (
            "eth0",
            netdev::IFF_UP | netdev::IFF_BROADCAST | netdev::IFF_RUNNING | netdev::IFF_MULTICAST,
            netdev::ARPHRD_ETHER,
        ),
    ] {
        let index = control.get(netdev::SIOCGIFINDEX, name)?.int();
        let mut by_index = InterfaceRequest::with_int("", index);
        netdev::interface(control.fd(), netdev::SIOCGIFNAME, &mut by_index)?;
        check(by_index.name() == name, &format!("index {index} of {name} names {}", by_index.name()))?;
        let flags = control.get(netdev::SIOCGIFFLAGS, name)?.half();
        check(flags == fixed, &format!("{name} has flags {flags:#x}, expected {fixed:#x}"))?;
        let address = control.get(netdev::SIOCGIFHWADDR, name)?;
        check(
            address.half() == hardware && (address.mac() != [0; 6]) == (name == "eth0"),
            &format!("{name} has hardware type {} and address {:02x?}", address.half(), address.mac()),
        )?;
        let mtu = control.get(netdev::SIOCGIFMTU, name)?.int();
        check((576..=65536).contains(&mtu), &format!("{name} has MTU {mtu}"))?;
    }
    let mask = u32::from_be_bytes(control.ip(netdev::SIOCGIFNETMASK, "eth0")?);
    let broadcast = u32::from_be_bytes(control.ip(netdev::SIOCGIFBRDADDR, "eth0")?);
    check(
        mask != 0 && mask.leading_ones() + mask.trailing_zeros() == 32,
        &format!("eth0 has netmask {mask:#010x}"),
    )?;
    check(
        broadcast == u32::from_be_bytes(eth0) | !mask,
        &format!("eth0 has broadcast {broadcast:#010x} under netmask {mask:#010x}"),
    )?;
    refused("an unknown interface", control.get(netdev::SIOCGIFFLAGS, "eth7"), Errno::ENODEV)?;
    // An alias that does not exist: were the check missing, this would fail
    // with another error instead of changing anything.
    as_user(A, || {
        let control = Control::open().map_err(|_| String::from("open a UDP socket as a user"))?;
        control.get(netdev::SIOCGIFFLAGS, "eth0").map_err(|e| format!("read eth0's flags: {e:?}"))?;
        match control.set(netdev::SIOCSIFFLAGS, InterfaceRequest::new(ALIAS)) {
            Err(Error::Os(Errno::EPERM)) => Ok(()),
            other => Err(format!("a user's SIOCSIFFLAGS returned {other:?}")),
        }
    })
}

pub(super) fn alias() -> CaseResult {
    let control = Control::open()?;
    let eth0 = control.wait_for_eth0()?;
    let before = (control.list()?, routes()?);
    control.with_alias(|| {
        check(
            control.ip(netdev::SIOCGIFADDR, ALIAS)? == ALIAS_IP
                && control.ip(netdev::SIOCGIFNETMASK, ALIAS)? == ALIAS_MASK
                && control.ip(netdev::SIOCGIFBRDADDR, ALIAS)? == ALIAS_BROADCAST,
            "the alias does not read back as set",
        )?;
        check(control.list()?.contains(&(ALIAS.into(), ALIAS_IP)), "SIOCGIFCONF omits the alias")?;
        check(control.ip(netdev::SIOCGIFADDR, "eth0")? == eth0, "the alias changed eth0's own address")?;
        let connected = route_flags(ALIAS_NET, ALIAS_MASK)?;
        check(connected.as_deref() == Some("0001"), &format!("the alias's network route: {connected:?}"))?;

        // The second address is this machine's: traffic to it arrives here.
        let local = UdpSocket::bind((std::net::Ipv4Addr::from(ALIAS_IP), 0))
            .map_err(|e| io_error("bind the alias", e))?;
        let to = local.local_addr().map_err(|e| io_error("alias address", e))?;
        local
            .set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .map_err(|e| io_error("read timeout", e))?;
        local.send_to(b"alias", to).map_err(|e| io_error("send to the alias", e))?;
        let mut got = [0; 16];
        let (len, from) = local.recv_from(&mut got).map_err(|e| io_error("receive at the alias", e))?;
        check(&got[..len] == b"alias" && from == to, &format!("the alias received {len} bytes from {from}"))?;

        // A route through a neighbor on the alias's network.
        let mut entry = RouteEntry {
            destination: InetAddress::new(REMOTE_NET),
            gateway: InetAddress::new(NEIGHBOR),
            mask: InetAddress::new([255, 255, 255, 0]),
            flags: netdev::RTF_UP | netdev::RTF_GATEWAY,
            ..RouteEntry::default()
        };
        netdev::route(control.fd(), netdev::SIOCADDRT, &mut entry)?;
        let row = routes()?.into_iter().find(|row| row[1] == hex(REMOTE_NET));
        check(
            row.as_ref().is_some_and(|row| row[0] == "eth0" && row[2] == hex(NEIGHBOR) && row[3] == "0003"),
            &format!("the added route reads {row:?}"),
        )?;
        refused("the same route again", netdev::route(control.fd(), netdev::SIOCADDRT, &mut entry), Errno::EEXIST)?;
        netdev::route(control.fd(), netdev::SIOCDELRT, &mut entry)?;
        check(!routes()?.iter().any(|row| row[1] == hex(REMOTE_NET)), "the deleted route is still listed")?;
        refused("deleting it again", netdev::route(control.fd(), netdev::SIOCDELRT, &mut entry), Errno::ESRCH)
    })?;
    refused("the removed alias", control.ip(netdev::SIOCGIFADDR, ALIAS), Errno::EADDRNOTAVAIL)?;
    let after = (control.list()?, routes()?);
    check(after == before, &format!("the configuration was {before:?} and is {after:?}"))
}

/// `lo` under an MTU of 1500, as Linux 7.0 answered: a datagram over it is cut
/// or refused, and TCP's segments fit, also those of an open connection. The MTU
/// stays above IPv6's least, so `lo` keeps its addresses.
pub(super) fn loopback_mtu() -> CaseResult {
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
    let control = Control::open()?;
    let mtu = |mtu: i32| control.set(netdev::SIOCSIFMTU, InterfaceRequest::with_int("lo", mtu));
    refused("an MTU of -1", mtu(-1), Errno::EINVAL)?;
    let before = control.get(netdev::SIOCGIFMTU, "lo")?.int();
    let word = |socket: i32, level: u64, option: u64| -> Result<i32, CaseError> {
        let (mut value, mut len) = (0i32, 4u32);
        let at = [&raw mut value as u64, &raw mut len as u64];
        super::ok("getsockopt", super::sc(nr::GETSOCKOPT, &[socket as u64, level, option, at[0], at[1]]))?;
        Ok(value)
    };
    let pair = |host: IpAddr| -> std::io::Result<(TcpStream, TcpStream)> {
        let listener = TcpListener::bind((host, 0))?;
        let client = TcpStream::connect(listener.local_addr()?)?;
        Ok((client, listener.accept()?.0))
    };
    let carry = |(from, to): &mut (TcpStream, TcpStream)| -> std::io::Result<bool> {
        let sent: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let (mut writer, data) = (from.try_clone()?, sent.clone());
        let write = std::thread::spawn(move || writer.write_all(&data));
        let mut got = vec![0; sent.len()];
        to.set_read_timeout(Some(std::time::Duration::from_secs(3)))?;
        to.read_exact(&mut got)?;
        Ok(write.join().is_ok_and(|wrote| wrote.is_ok()) && got == sent)
    };
    let within = || -> CaseResult {
        // The options for the least path MTU, its discovery, and the header's length.
        for (host, level, [path, discover], header) in
            [(IpAddr::from(Ipv4Addr::LOCALHOST), 0, [14, 10], 28), (Ipv6Addr::LOCALHOST.into(), 41, [24, 23], 48)]
        {
            let failed = |e| io_error("a socket", e);
            let mut open = pair(host).map_err(failed)?;
            mtu(1500)?;
            let (server, client) = (UdpSocket::bind((host, 0)).map_err(failed)?, UdpSocket::bind((host, 0)).map_err(failed)?);
            client.connect(server.local_addr().map_err(failed)?).map_err(failed)?;
            server.set_read_timeout(Some(std::time::Duration::from_secs(2))).map_err(failed)?;
            check(word(client.as_raw_fd(), level, path)? == 1500, &format!("the path MTU to {host} is not 1500"))?;
            let mut buffer = vec![0; 10_000];
            for (mode, len, goes) in [(1i32, 9000, true), (2, 1500 - header, true), (2, 1501 - header, false), (3, 9000, false)] {
                let about = [client.as_raw_fd() as u64, level, discover, &raw const mode as u64, 4];
                super::ok("setsockopt", super::sc(nr::SETSOCKOPT, &about))?;
                let sent = client.send(&vec![7; len]);
                let right = match sent {
                    Ok(_) => goes && server.recv(&mut buffer).is_ok_and(|got| got == len),
                    Err(error) => !goes && error.raw_os_error() == Some(Errno::EMSGSIZE as i32),
                };
                check(right, &format!("{len} bytes to {host} in mode {mode}"))?;
            }
            let mut new = pair(host).map_err(failed)?;
            for (what, pair) in [("an open", &mut open), ("a new", &mut new)] {
                let packets = traffic("lo")?[1];
                check(carry(pair).map_err(failed)?, &format!("{what} connection to {host} lost data"))?;
                let packets = traffic("lo")?[1] - packets;
                check(packets > 300_000 / 1460, &format!("{what} connection to {host} took {packets} packets"))?;
            }
            mtu(before)?;
        }
        Ok(())
    };
    let result = within();
    mtu(before)?;
    result
}

/// The counters of `name`'s row of /proc/net/dev.
fn traffic(name: &str) -> Result<Vec<u64>, CaseError> {
    let text = read("/proc/net/dev")?;
    check(text.starts_with("Inter-|   Receive ") && text.lines().nth(1).is_some_and(|l| l.starts_with(" face |bytes ")), &text)?;
    let row = text.lines().skip(2).find_map(|line| line.trim_start().strip_prefix(name)?.strip_prefix(':'));
    let row = row.ok_or_else(|| CaseError::from(format!("/proc/net/dev has no {name}: {text}")))?;
    let counts: Vec<u64> = row.split_whitespace().filter_map(|field| field.parse().ok()).collect();
    check(counts.len() == 16, &text)?;
    Ok(counts)
}

/// /proc/net/snmp as (protocol, counter) -> value.
fn snmp() -> Result<BTreeMap<(String, String), i64>, CaseError> {
    let text = read("/proc/net/snmp")?;
    let lines: Vec<Vec<&str>> = text.lines().map(|line| line.split(' ').collect()).collect();
    let mut counters = BTreeMap::new();
    for pair in lines.chunks(2) {
        check(pair.len() == 2 && pair[0][0] == pair[1][0] && pair[0].len() == pair[1].len(), &text)?;
        for (name, value) in pair[0].iter().zip(&pair[1]).skip(1) {
            let value = value.parse().map_err(|_| CaseError::from(format!("{name} is {value}: {text}")))?;
            counters.insert((pair[0][0].trim_end_matches(':').into(), String::from(*name)), value);
        }
    }
    Ok(counters)
}

pub(super) fn proc_files() -> CaseResult {
    let control = Control::open()?;
    control.wait_for_eth0()?;
    check(routes()?.iter().all(|row| row[0] == "eth0"), "a route names no interface")?;
    let count = |counters: &BTreeMap<(String, String), i64>, protocol: &str, name: &str| {
        counters
            .get(&(protocol.into(), name.into()))
            .copied()
            .ok_or_else(|| CaseError::from(format!("/proc/net/snmp has no {protocol} {name}")))
    };
    let (lo, mib) = (traffic("lo")?, snmp()?);
    let to = control.0.local_addr().map_err(|e| io_error("local address", e))?;
    let mut buffer = [0; 200];
    control.0.send_to(&[7; 100], to).map_err(|e| io_error("send", e))?;
    let (len, _) = control.0.recv_from(&mut buffer).map_err(|e| io_error("receive", e))?;
    check(len == 100, &format!("received {len} bytes"))?;
    let (lo_after, mib_after) = (traffic("lo")?, snmp()?);
    // 100 bytes of data under UDP's 8-byte and IPv4's 20-byte headers.
    for (at, least) in [(0, 128), (1, 1), (8, 128), (9, 1)] {
        check(
            lo_after[at] >= lo[at] + least,
            &format!("lo's column {at} went from {} to {}", lo[at], lo_after[at]),
        )?;
    }
    for name in ["InDatagrams", "OutDatagrams"] {
        let (old, new) = (count(&mib, "Udp", name)?, count(&mib_after, "Udp", name)?);
        check(new > old, &format!("Udp {name} went from {old} to {new}"))?;
    }
    for (protocol, name) in [("Ip", "InReceives"), ("Icmp", "InMsgs"), ("Tcp", "CurrEstab")] {
        count(&mib_after, protocol, name)?;
    }
    let eth0 = traffic("eth0")?;
    check(eth0[9] > 0 && eth0[8] >= eth0[9], &format!("eth0 counts {eth0:?}"))
}

pub(super) fn arp_cache() -> CaseResult {
    let control = Control::open()?;
    control.wait_for_eth0()?;
    let header = "IP address       HW type     Flags       HW address            Mask     Device\n";
    let rows = || -> Result<Vec<Vec<String>>, CaseError> {
        let text = read("/proc/net/arp")?;
        check(text.starts_with(header), &text)?;
        Ok(text.lines().skip(1).map(|l| l.split_whitespace().map(String::from).collect()).collect())
    };
    check(
        rows()?.iter().all(|row| row.len() == 6 && row[1] == "0x1" && row[4] == "*" && row[5] == "eth0"),
        &format!("/proc/net/arp lists {:?}", rows()?),
    )?;
    let mut entry = ArpRequest::new(NEIGHBOR, "eth0");
    entry.hardware_type = netdev::ARPHRD_ETHER;
    entry.mac = NEIGHBOR_MAC;
    entry.flags = netdev::ATF_COM | netdev::ATF_PERM;
    refused(
        "an entry for an address on no attached network",
        netdev::neighbor(control.fd(), netdev::SIOCSARP, &mut { entry }),
        Errno::ENETUNREACH,
    )?;
    control.with_alias(|| {
        netdev::neighbor(control.fd(), netdev::SIOCSARP, &mut entry)?;
        let mut read_back = ArpRequest::new(NEIGHBOR, "eth0");
        let answer = netdev::neighbor(control.fd(), netdev::SIOCGARP, &mut read_back);
        let listed = rows()?.into_iter().find(|row| row[0] == dotted(NEIGHBOR));
        netdev::neighbor(control.fd(), netdev::SIOCDARP, &mut ArpRequest::new(NEIGHBOR, "eth0"))?;
        answer?;
        check(
            read_back.mac == NEIGHBOR_MAC && read_back.flags == netdev::ATF_COM | netdev::ATF_PERM,
            &format!("SIOCGARP answered {read_back:?}"),
        )?;
        check(
            listed.as_ref().is_some_and(|row| row[2] == "0x6" && row[3] == "02:00:00:00:00:12"),
            &format!("/proc/net/arp showed {listed:?}"),
        )?;
        refused(
            "the deleted entry",
            netdev::neighbor(control.fd(), netdev::SIOCGARP, &mut ArpRequest::new(NEIGHBOR, "eth0")),
            Errno::ENXIO,
        )
    })
}

pub(super) fn dhcp_state() -> CaseResult {
    let control = Control::open()?;
    let eth0 = control.wait_for_eth0()?;
    let text = read("/proc/breenix/dhcp")?;
    // The lines of the first port, which end at an empty line.
    let first = text.lines().take_while(|line| !line.is_empty());
    let fields: BTreeMap<&str, &str> = first.filter_map(|line| line.split_once(": ")).collect();
    let field = |name: &str| fields.get(name).copied().unwrap_or("");
    check(field("interface") == "eth0" && field("pending_request") == "none", &text)?;
    match field("state") {
        "static" => check(!fields.contains_key("address"), &text)?,
        "BOUND" | "RENEWING" | "REBINDING" | "REBOOTING" => {
            let mask = control.ip(netdev::SIOCGIFNETMASK, "eth0")?;
            check(field("address") == dotted(eth0) && field("netmask") == dotted(mask), &text)?;
            let seconds = |name: &str| match field(name) {
                "never" => Some(u64::MAX),
                value => value.parse::<u64>().ok(),
            };
            let times = ["renew_in", "rebind_in", "expires_in"].map(seconds);
            check(times.iter().all(Option::is_some) && times.is_sorted(), &text)?;
        }
        _ => return fail(format!("the lease state with eth0 configured: {text}")),
    }
    // Asked of lo, which has no DHCP client, so no lease is ever touched.
    let release = |control: &Control| control.set(netdev::BREENIX_DHCP_RELEASE, InterfaceRequest::new("lo"));
    refused("root's release of lo", release(&control), Errno::EOPNOTSUPP)?;
    as_user(A, || {
        let control = Control::open().map_err(|_| String::from("open a UDP socket as a user"))?;
        match release(&control) {
            Err(Error::Os(Errno::EPERM)) => Ok(()),
            other => Err(format!("a user's DHCP release returned {other:?}")),
        }
    })
}

pub(super) fn spawn_arguments() -> CaseResult {
    // The shell sees 300 positional parameters, and the last one is the last
    // one passed.
    let script = "[ $# -eq 300 ] && [ \"${1}\" = a1 ] && [ \"${300}\" = a300 ]";
    let mut arguments: Vec<CString> = Vec::new();
    for argument in ["sh", "-c", script, "sh"] {
        arguments.push(CString::new(argument).map_err(|_| "an argument with a NUL")?);
    }
    for at in 1..=300 {
        arguments.push(CString::new(format!("a{at}")).map_err(|_| "an argument with a NUL")?);
    }
    let mut pointers: Vec<*const u8> = arguments.iter().map(|argument| argument.as_ptr().cast()).collect();
    pointers.push(std::ptr::null());
    let child = process::spawnv(b"/bin/sh\0", pointers.as_ptr())?;
    let mut status = 0;
    process::waitpid(child.raw() as i32, &mut status, 0)?;
    check(status == 0, &format!("the shell ended with wait status {status:#x}"))?;

    // 24 arguments of 100,000 bytes pass the 2 MiB limit exec applies.
    let long = CString::new(vec![b'x'; 100_000]).map_err(|_| "an argument with a NUL")?;
    let mut pointers = vec![long.as_ptr().cast::<u8>(); 24];
    pointers.push(std::ptr::null());
    refused("a list over ARG_MAX", process::spawnv(b"/bin/sh\0", pointers.as_ptr()), Errno::E2BIG)
}
