//! What setpriv(1), unshare(1), and nsenter(1) share: users, groups, and
//! signals given by name or number, and the report of a program that did not
//! start.
#![forbid(unsafe_code)]
use bu_intarg::{decimal, Bad};
use bu_sys::{shell::Environment, signal};
use std::{
    ffi::{OsStr, OsString},
    io,
    os::unix::{ffi::OsStrExt, process::ExitStatusExt},
    path::Path,
    process::ExitStatus,
};

/// The largest user or group ID. The number after it, -1 in 32 bits, tells
/// the kernel to leave an ID as it is.
pub const LAST_ID: i64 = u32::MAX as i64 - 1;

/// A passwd(5) entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct User {
    pub name: OsString,
    pub uid: u32,
    pub gid: u32,
    pub home: OsString,
    pub shell: OsString,
}

/// The accounts a command looks names up in.
pub trait Accounts {
    fn user(&self, name: &OsStr) -> Option<User>;
    fn user_by_id(&self, uid: u32) -> Option<User>;
    fn group(&self, name: &OsStr) -> Option<u32>;
    /// The user's own group and every group that lists the user.
    fn groups(&self, user: &User) -> io::Result<Vec<u32>>;
}

/// A user by name, or by number when no user has that name.
pub fn uid(accounts: &(impl Accounts + ?Sized), text: &OsStr) -> Result<u32, Bad> {
    accounts.user(text).map_or_else(|| id(text), |user| Ok(user.uid))
}

/// A group by name, or by number when no group has that name.
pub fn gid(accounts: &(impl Accounts + ?Sized), text: &OsStr) -> Result<u32, Bad> {
    accounts.group(text).map_or_else(|| id(text), Ok)
}

/// A user or group ID.
pub fn id(text: &OsStr) -> Result<u32, Bad> {
    decimal(text, 0, LAST_ID).map(|id| id as u32)
}

/// The accounts of the running system.
pub struct System;

// The hosts ask their C library, which may know accounts that no file lists.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
mod database {
    use super::*;
    use bu_sys::identity::{self, Account};

