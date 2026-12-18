//! POSIX account queries return owned bytes before releasing the lookup buffer.
pub mod parse;

use super::{abi, checked};
use std::{
    ffi::{c_char, CStr, CString, OsString},
    io,
    os::unix::ffi::OsStringExt,
    ptr,
};

// getpwnam(3) and getpwent(3), LP64. accounts checks the UID, name, and
// home directory. memberships checks the GID and reverse lookup.
#[repr(C)]
#[derive(Default)]
struct Passwd {
    name: *const c_char,
    password: *const c_char,
    uid: u32,
    gid: u32,
    #[cfg(not(target_os = "linux"))]
    change: i64,
    #[cfg(not(target_os = "linux"))]
    class: *const c_char,
    gecos: *const c_char,
    home: *const c_char,
    shell: *const c_char,
    #[cfg(not(target_os = "linux"))]
    expire: i64,
    #[cfg(not(target_os = "linux"))]
    fields: i32,
}

// getgrnam(3) and getgrent(3), LP64. accounts and memberships check
// the name and numeric ID in both directions.
#[repr(C)]
#[derive(Default)]
struct Group {
    name: *const c_char,
    password: *const c_char,
    gid: u32,
    members: *const *const c_char,
}

extern "C" {
    fn getpwuid_r(
        uid: u32,
        entry: *mut Passwd,
        buf: *mut u8,
        len: usize,
        result: *mut *mut Passwd,
    ) -> i32;
    fn getpwnam_r(
        name: *const c_char,
        entry: *mut Passwd,
        buf: *mut u8,
        len: usize,
        result: *mut *mut Passwd,
    ) -> i32;
    fn getgrgid_r(
        gid: u32,
        entry: *mut Group,
        buf: *mut u8,
        len: usize,
        result: *mut *mut Group,
    ) -> i32;
    fn getgrnam_r(
        name: *const c_char,
        entry: *mut Group,
        buf: *mut u8,
        len: usize,
        result: *mut *mut Group,
    ) -> i32;
    // getgrouplist(3), memberships. Darwin spells the 32-bit group slots int.
    fn getgrouplist(name: *const c_char, base: u32, groups: *mut u32, count: *mut i32) -> i32;
    // macOS getgroups(2), _DARWIN_UNLIMITED_GETGROUPS. Like id -G, read
    // the default memberships, which can exceed the process credential limit.
    #[cfg_attr(target_os = "macos", link_name = "getgroups$DARWIN_EXTSN")]
    fn getgroups(count: i32, groups: *mut u32) -> i32;
    fn ttyname_r(fd: i32, buf: *mut u8, len: usize) -> i32;
}

#[derive(Debug, Clone)]
pub struct Account {
    pub name: OsString,
    pub uid: u32,
    pub gid: u32,
    pub gecos: OsString,
    pub home: OsString,
    pub shell: std::path::PathBuf,
    pub groups: Vec<u32>,
}

// The database can have long member lists. Size the scratch space on
// ERANGE, keeping pointers into it live until the record has been copied.
fn lookup<T: Default, U>(
    read: impl Fn(&mut T, &mut [u8], &mut *mut T) -> i32,
    copy: impl FnOnce(&T) -> U,
) -> Option<U> {
    let mut buf = vec![0; 1024];
    loop {
        let mut entry = T::default();
        let mut found = ptr::null_mut();
        let code = read(&mut entry, &mut buf, &mut found);
        if code != abi::ERANGE {
            return (code == 0 && !found.is_null()).then(|| copy(&entry));
        }
        let size = buf.len();
        buf.try_reserve_exact(size).ok()?;
        buf.resize(size * 2, 0);
    }
}

/// Copy one string field, where null means empty.
///
/// # Safety
/// `value` must be null or point to a NUL-terminated string that stays live
/// and unchanged during the call.
unsafe fn field(value: *const c_char) -> OsString {
    if value.is_null() {
        return OsString::new();
    }
    // SAFETY: the caller vouches for a non-null pointer. Core reads a C string
    // behind a pointer only through this call.
    OsString::from_vec(unsafe { CStr::from_ptr(value) }.to_bytes().to_vec())
}

pub fn user_by_uid(uid: u32) -> Option<Account> {
    user(None, uid)
}
pub fn user_by_name(name: &[u8]) -> Option<Account> {
    user(Some(CString::new(name).ok()?), 0)
}
fn user(name: Option<CString>, uid: u32) -> Option<Account> {
    lookup(
        // SAFETY: the call reads the terminated name and writes only to the
        // entry, the result slot, and buf.len() bytes of buf, which are
        // exclusive borrows. Std has no account lookup.
        |entry, buf, result| unsafe {
            match &name {
                Some(n) => getpwnam_r(n.as_ptr(), entry, buf.as_mut_ptr(), buf.len(), result),
                None => getpwuid_r(uid, entry, buf.as_mut_ptr(), buf.len(), result),
            }
        },
        // SAFETY: lookup calls this only after success, while buf, which holds
        // the terminated strings, is still live. Std has no account lookup.
        |p| unsafe {
            Account {
                name: field(p.name),
                uid: p.uid,
                gid: p.gid,
                gecos: field(p.gecos),
                home: field(p.home),
                shell: field(p.shell).into(),
                groups: Vec::new(),
            }
        },
    )
}

