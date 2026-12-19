//! Native system and resolver records stay behind the byte-oriented API.
use super::{abi, checked};
use std::{
    ffi::{c_char, c_void, CStr, CString, OsString},
    io,
    net::IpAddr,
    os::unix::ffi::OsStringExt,
    ptr,
};

// getaddrinfo(3), LP64. See the host table for the two pointer offsets.
// resolver checks both pointers, the address length, and list traversal.
#[repr(C)]
#[derive(Default)]
struct Address {
    flags: i32,
    family: i32,
    kind: i32,
    protocol: i32,
    len: u32,
    #[cfg(not(target_os = "linux"))]
    canonical: *const c_char,
    socket: *const c_void,
    #[cfg(target_os = "linux")]
    canonical: *const c_char,
    next: *const Address,
}

// getifaddrs(3) on each host lists these fields first, in this order.
// interface_addresses checks them against the host's own listing.
#[repr(C)]
struct Interface {
    next: *const Interface,
    _name: *const c_char,
    flags: u32,
    address: *const c_void,
}

type Fields = [[u8; abi::UTS_WIDTH]; abi::UTS_COUNT];

extern "C" {
    fn uname(fields: *mut Fields) -> i32;
    // gethostname(3) on macOS and FreeBSD, sethostname(2) on Linux.
    #[cfg(target_os = "linux")]
    fn sethostname(name: *const u8, len: usize) -> i32;
    #[cfg(not(target_os = "linux"))]
    fn sethostname(name: *const u8, len: i32) -> i32;
    fn getaddrinfo(
        name: *const c_char,
        service: *const c_char,
        hints: *const Address,
        head: *mut *mut Address,
    ) -> i32;
    fn freeaddrinfo(head: *mut Address);
    fn getifaddrs(head: *mut *mut Interface) -> i32;
    fn freeifaddrs(head: *mut Interface);
    fn getnameinfo(
        addr: *const c_void,
        len: u32,
        host: *mut u8,
        size: u32,
        service: *mut c_char,
        capacity: u32,
        flags: i32,
    ) -> i32;
}

pub fn system_fields() -> io::Result<[OsString; 6]> {
    let mut fields = [[0; abi::UTS_WIDTH]; abi::UTS_COUNT];
    // SAFETY: uname(2) writes one utsname to the exclusive array, whose size
    // system_names checks. Std does not report the system's names.
    checked(unsafe { uname(&mut fields) })?;
    let mut result: [OsString; 6] = Default::default();
    for (dest, field) in result.iter_mut().zip(fields) {
        let value = CStr::from_bytes_until_nul(&field).map_err(|_| io::ErrorKind::InvalidData)?;
        *dest = OsString::from_vec(value.to_bytes().to_vec());
    }
    #[cfg(target_os = "freebsd")]
    for (index, name) in [(1, c"kern.hostname"), (3, c"kern.version")] {
        // The exported uname(3) truncates these to 31 bytes. sysctl(3)
        // returns the full strings checked by system_names against uname(1).
        if result[index].len() == abi::UTS_WIDTH - 1 {
            extern "C" {
                fn sysctlbyname(
                    name: *const c_char,
                    out: *mut u8,
                    len: *mut usize,
                    new: *const u8,
                    size: usize,
                ) -> i32;
            }
            let mut bytes = vec![0; 4096];
            let mut len = bytes.len();
            // SAFETY: sysctlbyname(3) reads the terminated name and writes at
            // most len bytes, the length of the private buffer, and then len. A
            // null new value makes the call a read. Std has no sysctl.
            checked(unsafe {
                sysctlbyname(name.as_ptr(), bytes.as_mut_ptr(), &mut len, ptr::null(), 0)
            })?;
            bytes.truncate(len);
            if bytes.pop() != Some(0) {
                return Err(io::ErrorKind::InvalidData.into());
            }
            if index == 3 && bytes.last() == Some(&b'\n') {
                bytes.pop();
            }
            result[index] = OsString::from_vec(bytes);
        }
    }
    Ok(result)
}

pub fn set_hostname(name: &[u8]) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    let len = name.len();
    #[cfg(not(target_os = "linux"))]
    let len = name
        .len()
        .try_into()
        .map_err(|_| io::ErrorKind::InvalidInput)?;
    // SAFETY: sethostname(2) only reads len bytes, the length of the live
    // slice. Std cannot set the host name.
    checked(unsafe { sethostname(name.as_ptr(), len) })
}

/// A list from a successful getaddrinfo(3), so not null.
struct Answers(*mut Address);
impl Answers {
    fn iter(&self) -> impl Iterator<Item = &Address> {
        let mut next = self.0.cast_const();
        std::iter::from_fn(move || {
            // SAFETY: each pointer is null or a node of the list, which self
            // keeps live and unmodified. Std's resolver hides the canonical
            // name and rejects names that are not UTF-8.
            let entry = unsafe { next.as_ref() }?;
            next = entry.next;
            Some(entry)
        })
    }
}
impl Drop for Answers {
    fn drop(&mut self) {
        // SAFETY: self owns the list, and iter's borrows have ended. Std
        // cannot free it.
        unsafe { freeaddrinfo(self.0) }
    }
}

