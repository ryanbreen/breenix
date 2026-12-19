//! Host-only checks for the POSIX identity and name services.
#![cfg(not(target_os = "breenix"))]
use bu_sys::identity::session;
use std::{
    ffi::OsStr,
    fs,
    os::{fd::AsRawFd, unix::fs::MetadataExt},
    process::Command,
};

#[test]
fn accounts() {
    let uid = session::real_uid();
    let account = session::account_by_uid("/".as_ref(), uid).unwrap();
    assert_eq!(account.uid, uid);
    assert_eq!(OsStr::new(&account.home), std::env::var_os("HOME").unwrap());
    assert_eq!(bu_sys::owner_name(uid).unwrap(), OsStr::new(&account.name));
    assert!(!bu_sys::group_name(bu_sys::real_gid()).unwrap().is_empty());
}

#[test]
fn terminal_path() {
    let (_master, slave) = bu_sys::process::terminal_pair().unwrap();
    let fd = slave.as_raw_fd();
    let name = session::terminal_name(fd).unwrap();
    let path = std::path::Path::new("/dev").join(name);
    let metadata = slave.metadata().unwrap();
    assert_eq!(fs::metadata(path).unwrap().rdev(), metadata.rdev());
    assert_eq!(session::terminal_owner(fd), Some(metadata.uid()));
    assert!(session::terminal_name(fs::File::open("/dev/null").unwrap().as_raw_fd()).is_none());
}

#[test]
fn system_names() {
    let fields = bu_sys::system_fields().unwrap();
    for (index, flag) in ["-s", "-n", "-r", "-v", "-m"].iter().enumerate() {
        let result = Command::new("uname").arg(flag).output().unwrap();
        assert!(result.status.success());
        assert_eq!(
            fields[index].as_encoded_bytes(),
            result.stdout.strip_suffix(b"\n").unwrap()
        );
    }
}

#[test]
fn memberships() {
    let uid = session::real_uid();
    let name = bu_sys::owner_name(uid).unwrap();
    let user = bu_sys::identity::user_by_name(name.as_encoded_bytes()).unwrap();
    assert_eq!(user.uid, uid);
    let primary = bu_sys::group_name(user.gid).unwrap();
    assert_eq!(
        bu_sys::identity::group_id(primary.as_encoded_bytes()),
        Some(user.gid)
    );
    let groups = user.group_list().unwrap();
    assert!(groups.contains(&user.gid));
    let current = session::groups().unwrap();
    assert!(current.iter().all(|gid| groups.contains(gid)));
    #[cfg(target_os = "macos")]
    {
        use std::collections::BTreeSet;
        let result = Command::new("/usr/bin/id").arg("-G").output().unwrap();
        assert!(result.status.success());
        let expected: BTreeSet<u32> = std::str::from_utf8(&result.stdout)
            .unwrap()
            .split_ascii_whitespace()
            .map(|gid| gid.parse().unwrap())
            .collect();
        assert_eq!(current.into_iter().collect::<BTreeSet<_>>(), expected);
    }
}

#[test]
fn resolver() {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    let (canonical, addresses) = bu_sys::resolve_host(b"localhost").unwrap();
    assert_eq!(canonical, b"localhost");
    assert!(!addresses.is_empty());
    assert!(addresses.iter().all(IpAddr::is_loopback));
    for addr in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
    ] {
        let text = addr.to_string();
        let (_, addresses) = bu_sys::resolve_host(text.as_bytes()).unwrap();
        assert_eq!(addresses, [addr]);
    }
    assert!(bu_sys::resolve_host(b"x\0y").is_err());
}

#[test]
fn interface_addresses() {
    use std::{net::IpAddr, process::Command};
    let mut expected = Vec::new();
    #[cfg(target_os = "linux")]
    {
        // Debian's hostname(1) in the pinned image.
        let output = Command::new("hostname").arg("-I").output().unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        expected.extend(
            text.split_ascii_whitespace()
                .map(|s| s.parse::<IpAddr>().unwrap()),
        );
    }
    #[cfg(not(target_os = "linux"))]
    {
        let output = Command::new("/sbin/ifconfig").arg("-a").output().unwrap();
        assert!(output.status.success());
        let mut listed = false;
        for line in String::from_utf8(output.stdout).unwrap().lines() {
            if !line.starts_with(char::is_whitespace) {
                listed = line.split(['<', ',', '>']).any(|flag| flag == "UP")
                    && !line.contains("LOOPBACK");
                continue;
            }
            let mut words = line.split_ascii_whitespace();
            if !listed || !matches!(words.next(), Some("inet" | "inet6")) {
                continue;
            }
            let word = words.next().unwrap().split('%').next().unwrap();
            let address: IpAddr = word.parse().unwrap();
            if !matches!(address, IpAddr::V6(v6) if v6.is_unicast_link_local()) {
                expected.push(address);
            }
        }
    }
    assert_eq!(bu_sys::interface_addresses().unwrap(), expected);
}