pub fn owner_name(uid: u32) -> Option<OsString> {
    Some(user_by_uid(uid)?.name)
}
pub fn group_name(gid: u32) -> Option<OsString> {
    lookup(
        // SAFETY: the call writes only to the entry, the result slot, and
        // buf.len() bytes of buf, which are exclusive borrows. Std has no
        // account lookup.
        |entry, buf, result| unsafe { getgrgid_r(gid, entry, buf.as_mut_ptr(), buf.len(), result) },
        // SAFETY: lookup calls this only after success, while buf, which holds
        // the terminated name, is still live. Std has no account lookup.
        |g| unsafe { field(g.name) },
    )
}
pub fn group_id(name: &[u8]) -> Option<u32> {
    let name = CString::new(name).ok()?;
    lookup(
        // SAFETY: the call reads the terminated name and writes only to the
        // entry, the result slot, and buf.len() bytes of buf, which are
        // exclusive borrows. Std has no account lookup.
        |entry, buf, result| unsafe {
            getgrnam_r(name.as_ptr(), entry, buf.as_mut_ptr(), buf.len(), result)
        },
        |g| g.gid,
    )
}

impl Account {
    pub fn group_list(&self) -> io::Result<Vec<u32>> {
        let name = CString::new(self.name.as_encoded_bytes())?;
        let mut ids = vec![0; 128];
        loop {
            let mut n = ids.len() as i32;
            // SAFETY: getgrouplist(3) reads the terminated name and writes at
            // most n IDs, the length of ids, and then n itself. Std has no
            // account lookup.
            let rc = unsafe { getgrouplist(name.as_ptr(), self.gid, ids.as_mut_ptr(), &mut n) };
            if rc >= 0 {
                ids.truncate(n as usize);
                return Ok(ids);
            }
            if n <= ids.len() as i32 {
                return Err(io::Error::other("cannot determine group list"));
            }
            ids.resize(n as usize, 0);
        }
    }
}

/// Limit automatic memberships only. Explicit lists must reach setgroups intact.
#[cfg(target_os = "macos")]
pub fn limit_credential_groups(mut groups: Vec<u32>) -> io::Result<Vec<u32>> {
    // setgroups(2) rejects more than NGROUPS_MAX entries even when
    // getgrouplist returns more. The key is NGROUPS_MAX in os/config.rs.
    let limit = crate::configuration::system(3)?
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(io::ErrorKind::Unsupported)?;
    groups.truncate(limit);
    Ok(groups)
}

#[cfg(target_os = "macos")]
#[test]
fn credential_group_limit() {
    let output = std::process::Command::new("/usr/bin/getconf")
        .arg("NGROUPS_MAX")
        .output()
        .unwrap();
    assert!(output.status.success());
    let limit: u32 = std::str::from_utf8(&output.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let groups = (0..=limit).collect();
    assert_eq!(
        limit_credential_groups(groups).unwrap(),
        (0..limit).collect::<Vec<_>>()
    );
}

pub mod session {
    use super::*;
    use std::{fs, os::unix::fs::MetadataExt, path::Path};

    pub fn real_uid() -> u32 {
        crate::user_ids().0
    }

    pub fn account_by_uid(root: &Path, uid: u32) -> Option<Account> {
        if root != Path::new("/") {
            return None;
        }
        let mut account = user_by_uid(uid)?;
        account.groups = account.group_list().ok()?;
        Some(account)
    }

    pub fn terminal_name(fd: i32) -> Option<OsString> {
        let mut buf = [0; 4096];
        // SAFETY: ttyname_r(3) checks fd and writes at most buf.len() bytes to
        // that private buffer. Std does not name terminals.
        if unsafe { ttyname_r(fd, buf.as_mut_ptr(), buf.len()) } != 0 {
            return None;
        }
        let path = CStr::from_bytes_until_nul(&buf).ok()?.to_bytes();
        Some(OsString::from_vec(path.strip_prefix(b"/dev/")?.to_vec()))
    }

    pub fn terminal_owner(fd: i32) -> Option<u32> {
        Some(
            fs::metadata(Path::new("/dev").join(terminal_name(fd)?))
                .ok()?
                .uid(),
        )
    }

    pub fn groups() -> io::Result<Vec<u32>> {
        // SAFETY: given a count of 0, getgroups(2) leaves the list alone and
        // returns the number of groups. Std does not report them.
        let count = unsafe { getgroups(0, ptr::null_mut()) };
        checked(count)?;
        let mut list = vec![0; count as usize];
        if count > 0 {
            // SAFETY: getgroups(2) writes at most count IDs, the length of
            // the private list. Std does not report them.
            let used = unsafe { getgroups(count, list.as_mut_ptr()) };
            checked(used)?;
            list.truncate(used as usize);
        }
        Ok(list)
    }
}
#[test]
fn short_account_buffers() {
    let mut user = Passwd::default();
    let mut group = Group::default();
    let mut byte = 0;
    // SAFETY: each call writes only to its record, its result slot, and one
    // byte, which are separate locals. Std has no account lookup.
    unsafe {
        assert_eq!(
            getpwuid_r(
                session::real_uid(),
                &mut user,
                &mut byte,
                1,
                &mut ptr::null_mut()
            ),
            abi::ERANGE
        );
        assert_eq!(
            getgrgid_r(
                crate::real_gid(),
                &mut group,
                &mut byte,
                1,
                &mut ptr::null_mut()
            ),
            abi::ERANGE
        );
    }
}