    fn entry(account: Account) -> User {
        User { name: account.name, uid: account.uid, gid: account.gid, home: account.home, shell: account.shell.into() }
    }
    impl Accounts for System {
        fn user(&self, name: &OsStr) -> Option<User> {
            identity::user_by_name(name.as_bytes()).map(entry)
        }
        fn user_by_id(&self, uid: u32) -> Option<User> {
            identity::user_by_uid(uid).map(entry)
        }
        fn group(&self, name: &OsStr) -> Option<u32> {
            identity::group_id(name.as_bytes())
        }
        fn groups(&self, user: &User) -> io::Result<Vec<u32>> {
            let account = identity::user_by_uid(user.uid).ok_or(io::ErrorKind::NotFound)?;
            account.group_list()
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
mod database {
    use super::*;
    use bu_sys::identity::parse::{Group, Passwd};

    fn find(matches: impl Fn(&Passwd) -> bool) -> Option<User> {
        let text = std::fs::read("/etc/passwd").ok()?;
        let entry = text.split(|&b| b == b'\n').filter_map(Passwd::parse).find(matches)?;
        let field = |index: usize| OsStr::from_bytes(entry.fields[index]).to_owned();
        Some(User { name: field(0), uid: entry.uid, gid: entry.gid, home: field(5), shell: field(6) })
    }
    impl Accounts for System {
        fn user(&self, name: &OsStr) -> Option<User> {
            find(|entry| entry.fields[0] == name.as_bytes())
        }
        fn user_by_id(&self, uid: u32) -> Option<User> {
            find(|entry| entry.uid == uid)
        }
        fn group(&self, name: &OsStr) -> Option<u32> {
            let text = std::fs::read("/etc/group").ok()?;
            let mut groups = text.split(|&b| b == b'\n').filter_map(Group::parse);
            groups.find(|group| group.fields[0] == name.as_bytes()).map(|group| group.gid)
        }
        fn groups(&self, user: &User) -> io::Result<Vec<u32>> {
            let text = std::fs::read("/etc/group")?;
            let lists = |group: &Group| group.fields[3].split(|&b| b == b',').any(|name| name == user.name.as_bytes());
            let mut ids = vec![user.gid];
            for group in text.split(|&b| b == b'\n').filter_map(Group::parse).filter(lists) {
                if !ids.contains(&group.gid) {
                    ids.push(group.gid);
                }
            }
            Ok(ids)
        }
    }
}

/// Second names of signals: signal(7).
const ALIASES: [(&str, &str); 3] = [("IOT", "ABRT"), ("CLD", "CHLD"), ("POLL", "IO")];
/// Enough for the named signals of every system.
const NAMED: std::ops::Range<i32> = 1..32;

/// A signal by name, in any case and with or without `SIG`, or a real-time
/// signal as `RTMIN+N` or `RTMAX-N`. A number is not a name.
pub fn signal_number(text: &OsStr) -> Option<i32> {
    let text = text.to_str()?.to_ascii_uppercase();
    let name = text.strip_prefix("SIG").unwrap_or(&text);
    let name = ALIASES.iter().find(|(alias, _)| *alias == name).map_or(name, |(_, name)| name);
    real_time(name).or_else(|| NAMED.into_iter().find(|&number| signal_name(number) == Some(name)))
}

#[cfg(any(target_os = "linux", target_os = "breenix"))]
fn real_time(name: &str) -> Option<i32> {
    let range = signal::real_time();
    let offset = |text: &str| decimal(OsStr::new(text), 0, range.end().abs_diff(*range.start()).into()).ok();
    if let Some(up) = name.strip_prefix("RTMIN+") {
        return offset(up).map(|up| range.start() + up as i32);
    }
    name.strip_prefix("RTMAX-").and_then(offset).map(|down| range.end() - down as i32)
}
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
fn real_time(_: &str) -> Option<i32> {
    None
}

/// A signal's name without `SIG`, if it has one.
pub fn signal_name(number: i32) -> Option<&'static str> {
    if !NAMED.contains(&number) {
        return None;
    }
    let name = signal::signame(number);
    // The name of a number that has none is UNKNOWN, with or without SIG.
    name.strip_prefix("SIG").filter(|name| *name != "UNKNOWN")
}

/// The report and the exit status when a program does not start: 127 if it is
/// not there, and 126 if it cannot run.
pub fn not_run(program: &OsStr, error: &io::Error) -> (String, u8) {
    let status = if error.kind() == io::ErrorKind::NotFound { bu_diag::NOT_FOUND } else { bu_diag::CANNOT_EXECUTE };
    (format!("failed to execute {}: {}", program.to_string_lossy(), bu_diag::file_error(error)), status)
}

/// Replace the process with a login shell, whose name starts with `-`. This
/// returns only on failure.
pub fn exec_shell(path: &OsStr, environment: &Environment) -> io::Error {
    let mut name = OsString::from("-");
    name.push(Path::new(path).file_name().unwrap_or(path));
    environment.exec_first(&[path.as_bytes().to_vec()], &[&name])
}

/// Let the next program have every capability that is permitted now, even if
/// its user is not root. The error names the call that failed.
pub fn keep_capabilities() -> Result<(), (&'static str, io::Error)> {
    use bu_sys::privilege::*;
    let sets = capabilities().map_err(|e| ("capget failed", e))?;
    // Only an inheritable capability can be ambient: capabilities(7).
    let wanted = Capabilities { effective: sets.permitted, inheritable: sets.permitted, ..sets };
    set_capabilities(wanted).map_err(|e| ("capset failed", e))?;
    let mut held = (0..64).filter(|bit| sets.permitted & 1 << bit != 0);
    held.try_for_each(|bit| set_ambient(bit, true)).map_err(|e| ("prctl(PR_CAP_AMBIENT) failed", e))
}

/// Whether the kernel runs SELinux, which only Linux has. An error means that
/// this is not known.
pub fn selinux() -> io::Result<bool> {
    if !cfg!(target_os = "linux") {
        return Ok(false);
    }
    selinux_in(Path::new("/proc/filesystems"))
}

/// The kernel lists the filesystem types that it has, and SELinux's among them,
/// in every mount namespace: proc(5). Whether that filesystem is mounted at
/// /sys/fs/selinux depends on the namespace, so its absence there tells nothing.
fn selinux_in(filesystems: &Path) -> io::Result<bool> {
    let types = std::fs::read(filesystems)?;
    Ok(types.split(|b| b.is_ascii_whitespace()).any(|word| word == b"selinuxfs"))
}

/// Set the SELinux context for the next execve(2): proc(5).
pub fn set_label(label: &[u8]) -> io::Result<()> {
    std::fs::write("/proc/self/attr/exec", label)
}

/// Wait for a child to end.
pub fn wait(pid: i32) -> io::Result<ExitStatus> {
    loop {
        match bu_sys::shell::wait(pid, true, false) {
            Ok(Some((_, status))) => return Ok(status),
            Ok(None) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Wait for a child to end. When it stops, stop too, and let it go on when
/// this process does.
pub fn follow(pid: i32) -> io::Result<ExitStatus> {
    loop {
        match bu_sys::shell::wait(pid, true, true) {
            Ok(Some((_, status))) if status.stopped_signal().is_some() => {
                signal::kill(std::process::id() as i32, signal::SIGSTOP)?;
                signal::kill(pid, signal::SIGCONT)?;
            }
            Ok(Some((_, status))) if status.code().is_some() || status.signal().is_some() => return Ok(status),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// End as a child ended: by the same signal, or with the same status. This
/// returns the exit status to use.
pub fn end_as(status: ExitStatus) -> u8 {
    if let Some(number) = status.signal() {
        let _ = signal::sigaction(number, Some(&signal::Sigaction::default_action()), None);
        let _ = bu_sys::SignalSet::default().restore();
        let _ = signal::kill(std::process::id() as i32, number);
        return 128 + number as u8;
    }
    status.code().unwrap_or(1) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signals_have_names_in_any_case_and_no_numbers() {
        let number = |text: &str| signal_number(OsStr::new(text));
        for name in ["TERM", "term", "SIGTERM", "sigterm"] {
            assert_eq!(number(name), Some(15), "{name}");
        }
        assert_eq!(number("IOT"), number("ABRT"));
        assert_eq!(number("CLD"), number("CHLD"));
        assert_eq!(number("POLL"), number("IO"));
        for name in ["", "SIG", "9", "0", "BOGUS", "UNKNOWN", "TERMx", "RTMIN", "RTMAX", "RTMIN+99"] {
            assert_eq!(number(name), None, "{name}");
        }
        #[cfg(target_os = "linux")]
        assert_eq!((number("RTMIN+1"), number("rtmax-1")), (Some(signal::real_time().start() + 1), Some(63)));
    }

    #[test]
    fn a_name_comes_before_a_number() {
        struct Fake;
        impl Accounts for Fake {
            fn user(&self, name: &OsStr) -> Option<User> {
                (name == "7").then(|| User { uid: 70, ..User::default() })
            }
            fn user_by_id(&self, _: u32) -> Option<User> {
                None
            }
            fn group(&self, _: &OsStr) -> Option<u32> {
                None
            }
            fn groups(&self, _: &User) -> io::Result<Vec<u32>> {
                Ok(Vec::new())
            }
        }
        assert_eq!(uid(&Fake, OsStr::new("7")), Ok(70));
        assert_eq!(gid(&Fake, OsStr::new("7")), Ok(7));
        assert_eq!(gid(&Fake, OsStr::new("4294967294")), Ok(u32::MAX - 1));
        // These would leave the ID as it is, and the program would run as root.
        assert_eq!(gid(&Fake, OsStr::new("4294967295")), Err(Bad::Range));
        assert_eq!(uid(&Fake, OsStr::new("-1")), Err(Bad::Range));
        assert_eq!(uid(&Fake, OsStr::new("5x")), Err(Bad::Invalid));
    }

    /// A mount namespace can lack SELinux's filesystem while the kernel runs
    /// SELinux, and can lack /proc too.
    #[test]
    fn selinux_is_known_from_the_kernels_filesystem_types() {
        let path = std::env::temp_dir().join(format!("bu-privilege-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        assert_eq!(selinux_in(&path).map_err(|e| e.kind()), Err(io::ErrorKind::NotFound));
        for (types, expected) in [
            ("nodev\tsysfs\nnodev\tselinuxfs\n\text4\n", true),
            ("nodev\tsysfs\n\text4\n", false),
            ("nodev\tnotselinuxfs\n", false),
        ] {
            std::fs::write(&path, types).unwrap();
            assert_eq!(selinux_in(&path).unwrap(), expected, "{types}");
        }
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn root_is_a_user_of_every_system() {
        let root = System.user(OsStr::new("root")).unwrap();
        assert_eq!((root.uid, System.user_by_id(0).unwrap()), (0, root.clone()));
        assert!(System.groups(&root).unwrap().contains(&root.gid));
    }
}
