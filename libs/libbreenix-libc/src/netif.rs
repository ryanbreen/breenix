//! Network interfaces: their names and numbers (net/if.h, from POSIX), and what
//! name lookups ask of them. The requests are netdevice(7)'s.

use core::net::{IpAddr, SocketAddr, SocketAddrV6};
use core::{mem, ptr};
use libbreenix::errno::Errno;
use libbreenix::netdev::{self, InterfaceRequest, SIOCGIFNAME};
use libbreenix::socket::{self, SOCK_CLOEXEC, SOCK_DGRAM};
use libbreenix::types::OwnedFd;

/// IF_NAMESIZE, with the byte that ends the name.
const SIZE: usize = 16;
/// The longest name.
pub(crate) const NAME: usize = SIZE - 1;
/// Interfaces with an address that are looked at.
const INTERFACES: usize = 16;

/// An interface's name.
pub(crate) struct Name(InterfaceRequest);
impl Name {
    pub(crate) fn text(&self) -> &str {
        self.0.name()
    }
}

fn any_socket() -> Option<OwnedFd> {
    socket::socket(socket::AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0).ok().map(OwnedFd::new)
}

/// The number of the interface called `name`.
pub(crate) fn index(name: &str) -> Option<u32> {
    netdev::index(name)
}

/// The name of the interface with the number `index`.
pub(crate) fn name(index: u32) -> Option<Name> {
    let socket = any_socket()?;
    // The kernel reads the number and fills in the name.
    let mut about = InterfaceRequest::with_int("", i32::try_from(index).ok()?);
    netdev::interface(socket.fd(), SIOCGIFNAME, &mut about).ok().map(|()| Name(about))
}

/// Whether this host has an IPv4 address that is not its loopback address.
pub(crate) fn has_ipv4() -> bool {
    let mut rows = [InterfaceRequest::new(""); INTERFACES];
    let count = any_socket().and_then(|socket| netdev::configured(socket.fd(), &mut rows).ok());
    rows[..count.unwrap_or(0).min(INTERFACES)].iter().any(|row| row.ip()[0] != 127)
}

/// The address that a packet to `ip`, on the interface `scope` if it is not 0,
/// is sent from. None if there is no way there. No packet is sent.
pub(crate) fn source(ip: IpAddr, scope: u32) -> Option<IpAddr> {
    const DISCARD: u16 = 9;
    let to = match ip {
        IpAddr::V4(ip) => (ip, DISCARD).into(),
        IpAddr::V6(ip) => SocketAddr::V6(SocketAddrV6::new(ip, DISCARD, 0, scope)),
    };
    let socket = OwnedFd::new(socket::socket(socket::family(&to), SOCK_DGRAM | SOCK_CLOEXEC, 0).ok()?);
    socket::connect(socket.fd(), &to).ok()?;
    socket::local_address(socket.fd()).ok().map(|from| from.ip())
}

#[no_mangle]
pub unsafe extern "C" fn if_nametoindex(name: *const u8) -> u32 {
    let text = crate::inet::c_bytes(name, NAME).and_then(|text| core::str::from_utf8(text).ok());
    text.and_then(index).unwrap_or_else(|| {
        *crate::__errno_location() = Errno::ENODEV as i32;
        0
    })
}

/// `buffer` has room for IF_NAMESIZE bytes.
#[no_mangle]
pub unsafe extern "C" fn if_indextoname(number: u32, buffer: *mut u8) -> *mut u8 {
    let Some(name) = name(number) else {
        *crate::__errno_location() = Errno::ENXIO as i32;
        return ptr::null_mut();
    };
    buffer.copy_from_nonoverlapping(name.0.name.as_ptr(), SIZE);
    buffer
}

/// `struct if_nameindex`.
#[repr(C)]
pub struct NameIndex {
    index: u32,
    name: *mut u8,
}

/// The list ends with an entry of zeros, and the names are behind it. The kernel
/// numbers its interfaces from 1 without a gap.
#[no_mangle]
pub unsafe extern "C" fn if_nameindex() -> *mut NameIndex {
    let count = (1..=INTERFACES as u32).take_while(|index| name(*index).is_some()).count();
    let entry = mem::size_of::<NameIndex>();
    let list = crate::calloc(count + 1, entry + SIZE).cast::<NameIndex>();
    if list.is_null() {
        *crate::__errno_location() = Errno::ENOBUFS as i32;
        return list;
    }
    let names = list.add(count + 1).cast::<u8>();
    for at in 0..count {
        let to = names.add(at * SIZE);
        if !if_indextoname(at as u32 + 1, to).is_null() {
            *list.add(at) = NameIndex { index: at as u32 + 1, name: to };
        }
    }
    list
}

#[no_mangle]
pub unsafe extern "C" fn if_freenameindex(list: *mut NameIndex) {
    crate::free(list.cast());
}
