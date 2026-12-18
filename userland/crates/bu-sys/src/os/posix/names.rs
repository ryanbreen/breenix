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
    name: *const c_char,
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
    // SAFETY: writable native utsname, checked against uname(1) in system_names.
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
            // SAFETY: counted writable storage and a null new-value pointer.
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
    // SAFETY: the host reads the counted bytes during the call.
    checked(unsafe { sethostname(name.as_ptr(), len) })
}

struct Answers(*mut Address);
impl Drop for Answers {
    fn drop(&mut self) {
        // SAFETY: only the original successful result owns the list.
        unsafe { freeaddrinfo(self.0) }
    }
}

fn answers(query: &CStr) -> io::Result<Answers> {
    let hints = Address {
        flags: abi::AI_CANONNAME,
        ..Address::default()
    };
    let mut head = ptr::null_mut();
    // SAFETY: terminated node, initialized hints, and a writable result slot.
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
    // SAFETY: the caller vouches for the address. Only request numeric host
    // output in the live buffer.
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

struct Interfaces(*mut Interface);
impl Drop for Interfaces {
    fn drop(&mut self) {
        // SAFETY: only the original successful result owns the list.
        unsafe { freeifaddrs(self.0) }
    }
}

/// The configured addresses in the host's order, without the loopback
/// interface and IPv6 link-local addresses (hostname(1), -I).
pub fn interface_addresses() -> io::Result<Vec<IpAddr>> {
    // Linux, macOS, and FreeBSD start a socket address with two bytes that
    // identify its family. Take them and the length from the resolver's own
    // records instead of declaring family numbers.
    // SAFETY: a socket address is longer than two bytes.
    let header = |socket: *const c_void| unsafe { socket.cast::<[u8; 2]>().read() };
    let mut families = Vec::new();
    for literal in [c"127.0.0.1", c"::1"] {
        let found = answers(literal)?;
        // SAFETY: answers returns a nonempty list that outlives this borrow.
        let entry = unsafe { &*found.0 };
        families.push((header(entry.socket), entry.len));
    }
    let mut head = ptr::null_mut();
    // SAFETY: a writable result slot.
    checked(unsafe { getifaddrs(&mut head) })?;
    let list = Interfaces(head);
    let mut current = list.0.cast_const();
    let mut found = Vec::new();
    // SAFETY: the list, its names, and its addresses are borrowed until list
    // drops. No native pointers escape.
    while let Some(entry) = unsafe { current.as_ref() } {
        current = entry.next;
        if entry.address.is_null() {
            continue;
        }
        let Some(&(_, len)) = families.iter().find(|f| f.0 == header(entry.address)) else {
            continue;
        };
        // SAFETY: the family fixes the length, and the name is terminated.
        let (name, address) = unsafe {
            let name = CStr::from_ptr(entry.name).to_bytes().to_vec();
            (name, numeric(entry.address, len)?)
        };
        found.push((name, address));
    }
    // A loopback interface can carry other addresses too.
    let loopback: Vec<_> = found
        .iter()
        .filter(|(_, address)| address.is_loopback())
        .map(|(name, _)| name.clone())
        .collect();
    Ok(found
        .into_iter()
        .filter(|(name, address)| {
            !loopback.contains(name)
                && !matches!(address, IpAddr::V6(v6) if v6.is_unicast_link_local())
        })
        .map(|(_, address)| address)
        .collect())
}

/// std's ToSocketAddrs requires UTF-8 and omits the canonical name.
pub fn resolve_host(name: &[u8]) -> io::Result<(Vec<u8>, Vec<IpAddr>)> {
    let answers = answers(&CString::new(name)?)?;
    let mut current = answers.0.cast_const();
    let mut canonical = name.to_vec();
    let mut addresses = Vec::new();
    // SAFETY: the list, its optional name, and each socket address are
    // borrowed until answers drops. No native pointers escape.
    while let Some(entry) = unsafe { current.as_ref() } {
        if current == answers.0 && !entry.canonical.is_null() {
            // SAFETY: AI_CANONNAME returns a terminated string when present.
            canonical = unsafe { CStr::from_ptr(entry.canonical) }
                .to_bytes()
                .to_vec();
        }
        // SAFETY: borrow this node's address with its own length.
        let address = unsafe { numeric(entry.socket, entry.len) }?;
        if !addresses.contains(&address) {
            addresses.push(address);
        }
        current = entry.next;
    }
    Ok((canonical, addresses))
}
