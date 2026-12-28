//! The service, protocol, and network tables of <netdb.h> (POSIX.1-2024 XSH
//! endservent(), endprotoent(), endnetent(); services(5), protocols(5),
//! networks(5)): `name value alias...`, with a comment from `#` on. A line that
//! is not of that form is passed over.
//!
//! An entry is in the storage of its table, which the next call for the same
//! table overwrites. A search reads the file anew, and does not move the
//! position of the get...ent functions.

use core::ffi::CStr;
use core::ptr::null_mut;

use crate::pwd::{Database, Packer};

const AF_UNSPEC: i32 = 0;
const AF_INET: i32 = 2;
/// Room for the strings and the alias pointers of one entry.
const ENTRY: usize = 4096;

type Aliases = *mut *mut u8;

#[repr(C)]
pub struct ServEnt {
    name: *mut u8,
    aliases: Aliases,
    /// In network byte order.
    port: i32,
    proto: *mut u8,
}

#[repr(C)]
pub struct ProtoEnt {
    name: *mut u8,
    aliases: Aliases,
    proto: i32,
}

#[repr(C)]
pub struct NetEnt {
    name: *mut u8,
    aliases: Aliases,
    addrtype: i32,
    net: u32,
}

struct Table<E> {
    walk: Database,
    entry: Option<E>,
    text: [usize; ENTRY / size_of::<usize>()],
}

impl<E> Table<E> {
    const fn new() -> Self {
        Table { walk: Database::empty(), entry: None, text: [0; ENTRY / size_of::<usize>()] }
    }
}

trait Record: Sized + 'static {
    const PATH: &'static [u8];
    fn table() -> *mut Table<Self>;
    /// The entry of a line's name, value, and aliases. The strings that it
    /// needs beside those two are put into `strings`.
    unsafe fn new(name: *mut u8, value: &[u8], aliases: Aliases, strings: &mut Packer) -> Option<Self>;
    fn names(&self) -> (*mut u8, Aliases);
}

macro_rules! record {
    ($entry:ident, $path:literal, $new:expr) => {
        impl Record for $entry {
            const PATH: &'static [u8] = $path;
            fn table() -> *mut Table<Self> {
                static mut TABLE: Table<$entry> = Table::new();
                core::ptr::addr_of_mut!(TABLE)
            }
            unsafe fn new(name: *mut u8, value: &[u8], aliases: Aliases, strings: &mut Packer) -> Option<Self> {
                let new: unsafe fn(*mut u8, &[u8], Aliases, &mut Packer) -> Option<Self> = $new;
                new(name, value, aliases, strings)
            }
            fn names(&self) -> (*mut u8, Aliases) {
                (self.name, self.aliases)
            }
        }
    };
}

record!(ServEnt, b"/etc/services\0", |name, value, aliases, strings| {
    let slash = value.iter().position(|&b| b == b'/')?;
    let port = u16::try_from(number(&value[..slash])?).ok()?;
    let proto = strings.string(&value[slash + 1..])?;
    Some(ServEnt { name, aliases, port: i32::from(port.to_be()), proto })
});
record!(ProtoEnt, b"/etc/protocols\0", |name, value, aliases, _| {
    Some(ProtoEnt { name, aliases, proto: number(value)? as i32 })
});
record!(NetEnt, b"/etc/networks\0", |name, value, aliases, _| {
    Some(NetEnt { name, aliases, addrtype: AF_INET, net: network(value)? })
});

fn number(text: &[u8]) -> Option<u32> {
    core::str::from_utf8(text).ok()?.parse().ok().filter(|&n: &u32| n <= i32::MAX as u32)
}

/// A network in dotted notation, whose zeros at the end may be left out.
fn network(text: &[u8]) -> Option<u32> {
    let mut full = [0; 64];
    let mut len = text.len();
    full.get_mut(..len)?.copy_from_slice(text);
    for _ in text.iter().filter(|&&b| b == b'.').count()..3 {
        full.get_mut(len..len + 2)?.copy_from_slice(b".0");
        len += 2;
    }
    crate::inet::parse_inet_addr(&full[..len]).map(u32::from_be_bytes)
}

/// Put the entry of `line` into the table's storage.
unsafe fn store<E: Record>(line: &[u8]) -> Option<*mut E> {
    let end = line.iter().position(|&b| b == b'#').unwrap_or(line.len());
    let words = || line[..end].split(u8::is_ascii_whitespace).filter(|word| !word.is_empty());
    let (name, value) = (words().next()?, words().nth(1)?);
    let table = E::table();
    let mut strings = Packer::new(core::ptr::addr_of_mut!((*table).text).cast(), ENTRY);
    let aliases = strings.pointers(words().count() - 1)?;
    let mut last = aliases;
    for alias in words().skip(2) {
        *last = strings.string(alias)?;
        last = last.add(1);
    }
    *last = null_mut();
    let name = strings.string(name)?;
    let entry = E::new(name, value, aliases, &mut strings)?;
    Some((*core::ptr::addr_of_mut!((*table).entry)).insert(entry))
}

