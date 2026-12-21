use super::run;
#[path = "../../crates/bu-holds/fixture.rs"]
mod fixture;
use fixture::Fixture;
use std::os::unix::ffi::OsStrExt;
fn check(p: &bu_proc::Proc, args: &[&[u8]]) -> (u8, Vec<u8>, Vec<u8>) {
    let (mut out, mut err) = (vec![], vec![]);
    let status = run(p, args, &mut out, &mut err).unwrap();
    (status, out, err)
}
#[test]
fn descriptors_and_selection() {
    let f = Fixture::new("list");
    let (s, out, _) = check(&f.0, &[b"-nP", b"-u", b"runner"]);
    assert_eq!(s, 0);
    for field in [
        b"3u".as_slice(),
        b"socket:[96]",
        b"/a b/c\xff",
        b"tree/sub/file",
    ] {
        assert!(out.windows(field.len()).any(|w| w == field));
    }
    let tree = f.1.join("tree");
    assert_eq!(
        check(&f.0, &[b"-t", b"+D", tree.as_os_str().as_bytes()]).1,
        b"27\n"
    );
    assert_eq!(check(&f.0, &[b"-tp27", b"-u^13"]).0, 1);
}
#[path = "../../crates/bu-holds/socket_fixture.rs"]
mod socket_fixture;

#[test]
fn socket_internet_rows() {
    let f = socket_fixture::sockets("internet");
    let (s, out, err) = check(&f.0, &[b"-nP", b"-i"]);
    assert_eq!((s, err), (0, vec![]));
    let ip = std::net::Ipv4Addr::LOCALHOST;
    let out = String::from_utf8(out).unwrap();
    let rows = out
        .lines()
        .skip(1)
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            format!("worker 27 runner 5u IPv4 96 0t0 TCP {ip}:80 (LISTEN)"),
            "worker 27 runner 6u IPv4 97 0t0 UDP *:53".into(),
            format!("worker 27 runner 8u IPv4 99 0t0 TCP {ip}:43981->{ip}:443 (ESTABLISHED)")
        ]
    );
    let (_, out, _) = check(&f.0, &[b"-i", b":80"]);
    assert!(out.ends_with(b"fixture:web (LISTEN)\n"));
    assert_eq!(out.iter().filter(|&&c| c == b'\n').count(), 2);
}

#[test]
fn socket_selectors() {
    let f = socket_fixture::sockets("selectors");
    assert_eq!(
        check(&f.0, &[b"-ti4tCp@alias:1-10,secure", b"-i", b"udp:53"]),
        (0, b"27\n".to_vec(), vec![])
    );
    assert_eq!(
        check(&f.0, &[b"-ti:443", b"-iUDP:80"]),
        (1, b"27\n".to_vec(), vec![])
    );
    assert_eq!(check(&f.0, &[b"-ti:80", b"-u^13"]), (1, vec![], vec![]));
    assert_eq!(check(&f.0, &[b"-ti:81"]), (1, vec![], vec![]));
    assert_eq!(
        check(&f.0, &[b"-ti:81", b"-p27"]),
        (1, b"27\n".to_vec(), vec![])
    );
}

#[test]
fn socket_unix_preserves_bytes() {
    let f = socket_fixture::sockets("unix");
    let (_, out, _) = check(&f.0, &[b"-p27"]);
    let row = out
        .split(|&v| v == b'\n')
        .find(|line| line.ends_with(b"@a b\xff type=STREAM (LISTEN)"))
        .unwrap();
    assert!(row.windows(4).any(|s| s == b"unix"));
    assert_eq!(check(&f.0, &[b"-nPti4UDP:80"]), (1, vec![], vec![]));
}

#[test]
fn effective_owner() {
    let f = Fixture::new("effective");
    std::fs::write(f.0.process(27).join("status"), b"Uid:\t42\t13\t13\t13\n").unwrap();
    assert_eq!(check(&f.0, &[b"-tu13"]).1, b"27\n");
    assert_eq!(check(&f.0, &[b"-tu42"]).0, 1);
}

#[test]
fn control_bytes_stay_in_one_row() {
    let f = Fixture::new("escaped");
    std::os::unix::fs::symlink("a\nb\x1b", f.0.process(27).join("fd/6")).unwrap();
    let out = check(&f.0, &[b"-p27"]).1;
    assert!(out.windows(4).any(|s| s == b"a\\nb"));
    assert!(!out.contains(&27));
}

#[test]
fn unresolved_login_is_an_error_even_when_excluded() {
    let f = Fixture::new("login");
    for arg in [b"-tu^typo".as_slice(), b"-turunner,typo"] {
        let (status, out, err) = check(&f.0, &[arg]);
        assert_eq!(status, 1);
        assert!(out.is_empty() && err.windows(4).any(|s| s == b"typo"));
    }
}

#[test]
fn mounted_directory_selects_children() {
    let f = Fixture::new("mounted");
    let mount = f.1.join("tree");
    std::fs::write(
        f.0.procfs().join("mounts"),
        format!("none {} tmpfs rw 0 0\n", mount.display()),
    )
    .unwrap();
    assert_eq!(
        check(&f.0, &[b"-t", mount.as_os_str().as_bytes()]).1,
        b"27\n"
    );
}

