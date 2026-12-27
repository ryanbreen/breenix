//! Network interface, route, and ARP cache ioctls on a socket descriptor.
//! Request numbers and layouts are the Linux ABI that `libs/libc` lists;
//! semantics are netdevice(7)'s, route(8)'s, and arp(7)'s.

use crate::error::Error;
use crate::syscall::{nr, raw};
use crate::types::Fd;

pub const SIOCADDRT: u64 = 0x890B;
pub const SIOCDELRT: u64 = 0x890C;
pub const SIOCGIFNAME: u64 = 0x8910;
pub const SIOCGIFCONF: u64 = 0x8912;
pub const SIOCGIFFLAGS: u64 = 0x8913;
pub const SIOCSIFFLAGS: u64 = 0x8914;
pub const SIOCGIFADDR: u64 = 0x8915;
pub const SIOCSIFADDR: u64 = 0x8916;
pub const SIOCGIFBRDADDR: u64 = 0x8919;
pub const SIOCSIFBRDADDR: u64 = 0x891A;
pub const SIOCGIFNETMASK: u64 = 0x891B;
pub const SIOCSIFNETMASK: u64 = 0x891C;
pub const SIOCGIFMTU: u64 = 0x8921;
pub const SIOCSIFMTU: u64 = 0x8922;
pub const SIOCGIFHWADDR: u64 = 0x8927;
pub const SIOCGIFINDEX: u64 = 0x8933;
pub const SIOCDARP: u64 = 0x8953;
pub const SIOCGARP: u64 = 0x8954;
pub const SIOCSARP: u64 = 0x8955;
/// Breenix's, in netdevice(7)'s device-private range: give the interface's
/// DHCP lease back, or renew it now. `/proc/breenix/dhcp` shows the outcome.
pub const BREENIX_DHCP_RELEASE: u64 = 0x89F0;
pub const BREENIX_DHCP_RENEW: u64 = 0x89F1;

pub const IFF_UP: u16 = 0x1;
pub const IFF_BROADCAST: u16 = 0x2;
pub const IFF_LOOPBACK: u16 = 0x8;
pub const IFF_RUNNING: u16 = 0x40;
pub const IFF_MULTICAST: u16 = 0x1000;

pub const ARPHRD_ETHER: u16 = 1;
pub const ARPHRD_LOOPBACK: u16 = 772;

pub const RTF_UP: u16 = 0x1;
pub const RTF_GATEWAY: u16 = 0x2;
pub const RTF_HOST: u16 = 0x4;

pub const ATF_COM: i32 = 0x2;
pub const ATF_PERM: i32 = 0x4;

/// `struct sockaddr` holding an IPv4 address.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct InetAddress {
    pub family: u16,
    pub port: u16,
    pub ip: [u8; 4],
    pub zero: [u8; 8],
}

impl InetAddress {
    pub fn new(ip: [u8; 4]) -> Self {
        Self { family: 2, ip, ..Self::default() }
    }
}

/// `struct ifreq`: an interface name and the request's own data.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug)]
pub struct InterfaceRequest {
    pub name: [u8; 16],
    pub data: [u8; 24],
}

impl InterfaceRequest {
    /// A name longer than 15 bytes is cut there.
    pub fn new(name: &str) -> Self {
        let mut request = Self { name: [0; 16], data: [0; 24] };
        let len = name.len().min(15);
        request.name[..len].copy_from_slice(&name.as_bytes()[..len]);
        request
    }

    pub fn with_ip(name: &str, ip: [u8; 4]) -> Self {
        let mut request = Self::new(name);
        request.data[0] = 2;
        request.data[4..8].copy_from_slice(&ip);
        request
    }

    pub fn with_int(name: &str, value: i32) -> Self {
        let mut request = Self::new(name);
        request.data[..4].copy_from_slice(&value.to_ne_bytes());
        request
    }