fn answers(query: &CStr) -> io::Result<Answers> {
    let hints = Address {
        flags: abi::AI_CANONNAME,
        ..Address::default()
    };
    let mut head = ptr::null_mut();
    // SAFETY: getaddrinfo(3) reads the terminated name and the hints, accepts
    // a null service, and writes one pointer to head. Std's resolver hides
    // the canonical name and rejects names that are not UTF-8.
    let rc = unsafe { getaddrinfo(query.as_ptr(), ptr::null(), &hints, &mut head) };
    if rc != 0 || head.is_null() {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(Answers(head))
}

/// # Safety
/// `socket` must point to a socket address of `len` bytes.
unsafe fn numeric(socket: *const c_void, len: u32) -> io::Result<IpAddr> {
    let mut buf = [0u8; 256];
    // SAFETY: the caller vouches for the address. getnameinfo(3) writes at most
    // buf.len() bytes to the private buffer, and a null service of no capacity
    // is skipped. Std cannot decode a native socket address.
    let rc = unsafe {
        getnameinfo(
            socket,
            len,
            buf.as_mut_ptr(),
            buf.len() as u32,
            ptr::null_mut(),
            0,
            abi::NI_NUMERICHOST,
        )
    };
    if rc != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    CStr::from_bytes_until_nul(&buf)
        .ok()
        .and_then(|s| s.to_str().ok())
        .and_then(|s| s.split('%').next()?.parse().ok())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// A list from a successful getifaddrs(3), null when empty.
struct Interfaces(*mut Interface);
impl Interfaces {
    fn iter(&self) -> impl Iterator<Item = &Interface> {
        let mut next = self.0.cast_const();
        std::iter::from_fn(move || {
            // SAFETY: each pointer is null or a node of the list, which self
            // keeps live and unmodified. Std does not list interfaces.
            let entry = unsafe { next.as_ref() }?;
            next = entry.next;
            Some(entry)
        })
    }
}
impl Drop for Interfaces {
    fn drop(&mut self) {
        // SAFETY: self owns the list, and iter's borrows have ended. Std
        // cannot free it.
        unsafe { freeifaddrs(self.0) }
    }
}

/// The two bytes that identify a socket address's family. Linux, macOS, and
/// FreeBSD start an address with them.
///
/// # Safety
/// `socket` must point to a live socket address.
unsafe fn family(socket: *const c_void) -> [u8; 2] {
    // SAFETY: the caller vouches for the address, which is longer than two
    // bytes, and a byte array needs no alignment. Std cannot decode a native
    // socket address.
    unsafe { socket.cast::<[u8; 2]>().read() }
}

/// The configured addresses in the host's order, without the loopback
/// interface and IPv6 link-local addresses (hostname(1), -I).
pub fn interface_addresses() -> io::Result<Vec<IpAddr>> {
    // Take each family and length from the resolver's own records instead of
    // declaring family numbers.
    let mut families = Vec::new();
    for literal in [c"127.0.0.1", c"::1"] {
        let found = answers(literal)?;
        let entry = found.iter().next().ok_or(io::ErrorKind::NotFound)?;
        // SAFETY: a getaddrinfo(3) node has a socket address, live while found
        // is. Std cannot decode a native socket address.
        families.push((unsafe { family(entry.socket) }, entry.len));
    }
    let mut head = ptr::null_mut();
    // SAFETY: getifaddrs(3) writes one pointer to head. Std does not list
    // interfaces.
    checked(unsafe { getifaddrs(&mut head) })?;
    let list = Interfaces(head);
    let mut found = Vec::new();
    for entry in list.iter().filter(|entry| !entry.address.is_null()) {
        // SAFETY: a non-null address is a socket address, live while list is.
        // Std cannot decode a native socket address.
        let kind = unsafe { family(entry.address) };
        let Some(&(_, len)) = families.iter().find(|f| f.0 == kind) else {
            continue;
        };
        // SAFETY: the address is live while list is, and an address of this
        // family has the length the resolver gave. Std cannot decode a
        // native socket address.
        let address = unsafe { numeric(entry.address, len) }?;
        if listed(entry.flags, &address) {
            found.push(address);
        }
    }
    Ok(found)
}

/// A loopback interface can carry addresses outside 127/8, so ask its flag.
fn listed(flags: u32, address: &IpAddr) -> bool {
    flags & (abi::IFF_UP | abi::IFF_LOOPBACK) == abi::IFF_UP
        && !matches!(address, IpAddr::V6(v6) if v6.is_unicast_link_local())
}

#[test]
fn loopback_interfaces_are_not_listed() {
    let address = IpAddr::from([192, 0, 2, 7]);
    assert!(listed(0x1, &address));
    assert!(!listed(0, &address));
    assert!(!listed(0x1 | abi::IFF_LOOPBACK, &address));
    assert!(!listed(0x1, &"fe80::1".parse().unwrap()));
}

/// std's ToSocketAddrs requires UTF-8 and omits the canonical name.
pub fn resolve_host(name: &[u8]) -> io::Result<(Vec<u8>, Vec<IpAddr>)> {
    let answers = answers(&CString::new(name)?)?;
    let mut canonical = name.to_vec();
    let mut addresses = Vec::new();
    for (index, entry) in answers.iter().enumerate() {
        if index == 0 && !entry.canonical.is_null() {
            // SAFETY: a canonical name is a terminated string, live while
            // answers is. Core reads a C string behind a pointer only
            // through this call.
            canonical = unsafe { CStr::from_ptr(entry.canonical) }
                .to_bytes()
                .to_vec();
        }
        // SAFETY: a getaddrinfo(3) node has a socket address of the length it
        // records, live while answers is. Std cannot decode a native socket
        // address.
        let address = unsafe { numeric(entry.socket, entry.len) }?;
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    Ok((canonical, addresses))
}