/// The next entry from `file` that `wanted` accepts.
unsafe fn search<E: Record>(file: &mut Database, wanted: impl Fn(&E) -> bool) -> *mut E {
    while let Some(line) = file.next_line() {
        if let Some(entry) = store::<E>(line) {
            if wanted(&*entry) {
                return entry;
            }
        }
    }
    null_mut()
}

unsafe fn find<E: Record>(wanted: impl Fn(&E) -> bool) -> *mut E {
    let Ok(mut file) = Database::open(E::PATH) else { return null_mut() };
    let entry = search(&mut file, wanted);
    file.close();
    entry
}

unsafe fn next<E: Record>() -> *mut E {
    let walk = &mut *core::ptr::addr_of_mut!((*E::table()).walk);
    if !walk.is_open() {
        let Ok(file) = Database::open(E::PATH) else { return null_mut() };
        *walk = file;
    }
    search(walk, |_| true)
}

/// The set...ent functions start again. Their argument, whether a search may
/// keep the file open, changes nothing here: a search has the file for itself.
unsafe fn rewind<E: Record>() {
    (*core::ptr::addr_of_mut!((*E::table()).walk)).rewind();
}

unsafe fn end<E: Record>() {
    (*core::ptr::addr_of_mut!((*E::table()).walk)).close();
}

unsafe fn bytes<'a>(text: *const u8) -> &'a [u8] {
    CStr::from_ptr(text.cast()).to_bytes()
}

/// Whether the entry's name, or one of its aliases, is `name`.
unsafe fn called<E: Record>(entry: &E, name: &[u8], same: fn(&[u8], &[u8]) -> bool) -> bool {
    let (official, mut alias) = entry.names();
    if same(bytes(official), name) {
        return true;
    }
    while !(*alias).is_null() {
        if same(bytes(*alias), name) {
            return true;
        }
        alias = alias.add(1);
    }
    false
}

fn exact(a: &[u8], b: &[u8]) -> bool {
    a == b
}

/// Whether the service is of the protocol `proto`, where null stands for each.
unsafe fn over(entry: &ServEnt, proto: *const u8) -> bool {
    proto.is_null() || bytes(entry.proto) == bytes(proto)
}

#[no_mangle]
pub unsafe extern "C" fn getservbyname(name: *const u8, proto: *const u8) -> *mut ServEnt {
    find(|entry: &ServEnt| over(entry, proto) && called(entry, bytes(name), exact))
}

#[no_mangle]
pub unsafe extern "C" fn getservbyport(port: i32, proto: *const u8) -> *mut ServEnt {
    find(|entry: &ServEnt| entry.port == port && over(entry, proto))
}

#[no_mangle]
pub unsafe extern "C" fn getservent() -> *mut ServEnt {
    next()
}

#[no_mangle]
pub unsafe extern "C" fn setservent(_stay_open: i32) {
    rewind::<ServEnt>();
}

#[no_mangle]
pub unsafe extern "C" fn endservent() {
    end::<ServEnt>();
}

#[no_mangle]
pub unsafe extern "C" fn getprotobyname(name: *const u8) -> *mut ProtoEnt {
    find(|entry: &ProtoEnt| called(entry, bytes(name), exact))
}

#[no_mangle]
pub unsafe extern "C" fn getprotobynumber(proto: i32) -> *mut ProtoEnt {
    find(|entry: &ProtoEnt| entry.proto == proto)
}

#[no_mangle]
pub unsafe extern "C" fn getprotoent() -> *mut ProtoEnt {
    next()
}

#[no_mangle]
pub unsafe extern "C" fn setprotoent(_stay_open: i32) {
    rewind::<ProtoEnt>();
}

#[no_mangle]
pub unsafe extern "C" fn endprotoent() {
    end::<ProtoEnt>();
}

#[no_mangle]
pub unsafe extern "C" fn getnetbyname(name: *const u8) -> *mut NetEnt {
    find(|entry: &NetEnt| called(entry, bytes(name), <[u8]>::eq_ignore_ascii_case))
}

#[no_mangle]
pub unsafe extern "C" fn getnetbyaddr(net: u32, family: i32) -> *mut NetEnt {
    if !matches!(family, AF_UNSPEC | AF_INET) {
        return null_mut();
    }
    find(|entry: &NetEnt| entry.net == net)
}

#[no_mangle]
pub unsafe extern "C" fn getnetent() -> *mut NetEnt {
    next()
}

#[no_mangle]
pub unsafe extern "C" fn setnetent(_stay_open: i32) {
    rewind::<NetEnt>();
}

#[no_mangle]
pub unsafe extern "C" fn endnetent() {
    end::<NetEnt>();
}