    pub fn name(&self) -> &str {
        let len = self.name.iter().position(|byte| *byte == 0).unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..len]).unwrap_or("")
    }

    pub fn ip(&self) -> [u8; 4] {
        [self.data[4], self.data[5], self.data[6], self.data[7]]
    }

    /// The flags word, or a hardware address's type.
    pub fn half(&self) -> u16 {
        u16::from_ne_bytes([self.data[0], self.data[1]])
    }

    pub fn int(&self) -> i32 {
        i32::from_ne_bytes([self.data[0], self.data[1], self.data[2], self.data[3]])
    }

    pub fn mac(&self) -> [u8; 6] {
        let d = &self.data;
        [d[2], d[3], d[4], d[5], d[6], d[7]]
    }
}

/// `struct ifconf`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct InterfaceList {
    pub len: i32,
    /// Address of an `InterfaceRequest` array, or 0 to ask for the length.
    pub buffer: u64,
}

/// `struct rtentry`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RouteEntry {
    pub pad1: u64,
    pub destination: InetAddress,
    pub gateway: InetAddress,
    pub mask: InetAddress,
    pub flags: u16,
    pub pad2: i16,
    pub pad3: u64,
    pub tos: u8,
    pub class: u8,
    pub pad4: [i16; 3],
    /// One more than the metric; 0 leaves it out.
    pub metric: i16,
    /// Address of the NUL-terminated interface name, or 0.
    pub device: u64,
    pub mtu: u64,
    pub window: u64,
    pub irtt: u16,
}

/// `struct arpreq`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct ArpRequest {
    pub ip: InetAddress,
    pub hardware_type: u16,
    pub mac: [u8; 6],
    pub hardware_rest: [u8; 8],
    pub flags: i32,
    pub mask: InetAddress,
    pub device: [u8; 16],
}

impl ArpRequest {
    pub fn new(ip: [u8; 4], device: &str) -> Self {
        Self {
            ip: InetAddress::new(ip),
            hardware_type: 0,
            mac: [0; 6],
            hardware_rest: [0; 8],
            flags: 0,
            mask: InetAddress::default(),
            device: InterfaceRequest::new(device).name,
        }
    }
}

const _: () = assert!(core::mem::size_of::<InterfaceRequest>() == 40);
const _: () = assert!(core::mem::size_of::<RouteEntry>() == 120);
const _: () = assert!(core::mem::offset_of!(RouteEntry, device) == 88);
const _: () = assert!(core::mem::size_of::<ArpRequest>() == 68);

fn ioctl<T>(socket: Fd, request: u64, argument: &mut T) -> Result<(), Error> {
    // SAFETY: each caller passes the structure `request` reads and writes.
    let ret = unsafe { raw::syscall3(nr::IOCTL, socket.raw(), request, argument as *mut T as u64) };
    Error::from_syscall(ret as i64).map(|_| ())
}

/// An interface request, or a DHCP one.
pub fn interface(socket: Fd, request: u64, about: &mut InterfaceRequest) -> Result<(), Error> {
    ioctl(socket, request, about)
}

/// The index of the interface called `name`, or None if there is none.
pub fn index(name: &str) -> Option<u32> {
    use crate::socket::{socket, AF_INET, SOCK_CLOEXEC, SOCK_DGRAM};
    let fd = crate::types::OwnedFd::new(socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0).ok()?);
    let mut about = InterfaceRequest::new(name);
    let known = about.name() == name && interface(fd.fd(), SIOCGIFINDEX, &mut about).is_ok();
    u32::try_from(about.int()).ok().filter(|_| known)
}

/// Fill `rows` with the configured addresses; returns how many it holds.
pub fn configured(socket: Fd, rows: &mut [InterfaceRequest]) -> Result<usize, Error> {
    let size = core::mem::size_of::<InterfaceRequest>();
    let len = i32::try_from(rows.len() * size).unwrap_or(i32::MAX);
    let mut list = InterfaceList { len, buffer: rows.as_mut_ptr() as u64 };
    ioctl(socket, SIOCGIFCONF, &mut list)?;
    Ok(list.len as usize / size)
}

/// SIOCADDRT or SIOCDELRT.
pub fn route(socket: Fd, request: u64, entry: &mut RouteEntry) -> Result<(), Error> {
    ioctl(socket, request, entry)
}

/// SIOCGARP, SIOCSARP, or SIOCDARP.
pub fn neighbor(socket: Fd, request: u64, entry: &mut ArpRequest) -> Result<(), Error> {
    ioctl(socket, request, entry)
}