#[test]
fn unreadable_subtree_keeps_siblings() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("denied");
    let tree = f.1.join("tree");
    let denied = tree.join("private");
    std::fs::create_dir(&denied).unwrap();
    std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o000)).unwrap();
    let mut out = vec![];
    let mut err = vec![];
    let result = run(
        &f.0,
        &[b"-t", b"+D", tree.as_os_str().as_bytes()],
        &mut out,
        &mut err,
    );
    std::fs::set_permissions(&denied, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(result.unwrap(), 0);
    assert_eq!(out, b"27\n");
    assert!(err.windows(7).any(|w| w == b"private"));
}

#[test]
fn partial_match_lists_once_and_fails() {
    let f = Fixture::new("partial");
    let held = f.1.join("tree/sub/file");
    let other = f.1.join("other");
    let file = held.as_os_str().as_bytes();
    let name = other.as_os_str().as_bytes();
    assert_eq!(check(&f.0, &[b"-tp27,28"]), (1, b"27\n".to_vec(), vec![]));
    let (status, out, err) = check(&f.0, &[b"-t", name, file]);
    assert_eq!((status, out), (1, b"27\n".to_vec()));
    assert!(err.windows(name.len()).any(|w| w == name));
    std::fs::write(other.as_path(), b"").unwrap();
    assert_eq!(
        check(&f.0, &[b"-t", file, name]),
        (1, b"27\n".to_vec(), vec![])
    );
}

#[test]
fn denied_descriptors_are_visible() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new("nofd");
    let dir = f.0.process(27);
    std::fs::remove_file(dir.join("maps")).unwrap();
    let fd = dir.join("fd");
    std::fs::set_permissions(&fd, std::fs::Permissions::from_mode(0o000)).unwrap();
    let (s, out, _) = check(&f.0, &[b"-p27"]);
    std::fs::set_permissions(&fd, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(s, 0);
    assert!(out.windows(4).any(|w| w == b"NOFD"));
    assert!(out.windows(17).any(|w| w == b"Permission denied"));
}

#[test]
fn device_and_mapping_columns() {
    use std::os::unix::fs::MetadataExt;
    let f = Fixture::new("columns");
    let dir = f.0.process(27);
    std::os::unix::fs::symlink("/dev/null", dir.join("fd/6")).unwrap();
    let path = f.1.join("mapped");
    std::fs::write(&path, b"1234567").unwrap();
    let meta = path.metadata().unwrap();
    let (major, minor) = bu_holds::Id::of(&meta).device;
    let dev = if cfg!(target_os = "linux") {
        format!("{major:x}:{minor:x}")
    } else {
        format!("00:{:x}", meta.dev() - 1)
    };
    std::fs::write(
        dir.join("maps"),
        format!(
            "1000-2000 r--p 00000000 {dev} {} {}\n",
            meta.ino(),
            path.display()
        ),
    )
    .unwrap();
    let out = String::from_utf8(check(&f.0, &[b"-p27"]).1).unwrap();
    let header = out.lines().next().unwrap();
    let mem = out.lines().find(|s| s.ends_with("/mapped")).unwrap();
    assert_eq!(mem.split_whitespace().nth(6), Some("7"));
    let chr = out.lines().find(|s| s.ends_with("/dev/null")).unwrap();
    assert_ne!(chr.split_whitespace().nth(5), mem.split_whitespace().nth(5));
    let raw = std::fs::metadata("/dev/null").unwrap().rdev();
    let device = format!(
        "{},{}",
        ((raw >> 8) & 0xfff) | ((raw >> 32) & 0xfffff000),
        (raw & 255) | ((raw >> 12) & 0xffffff00)
    );
    assert_eq!(chr.split_whitespace().nth(5), Some(device.as_str()));
    assert_eq!(header.find("NAME"), mem.find('/'));
    assert_eq!(header.find("NAME"), chr.find('/'));
}

#[test]
fn and_requires_every_list() {
    let f = Fixture::new("and");
    let held = f.1.join("tree/sub/file");
    let file = held.as_os_str().as_bytes();
    // Without -a either list selects the process; with it both must.
    assert_eq!(check(&f.0, &[b"-t", b"-p27", b"-u", b"14"]).1, b"27\n");
    assert_eq!(
        check(&f.0, &[b"-t", b"-a", b"-p27", b"-u", b"14"]),
        (1, vec![], vec![])
    );
    assert_eq!(
        check(&f.0, &[b"-t", b"-a", b"-p27", b"-u", b"runner"]),
        (0, b"27\n".to_vec(), vec![])
    );
    assert_eq!(
        check(&f.0, &[b"-t", b"-a", b"-u", b"runner", file]).1,
        b"27\n"
    );
    assert_eq!(check(&f.0, &[b"-t", b"-a", b"-p28", file]).1, b"");
    // A file that cannot be found still forms a list that nothing matches.
    let missing = f.1.join("missing");
    let (status, out, _) = check(
        &f.0,
        &[b"-t", b"-a", b"-p27", missing.as_os_str().as_bytes()],
    );
    assert_eq!((status, out), (1, vec![]));
}
